//! 助理流记录的强类型与读取器（P1-03 方案 §5.2 / §6.1）：compact record 的四类形状 + 未知记录透传臂、
//! 累加器 `AssistantStreamAccumulator`、展开 `expand_assistant_stream`、装配入口
//! `assemble_assistant_stream` 与读取器。
//!
//! **解码宽容、消费严格**（方案 §5.2 / D-P1-03-05）：
//!
//! - 解码（`Deserialize` / [`AssistantStreamRecord::from_json`]）：先读 `type`；四个已知名字之一
//!   且形状逐条合规（键集恰好相等 / `dt.len == members.len - 1` / 时间与 index 是安全整数 /
//!   成员非空 / `id` 与 `name` 非空）⇒ 落成强类型；**其余任何值**（未知 `type`、或已知
//!   `type` 但形状不合）⇒ [`AssistantStreamRecord::Unknown`] 原样保留，**解码不失败**（日志里读
//!   到的每条记录都要能打开，比 TS 更严会打破跨语言双向可读）；
//! - 序列化：四个已知记录写回 TS 的形状；`Unknown` 原样写回；
//! - **严格校验只在** [`expand_assistant_stream`]：它逐条校验并回 `MALFORMED_RESPONSE`（消息点名
//!   `record.type` 与原因）；`Unknown` 记录**无条件被拒**（方案 §5.2 / §6.1 规则 6 的 `Unknown` → 拒，
//!   不因原始 JSON 形状合规而放行）；[`assemble_assistant_stream`] 对 `Unknown` 同样无条件拒。
//!
//! 累加器的打包条件（方案 §6.1 规则 7）：`text-delta` / `reasoning-delta` 合并进上一条 run 的条件 =
//! 上一条同 type **且** 同 `index` **且** 时间差是可表示的安全整数；`tool-call-delta` 还要 `id` 相同
//! **且** `name` 的有无与取值都相同；不满足就开新 run；`name` 为空串的 chunk 不进 run（原样落成裸
//! `chunk` 记录；`id` 由 [`crate::values::ToolCallId`] 保证非空，空 `id` 在类型上构造不出来）。
//! `snapshot()` 出的记录**不带** `lastTime`（累加器的内部量），`dt` / `texts` / `args` 是拷贝。
//!
//! 本模块是纯模块：无服务、无上下文、无注册，也不碰任何会话运行时。

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map as JsonMap, Value as JsonValue};

use super::assembler::BlockAssembler;
use super::chunk::StreamChunk;
use super::failure::{LlmError, LlmFailure, LlmFailureCode};
use crate::values::{ContentBlock, ToolCallId};

/// JavaScript 的安全整数上界（2^53 - 1）：时间戳与 `dt` / `index` 都不许超过它。
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// `MALFORMED_RESPONSE` 错误，消息点名第几条记录、`record.type` 与原因。
fn record_error(position: usize, record_type_label: &str, reason: &str) -> LlmError {
    LlmError::new(LlmFailure::new(
        format!("assistant stream record {position} (type {record_type_label}): {reason}"),
        LlmFailureCode::MalformedResponse,
    ))
}

/// 已知记录（`text-chunks` / `reasoning-chunks` / `tool-call-chunks` / `chunk`）的 `MALFORMED_RESPONSE`
/// 错误：`record.type` 照 JSON 字符串写。
fn known_record_error(position: usize, type_name: &str, reason: &str) -> LlmError {
    record_error(position, &format!("\"{type_name}\""), reason)
}

/// 一条模型 chunk 与它原来的会话时间戳（毫秒，安全整数）。
#[derive(Debug, Clone, PartialEq)]
pub struct TimedStreamChunk {
    /// 会话给的时间戳（毫秒；安全整数 ≤ 2^53 - 1）。
    pub time: u64,
    /// 那条 chunk。
    pub chunk: StreamChunk,
}

/// 一次模型流尝试的无损 compact 记录（方案 §5.2）：四类 TS 形状 + Rust 侧的未知记录透传臂。
///
/// 判别式就是变体名：`text-chunks` / `reasoning-chunks` / `tool-call-chunks` / `chunk`；
/// [`AssistantStreamRecord::Unknown`] 原样保留没认出来的 JSON（解码宽容，严格校验在
/// [`expand_assistant_stream`]）。
#[derive(Debug, Clone, PartialEq)]
pub enum AssistantStreamRecord {
    /// `text-chunks`：一段 `text-delta` 的打包（`time0` + 逐条间隔 `dt` + 逐条文本 `texts`）。
    TextChunks {
        /// 第一条成员的时间戳。
        time0: u64,
        /// 块序号。
        index: u32,
        /// 相邻成员的时间差（`dt.len() == texts.len() - 1`）。
        dt: Vec<u64>,
        /// 逐条文本增量（非空）。
        texts: Vec<String>,
    },
    /// `reasoning-chunks`：一段 `reasoning-delta` 的打包。
    ReasoningChunks {
        /// 第一条成员的时间戳。
        time0: u64,
        /// 块序号。
        index: u32,
        /// 相邻成员的时间差（`dt.len() == texts.len() - 1`）。
        dt: Vec<u64>,
        /// 逐条推理增量（非空）。
        texts: Vec<String>,
    },
    /// `tool-call-chunks`：一段 `tool-call-delta` 的打包（同 `index` / 同 `id` / 同 `name` 有无与取值）。
    ToolCallChunks {
        /// 第一条成员的时间戳。
        time0: u64,
        /// 块序号。
        index: u32,
        /// 相邻成员的时间差（`dt.len() == args.len() - 1`）。
        dt: Vec<u64>,
        /// provider 给调用 id（非空）。
        id: ToolCallId,
        /// 工具名（非空；没有就是 `None`，序列化时整键省略）。
        name: Option<String>,
        /// 逐条参数增量（非空）。
        args: Vec<String>,
    },
    /// `chunk`：一条原样落账的 chunk（累加器从不打包的那些，外加带空 `name` 的 tool delta）。
    Chunk {
        /// 会话给的时间戳（毫秒；安全整数）。
        time: u64,
        /// 那条 chunk。
        chunk: StreamChunk,
    },
    /// 未知记录：没认出来的 JSON 原样保留，序列化时原样写回。
    Unknown(JsonValue),
}

