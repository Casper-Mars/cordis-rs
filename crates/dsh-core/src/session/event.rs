//! 事件信封（§5.3）、14 个核心 payload 的强类型（附录 B）与 `EventInput` / `SurfaceIntent`（§6.3）。
//!
//! 信封是 session v4 的 JSON 形状：`type` / `seq` / `time` / `data` / `surfaceOp` /
//! `sourceEventSeqs` / `ignorable`（**键白名单**，多出任何键即拒）。`EventPayload` 的判别式就是变体
//! （`Core(CoreEvent)` = 14 个核心名之一；`Opaque` = 其余名字 + 未知 ignorable），所以「名字与变体
//! 不一致」的状态构造不出来。
//!
//! [`SessionEvent::from_json`] 是**边界**：它按 `index`（日志下标）校验信封、`seq == 下标`、`ignorable`、
//! 事件类型分类（核心 / 已知非核心 / retired / `plugin:` / 未知 ignorable）、表面元数据与条内数据规则，
//! 然后才落成强类型。/ 依赖更早事件 / 表面的规则（developer 的 `headerSeq`、replace 的范围与三条守卫）
//! 在 [`crate::session::surface::fold_surface`] 与 [`crate::session::validation::assert_developer_header`] 里。

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{DshError, ErrorCode};
use crate::session::types::{SessionSeq, ToolCallId, UnixMillis};
use crate::session::validation::{
    check_message_shape_json, validate_event_data_json, validate_lossless_json,
    validate_surface_metadata_raw,
};
use crate::session::vocabulary::{
    is_core_event_type, is_known_event_type, is_plugin_record_type, is_surface_event_type,
};
use crate::values::{
    object_without, AssistantStreamRecord, EpochHeader, JsonObject, Message, TokenUsage,
};

/// 信封键白名单（§5.3）：多出任何键即拒（与 TS 的 `assertSessionEventEnvelope` 一致）。
pub const ENVELOPE_KEYS: [&str; 7] = [
    "type",
    "seq",
    "time",
    "data",
    "surfaceOp",
    "sourceEventSeqs",
    "ignorable",
];

/// 表面操作（§5.5）：追加到表面尾部，或替换表面上的一段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceOp {
    /// `append`：挂到表面尾部。
    Append,
    /// `replace`：用本节点替换表面上 `start`..=`end` 这一段（两端都必须在当前表面上）。
    Replace {
        /// 被遮蔽区段的起始节点 seq（含）。
        start: SessionSeq,
        /// 被遮蔽区段的结束节点 seq（含）。
        end: SessionSeq,
    },
}

impl SurfaceOp {
    /// 落盘 JSON 形状（`"append"` 或 `{"op":"replace","startSeq":n,"endSeq":m}`）。
    pub fn to_json(&self) -> JsonValue {
        match self {
            SurfaceOp::Append => JsonValue::String("append".into()),
            SurfaceOp::Replace { start, end } => {
                let mut object = JsonMap::new();
                object.insert("op".into(), JsonValue::String("replace".into()));
                object.insert("startSeq".into(), JsonValue::Number(start.get().into()));
                object.insert("endSeq".into(), JsonValue::Number(end.get().into()));
                JsonValue::Object(object)
            }
        }
    }
}

/// 事件的表面元数据（§5.5）：只有 5 个表面类型有。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceMeta {
    /// 表面操作。
    pub op: SurfaceOp,
    /// 引用的更早事件 seq（非空、无重复、全部 < 本事件 seq；`assistant/message` 禁止携带）。
    pub source_event_seqs: Vec<SessionSeq>,
}

impl SurfaceMeta {
    /// 落盘形状的两半（`surfaceOp` 与可选的 `sourceEventSeqs`）。
    pub fn to_raw(&self) -> (JsonValue, Option<JsonValue>) {
        let sources = if self.source_event_seqs.is_empty() {
            None
        } else {
            Some(JsonValue::Array(
                self.source_event_seqs
                    .iter()
                    .map(|seq| JsonValue::Number(seq.get().into()))
                    .collect(),
            ))
        };
        (self.op.to_json(), sources)
    }
}

