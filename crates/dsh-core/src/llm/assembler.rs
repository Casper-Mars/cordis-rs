//! 流装配（P1-03 方案 §6.1）：把一串 [`StreamChunk`] 累积成内容块 / 用量 / 终态 / replay 信封与一条
//! assistant 消息。
//!
//! 整份 crate 只有这一份「chunk → 块 / 消息」的算法（方案 §8 不变式 2）。纯模块：无服务、无上下文、
//! 无注册；消费方 `use` 就能用。行为逐条对齐上游 `BlockAssembler`（`llm` 包的装配器）：
//!
//! 1. 块按 `index` 首次出现的顺序（首见序）组装，`block-start` 的 `blockType` 记账；只有 delta 的
//!    协议也认（按 delta 的类型补一个隐式 partial）；
//! 2. 已 `block-end` 的块忽略后续 delta（误行为适配器不能撑大内存或污染已完成的块）；
//!    `block-end` 的**第一次**赢；
//! 3. 没有 `block-end` 的块按累计 delta 组装；`tool-call` 的 `id` 缺省 `call-<index>`、`name` 缺省
//!    空串；**未知块类型且没有被 `block-end` 闭合** ⇒ [`BlockAssembler::blocks`] 回
//!    `MALFORMED_RESPONSE`（上游在这里抛）；
//! 4. `finish.kind = max-tokens` ⇒ 丢 `tool-call` 块，`replayState.blocks` 与块**同步裁剪**
//!    （块数不符就整封丢弃 = `None`）；`blocks()` 与 `replay_state()` 共用同一处 keep / drop；
//! 5. [`BlockAssembler::interrupted_blocks`]：只留 text / reasoning 且 `trim()` 后非空；tool-call 与
//!    未闭合的未知块都丢。
//!
//! **回错误而不是 panic**：上游的装配器在「未闭合的未知块」处 `throw`；Rust 侧把同一条规则落成
//! [`LlmError`]（码 `MALFORMED_RESPONSE`，方案 §5.3 码表把「未知块类型」归在这一格），于是
//! `blocks` / `replay_state` / `message` 都回 `Result`，模块里没有 panic 路径。

use std::collections::HashMap;

use super::chunk::{ContentBlockType, FinishReason, ReplayEnvelope, StreamChunk};
use super::failure::{LlmError, LlmFailure, LlmFailureCode};
use crate::values::{
    ContentBlock, JsonObject, Message, MessageId, MessageRole, MessageSource, ReasoningBlock,
    TextBlock, TokenUsage, ToolCallBlock, ToolCallId,
};

/// `MALFORMED_RESPONSE` 错误（消息说明违反的是哪条规则）。
fn malformed(message: impl Into<String>) -> LlmError {
    LlmError::new(LlmFailure::new(message, LlmFailureCode::MalformedResponse))
}

/// 一个内容块的累积状态：`block-start` / delta 记的账，以及 `block-end` 冻结的块。
#[derive(Debug, Clone)]
struct PartialBlock {
    /// 块序号（`index`）。
    index: u32,
    /// `block-start` 的 `blockType`（或首个 delta 推出来的类型）。
    block_type: ContentBlockType,
    /// 文本 / 推理增量累计。
    text: String,
    /// 工具调用的 provider 给 id（delta 给了才有）。
    tool_call_id: Option<ToolCallId>,
    /// 工具名（delta 给了非空 `name` 才有）。
    tool_call_name: Option<String>,
    /// 工具调用参数增量的拼接。
    tool_call_arguments: String,
    /// `block-end` 给的内容块（第一次闭合后冻结，后续 delta / re-close 都忽略）。
    block: Option<ContentBlock>,
}

/// [`BlockAssembler::message`] 的入参：消息的 provider / model 归属与可选的 replay 信封（不含
/// `kind`，`kind = "model"` 由装配器补）。
///
/// 不提供 `Default`：空的 `provider` / `model` 落不了账（`session/validation.rs` 要求 model 来源的
/// `provider` / `model` 非空），[`BlockAssembler::message`] 也会对空串早拒（`INVALID_REQUEST`）。
#[derive(Debug, Clone, PartialEq)]
pub struct ModelSource {
    /// provider 路由键。
    pub provider: String,
    /// provider 侧模型 id。
    pub model: String,
    /// 落进 `source.replayState` 的 replay 信封（给了才出现；通常是 `replay_state()` 的结果）。
    pub replay_state: Option<ReplayEnvelope>,
}