/// 读取器里「只以裸 `chunk` 记录出现的 4 类 chunk」（上游 `RawStreamChunkType` 的 Rust 落法：
/// 累加器从不把这些打包成 run，所以每条都一定是裸 `chunk` 记录）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RawStreamChunkType {
    /// `block-start`。
    BlockStart,
    /// `block-end`。
    BlockEnd,
    /// `usage`。
    Usage,
    /// `finish`。
    Finish,
}

impl RawStreamChunkType {
    /// 这条 chunk 是不是本类型。
    fn matches(self, chunk: &StreamChunk) -> bool {
        matches!(
            (self, chunk),
            (
                RawStreamChunkType::BlockStart,
                StreamChunk::BlockStart { .. }
            ) | (RawStreamChunkType::BlockEnd, StreamChunk::BlockEnd { .. })
                | (RawStreamChunkType::Usage, StreamChunk::Usage { .. })
                | (RawStreamChunkType::Finish, StreamChunk::Finish { .. })
        )
    }
}

impl AssistantStreamRecord {
    /// 从 JSON 构造（宽容解码：已知类型且形状合规 ⇒ 强类型；其余任何值 ⇒ `Unknown(原值)`）。
    ///
    /// 不失败：日志里读到的每条记录都要能打开（严格校验在 [`expand_assistant_stream`]）。
    pub fn from_json(value: &JsonValue) -> Self {
        match parse_record(value) {
            Ok(record) => record,
            Err(_) => AssistantStreamRecord::Unknown(value.clone()),
        }
    }

    /// 落盘 JSON 形状（四个已知记录写回 TS 形状；`Unknown` 原样写回）。
    pub fn to_json(&self) -> JsonValue {
        match self {
            AssistantStreamRecord::TextChunks {
                time0,
                index,
                dt,
                texts,
            } => run_json("text-chunks", *time0, *index, dt, texts),
            AssistantStreamRecord::ReasoningChunks {
                time0,
                index,
                dt,
                texts,
            } => run_json("reasoning-chunks", *time0, *index, dt, texts),
            AssistantStreamRecord::ToolCallChunks {
                time0,
                index,
                dt,
                id,
                name,
                args,
            } => {
                let mut object = JsonMap::new();
                object.insert(
                    "type".to_string(),
                    JsonValue::String("tool-call-chunks".to_string()),
                );
                object.insert("time0".to_string(), JsonValue::from(*time0));
                object.insert("index".to_string(), JsonValue::from(*index));
                object.insert("dt".to_string(), JsonValue::from(dt.clone()));
                object.insert("id".to_string(), JsonValue::String(id.as_str().to_string()));
                if let Some(name) = name {
                    object.insert("name".to_string(), JsonValue::String(name.clone()));
                }
                object.insert("args".to_string(), JsonValue::from(args.clone()));
                JsonValue::Object(object)
            }
            AssistantStreamRecord::Chunk { time, chunk } => {
                let mut object = JsonMap::new();
                object.insert("type".to_string(), JsonValue::String("chunk".to_string()));
                object.insert("time".to_string(), JsonValue::from(*time));
                object.insert("chunk".to_string(), chunk.to_json());
                JsonValue::Object(object)
            }
            AssistantStreamRecord::Unknown(value) => value.clone(),
        }
    }
}

impl Serialize for AssistantStreamRecord {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AssistantStreamRecord {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = JsonValue::deserialize(deserializer)?;
        Ok(AssistantStreamRecord::from_json(&value))
    }
}

/// 一段 run 记录的 JSON 形状（`text-chunks` / `reasoning-chunks` 共用）。
fn run_json(type_name: &str, time0: u64, index: u32, dt: &[u64], texts: &[String]) -> JsonValue {
    let mut object = JsonMap::new();
    object.insert("type".to_string(), JsonValue::String(type_name.to_string()));
    object.insert("time0".to_string(), JsonValue::from(time0));
    object.insert("index".to_string(), JsonValue::from(index));
    object.insert("dt".to_string(), JsonValue::from(dt.to_vec()));
    object.insert("texts".to_string(), JsonValue::from(texts.to_vec()));
    JsonValue::Object(object)
}

