//! 一次模型流尝试（attempt）的帧与结算（**上游口径** `e018ed8:packages/core/agent-loop/src/assistant-stream.ts`；
//! 方案 v1.3 §5.4 / §6.7 第 11 步 / §9.4；D-P1-06-13；账本 P106-B29）。
//!
//! **两件一起喂同一串 chunk**（§12.5 已核实的接缝）：[`crate::llm::assembler::BlockAssembler`]
//! （`blocks` / `interrupted_blocks` / `usage` / `finish` / `replay_state` / `message`）与
//! [`crate::llm::assistant_stream::AssistantStreamAccumulator`]（compact 记录）。上游
//! `AssistantStreamAttempt` 就是这两件事，本模块的 [`AttemptSink`] 只把它们与帧收在一处。
//!
//! **`revision` 逐帧分配**（结构评审 major 3，上游 `nextRevision()`）：`start` 一次、**每个 `push`
//! 一次**、`settle` / `abandon` 一次 —— 一帧拿一个严格递增的数，整生命期单调（驱动持一个
//! `Rc<Cell<u64>>` 发给每个尝试）。**不是**「一次尝试一个 revision」。
//!
//! **帧的形状**（[`crate::agent::values::AssistantStreamFrame`]）：`Start`（尝试开始）/ `Chunk`（每次
//! 尝试 index 从 0 稠密）/ `End`（结算：`Committed{event_type, seq}` 或 `Abandoned`，`index` = 发过的
//! chunk 帧数）。**`settle` 先落盘再发帧**（上游同上）；落盘失败 ⇒ 发 `Abandoned` 并把错上抛。
//!
//! **`Start` 帧晚发**（上游 `agent.ts:481` `live.start()`：**拿到 stream 之后**才停靠）：分派前失败
//! （`llm.stream` 原样回 `Err` 的两条路：`NO_ADAPTER`、请求前闸门拒绝 —— 适配器**自己在流里**失败不算，
//! 那条被归一成终态 `Finish{Error}` 并回 `Ok`）一个帧都不发 —— 驱动不调 `emit_start`、也不落
//! `assistant/attempt`。`Start` 由第一块 chunk（`push` 里补发）或驱动分派成功后的 `emit_start` 发出，
//! 两者幂等，仍只一条。
//!
//! **attempt id 形状**（D-P1-06-13）：`<sessionId>:<n>`（n 按这个 Agent 的尝试序数，与 revision 无关）。

use std::rc::Rc;

use crate::agent::values::{AssistantStreamFrame, StreamEndOutcome};
use crate::error::DshError;
use crate::llm::assembler::{BlockAssembler, ModelSource};
use crate::llm::assistant_stream::{
    AssistantStreamAccumulator, AssistantStreamRecord, TimedStreamChunk,
};
use crate::llm::chunk::{FinishReason, StreamChunk};
use crate::llm::failure::{LlmError, LlmFailure};
use crate::llm::sink::ChunkSink;
use crate::session::SessionSeq;
use crate::tools::clock::ToolClock;
use crate::values::{ContentBlock, Message, TokenUsage};

/// 帧的发射口（`agent/assistant-stream` 的 emit 派发器，由驱动接上）。
pub type FrameEmitter = Rc<dyn Fn(AssistantStreamFrame)>;
/// `revision` 的分配口（上游 `nextRevision`）：**每发一帧问一次**，回来一个严格递增的数。
pub type RevisionAllocator = Rc<dyn Fn() -> u64>;