/// 追加意图（§6.3 `SurfaceIntent`）：把 TS 的「表面意图」做成类型。
///
/// 与 [`EventInput::new`] 配套：5 个表面类型必带意图、非表面类型必不带（不合的组合构造不出来）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SurfaceIntent {
    /// 追加到表面尾部。
    Append {
        /// 引用的更早事件 seq（可空；非空时按 §5.5 校验）。
        source_event_seqs: Vec<SessionSeq>,
    },
    /// 替换表面上 `start`..=`end` 这一段。
    Replace {
        /// 被遮蔽区段的起始节点 seq（含）。
        start: SessionSeq,
        /// 被遮蔽区段的结束节点 seq（含）。
        end: SessionSeq,
        /// 必须包含全部被遮蔽节点。
        source_event_seqs: Vec<SessionSeq>,
    },
}

impl SurfaceIntent {
    /// 无源引用的追加意图。
    pub fn append() -> Self {
        SurfaceIntent::Append {
            source_event_seqs: Vec::new(),
        }
    }

    /// 替换意图。
    pub fn replace(start: SessionSeq, end: SessionSeq, source_event_seqs: Vec<SessionSeq>) -> Self {
        SurfaceIntent::Replace {
            start,
            end,
            source_event_seqs,
        }
    }

    /// 操作种类。
    pub fn op(&self) -> SurfaceOp {
        match self {
            SurfaceIntent::Append { .. } => SurfaceOp::Append,
            SurfaceIntent::Replace { start, end, .. } => SurfaceOp::Replace {
                start: *start,
                end: *end,
            },
        }
    }

    /// 引用的更早事件 seq。
    pub fn source_event_seqs(&self) -> &[SessionSeq] {
        match self {
            SurfaceIntent::Append { source_event_seqs }
            | SurfaceIntent::Replace {
                source_event_seqs, ..
            } => source_event_seqs,
        }
    }

    /// 落成 [`SurfaceMeta`]。
    pub fn to_surface_meta(&self) -> SurfaceMeta {
        SurfaceMeta {
            op: self.op(),
            source_event_seqs: self.source_event_seqs().to_vec(),
        }
    }
}

/// append 的输入（§6.3 `EventInput`）：载荷 + 表面意图（表面类型必有、非表面类型必无）。
#[derive(Debug, Clone, PartialEq)]
pub struct EventInput {
    /// 载荷（类型名由变体决定）。
    pub payload: EventPayload,
    /// 表面意图。
    pub surface: Option<SurfaceIntent>,
}

impl EventInput {
    /// 构造并拦截「表面类型缺意图 / 非表面类型带意图」的组合（`session.surface_metadata`）。
    pub fn new(payload: EventPayload, surface: Option<SurfaceIntent>) -> Result<Self, DshError> {
        let type_name = payload.type_name();
        let eligible = is_surface_event_type(type_name);
        match (eligible, surface.is_some()) {
            (true, false) => Err(DshError::new(
                ErrorCode::SurfaceMetadata,
                format!(
                    "event \"{type_name}\" is surface-eligible and requires a surfaceOp marker"
                ),
            )),
            (false, true) => Err(DshError::new(
                ErrorCode::SurfaceMetadata,
                format!(
                    "event \"{type_name}\" is not surface-eligible and cannot carry surfaceOp / sourceEventSeqs"
                ),
            )),
            _ => Ok(EventInput { payload, surface }),
        }
    }

    /// 落成一条事件（`seq` / `time` 由调用方按日志位次与时钟给定；数据规则由调用方校验）。
    pub fn into_event(self, seq: SessionSeq, time: UnixMillis) -> SessionEvent {
        SessionEvent {
            seq,
            time,
            payload: self.payload,
            surface: self.surface.map(|intent| intent.to_surface_meta()),
            ignorable: false,
        }
    }
}

/// `turn/start` 的载荷。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnStartEvent {
    /// 轮次号。
    pub turn: u64,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// 结束原因的种类与其余字段（merge-extensible：未知种类原样保留，上游可合并扩展）。