/// 一条记录的累加状态（run 的 `lastTime` 只在这里，`snapshot()` 不带出去）。
#[derive(Debug, Clone)]
struct MutableRun {
    /// 打包类型与（工具调用的）`id` / `name`。
    kind: RunKind,
    /// 第一条成员的时间戳。
    time0: u64,
    /// 块序号。
    index: u32,
    /// 相邻成员的时间差。
    dt: Vec<u64>,
    /// 逐条增量文本（工具调用是参数增量）。
    fragments: Vec<String>,
    /// 最后一条成员的时间戳（合并条件用）。
    last_time: u64,
}

/// run 的类型与合并键。
#[derive(Debug, Clone, PartialEq, Eq)]
enum RunKind {
    /// `text-delta` run。
    Text,
    /// `reasoning-delta` run。
    Reasoning,
    /// `tool-call-delta` run（合并条件含 `id` 与 `name` 的有无与取值）。
    ToolCall {
        /// provider 给调用 id。
        id: ToolCallId,
        /// 工具名（非空；没有就是 `None`）。
        name: Option<String>,
    },
}

/// 累加器里的一条记录：run 或裸 chunk。
#[derive(Debug, Clone)]
enum MutableRecord {
    /// 一段可合并的 delta run。
    Run(MutableRun),
    /// 一条不打包的裸 chunk。
    Chunk {
        /// 时间戳。
        time: u64,
        /// 那条 chunk。
        chunk: StreamChunk,
    },
}

/// 一次模型流尝试的增量压缩器：不保留第二份原始 chunk 列表（方案 §6.1 规则 7 / 8）。
#[derive(Debug, Clone, Default)]
pub struct AssistantStreamAccumulator {
    /// 首见序的记录。
    records: Vec<MutableRecord>,
}

impl AssistantStreamAccumulator {
    /// 一个空累加器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 收一条带时间戳的 chunk；回一份脱离累加器的副本（装配与实时发布用）。
    ///
    /// 合并条件见模块文档；不满足就开新 run。`block-start` / `block-end` / `usage` / `finish` 与
    /// `name` 为空串的 `tool-call-delta` 原样落成裸 `chunk` 记录。
    ///
    /// 时间戳超出安全整数范围时仍按原值记账，但不与相邻 run 合并（严格校验在
    /// [`expand_assistant_stream`]）。
    pub fn push(&mut self, value: TimedStreamChunk) -> TimedStreamChunk {
        let TimedStreamChunk { time, chunk } = value;
        match &chunk {
            StreamChunk::TextDelta { index, text } => {
                self.push_run(RunKind::Text, *index, text, time);
            }
            StreamChunk::ReasoningDelta { index, text } => {
                self.push_run(RunKind::Reasoning, *index, text, time);
            }
            StreamChunk::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
            } => {
                if name.as_deref() == Some("") {
                    self.records.push(MutableRecord::Chunk {
                        time,
                        chunk: chunk.clone(),
                    });
                } else {
                    let kind = RunKind::ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                    };
                    self.push_run(kind, *index, arguments_delta, time);
                }
            }
            StreamChunk::BlockStart { .. }
            | StreamChunk::BlockEnd { .. }
            | StreamChunk::Usage { .. }
            | StreamChunk::Finish { .. } => {
                self.records.push(MutableRecord::Chunk {
                    time,
                    chunk: chunk.clone(),
                });
            }
        }
        TimedStreamChunk { time, chunk }
    }

    /// 当前的 compact 记录（落 durable 事件的形状）：run 不带 `lastTime`，`dt` / `texts` / `args` 是
    /// 拷贝。
    pub fn snapshot(&self) -> Vec<AssistantStreamRecord> {
        self.records
            .iter()
            .map(|record| match record {
                MutableRecord::Chunk { time, chunk } => AssistantStreamRecord::Chunk {
                    time: *time,
                    chunk: chunk.clone(),
                },
                MutableRecord::Run(run) => match &run.kind {
                    RunKind::Text => AssistantStreamRecord::TextChunks {
                        time0: run.time0,
                        index: run.index,
                        dt: run.dt.clone(),
                        texts: run.fragments.clone(),
                    },
                    RunKind::Reasoning => AssistantStreamRecord::ReasoningChunks {
                        time0: run.time0,
                        index: run.index,
                        dt: run.dt.clone(),
                        texts: run.fragments.clone(),
                    },
                    RunKind::ToolCall { id, name } => AssistantStreamRecord::ToolCallChunks {
                        time0: run.time0,
                        index: run.index,
                        dt: run.dt.clone(),
                        id: id.clone(),
                        name: name.clone(),
                        args: run.fragments.clone(),
                    },
                },
            })
            .collect()
    }

    /// 追加一条 delta：能并进上一条 run 就并，否则开新 run。
    fn push_run(&mut self, kind: RunKind, index: u32, fragment: &str, time: u64) {
        if let Some(MutableRecord::Run(previous)) = self.records.last_mut() {
            if previous.kind == kind && previous.index == index {
                if let Some(gap) = mergable_gap(previous.last_time, time) {
                    previous.dt.push(gap);
                    previous.fragments.push(fragment.to_string());
                    previous.last_time = time;
                    return;
                }
            }
        }
        self.records.push(MutableRecord::Run(MutableRun {
            kind,
            time0: time,
            index,
            dt: Vec::new(),
            fragments: vec![fragment.to_string()],
            last_time: time,
        }));
    }
}