impl ModelSource {
    /// 用 provider 与 model 造一份来源（不带 replay 信封）。
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        ModelSource {
            provider: provider.into(),
            model: model.into(),
            replay_state: None,
        }
    }

    /// 挂上 replay 信封（`source.replayState` 原样落成 `ReplayEnvelope` 的 JSON 形状，走
    /// `serde_json::to_value`）。
    #[must_use]
    pub fn with_replay_state(mut self, replay_state: ReplayEnvelope) -> Self {
        self.replay_state = Some(replay_state);
        self
    }
}

/// `blocks()` 与 `replay_state()` 共用的装配结果（同一处 keep / drop）。
#[derive(Debug, Clone)]
struct Assembled {
    /// 按首见序的内容块（`max-tokens` 截断已经裁过 `tool-call`）。
    blocks: Vec<ContentBlock>,
    /// 与 `blocks` 同步裁剪过的 replay 信封（块数不符或没收到都回 `None`）。
    replay: Option<ReplayEnvelope>,
}

/// 增量装配器：把 chunk 逐个喂进来，读内容块 / 用量 / 终态 / replay 信封 / assistant 消息。
///
/// 读出来的东西只在流结束后读一次（`blocks()` / `usage()` / `finish()` / `replay_state()` /
/// `message(source)`）；取消切断了流就读 `interrupted_blocks()`。
#[derive(Debug, Clone, Default)]
pub struct BlockAssembler {
    /// 首见序的内容块状态（`index` 唯一）。
    partials: Vec<PartialBlock>,
    /// `index` → `partials` 下标。
    positions: HashMap<u32, usize>,
    /// `usage` chunk 报的 token 计数（收到才有）。
    usage: Option<TokenUsage>,
    /// `finish` chunk 的停止原因（收到才有；没收到时 `finish()` 回 `Stop`）。
    finish: Option<FinishReason>,
    /// `finish` chunk 带的 replay 信封（收到才有）。
    replay_state: Option<ReplayEnvelope>,
}