#[derive(Debug, Clone, PartialEq)]
pub struct TurnEndReason {
    kind: String,
    fields: JsonObject,
}

impl TurnEndReason {
    /// 用种类与其余字段构造（`kind` 必须非空）。
    pub fn new(kind: impl Into<String>, fields: JsonObject) -> Result<Self, DshError> {
        let kind = kind.into();
        if kind.is_empty() {
            return Err(DshError::new(
                ErrorCode::EventEnvelope,
                "turn end reason requires a non-empty \"kind\"",
            ));
        }
        Ok(TurnEndReason { kind, fields })
    }

    /// `completed`。
    pub fn completed() -> Self {
        TurnEndReason {
            kind: "completed".into(),
            fields: JsonObject::new(),
        }
    }

    /// 种类字符串。
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// 种类之外的字段（原样保留）。
    pub fn fields(&self) -> &JsonObject {
        &self.fields
    }

    /// 读一个种类之外的字段。
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.fields.get(key)
    }

    /// `aborted` 的取消原因（`reason` 字段）；不是 `aborted` 或字段形状不合时返回 `None`。
    pub fn cancel_cause(&self) -> Option<TurnEndCancelCause> {
        if self.kind != "aborted" {
            return None;
        }
        let raw = self.fields.get("reason")?;
        TurnEndCancelCause::from_json(raw).ok()
    }

    /// 落盘 JSON 形状。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert("kind".into(), JsonValue::String(self.kind.clone()));
        for (key, value) in &self.fields {
            object.entry(key.clone()).or_insert_with(|| value.clone());
        }
        JsonValue::Object(object)
    }

    /// 从 JSON 构造（对象 + 非空字符串 `kind`）。
    pub fn from_json(value: &JsonValue) -> Result<Self, DshError> {
        let Some(object) = value.as_object() else {
            return Err(DshError::new(
                ErrorCode::EventEnvelope,
                format!("turn end reason must be an object with a \"kind\", got {value}"),
            ));
        };
        let Some(kind) = object.get("kind").and_then(JsonValue::as_str) else {
            return Err(DshError::new(
                ErrorCode::EventEnvelope,
                format!("turn end reason must have a string \"kind\", got {value}"),
            ));
        };
        Self::new(kind, object_without(object, &["kind"]))
    }
}

impl Serialize for TurnEndReason {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for TurnEndReason {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = JsonValue::deserialize(deserializer)?;
        Self::from_json(&value).map_err(serde::de::Error::custom)
    }
}

/// 取消原因（`aborted.reason`）：`user` / `parent` / `hook{reason}` / `disposed` / `legacy`（未知种类原样保留）。
#[derive(Debug, Clone, PartialEq)]
pub struct TurnEndCancelCause {
    kind: String,
    fields: JsonObject,
}

impl TurnEndCancelCause {
    /// 种类字符串。
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// 种类之外的字段（`hook` 的 `reason` 在这里）。
    pub fn fields(&self) -> &JsonObject {
        &self.fields
    }

    /// 落盘 JSON 形状。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert("kind".into(), JsonValue::String(self.kind.clone()));
        for (key, value) in &self.fields {
            object.entry(key.clone()).or_insert_with(|| value.clone());
        }
        JsonValue::Object(object)
    }

    /// 从 JSON 构造（对象 + 非空字符串 `kind`）。
    pub fn from_json(value: &JsonValue) -> Result<Self, DshError> {
        let Some(object) = value.as_object() else {
            return Err(DshError::new(
                ErrorCode::EventEnvelope,
                format!("turn end cancel cause must be an object with a \"kind\", got {value}"),
            ));
        };
        let Some(kind) = object.get("kind").and_then(JsonValue::as_str) else {
            return Err(DshError::new(
                ErrorCode::EventEnvelope,
                format!("turn end cancel cause must have a string \"kind\", got {value}"),
            ));
        };
        if kind.is_empty() {
            return Err(DshError::new(
                ErrorCode::EventEnvelope,
                format!("turn end cancel cause requires a non-empty \"kind\", got {value}"),
            ));
        }
        Ok(TurnEndCancelCause {
            kind: kind.to_owned(),
            fields: object_without(object, &["kind"]),
        })
    }
}