/// 两步时间戳之间的间隔能不能表示成安全整数（`next - previous` 非负且不超过安全整数上界，
/// 且两端都在安全整数范围内）。
fn mergable_gap(previous: u64, next: u64) -> Option<u64> {
    if previous > MAX_SAFE_INTEGER || next > MAX_SAFE_INTEGER {
        return None;
    }
    let gap = next.checked_sub(previous)?;
    (gap <= MAX_SAFE_INTEGER).then_some(gap)
}

/// 展开成逐条 chunk 的序列（方案 §6.1 规则 6）：保留每个 delta 的边界与重构出的时间戳
/// （`time0` 起、按 `dt` 累积），`chunk` 记录原样。
///
/// **严格校验在这里**：每条记录按 TS 的 `validateRecord` / `validateRun` 同一套规则判（键集恰好
/// 等于该记录的键集 / `dt.len == members.len - 1` / 时间与 index 是安全整数 / 成员非空 / `id`
/// 与 `name` 非空）；`Unknown` 记录**无条件被拒**（哪怕原始 JSON 形状合规也不放行；消息点名
/// `record.type` 与原因）。失败一律 `MALFORMED_RESPONSE`。
pub fn expand_assistant_stream(
    records: &[AssistantStreamRecord],
) -> Result<Vec<TimedStreamChunk>, LlmError> {
    let mut chunks = Vec::new();
    for (position, record) in records.iter().enumerate() {
        expand_record(position, record, &mut chunks)?;
    }
    Ok(chunks)
}

/// 展开一条记录（`position` 只用于错误消息）。
fn expand_record(
    position: usize,
    record: &AssistantStreamRecord,
    chunks: &mut Vec<TimedStreamChunk>,
) -> Result<(), LlmError> {
    match record {
        AssistantStreamRecord::Chunk { time, chunk } => {
            ensure_safe_time(*time, position)?;
            chunks.push(TimedStreamChunk {
                time: *time,
                chunk: chunk.clone(),
            });
            Ok(())
        }
        AssistantStreamRecord::TextChunks {
            time0,
            index,
            dt,
            texts,
        } => {
            if texts.is_empty() {
                return Err(known_record_error(
                    position,
                    "text-chunks",
                    "texts must be non-empty",
                ));
            }
            let times = run_member_times(*time0, dt, texts.len(), "text-chunks", position)?;
            for (time, text) in times.into_iter().zip(texts) {
                chunks.push(TimedStreamChunk {
                    time,
                    chunk: StreamChunk::TextDelta {
                        index: *index,
                        text: text.clone(),
                    },
                });
            }
            Ok(())
        }
        AssistantStreamRecord::ReasoningChunks {
            time0,
            index,
            dt,
            texts,
        } => {
            if texts.is_empty() {
                return Err(known_record_error(
                    position,
                    "reasoning-chunks",
                    "texts must be non-empty",
                ));
            }
            let times = run_member_times(*time0, dt, texts.len(), "reasoning-chunks", position)?;
            for (time, text) in times.into_iter().zip(texts) {
                chunks.push(TimedStreamChunk {
                    time,
                    chunk: StreamChunk::ReasoningDelta {
                        index: *index,
                        text: text.clone(),
                    },
                });
            }
            Ok(())
        }
        AssistantStreamRecord::ToolCallChunks {
            time0,
            index,
            dt,
            id,
            name,
            args,
        } => {
            if args.is_empty() {
                return Err(known_record_error(
                    position,
                    "tool-call-chunks",
                    "args must be non-empty",
                ));
            }
            let times = run_member_times(*time0, dt, args.len(), "tool-call-chunks", position)?;
            if name.as_deref() == Some("") {
                return Err(known_record_error(
                    position,
                    "tool-call-chunks",
                    "name must be a non-empty string",
                ));
            }
            for (time, argument) in times.into_iter().zip(args) {
                chunks.push(TimedStreamChunk {
                    time,
                    chunk: StreamChunk::ToolCallDelta {
                        index: *index,
                        id: id.clone(),
                        name: name.clone(),
                        arguments_delta: argument.clone(),
                    },
                });
            }
            Ok(())
        }
        AssistantStreamRecord::Unknown(raw) => Err(unknown_record_error(position, raw)),
    }
}