/// 一次尝试的累计器：收 chunk → 发 `Chunk` 帧 → 同时喂 [`BlockAssembler`] 与
/// [`AssistantStreamAccumulator`]。
///
/// 它也是 [`ChunkSink`]：`PreparedCall::stream` / `LlmRuntime::stream` 直接拿它当 sink。
pub struct AttemptSink {
    attempt_id: String,
    next_revision: RevisionAllocator,
    index: u32,
    clock: Rc<dyn ToolClock>,
    emit: FrameEmitter,
    blocks: BlockAssembler,
    compact: AssistantStreamAccumulator,
    finish: Option<FinishReason>,
    terminal: bool,
    /// 这次尝试属于哪个 `(turn, step)`（[`AttemptSink::new`] 给的，之后不改）：`Start` 帧用它。
    /// 收进构造函数而不是后补，`Start` 帧的 turn / step 就**漏不了**（没人能在没给 turn / step 的
    /// sink 上推 chunk）。
    turn: u64,
    step: u64,
    /// 这次尝试是否已经发过 `Start` 帧（`Start` 只发一次，晚发也算）。
    started: bool,
}

impl std::fmt::Debug for AttemptSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttemptSink")
            .field("attempt_id", &self.attempt_id)
            .field("index", &self.index)
            .field("finish", &self.finish)
            .field("terminal", &self.terminal)
            .finish_non_exhaustive()
    }
}

impl AttemptSink {
    /// 造一次尝试的累计器（`emit_start` / `push` / `emit_end` 各向 `next_revision` 要一个新数）。
    ///
    /// **`turn` / `step` 在这里一次性给定**（`Start` 帧用它们，之后改不了）：`Start` 帧的
    /// turn / step 因此**不可能漏** —— 没有「先造 sink、忘了给它 turn / step 就推 chunk」那条路
    /// （`Start` 仍要等拿到流才发，见 [`AttemptSink::emit_start`] / [`AttemptSink::push`]）。
    ///
    /// **签名变更（相对上一个 commit 的 `&self` / 无 turn、step 版）**：构造多收 `turn`、`step` 两个
    /// 参数（原来的 `arm_start(turn, step)` 后补口已删）；`emit_start` 由 `&self` 变 `&mut self` 且
    /// 不再带参数 —— 见 [`AttemptSink::emit_start`] 的说明。
    #[must_use]
    pub fn new(
        attempt_id: impl Into<String>,
        turn: u64,
        step: u64,
        next_revision: RevisionAllocator,
        clock: Rc<dyn ToolClock>,
        emit: FrameEmitter,
    ) -> Self {
        AttemptSink {
            attempt_id: attempt_id.into(),
            turn,
            step,
            next_revision,
            index: 0,
            clock,
            emit,
            blocks: BlockAssembler::new(),
            compact: AssistantStreamAccumulator::new(),
            finish: None,
            terminal: false,
            started: false,
        }
    }

    /// 尝试 id（`<sessionId>:<n>`）。
    #[must_use]
    pub fn attempt_id(&self) -> &str {
        &self.attempt_id
    }

    /// 已发出的 chunk 帧数（`End` 帧的 `index` 就是它）。
    #[must_use]
    pub fn frames_sent(&self) -> u32 {
        self.index
    }

    /// 这次尝试是否已经发过终帧（上游 `ended` 的反面：`terminal`）。
    #[must_use]
    pub fn ended(&self) -> bool {
        self.terminal
    }

    fn revision(&self) -> u64 {
        (self.next_revision)()
    }

    /// 这次尝试是否已经发过 `Start` 帧。
    #[must_use]
    pub fn started(&self) -> bool {
        self.started
    }

    /// 发 `Start` 帧（尝试开始；驱动在**拿到流之后**调一次，上游 `agent.ts:481` `live.start()`）。
    ///
    /// 幂等：第一块 chunk 已经替它发过就什么都不做（帧仍然只发一条）。分派前失败
    /// （`prepared_call.stream` 的两处 `INVALID_PREPARED_CALL` / `llm.stream` 的 `NO_ADAPTER` 与
    /// 请求前闸门拒绝）**不许调它**，那次尝试一个帧都不发。
    ///
    /// **签名变更（相对上一个 commit）**：由 `&self` 变 `&mut self`（要写 `started` 那位）且不再带
    /// `turn` / `step` 参数 —— 那两个数在 [`AttemptSink::new`] 里一次性给定，改不了也漏不了。
    pub fn emit_start(&mut self) {
        self.latch_start();
    }