impl Serialize for TurnEndCancelCause {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for TurnEndCancelCause {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = JsonValue::deserialize(deserializer)?;
        Self::from_json(&value).map_err(serde::de::Error::custom)
    }
}

/// `LlmFailure`（用在 `turn/end` 的 `error` 里，附录 B）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmFailure {
    /// 人类可读的失败说明。
    pub message: String,
    /// 稳定的机读码。
    pub code: String,
    /// HTTP 状态（有就给）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u64>,
    /// provider 要求的重试延迟毫秒（有就给）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_retry_after_ms: Option<u64>,
    /// provider 给的请求 id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// provider 给的 trace id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// `IMAGE_OFFLOAD_REQUIRED` 时的卸载张数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offload_images: Option<u64>,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// `turn/end` 的载荷。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnEndEvent {
    /// 轮次号。
    pub turn: u64,
    /// 结束原因（种类 + 其余字段；`error` / `aborted` 的字段在 `fields` 里原样保留）。
    pub reason: TurnEndReason,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// `step/start` 的载荷。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepStartEvent {
    /// 轮次号。
    pub turn: u64,
    /// 步号。
    pub step: u64,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// `step/end` 的载荷。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepEndEvent {
    /// 轮次号。
    pub turn: u64,
    /// 步号。
    pub step: u64,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// `developer/message` 的载荷（`headerSeq` 必须指向更早的 `request/header`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeveloperMessageEvent {
    /// 轮次号。
    pub turn: u64,
    /// 步号。
    pub step: u64,
    /// developer 消息（`role = developer`；`content` 常用 `tool-addition` / `tool-removal` 块）。
    pub message: Message,
    /// 定义每个工具新增的更早 `request/header`；有新增当且仅当它存在。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_seq: Option<SessionSeq>,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// `system/message` 的载荷。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemMessageEvent {
    /// 轮次号。
    pub turn: u64,
    /// 步号。
    pub step: u64,
    /// 系统消息（`source.kind = system-prompt`）。
    pub message: Message,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// `assistant/message` 的载荷。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantMessageEvent {
    /// 轮次号。
    pub turn: u64,
    /// 步号。
    pub step: u64,
    /// 组装好的 assistant 消息（`source.kind = model` + provider / model）。
    pub message: Message,
    /// 精确的模型流记录（P1-03 的 `AssistantStreamRecord`；未知记录原样保留，本单元不解释）。
    pub stream: Vec<AssistantStreamRecord>,
    /// 本步的 token 计数（适配器报了才有）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    /// 中途取消后的交付前缀标记（只写 `true`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted: Option<bool>,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// `assistant/attempt` 的载荷（仅日志：不进表面、不出消息）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantAttemptEvent {
    /// 轮次号。
    pub turn: u64,
    /// 步号。
    pub step: u64,
    /// 未提交的模型流记录（P1-03 的 `AssistantStreamRecord`；未知记录原样保留）。
    pub stream: Vec<AssistantStreamRecord>,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// `tool/call` 的载荷（仅日志）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallEvent {
    /// 轮次号。
    pub turn: u64,
    /// 步号。
    pub step: u64,
    /// provider 给调用 id。
    pub call_id: ToolCallId,
    /// 工具名。
    pub name: String,
    /// 模型产出的原始 JSON 文本（不解析）。
    pub arguments: String,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// `tool/result` 的失败标识（`error` 字段；只在 `message.isError = true` 时允许）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResultError {
    /// 失败名。
    pub name: String,
    /// 失败码。
    pub code: String,
    /// 面向用户的原因（不进模型内容）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// `tool/result` 的载荷。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResultEvent {
    /// 轮次号。
    pub turn: u64,
    /// 步号。
    pub step: u64,
    /// 工具结果消息（`role = tool`；`toolCallId` 必须等于 `source.callId`）。
    pub message: Message,
    /// 失败标识（有它时 `message.isError` 必须为 `true`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ToolResultError>,
    /// 工具私有的呈现载荷（不透明，但必须能进无损 JSON）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<JsonValue>,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// `request/header` 的追加原因（四值之一）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum RequestHeaderReason {
    /// 日志里的第一个 header。
    Initial,
    /// 已有 header 的日志上的首个请求。
    Resume,
    /// 后续请求换了 header。
    Change,
    /// header 没变但显式开启新系列（或表面替换之后）。
    Series,
}

