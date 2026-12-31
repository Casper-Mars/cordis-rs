//! 一次模型流尝试（attempt）的帧与结算（方案 v1.3 §5.4 / §6.7 第 11 步 / §9.4；D-P1-06-13；账本 P106-B29）。
//!
//! **两件一起喂同一串 chunk**（§12.5 已核实的接缝，2026-12-31 实读确认、本卡编译验证）：
//!
//! | 件 | 出处 | 产出 |
//! |---|---|---|
//! | [`BlockAssembler`] | `crate::llm::assembler` | `blocks` / `interrupted_blocks` / `usage` / `finish` / `replay_state` / `message` |
//! | [`AssistantStreamAccumulator`] | `crate::llm::assistant_stream` | compact 记录（`assistant/message.stream` / `assistant/attempt.stream`） |
//!
//! 两件都**只吃原始 chunk**，喂的是同一串；本模块的 [`AttemptSink`] 把「收一块 → 发 Chunk 帧 → 喂两件」
//! 收在一处，驱动只读结果。**不自己另攒一份**：上游 `AssistantStreamAttempt` 就是这两件事。
//!
//! **帧的形状**（[`crate::agent::values::AssistantStreamFrame`]）：`Start`（尝试开始）/ `Chunk`（每次
//! 尝试 index 从 0 稠密）/ `End`（结算：`Committed{event_type, seq}` 或 `Abandoned`，`index` = 发过的
//! chunk 帧数）。`revision` 在整生命期单调（换一次尝试不重置），由驱动持有。
//!
//! **attempt id 形状**（D-P1-06-13）：`<sessionId>:<n>`（n 从 1 起，按这个 Agent 的尝试序数）。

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

/// 一次尝试的累计器：收 chunk → 发 `Chunk` 帧 → 同时喂 [`BlockAssembler`] 与
/// [`AssistantStreamAccumulator`]。
///
/// 它也是 [`ChunkSink`]：`PreparedCall::stream` / `LlmRuntime::stream` 直接拿它当 sink。
pub struct AttemptSink {
    attempt_id: String,
    revision: u64,
    index: u32,
    clock: Rc<dyn ToolClock>,
    emit: FrameEmitter,
    blocks: BlockAssembler,
    compact: AssistantStreamAccumulator,
    finish: Option<FinishReason>,
}

impl std::fmt::Debug for AttemptSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttemptSink")
            .field("attempt_id", &self.attempt_id)
            .field("revision", &self.revision)
            .field("index", &self.index)
            .field("finish", &self.finish)
            .finish_non_exhaustive()
    }
}

impl AttemptSink {
    /// 造一次尝试的累计器（**先**发 `Start` 帧的调用方负责发；本类型只接 `Chunk` / `End`）。
    #[must_use]
    pub fn new(
        attempt_id: impl Into<String>,
        revision: u64,
        clock: Rc<dyn ToolClock>,
        emit: FrameEmitter,
    ) -> Self {
        AttemptSink {
            attempt_id: attempt_id.into(),
            revision,
            index: 0,
            clock,
            emit,
            blocks: BlockAssembler::new(),
            compact: AssistantStreamAccumulator::new(),
            finish: None,
        }
    }

    /// 尝试 id（`<sessionId>:<n>`）。
    #[must_use]
    pub fn attempt_id(&self) -> &str {
        &self.attempt_id
    }

    /// 版本号（整生命期单调）。
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// 已发出的 chunk 帧数（`End` 帧的 `index` 就是它）。
    #[must_use]
    pub fn frames_sent(&self) -> u32 {
        self.index
    }

    /// 收一块：发 `Chunk` 帧（index 稠密零基）、喂两个累计器、记下 `finish`。
    pub fn push(&mut self, chunk: StreamChunk) {
        let time = self.clock.now_ms();
        let index = self.index;
        self.index += 1;
        (self.emit)(AssistantStreamFrame::Chunk {
            attempt_id: self.attempt_id.clone(),
            revision: self.revision,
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

    /// 发 `Start` 帧（尝试开始；驱动在推流之前调一次）。
    pub fn emit_start(&self, turn: u64, step: u64) {
        (self.emit)(AssistantStreamFrame::Start {
            attempt_id: self.attempt_id.clone(),
            revision: self.revision,
            turn,
            step,
        });
    }

    /// 发 `End` 帧（结算；驱动在落盘 / 丢弃之后调一次）。
    pub fn emit_end(&self, outcome: StreamEndOutcome) {
        (self.emit)(AssistantStreamFrame::End {
            attempt_id: self.attempt_id.clone(),
            revision: self.revision,
            index: self.index,
            outcome,
        });
    }

    /// 装配好的内容块（`max-tokens` 截断丢掉 `tool-call` 块；未闭合的未知块类型 ⇒ 错）。
    ///
    /// # Errors
    ///
    /// 见 [`BlockAssembler::blocks`]（`MALFORMED_RESPONSE`）。
    // 例外：`LlmError` 的形状由 P1-03 方案 §5.3 钉死（`failure` + `cause`），不为 clippy 的
    // 128 字节阈值改签名 —— 与 `llm` 模块的同一条处置一致。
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
    // 例外同上：签名里的 `LlmError` 是 P1-03 的既有形状，不为了 lint 包一层 Box。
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

/// 一条 `assistant/attempt` 的事件载荷构造（把丢弃的那次落下来；§6.9 第 1 步）。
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