impl BlockAssembler {
    /// 一个空的装配器（还没收到任何 chunk）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入一个 chunk（按流顺序）。
    ///
    /// 已 `block-end` 的块忽略后续 delta 与重复的 `block-end`（第一次赢）；只有 delta 的协议按
    /// delta 的类型补一个隐式 partial；`block-start` 的 `blockType` 记账。
    pub fn push(&mut self, chunk: StreamChunk) {
        match chunk {
            StreamChunk::BlockStart { index, block_type } => {
                if !self.positions.contains_key(&index) {
                    self.insert(index, block_type);
                }
            }
            StreamChunk::TextDelta { index, text } => {
                let partial = self.ensure(index, ContentBlockType::Text);
                if partial.block.is_none() {
                    partial.text.push_str(&text);
                }
            }
            StreamChunk::ReasoningDelta { index, text } => {
                let partial = self.ensure(index, ContentBlockType::Reasoning);
                if partial.block.is_none() {
                    partial.text.push_str(&text);
                }
            }
            StreamChunk::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
            } => {
                let partial = self.ensure(index, ContentBlockType::ToolCall);
                if partial.block.is_none() {
                    partial.tool_call_id = Some(id);
                    if let Some(name) = name {
                        if !name.is_empty() {
                            partial.tool_call_name = Some(name);
                        }
                    }
                    partial.tool_call_arguments.push_str(&arguments_delta);
                }
            }
            StreamChunk::BlockEnd { index, block } => {
                let block_type = ContentBlockType::from(block.block_type());
                let partial = self.ensure(index, block_type);
                if partial.block.is_none() {
                    partial.block = Some(block);
                }
            }
            StreamChunk::Usage { usage } => {
                self.usage = Some(usage);
            }
            StreamChunk::Finish {
                reason,
                replay_state,
                ..
            } => {
                self.finish = Some(reason);
                self.replay_state = replay_state;
            }
        }
    }

    /// 按首见序装配全部已见块（`max-tokens` 截断会丢 `tool-call` 块；未闭合的未知块类型 ⇒
    /// `MALFORMED_RESPONSE`）。
    pub fn blocks(&self) -> Result<Vec<ContentBlock>, LlmError> {
        Ok(self.assembled()?.blocks)
    }

    /// 中断前缀：只留已闭合 / 可闭合的 text / reasoning 块且 `trim()` 后非空（按首见序）。
    ///
    /// tool-call 与未闭合的未知块都丢（中断发生在派发之前，留下 tool-call 就得编一个结果）；
    /// 被 `block-end` 闭合的未知块也丢（不是 text / reasoning）。
    pub fn interrupted_blocks(&self) -> Vec<ContentBlock> {
        self.partials
            .iter()
            .filter_map(|partial| {
                let block_type = partial
                    .block
                    .as_ref()
                    .map(ContentBlock::block_type)
                    .unwrap_or_else(|| partial.block_type.as_str());
                if block_type != "text" && block_type != "reasoning" {
                    return None;
                }
                let block = assemble_partial(partial).ok()?;
                match &block {
                    ContentBlock::Text(text) if !text.text.trim().is_empty() => Some(block),
                    ContentBlock::Reasoning(reasoning) if !reasoning.text.trim().is_empty() => {
                        Some(block)
                    }
                    _ => None,
                }
            })
            .collect()
    }

    /// `usage` chunk 报的 token 计数（收到之前是 `None`）。
    pub fn usage(&self) -> Option<TokenUsage> {
        self.usage.clone()
    }

    /// `finish` chunk 的停止原因；没收到 `finish` 时是 `stop`。
    pub fn finish(&self) -> FinishReason {
        self.finish.clone().unwrap_or(FinishReason::Stop)
    }

    /// `finish` chunk 带的 replay 信封，逐块条目与 [`BlockAssembler::blocks`] 同步裁剪。
    ///
    /// 信封的 `blocks` 条数与已见块数不符 ⇒ 整封丢弃（`None`）；没收到 `finish` ⇒ `None`。
    pub fn replay_state(&self) -> Result<Option<ReplayEnvelope>, LlmError> {
        Ok(self.assembled()?.replay)
    }

    /// 装配好的 assistant 消息：`role = assistant`、`content = blocks()`、
    /// `source = { kind: "model", provider, model, replayState? }`。
    ///
    /// 消息 `id` 由内容与来源派生（纯函数，没有随机源：同样的内容与来源 ⇒ 同样的 id）；需要每个
    /// 事件独立身份的调用方可以改写返回值的 `id`。
    pub fn message(&self, source: ModelSource) -> Result<Message, LlmError> {
        if source.provider.is_empty() || source.model.is_empty() {
            return Err(LlmError::new(LlmFailure::new(
                format!(
                    "model source provider and model must be non-empty (provider len {}, model len {})",
                    source.provider.len(),
                    source.model.len()
                ),
                LlmFailureCode::InvalidRequest,
            )));
        }
        let content = self.blocks()?;
        let mut fields = JsonObject::new();
        fields.insert(
            "provider".to_string(),
            serde_json::Value::String(source.provider.clone()),
        );
        fields.insert(
            "model".to_string(),
            serde_json::Value::String(source.model.clone()),
        );
        if let Some(replay_state) = &source.replay_state {
            let replay_json = serde_json::to_value(replay_state)
                .map_err(|err| malformed(format!("replay state is not serializable: {err}")))?;
            fields.insert("replayState".to_string(), replay_json);
        }
        let message_source =
            MessageSource::new("model", fields).map_err(|err| malformed(err.to_string()))?;
        let id = MessageId::new(format!(
            "assistant-{:016x}",
            fingerprint(&content, &message_source)
        ))
        .map_err(|err| malformed(err.to_string()))?;
        Ok(Message {
            id,
            role: MessageRole::Assistant,
            content,
            source: message_source,
            tool_call_id: None,
            is_error: None,
            extra: JsonObject::new(),
        })
    }

    /// 取（或补建）一个 `index` 的 partial；补建时按首见序追加。
    fn ensure(&mut self, index: u32, block_type: ContentBlockType) -> &mut PartialBlock {
        match self.positions.get(&index).copied() {
            Some(position) => &mut self.partials[position],
            None => self.insert(index, block_type),
        }
    }

    /// 追加一个 partial（调用方保证 `index` 不在表里）。
    fn insert(&mut self, index: u32, block_type: ContentBlockType) -> &mut PartialBlock {
        self.partials.push(PartialBlock {
            index,
            block_type,
            text: String::new(),
            tool_call_id: None,
            tool_call_name: None,
            tool_call_arguments: String::new(),
            block: None,
        });
        let position = self.partials.len() - 1;
        self.positions.insert(index, position);
        &mut self.partials[position]
    }

    /// 唯一的 keep / drop 决策：`blocks()` 与 `replay_state()` 都从这里取，二者不会互相矛盾。
    fn assembled(&self) -> Result<Assembled, LlmError> {
        let all: Vec<ContentBlock> = self
            .partials
            .iter()
            .map(assemble_partial)
            .collect::<Result<Vec<_>, LlmError>>()?;
        let keep: Option<Vec<bool>> =
            if matches!(self.finish.as_ref(), Some(FinishReason::MaxTokens { .. })) {
                Some(
                    all.iter()
                        .map(|block| block.block_type() != "tool-call")
                        .collect(),
                )
            } else {
                None
            };
        let blocks: Vec<ContentBlock> = match &keep {
            None => all.clone(),
            Some(flags) => all
                .iter()
                .zip(flags)
                .filter(|(_, keep)| **keep)
                .map(|(block, _)| block.clone())
                .collect(),
        };
        let replay = match &self.replay_state {
            None => None,
            Some(envelope) => match &envelope.blocks {
                None => Some(envelope.clone()),
                Some(entries) if entries.len() != all.len() => None,
                Some(entries) => match &keep {
                    Some(flags) if blocks.len() != all.len() => Some(ReplayEnvelope {
                        response: envelope.response.clone(),
                        blocks: Some(
                            entries
                                .iter()
                                .zip(flags)
                                .filter(|(_, keep)| **keep)
                                .map(|(entry, _)| entry.clone())
                                .collect(),
                        ),
                    }),
                    _ => Some(envelope.clone()),
                },
            },
        };
        Ok(Assembled { blocks, replay })
    }
}