impl RequestHeaderReason {
    /// 落盘字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            RequestHeaderReason::Initial => "initial",
            RequestHeaderReason::Resume => "resume",
            RequestHeaderReason::Change => "change",
            RequestHeaderReason::Series => "series",
        }
    }

    /// 由字符串解析（四值之外返回 `None`）。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "initial" => Some(RequestHeaderReason::Initial),
            "resume" => Some(RequestHeaderReason::Resume),
            "change" => Some(RequestHeaderReason::Change),
            "series" => Some(RequestHeaderReason::Series),
            _ => None,
        }
    }
}

impl fmt::Display for RequestHeaderReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `request/header` 的载荷（仅日志：最新快照重建请求头）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestHeaderEvent {
    /// 请求头（`config` / `adapterDefaults?` / `tools?`；`system` 禁止出现）。
    pub header: EpochHeader,
    /// 追加原因（四值之一）。
    pub reason: RequestHeaderReason,
    /// 本请求开启一个独立的模型消息系列（只允许 `true`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starts_series: Option<bool>,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// `request/context` 的载荷（仅日志）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestContextEvent {
    /// provider 路由。
    pub provider: String,
    /// 模型 id。
    pub model: String,
    /// 上下文窗口（有就给）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<JsonValue>,
    /// `'in-history'` 表示路由把最新的 system 消息当有效系统提示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_update: Option<String>,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// `session/end-seed` 的载荷（分离继承 / 恢复历史与之后的生命周期工作；仅日志）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEndSeedEvent {
    /// 带它的是分叉继承切点标记；只有构造与分叉种子能写（P1-02）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited: Option<bool>,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// 14 个核心事件的强类型载荷（附录 B）。
#[derive(Debug, Clone, PartialEq)]
pub enum CoreEvent {
    /// `turn/start`。
    TurnStart(TurnStartEvent),
    /// `turn/end`。
    TurnEnd(TurnEndEvent),
    /// `step/start`。
    StepStart(StepStartEvent),
    /// `step/end`。
    StepEnd(StepEndEvent),
    /// `user/message`：`data` 本身就是消息。
    UserMessage(Message),
    /// `developer/message`。
    DeveloperMessage(DeveloperMessageEvent),
    /// `system/message`。
    SystemMessage(SystemMessageEvent),
    /// `assistant/message`。
    AssistantMessage(AssistantMessageEvent),
    /// `assistant/attempt`。
    AssistantAttempt(AssistantAttemptEvent),
    /// `tool/call`。
    ToolCall(ToolCallEvent),
    /// `tool/result`。
    ToolResult(ToolResultEvent),
    /// `request/header`。
    RequestHeader(RequestHeaderEvent),
    /// `request/context`。
    RequestContext(RequestContextEvent),
    /// `session/end-seed`。
    SessionEndSeed(SessionEndSeedEvent),
}

impl CoreEvent {
    /// 事件类型名（落盘形状的 `type`）。
    pub fn type_name(&self) -> &'static str {
        match self {
            CoreEvent::TurnStart(_) => "turn/start",
            CoreEvent::TurnEnd(_) => "turn/end",
            CoreEvent::StepStart(_) => "step/start",
            CoreEvent::StepEnd(_) => "step/end",
            CoreEvent::UserMessage(_) => "user/message",
            CoreEvent::DeveloperMessage(_) => "developer/message",
            CoreEvent::SystemMessage(_) => "system/message",
            CoreEvent::AssistantMessage(_) => "assistant/message",
            CoreEvent::AssistantAttempt(_) => "assistant/attempt",
            CoreEvent::ToolCall(_) => "tool/call",
            CoreEvent::ToolResult(_) => "tool/result",
            CoreEvent::RequestHeader(_) => "request/header",
            CoreEvent::RequestContext(_) => "request/context",
            CoreEvent::SessionEndSeed(_) => "session/end-seed",
        }
    }