/// 校验并重构一段 run 每条成员的时间戳（严格校验的一处）。
fn run_member_times(
    time0: u64,
    dt: &[u64],
    members: usize,
    type_name: &str,
    position: usize,
) -> Result<Vec<u64>, LlmError> {
    if members == 0 {
        return Err(known_record_error(
            position,
            type_name,
            "members must be non-empty",
        ));
    }
    if time0 > MAX_SAFE_INTEGER {
        return Err(known_record_error(
            position,
            type_name,
            "time must be a safe integer",
        ));
    }
    if dt.len() + 1 != members {
        return Err(known_record_error(
            position,
            type_name,
            "dt length must be one less than its members",
        ));
    }
    let mut times = Vec::with_capacity(members);
    let mut time = time0;
    times.push(time);
    for gap in dt {
        if *gap > MAX_SAFE_INTEGER {
            return Err(known_record_error(
                position,
                type_name,
                "dt must contain safe integers",
            ));
        }
        time = time
            .checked_add(*gap)
            .filter(|time| *time <= MAX_SAFE_INTEGER)
            .ok_or_else(|| {
                known_record_error(position, type_name, "member times must stay safe integers")
            })?;
        times.push(time);
    }
    Ok(times)
}

/// 校验单条 `chunk` 记录的时间戳。
fn ensure_safe_time(time: u64, position: usize) -> Result<(), LlmError> {
    if time > MAX_SAFE_INTEGER {
        return Err(known_record_error(
            position,
            "chunk",
            "time must be a safe integer",
        ));
    }
    Ok(())
}

/// 把一条 compact 记录喂进装配器（方案 §6.1）：每段 run 贡献一条带拼接文本的 delta（装配只做
/// 拼接，所以与逐成员 delta 装出同样的块），裸 `chunk` 记录按原样喂。
///
/// 记录是可信输入、不在这里做形状校验（durable 边界先用 [`expand_assistant_stream`] 校验）；
/// `Unknown` 记录**无条件**回 `MALFORMED_RESPONSE`（消息点名 `record.type` 与原因）。
pub fn assemble_assistant_stream(
    records: &[AssistantStreamRecord],
    into: &mut BlockAssembler,
) -> Result<(), LlmError> {
    for (position, record) in records.iter().enumerate() {
        push_record(position, record, into)?;
    }
    Ok(())
}

/// 把一条记录折成 chunk 喂给装配器（`position` 只用于错误消息）。
fn push_record(
    position: usize,
    record: &AssistantStreamRecord,
    into: &mut BlockAssembler,
) -> Result<(), LlmError> {
    match record {
        AssistantStreamRecord::Chunk { chunk, .. } => {
            into.push(chunk.clone());
            Ok(())
        }
        AssistantStreamRecord::TextChunks { index, texts, .. } => {
            into.push(StreamChunk::TextDelta {
                index: *index,
                text: texts.concat(),
            });
            Ok(())
        }
        AssistantStreamRecord::ReasoningChunks { index, texts, .. } => {
            into.push(StreamChunk::ReasoningDelta {
                index: *index,
                text: texts.concat(),
            });
            Ok(())
        }
        AssistantStreamRecord::ToolCallChunks {
            index,
            id,
            name,
            args,
            ..
        } => {
            into.push(StreamChunk::ToolCallDelta {
                index: *index,
                id: id.clone(),
                name: name.clone(),
                arguments_delta: args.concat(),
            });
            Ok(())
        }
        AssistantStreamRecord::Unknown(raw) => Err(unknown_record_error(position, raw)),
    }
}

// ---- 读取器（方案 §6.1 的 8 个纯函数面；逐条对齐上游 `assistant-stream` 的导出）----

/// 这条 chunk 是不是模型第一个输出 token（延迟计量用）：非空的文本 / 推理 / 工具参数增量，以及
/// 每一条带 `name` 的工具增量；块、用量、终态都不算。
pub fn is_token_delta(chunk: &StreamChunk) -> bool {
    match chunk {
        StreamChunk::TextDelta { text, .. } | StreamChunk::ReasoningDelta { text, .. } => {
            !text.is_empty()
        }
        StreamChunk::ToolCallDelta {
            name,
            arguments_delta,
            ..
        } => !arguments_delta.is_empty() || name.is_some(),
        _ => false,
    }
}

/// 这条 chunk 自己是否贡献读者可见的转录内容：文本 / 推理要有非空白内容（delta 或闭合的块都算）；
/// 其余块的 `block-start` / `block-end` 都算，**但工具调用不算**（它是协议不是内容）；用量与终态
/// 永不算。
pub fn is_visible_chunk(chunk: &StreamChunk) -> bool {
    match chunk {
        StreamChunk::TextDelta { text, .. } | StreamChunk::ReasoningDelta { text, .. } => {
            has_non_whitespace(text)
        }
        StreamChunk::BlockStart { block_type, .. } => !matches!(
            block_type,
            super::chunk::ContentBlockType::Text
                | super::chunk::ContentBlockType::Reasoning
                | super::chunk::ContentBlockType::ToolCall
        ),
        StreamChunk::BlockEnd { block, .. } => block_is_visible(block),
        _ => false,
    }
}

/// 这条 chunk 是否带非空白文本（`text-delta`，或闭合的 `text` 块）：推理、工具调用与其它块都不算。
pub fn chunk_has_visible_text(chunk: &StreamChunk) -> bool {
    match chunk {
        StreamChunk::TextDelta { text, .. } => has_non_whitespace(text),
        StreamChunk::BlockEnd { block, .. } => {
            matches!(block, ContentBlock::Text(text) if has_non_whitespace(&text.text))
        }
        _ => false,
    }
}