/// 装配一个 partial：已闭合的块原样交回；否则按累计 delta 组装（未知块类型 ⇒ 报错）。
fn assemble_partial(partial: &PartialBlock) -> Result<ContentBlock, LlmError> {
    if let Some(block) = &partial.block {
        return Ok(block.clone());
    }
    match &partial.block_type {
        ContentBlockType::Text => Ok(ContentBlock::Text(TextBlock {
            text: partial.text.clone(),
            extra: JsonObject::new(),
        })),
        ContentBlockType::Reasoning => Ok(ContentBlock::Reasoning(ReasoningBlock {
            text: partial.text.clone(),
            extra: JsonObject::new(),
        })),
        ContentBlockType::ToolCall => {
            let id = match &partial.tool_call_id {
                Some(id) => id.clone(),
                None => ToolCallId::new(format!("call-{}", partial.index)).map_err(|err| {
                    malformed(format!(
                        "cannot build the default tool call id for block {}: {err}",
                        partial.index
                    ))
                })?,
            };
            Ok(ContentBlock::ToolCall(ToolCallBlock {
                id,
                name: partial.tool_call_name.clone().unwrap_or_default(),
                arguments: partial.tool_call_arguments.clone(),
                extra: JsonObject::new(),
            }))
        }
        other => Err(malformed(format!(
            "cannot assemble incomplete block of type \"{}\" (block {})",
            other.as_str(),
            partial.index
        ))),
    }
}

/// 消息身份的内容指纹：FNV-1a 64（纯、无随机源），覆盖内容块与来源。
///
/// 同内容 + 同来源 ⇒ 同 `MessageId`；需要每个事件独立身份的调用方自己改写返回值的 `id`。
/// 每段先喂它的字节长度再喂字节，多段拼接无歧义（不是裸拼接）。
fn fingerprint(content: &[ContentBlock], source: &MessageSource) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    let mut feed_segment = |segment: &str| {
        let bytes = segment.as_bytes();
        feed(&(bytes.len() as u64).to_le_bytes());
        feed(bytes);
    };
    for block in content {
        feed_segment(&block.to_json().to_string());
    }
    feed_segment(&source.to_json().to_string());
    hash
}