    /// 载荷的 JSON 形状。
    pub fn data_json(&self) -> JsonValue {
        match self {
            CoreEvent::TurnStart(payload) => payload_json(payload),
            CoreEvent::TurnEnd(payload) => payload_json(payload),
            CoreEvent::StepStart(payload) => payload_json(payload),
            CoreEvent::StepEnd(payload) => payload_json(payload),
            CoreEvent::UserMessage(message) => payload_json(message),
            CoreEvent::DeveloperMessage(payload) => payload_json(payload),
            CoreEvent::SystemMessage(payload) => payload_json(payload),
            CoreEvent::AssistantMessage(payload) => payload_json(payload),
            CoreEvent::AssistantAttempt(payload) => payload_json(payload),
            CoreEvent::ToolCall(payload) => payload_json(payload),
            CoreEvent::ToolResult(payload) => payload_json(payload),
            CoreEvent::RequestHeader(payload) => payload_json(payload),
            CoreEvent::RequestContext(payload) => payload_json(payload),
            CoreEvent::SessionEndSeed(payload) => payload_json(payload),
        }
    }
}

fn payload_json<T: Serialize>(payload: &T) -> JsonValue {
    // 这些载荷只含 String / 数字 / bool / Vec / JsonValue，序列化不会失败。
    serde_json::to_value(payload).unwrap_or(JsonValue::Null)
}

/// 事件载荷（§5.4）：14 个核心类型强类型；其余名字按 JSON 透传。
///
// 理由：判别式必须在变体上（§5.4 的不变式：名字与变体不可能不一致），把 Core 塞进 Box 会让
// 每个 `match payload` 多一层解包；事件本身按 `Rc<SessionEvent>` 共享（D-P1-01-11），不按值搬。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum EventPayload {
    /// 14 个核心类型之一的强类型载荷。
    Core(CoreEvent),
    /// 其余载荷按 JSON 原样透传（50 个已知非核心、4 个 retired、`plugin:` 记录、未知 ignorable）。
    Opaque {
        /// 事件名（落盘形状的 `type`）。
        type_name: String,
        /// 载荷 JSON 原文。
        data: JsonValue,
    },
}

impl EventPayload {
    /// 事件类型名（落盘形状的 `type`）。
    pub fn type_name(&self) -> &str {
        match self {
            EventPayload::Core(core) => core.type_name(),
            EventPayload::Opaque { type_name, .. } => type_name,
        }
    }

    /// 载荷的 JSON 形状。
    pub fn data_json(&self) -> JsonValue {
        match self {
            EventPayload::Core(core) => core.data_json(),
            EventPayload::Opaque { data, .. } => data.clone(),
        }
    }
}

/// 一条已校验的会话日志事件（§5.4）。
#[derive(Debug, Clone, PartialEq)]
pub struct SessionEvent {
    /// 在日志里的位置（必须等于下标）。
    pub seq: SessionSeq,
    /// 事件时刻（Unix 毫秒）。
    pub time: UnixMillis,
    /// 载荷（判别式在变体里：核心类型强类型，其余透明的 JSON）。
    pub payload: EventPayload,
    /// 只有 5 个表面类型有；非表面类型必须 `None`。
    pub surface: Option<SurfaceMeta>,
    /// 只允许写 `true` 的兼容标记；省略 = 必需事件（读不懂就必须拒）。
    pub ignorable: bool,
}

fn envelope_error(type_name: &str, index: usize, detail: impl AsRef<str>) -> DshError {
    DshError::new(
        ErrorCode::EventEnvelope,
        format!(
            "event \"{type_name}\" at index {index}: {}",
            detail.as_ref()
        ),
    )
}