/// 一段 run 里第一条被 [`is_token_delta`] 认的成员的时间：带 `name` 的工具调用 run 从首成员起算，
/// 否则从第一条非空片段起算（碰到那条就停）。没有成员够格 ⇒ `None`。不是 run（裸 `chunk` /
/// `Unknown`）⇒ `None`。
pub fn run_first_token_time(run: &AssistantStreamRecord) -> Option<u64> {
    if let AssistantStreamRecord::ToolCallChunks {
        time0,
        name: Some(_),
        ..
    } = run
    {
        return Some(*time0);
    }
    first_run_member_time(run, |fragment| !fragment.is_empty())
}

/// 一段 run 里第一条被 [`is_visible_chunk`] 认的成员的时间：第一条非空白文本 / 推理片段；工具调用
/// run 没有 ⇒ `None`。不是 run ⇒ `None`。
pub fn run_first_visible_time(run: &AssistantStreamRecord) -> Option<u64> {
    match run {
        AssistantStreamRecord::TextChunks { .. }
        | AssistantStreamRecord::ReasoningChunks { .. } => {
            first_run_member_time(run, has_non_whitespace)
        }
        _ => None,
    }
}

/// 一份 compact 流里第一个 token 的时间（按 [`is_token_delta`] 从记录本身读，碰到第一条就停）；
/// 一个 token 都没有 ⇒ `None`。
pub fn assistant_stream_first_token_time(stream: &[AssistantStreamRecord]) -> Option<u64> {
    stream.iter().find_map(|record| match record {
        AssistantStreamRecord::Chunk { time, chunk } => is_token_delta(chunk).then_some(*time),
        _ => run_first_token_time(record),
    })
}

/// 一份 compact 流里有没有读者可见的内容（按 [`is_visible_chunk`] 从记录本身读，碰到第一条就停）。
pub fn assistant_stream_has_visible_content(stream: &[AssistantStreamRecord]) -> bool {
    stream.iter().any(|record| match record {
        AssistantStreamRecord::Chunk { chunk, .. } => is_visible_chunk(chunk),
        _ => run_first_visible_time(record).is_some(),
    })
}

/// 一份 compact 流里有没有非空白文本（按 [`chunk_has_visible_text`] 的口径：`text-chunks` 的成员与
/// 裸 `text-delta` / 闭合 `text` 块）。
pub fn assistant_stream_has_visible_text(stream: &[AssistantStreamRecord]) -> bool {
    stream.iter().any(|record| match record {
        AssistantStreamRecord::TextChunks { texts, .. } => {
            texts.iter().any(|text| has_non_whitespace(text))
        }
        AssistantStreamRecord::Chunk { chunk, .. } => chunk_has_visible_text(chunk),
        _ => false,
    })
}

/// 某类「从不打包」的 chunk 在一份 compact 流里的最后一条（从后往前扫，碰到第一条就停）；没有 ⇒
/// `None`。
pub fn last_assistant_stream_chunk(
    stream: &[AssistantStreamRecord],
    chunk_type: RawStreamChunkType,
) -> Option<&StreamChunk> {
    stream.iter().rev().find_map(|record| match record {
        AssistantStreamRecord::Chunk { chunk, .. } if chunk_type.matches(chunk) => Some(chunk),
        _ => None,
    })
}

/// 某类「从不打包」的 chunk 在一份 compact 流里的全部出现（按流顺序）；没有 ⇒ 空。
pub fn assistant_stream_chunks(
    stream: &[AssistantStreamRecord],
    chunk_type: RawStreamChunkType,
) -> Vec<&StreamChunk> {
    stream
        .iter()
        .filter_map(|record| match record {
            AssistantStreamRecord::Chunk { chunk, .. } if chunk_type.matches(chunk) => Some(chunk),
            _ => None,
        })
        .collect()
}

/// 把流里所有 `text-delta` 片段按流顺序拼起来（`text-chunks` 的成员与裸 `text-delta`）；推理与
/// 工具调用片段不算。
pub fn join_assistant_stream_text(stream: &[AssistantStreamRecord]) -> String {
    let mut joined = String::new();
    for record in stream {
        match record {
            AssistantStreamRecord::TextChunks { texts, .. } => {
                for text in texts {
                    joined.push_str(text);
                }
            }
            AssistantStreamRecord::Chunk {
                chunk: StreamChunk::TextDelta { text, .. },
                ..
            } => joined.push_str(text),
            _ => {}
        }
    }
    joined
}

// ---- 内部工具 ----

/// 有没有非空白字符（`/S/` 的等价物）。
fn has_non_whitespace(text: &str) -> bool {
    text.chars().any(|c| !c.is_whitespace())
}

/// 一个内容块自己是否可见（文本 / 推理看非空白，工具调用不算，其余算）。
fn block_is_visible(block: &ContentBlock) -> bool {
    if block.block_type() == "tool-call" {
        return false;
    }
    match block {
        ContentBlock::Text(text) => has_non_whitespace(&text.text),
        ContentBlock::Reasoning(reasoning) => has_non_whitespace(&reasoning.text),
        _ => true,
    }
}