    /// 把 `Start` 帧补发出来（还没发过才发；turn / step 来自 [`AttemptSink::new`]，不会缺）。
    fn latch_start(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        (self.emit)(AssistantStreamFrame::Start {
            attempt_id: self.attempt_id.clone(),
            revision: self.revision(),
            turn: self.turn,
            step: self.step,
        });
    }

    /// 收一块：发 `Chunk` 帧（index 稠密零基、revision 每次新分配）、喂两个累计器、记下 `finish`。
    ///
    /// 第一块 chunk 进来时先把 `Start` 帧补发出来（`Start` 永远在 `Chunk` 之前、revision 更小）；
    /// turn / step 来自 [`AttemptSink::new`]，`push` **不可能**推出「有 chunk、没 `Start`」的一次尝试。
    pub fn push(&mut self, chunk: StreamChunk) {
        self.latch_start();
        let time = self.clock.now_ms();
        let index = self.index;
        self.index += 1;
        (self.emit)(AssistantStreamFrame::Chunk {
            attempt_id: self.attempt_id.clone(),
            revision: self.revision(),
            index,
            time,
            chunk: chunk.clone(),
        });
        if let StreamChunk::Finish { reason, .. } = &chunk {
            self.finish = Some(reason.clone());
        }
        self.compact.push(TimedStreamChunk {
            time,
            chunk: chunk.clone(),
        });
        self.blocks.push(chunk);
    }

    /// 发 `End` 帧（结算；驱动在落盘 / 丢弃之后调一次）。终帧只发一次。
    ///
    /// **只在 `Start` 之后**（`debug_assert!` 守着，不是靠调用方记性）：分派前失败的那次尝试没开始
    /// 过，不该调到这儿 —— 驱动调它之前先看 [`AttemptSink::started`]，没开始过就一个帧都不发
    /// （不许留一条孤立的 `End`）。
    pub fn emit_end(&mut self, outcome: StreamEndOutcome) {
        debug_assert!(
            self.started,
            "AttemptSink::emit_end before emit_start: an End frame without a Start frame leaks a bare terminal frame"
        );
        if self.terminal {
            return;
        }
        self.terminal = true;
        (self.emit)(AssistantStreamFrame::End {
            attempt_id: self.attempt_id.clone(),
            revision: self.revision(),
            index: self.index,
            outcome,
        });
    }

    /// 装配好的内容块（`max-tokens` 截断丢掉 `tool-call` 块；未闭合的未知块类型 ⇒ 错）。
    ///
    /// # Errors
    ///
    /// 见 [`BlockAssembler::blocks`]（`MALFORMED_RESPONSE`）。
    ///
    /// # 例外
    ///
    /// `LlmError` 的形状由 P1-03 方案 §5.3 钉死（`failure` + `cause`），不为 clippy 的 128 字节阈值改签名
    /// —— 与 `llm` 模块的同一条处置一致。
    #[allow(clippy::result_large_err)]
    pub fn blocks(&self) -> Result<Vec<ContentBlock>, LlmError> {
        self.blocks.blocks()
    }

    /// 中断前缀：只留已闭合 / 可闭合的 text / reasoning 块（取消落一条 `assistant/message{interrupted}` 时用）。
    #[must_use]
    pub fn interrupted_blocks(&self) -> Vec<ContentBlock> {
        self.blocks.interrupted_blocks()
    }

    /// 适配器报的用量（没报 ⇒ `None`）。
    #[must_use]
    pub fn usage(&self) -> Option<TokenUsage> {
        self.blocks.usage()
    }

    /// 终态（没收到 `finish` ⇒ `Stop`）。
    #[must_use]
    pub fn finish(&self) -> FinishReason {
        self.finish.clone().unwrap_or_else(|| self.blocks.finish())
    }

    /// 这次尝试是不是**失败终态**（`error` / `aborted`）的失败事实。
    #[must_use]
    pub fn failure(&self) -> Option<LlmFailure> {
        match &self.finish {
            Some(FinishReason::Error { failure }) | Some(FinishReason::Aborted { failure }) => {
                Some(failure.clone())
            }
            _ => None,
        }
    }