fn safe_u64(value: &JsonValue) -> Option<u64> {
    value
        .as_u64()
        .filter(|raw| *raw <= crate::session::types::MAX_SAFE_INTEGER)
}

impl SessionEvent {
    /// 事件类型名（落盘形状的 `type`）。
    pub fn type_name(&self) -> &str {
        self.payload.type_name()
    }

    /// 该事件是不是 5 个表面类型之一。
    pub fn is_surface_type(&self) -> bool {
        is_surface_event_type(self.type_name())
    }

    /// 载荷的 JSON 形状。
    pub fn data_json(&self) -> JsonValue {
        self.payload.data_json()
    }

    /// 落盘 JSON 形状（信封键白名单、camelCase；未知 ignorable 记录上的表面元数据不重写、
    /// 与 TS 的「保留记录不管表面」一致）。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert(
            "type".into(),
            JsonValue::String(self.type_name().to_string()),
        );
        object.insert("seq".into(), JsonValue::Number(self.seq.get().into()));
        object.insert("time".into(), JsonValue::Number(self.time.get().into()));
        object.insert("data".into(), self.data_json());
        if let Some(surface) = &self.surface {
            let (op, sources) = surface.to_raw();
            object.insert("surfaceOp".into(), op);
            if let Some(sources) = sources {
                object.insert("sourceEventSeqs".into(), sources);
            }
        }
        if self.ignorable {
            object.insert("ignorable".into(), JsonValue::Bool(true));
        }
        JsonValue::Object(object)
    }

    /// 从 JSON 解析并校验一条事件；`index` 是它在日志里的下标（期望的 `seq`）。
    ///
    /// 校验面：信封键白名单与字段类型、`seq == index`、`ignorable` 只能 `true`、载荷必须是无损 JSON、
    /// 事件名称分类（未知且没有 `ignorable` 即拒）、表面元数据（§5.5）与条内数据规则（§6.7）。
    /// 依赖更早事件或表面状态的规则由 `fold_surface` / `assert_developer_header` 判。
    pub fn from_json(value: &JsonValue, index: usize) -> Result<Self, DshError> {
        let Some(object) = value.as_object() else {
            return Err(envelope_error(
                "<non-object>",
                index,
                format!("event envelope must be a JSON object, got {value}"),
            ));
        };
        let raw_type = object.get("type").and_then(JsonValue::as_str);
        let display_type = raw_type.unwrap_or("<missing>");
        for key in object.keys() {
            if !ENVELOPE_KEYS.contains(&key.as_str()) {
                return Err(envelope_error(
                    display_type,
                    index,
                    format!("unexpected envelope key \"{key}\""),
                ));
            }
        }
        let Some(type_name) = raw_type else {
            return Err(envelope_error(
                "<missing>",
                index,
                "\"type\" must be a string event name",
            ));
        };
        let Some(seq_value) = object.get("seq") else {
            return Err(envelope_error(type_name, index, "missing \"seq\""));
        };
        let Some(seq_raw) = safe_u64(seq_value) else {
            return Err(envelope_error(
                type_name,
                index,
                format!("\"seq\" must be a non-negative safe integer, got {seq_value}"),
            ));
        };
        if seq_raw != index as u64 {
            return Err(DshError::new(
                ErrorCode::SeqGap,
                format!(
                    "event \"{type_name}\" at index {index} has seq {seq_raw} (expected {index}); session log must be contiguous from 0"
                ),
            ));
        }
        let Some(time_value) = object.get("time") else {
            return Err(envelope_error(type_name, index, "missing \"time\""));
        };
        let Some(time_raw) = safe_u64(time_value) else {
            return Err(envelope_error(
                type_name,
                index,
                format!("\"time\" must be a non-negative safe integer, got {time_value}"),
            ));
        };
        let Some(data) = object.get("data") else {
            return Err(envelope_error(type_name, index, "missing \"data\""));
        };
        let ignorable = match object.get("ignorable") {
            None => false,
            Some(JsonValue::Bool(true)) => true,
            Some(other) => {
                return Err(envelope_error(
                    type_name,
                    index,
                    format!("\"ignorable\" must be true when present, got {other}"),
                ));
            }
        };
        let known = is_known_event_type(type_name);
        let core = is_core_event_type(type_name);
        if !known && !core && !ignorable {
            let hint = if is_plugin_record_type(type_name) {
                "plugin records must carry \"ignorable\": true"
            } else {
                "missing \"ignorable\": a reader refuses unknown required events"
            };
            return Err(DshError::new(
                ErrorCode::UnknownEventType,
                format!("event \"{type_name}\" at seq {seq_raw}: unknown event type; {hint}"),
            ));
        }
        let surface = validate_surface_metadata_raw(
            type_name,
            seq_raw,
            ignorable,
            object.get("surfaceOp"),
            object.get("sourceEventSeqs"),
        )?;
        validate_lossless_json(data, type_name, seq_raw)?;
        validate_event_data_json(type_name, seq_raw, data)?;
        check_message_shape_json(type_name, seq_raw, data)?;
        let payload = if core {
            EventPayload::Core(parse_core(type_name, seq_raw, data)?)
        } else {
            EventPayload::Opaque {
                type_name: type_name.to_owned(),
                data: data.clone(),
            }
        };
        Ok(SessionEvent {
            seq: SessionSeq::new(seq_raw),
            time: UnixMillis::new(time_raw),
            payload,
            surface,
            ignorable,
        })
    }
}