/// run 里第一条满足 `predicate` 的成员的时间（按 `time0` + `dt` 累积；时间溢出 ⇒ `None`）。
fn first_run_member_time(
    run: &AssistantStreamRecord,
    predicate: impl Fn(&str) -> bool,
) -> Option<u64> {
    let (time0, dt, fragments): (u64, &[u64], &[String]) = match run {
        AssistantStreamRecord::TextChunks {
            time0, dt, texts, ..
        } => (*time0, dt, texts),
        AssistantStreamRecord::ReasoningChunks {
            time0, dt, texts, ..
        } => (*time0, dt, texts),
        AssistantStreamRecord::ToolCallChunks {
            time0, dt, args, ..
        } => (*time0, dt, args),
        _ => return None,
    };
    let mut time = time0;
    for (position, fragment) in fragments.iter().enumerate() {
        if position > 0 {
            let gap = dt.get(position - 1)?;
            time = time.checked_add(*gap)?;
        }
        if predicate(fragment) {
            return Some(time);
        }
    }
    None
}

/// 一条记录的 `type` 在错误消息里的写法（字符串照 JSON 写，其余原样，缺键写 `undefined`）。
fn record_type_label(value: &JsonValue) -> String {
    match value.as_object().and_then(|object| object.get("type")) {
        Some(JsonValue::String(raw)) => JsonValue::String(raw.clone()).to_string(),
        Some(other) => other.to_string(),
        None => "undefined".to_string(),
    }
}

/// [`AssistantStreamRecord::Unknown`] 的拒绝（`MALFORMED_RESPONSE`）：**无条件拒**（方案 §5.2 / §6.1
/// 规则 6），消息点名 `record.type` 与原因。
///
/// 形状不合的原始 JSON（未知 `type`、已知 `type` 但键集 / `dt` 长度 / 安全整数 / 空成员 / 空 `id` /
/// 空 `name` 违规）由 [`parse_record`] 给出具体原因；原始 JSON 形状其实合规的 `Unknown` 也照拒
/// （持久化路径的 [`AssistantStreamRecord::from_json`] 只会把未知 `type` / 形状不合的落成 `Unknown`，
/// 所以 `Unknown(合规 JSON)` 只可能来自手工构造，照统一口径拒）。
fn unknown_record_error(position: usize, raw: &JsonValue) -> LlmError {
    let label = record_type_label(raw);
    let reason = match parse_record(raw) {
        Err(reason) => reason,
        Ok(_) => {
            "Unknown records are rejected even when the raw JSON shape is valid (decode the known record to its strong type)"
                .to_string()
        }
    };
    record_error(position, &label, &reason)
}

// ---- 严格解码（宽容层与严格层共用同一套规则）----

/// run 的三个校验后的字段。
struct RunFields {
    /// 第一条成员的时间戳。
    time0: u64,
    /// 块序号。
    index: u32,
    /// 相邻成员的时间差。
    dt: Vec<u64>,
}

/// 按 TS 的 `validateRecord` / `validateRun` 同一套规则解析一条记录；不合法回原因字符串
/// （由调用方包成 `MALFORMED_RESPONSE`，点名记录位置与 `record.type`）。
fn parse_record(value: &JsonValue) -> Result<AssistantStreamRecord, String> {
    let Some(object) = value.as_object() else {
        return Err("must be a JSON object".to_string());
    };
    let Some(type_name) = object.get("type").and_then(JsonValue::as_str) else {
        return Err(format!(
            "unsupported Assistant stream record {}",
            record_type_label(value)
        ));
    };
    match type_name {
        "text-chunks" | "reasoning-chunks" => parse_text_run(object, type_name),
        "tool-call-chunks" => parse_tool_call_run(object),
        "chunk" => parse_raw_chunk(object),
        _ => Err(format!(
            "unsupported Assistant stream record {}",
            record_type_label(value)
        )),
    }
}

/// 解析 `text-chunks` / `reasoning-chunks`。
fn parse_text_run(
    object: &JsonMap<String, JsonValue>,
    type_name: &str,
) -> Result<AssistantStreamRecord, String> {
    exact_keys(
        object,
        &["type", "time0", "index", "dt", "texts"],
        type_name,
    )?;
    let texts = string_array(object.get("texts"), &format!("{type_name} texts"))?;
    if texts.is_empty() {
        return Err(format!("{type_name} texts must be non-empty"));
    }
    let run = parse_run_fields(object, texts.len(), type_name)?;
    if type_name == "text-chunks" {
        Ok(AssistantStreamRecord::TextChunks {
            time0: run.time0,
            index: run.index,
            dt: run.dt,
            texts,
        })
    } else {
        Ok(AssistantStreamRecord::ReasoningChunks {
            time0: run.time0,
            index: run.index,
            dt: run.dt,
            texts,
        })
    }
}