    /// `finish` 记录带的 replay 信封（取消交付前缀时写进 `source.replayState`）。
    ///
    /// # Errors
    ///
    /// 见 [`BlockAssembler::replay_state`]（信封块数与已见块数不符 ⇒ `None`）。
    ///
    /// # 例外
    ///
    /// 同 [`AttemptSink::blocks`]：`LlmError` 的既有形状不改。
    #[allow(clippy::result_large_err)]
    pub fn replay_state(&self) -> Result<Option<crate::llm::chunk::ReplayEnvelope>, LlmError> {
        self.blocks.replay_state()
    }

    /// compact 流记录（`assistant/message.stream` / `assistant/attempt.stream` 的载荷）。
    #[must_use]
    pub fn compact_records(&self) -> Vec<AssistantStreamRecord> {
        self.compact.snapshot()
    }

    /// 装配好的 assistant 消息（`source.kind = "model"` + provider / model / replayState）。
    ///
    /// # Errors
    ///
    /// 见 [`BlockAssembler::message`] 与 [`BlockAssembler::replay_state`]。
    ///
    /// # 例外
    ///
    /// 同 [`AttemptSink::blocks`]：`LlmError` 的既有形状不改。
    #[allow(clippy::result_large_err)]
    pub fn message(&self, provider: &str, model: &str) -> Result<Message, LlmError> {
        let mut source = ModelSource::new(provider, model);
        if let Some(replay) = self.blocks.replay_state()? {
            source = source.with_replay_state(replay);
        }
        self.blocks.message(source)
    }
}

impl ChunkSink for AttemptSink {
    fn chunk(&mut self, chunk: StreamChunk) -> Result<(), LlmError> {
        self.push(chunk);
        Ok(())
    }
}

/// 结算方式：`Committed` 带落盘的事件类型名与 seq（`assistant/message` 或 `assistant/attempt`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptSettlement {
    /// 已落盘：`assistant/message` 或 `assistant/attempt`（在通知之前提交）。
    Committed {
        /// 落盘的事件类型名。
        event_type: String,
        /// 落盘那条事件的 seq。
        seq: SessionSeq,
    },
    /// 没有落盘、被丢弃。
    Abandoned,
}

impl AttemptSettlement {
    /// 落成 `End` 帧的 `outcome`。
    #[must_use]
    pub fn outcome(&self) -> StreamEndOutcome {
        match self {
            AttemptSettlement::Committed { event_type, seq } => StreamEndOutcome::Committed {
                event_type: event_type.clone(),
                seq: *seq,
            },
            AttemptSettlement::Abandoned => StreamEndOutcome::Abandoned,
        }
    }

    /// 落盘那条事件的类型名（没落盘 ⇒ `None`）。
    #[must_use]
    pub fn event_type(&self) -> Option<&str> {
        match self {
            AttemptSettlement::Committed { event_type, .. } => Some(event_type),
            AttemptSettlement::Abandoned => None,
        }
    }
}

/// 尝试 id：`<sessionId>:<n>`（D-P1-06-13 的形状；用例按前缀判）。
#[must_use]
pub fn attempt_id(session_id: &str, ordinal: u64) -> String {
    format!("{session_id}:{ordinal}")
}

/// 一条 `assistant/attempt` 的事件输入（把丢弃 / 失败的那次落下来）。
///
/// # Errors
///
/// `session.event_envelope`：事件输入构造失败（本载荷不需要表面意图，此路不可达）。
pub fn assistant_attempt_input(
    turn: u64,
    step: u64,
    stream: Vec<AssistantStreamRecord>,
) -> Result<crate::session::EventInput, DshError> {
    use crate::session::{AssistantAttemptEvent, CoreEvent, EventInput, EventPayload};
    EventInput::new(
        EventPayload::Core(CoreEvent::AssistantAttempt(AssistantAttemptEvent {
            turn,
            step,
            stream,
            extra: Default::default(),
        })),
        None,
    )
}