fn parse_core(type_name: &str, seq: u64, data: &JsonValue) -> Result<CoreEvent, DshError> {
    let parse = |err: serde_json::Error| {
        DshError::new(
            ErrorCode::EventEnvelope,
            format!("event \"{type_name}\" at seq {seq}: invalid payload ({err})"),
        )
    };
    Ok(match type_name {
        "turn/start" => CoreEvent::TurnStart(serde_json::from_value(data.clone()).map_err(parse)?),
        "turn/end" => CoreEvent::TurnEnd(serde_json::from_value(data.clone()).map_err(parse)?),
        "step/start" => CoreEvent::StepStart(serde_json::from_value(data.clone()).map_err(parse)?),
        "step/end" => CoreEvent::StepEnd(serde_json::from_value(data.clone()).map_err(parse)?),
        "user/message" => {
            CoreEvent::UserMessage(serde_json::from_value(data.clone()).map_err(parse)?)
        }
        "developer/message" => {
            CoreEvent::DeveloperMessage(serde_json::from_value(data.clone()).map_err(parse)?)
        }
        "system/message" => {
            CoreEvent::SystemMessage(serde_json::from_value(data.clone()).map_err(parse)?)
        }
        "assistant/message" => {
            CoreEvent::AssistantMessage(serde_json::from_value(data.clone()).map_err(parse)?)
        }
        "assistant/attempt" => {
            CoreEvent::AssistantAttempt(serde_json::from_value(data.clone()).map_err(parse)?)
        }
        "tool/call" => CoreEvent::ToolCall(serde_json::from_value(data.clone()).map_err(parse)?),
        "tool/result" => {
            CoreEvent::ToolResult(serde_json::from_value(data.clone()).map_err(parse)?)
        }
        "request/header" => {
            CoreEvent::RequestHeader(serde_json::from_value(data.clone()).map_err(parse)?)
        }
        "request/context" => {
            CoreEvent::RequestContext(serde_json::from_value(data.clone()).map_err(parse)?)
        }
        "session/end-seed" => {
            CoreEvent::SessionEndSeed(serde_json::from_value(data.clone()).map_err(parse)?)
        }
        other => {
            // 只有 14 个核心名会进 parse_core；非核心名走不到这里，保留可读错误而不是 panic。
            return Err(DshError::new(
                ErrorCode::EventEnvelope,
                format!("event \"{other}\" at seq {seq}: not a core event type"),
            ));
        }
    })
}