/// 解析 `tool-call-chunks`（`name` 可选，给了就必须是非空字符串）。
fn parse_tool_call_run(
    object: &JsonMap<String, JsonValue>,
) -> Result<AssistantStreamRecord, String> {
    let label = "tool-call-chunks";
    if object.contains_key("name") {
        exact_keys(
            object,
            &["type", "time0", "index", "dt", "id", "name", "args"],
            label,
        )?;
    } else {
        exact_keys(
            object,
            &["type", "time0", "index", "dt", "id", "args"],
            label,
        )?;
    }
    let args = string_array(object.get("args"), "tool-call-chunks args")?;
    if args.is_empty() {
        return Err("tool-call-chunks args must be non-empty".to_string());
    }
    let Some(id_raw) = object.get("id").and_then(JsonValue::as_str) else {
        return Err("tool-call-chunks id must be a non-empty string".to_string());
    };
    let id = ToolCallId::new(id_raw)
        .map_err(|_| "tool-call-chunks id must be a non-empty string".to_string())?;
    let name = match object.get("name") {
        None => None,
        Some(JsonValue::String(raw)) if !raw.is_empty() => Some(raw.clone()),
        Some(_) => return Err("tool-call-chunks name must be a non-empty string".to_string()),
    };
    let run = parse_run_fields(object, args.len(), label)?;
    Ok(AssistantStreamRecord::ToolCallChunks {
        time0: run.time0,
        index: run.index,
        dt: run.dt,
        id,
        name,
        args,
    })
}

/// 解析裸 `chunk` 记录（时间戳是安全整数；`chunk` 必须是能解码的流式 chunk）。
fn parse_raw_chunk(object: &JsonMap<String, JsonValue>) -> Result<AssistantStreamRecord, String> {
    exact_keys(object, &["type", "time", "chunk"], "chunk")?;
    let time = object
        .get("time")
        .and_then(json_safe_uint)
        .ok_or_else(|| "chunk time must be a safe integer".to_string())?;
    let Some(chunk_value) = object.get("chunk").filter(|value| value.is_object()) else {
        return Err("raw chunk must be a lossless JSON object".to_string());
    };
    let chunk = serde_json::from_value::<StreamChunk>(chunk_value.clone())
        .map_err(|err| format!("raw chunk is not a valid stream chunk: {err}"))?;
    Ok(AssistantStreamRecord::Chunk { time, chunk })
}

/// 解析一段 run 的 `time0` / `index` / `dt`（安全整数、`dt` 长度、成员时间不越界）。
fn parse_run_fields(
    object: &JsonMap<String, JsonValue>,
    members: usize,
    label: &str,
) -> Result<RunFields, String> {
    let time0 = object
        .get("time0")
        .and_then(json_safe_uint)
        .ok_or_else(|| format!("{label} time must be a safe integer"))?;
    let index_raw = object
        .get("index")
        .and_then(json_safe_uint)
        .ok_or_else(|| format!("{label} index must be a non-negative safe integer"))?;
    let index = u32::try_from(index_raw).map_err(|_| {
        format!("{label} index must be a non-negative safe integer within 32-bit range")
    })?;
    let Some(JsonValue::Array(items)) = object.get("dt") else {
        return Err(format!("{label} dt must contain safe integers"));
    };
    let mut dt = Vec::with_capacity(items.len());
    for item in items {
        let Some(gap) = json_safe_uint(item) else {
            return Err(format!("{label} dt must contain safe integers"));
        };
        dt.push(gap);
    }
    if dt.len() + 1 != members {
        return Err(format!(
            "{label} dt length must be one less than its members"
        ));
    }
    let mut time = time0;
    for gap in &dt {
        time = time
            .checked_add(*gap)
            .filter(|time| *time <= MAX_SAFE_INTEGER)
            .ok_or_else(|| format!("{label} member times must stay safe integers"))?;
    }
    Ok(RunFields { time0, index, dt })
}

/// 记录的键集必须恰好等于期望的键集（多一个少一个都拒）。
fn exact_keys(
    object: &JsonMap<String, JsonValue>,
    keys: &[&str],
    label: &str,
) -> Result<(), String> {
    if object.len() == keys.len() && keys.iter().all(|key| object.contains_key(*key)) {
        Ok(())
    } else {
        Err(format!(
            "{label} Assistant stream record must contain exactly {}",
            keys.join(", ")
        ))
    }
}

/// 字符串数组（必须存在、是数组、每个成员都是字符串）。
fn string_array(value: Option<&JsonValue>, label: &str) -> Result<Vec<String>, String> {
    let Some(JsonValue::Array(items)) = value else {
        return Err(format!("{label} must be a string array"));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(text) = item.as_str() else {
            return Err(format!("{label} must be a string array"));
        };
        out.push(text.to_string());
    }
    Ok(out)
}

/// 读一个 JSON 里的安全非负整数（整数值的浮点写法也认，如 `1.0`，与 JS 的 `Number.isSafeInteger`
/// 同口径）。
fn json_safe_uint(value: &JsonValue) -> Option<u64> {
    if let Some(raw) = value.as_u64() {
        return (raw <= MAX_SAFE_INTEGER).then_some(raw);
    }
    let raw = value.as_f64()?;
    if !raw.is_finite() || raw.fract() != 0.0 || raw < 0.0 || raw > MAX_SAFE_INTEGER as f64 {
        return None;
    }
    Some(raw as u64)
}
