//! 会话的身份与序号新类型（§5.1）、会话头（§5.2）与继承切点（§6.7 `session.inherited_cut`）。
//!
//! **与 TS 的一处有意差异**（§5.1）：TS 的光标是 `SessionSeq | -1`；Rust 侧没有负序号，
//! 「一条事件都还没有」用 `Option<SessionSeq>` 表示（光标只在状态 meta 里、不落盘，不影响 JSON 语义）。
//!
//! 字符串新类型的构造即校验（空串拒）；数值新类型（`SessionSeq` / `SessionLogOffset` / `UnixMillis`）
//! 是 `u64` 值域，JSON 边界的「非负安全整数」由 `SessionEvent::from_json` 与
//! `validate_session_header` 校验并带事件名 / seq / 字段名报错。

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{DshError, ErrorCode};
use crate::session::event::SessionEvent;
use crate::values::JsonObject;

pub use crate::values::{MessageId, ToolCallId};

/// `Number.MAX_SAFE_INTEGER`：安全整数上限（`seq` / `time` / 偏移的值域）。
pub const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// session v4 的逻辑格式版本（`SESSION_FORMAT_VERSION`，§5.9）。
pub const SESSION_FORMAT_VERSION: u32 = 4;

macro_rules! numeric_newtype {
    ($(#[$meta:meta])* $name:ident, $what:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(u64);

        impl $name {
            /// 构造（Rust 侧 `u64` 值域；JSON 边界的安全整数范围由校验器判）。
            pub const fn new(value: u64) -> Self {
                Self(value)
            }

            /// 数值。
            pub const fn get(self) -> u64 {
                self.0
            }
        }

        impl From<$name> for u64 {
            fn from(value: $name) -> u64 {
                value.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_u64(self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let raw = u64::deserialize(deserializer)?;
                if raw > MAX_SAFE_INTEGER {
                    return Err(serde::de::Error::custom(concat!(
                        $what,
                        " must be a non-negative safe integer (<= 9007199254740991)"
                    )));
                }
                Ok(Self(raw))
            }
        }
    };
}

numeric_newtype!(
    /// 一个已落事件在日志里的位置（非负安全整数）。
    SessionSeq,
    "SessionSeq"
);

numeric_newtype!(
    /// 日志长度 / 读取偏移（**可以等于事件数**；与 `SessionSeq` 分开，避免「用长度当地址」的错）。
    SessionLogOffset,
    "SessionLogOffset"
);

numeric_newtype!(
    /// 事件 `time` 与 `createdAt` 的 Unix 毫秒（非负安全整数）。
    UnixMillis,
    "UnixMillis"
);

/// 会话身份（§5.1：非空字符串；落盘形状是裸字符串，brand 不写进 JSON）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(String);

impl SessionId {
    /// 构造并校验：空串拒（`session.header_invalid`）。
    pub fn new(value: impl Into<String>) -> Result<Self, DshError> {
        let value = value.into();
        if value.is_empty() {
            return Err(DshError::new(
                ErrorCode::HeaderInvalid,
                "session header field \"id\" must not be empty",
            ));
        }
        Ok(Self(value))
    }

    /// 字符串视图。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for SessionId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SessionId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(raw).map_err(|err| serde::de::Error::custom(err.message()))
    }
}

/// 会话产物分类（§5.2 `origin`）：`subagent` / `side` / `rewind`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SessionOrigin {
    /// 子 agent 会话。
    Subagent,
    /// 侧会话（从另一个会话分叉）。
    Side,
    /// 回退子会话（顶替被撤回消息的来源）。
    Rewind,
}

impl SessionOrigin {
    /// 落盘字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            SessionOrigin::Subagent => "subagent",
            SessionOrigin::Side => "side",
            SessionOrigin::Rewind => "rewind",
        }
    }

    /// 由字符串解析（三值之外返回 `None`）。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "subagent" => Some(SessionOrigin::Subagent),
            "side" => Some(SessionOrigin::Side),
            "rewind" => Some(SessionOrigin::Rewind),
            _ => None,
        }
    }
}

impl fmt::Display for SessionOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 会话头（§5.2）：不可变、构造即校验、深度冻结；未知字段原样保留（`seedLength` 出现即拒）。
#[derive(Debug, Clone, PartialEq)]
pub struct SessionHeader {
    /// 逻辑格式版本（`SESSION_FORMAT_VERSION` = 4；不等于 4 即拒）。
    pub version: u32,
    /// 会话身份（必须等于构造它的 `Session` 的 id）。
    pub id: SessionId,
    /// 创建时刻（非负安全整数）。
    pub created_at: UnixMillis,
    /// 创建时的规范绝对工作目录（可空；必须是绝对路径）。
    pub cwd: Option<String>,
    /// 直接创建者 / 分叉来源（可空）。
    pub parent_session: Option<SessionId>,
    /// 是否含分叉继承前缀。
    pub is_seeded: bool,
    /// 会话产物分类（`subagent` / `side` / `rewind`，可空）。
    pub origin: Option<SessionOrigin>,
    /// 委托深度（可空；非负安全整数）。
    pub delegation_depth: Option<u64>,
    /// 组合该会话 Agent 的 preset id（可空）。
    pub agent_preset: Option<String>,
    /// 未知字段（上游更新的字段；不参与校验、不参与比较，原样保留）。
    pub extra: JsonObject,
}

/// `build_session_header` 的可选字段集（§5.2 `SessionHeaderMeta`）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionHeaderMeta {
    /// 规范绝对工作目录。
    pub cwd: Option<String>,
    /// 直接创建者 / 分叉来源。
    pub parent_session: Option<SessionId>,
    /// 创建时刻；省略 = 当前时间。
    pub created_at: Option<UnixMillis>,
    /// 是否含分叉继承前缀（缺省 `false`）。
    pub is_seeded: bool,
    /// 会话产物分类。
    pub origin: Option<SessionOrigin>,
    /// 委托深度。
    pub delegation_depth: Option<u64>,
    /// agent preset id。
    pub agent_preset: Option<String>,
}

fn header_invalid(message: impl Into<String>) -> DshError {
    DshError::new(ErrorCode::HeaderInvalid, message)
}

fn safe_u64(value: &JsonValue) -> Option<u64> {
    let number = value.as_number()?;
    if let Some(raw) = number.as_u64() {
        return (raw <= MAX_SAFE_INTEGER).then_some(raw);
    }
    None
}

fn json_kind(value: &JsonValue) -> &'static str {
    match value {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "boolean",
        JsonValue::Number(_) => "number",
        JsonValue::String(_) => "string",
        JsonValue::Array(_) => "array",
        JsonValue::Object(_) => "object",
    }
}

/// 校验并构造会话头（§5.2 的字段规则，含 `seedLength` 出现即拒；未知字段原样保留）。
pub fn validate_session_header(
    id: &SessionId,
    value: &JsonValue,
) -> Result<SessionHeader, DshError> {
    let Some(object) = value.as_object() else {
        return Err(header_invalid(format!(
            "session header must be a JSON object, got {}",
            json_kind(value)
        )));
    };
    if let Some(seed_length) = object.get("seedLength") {
        return Err(header_invalid(format!(
            "session header field \"seedLength\" is not allowed, got {seed_length}"
        )));
    }
    let version = match object.get("version") {
        Some(JsonValue::Number(number))
            if number.as_u64() == Some(u64::from(SESSION_FORMAT_VERSION)) =>
        {
            SESSION_FORMAT_VERSION
        }
        Some(other) => {
            return Err(header_invalid(format!(
                "session header field \"version\" must be {SESSION_FORMAT_VERSION}, got {other}"
            )));
        }
        None => {
            return Err(header_invalid(format!(
                "session header field \"version\" must be {SESSION_FORMAT_VERSION}, got missing"
            )));
        }
    };
    match object.get("id").and_then(JsonValue::as_str) {
        Some(raw) if raw == id.as_str() => {}
        Some(other) => {
            return Err(header_invalid(format!(
                "session header field \"id\" is \"{other}\" but the session id is \"{id}\""
            )));
        }
        None => {
            return Err(header_invalid(format!(
                "session header field \"id\" must be a string equal to \"{id}\", got {}",
                object
                    .get("id")
                    .map_or_else(|| "missing".to_string(), JsonValue::to_string)
            )));
        }
    }
    let Some(created_at) = object.get("createdAt").and_then(safe_u64) else {
        return Err(header_invalid(format!(
            "session header field \"createdAt\" must be a non-negative safe integer, got {}",
            object
                .get("createdAt")
                .map_or_else(|| "missing".to_string(), JsonValue::to_string)
        )));
    };
    let cwd = match object.get("cwd") {
        None => None,
        Some(JsonValue::String(raw)) => {
            if !std::path::Path::new(raw).is_absolute() {
                return Err(header_invalid(format!(
                    "session header field \"cwd\" must be an absolute path, got \"{raw}\""
                )));
            }
            Some(raw.clone())
        }
        Some(other) => {
            return Err(header_invalid(format!(
                "session header field \"cwd\" must be a string, got {other}"
            )));
        }
    };
    let parent_session = match object.get("parentSession") {
        None => None,
        Some(JsonValue::String(raw)) => Some(SessionId::new(raw.clone()).map_err(|_| {
            header_invalid(format!(
                "session header field \"parentSession\" must be a non-empty string, got \"{raw}\""
            ))
        })?),
        Some(other) => {
            return Err(header_invalid(format!(
                "session header field \"parentSession\" must be a string, got {other}"
            )));
        }
    };
    let is_seeded = match object.get("isSeeded") {
        Some(JsonValue::Bool(flag)) => *flag,
        Some(other) => {
            return Err(header_invalid(format!(
                "session header field \"isSeeded\" must be a boolean, got {other}"
            )));
        }
        None => {
            return Err(header_invalid(
                "session header field \"isSeeded\" must be a boolean, got missing",
            ));
        }
    };
    let origin = match object.get("origin") {
        None => None,
        Some(JsonValue::String(raw)) => Some(SessionOrigin::parse(raw).ok_or_else(|| {
            header_invalid(format!(
                "session header field \"origin\" must be \"subagent\", \"side\", or \"rewind\", got \"{raw}\""
            ))
        })?),
        Some(other) => {
            return Err(header_invalid(format!(
                "session header field \"origin\" must be \"subagent\", \"side\", or \"rewind\", got {other}"
            )));
        }
    };
    let delegation_depth = match object.get("delegationDepth") {
        None => None,
        Some(raw) => match safe_u64(raw) {
            Some(depth) => Some(depth),
            None => {
                return Err(header_invalid(format!(
                    "session header field \"delegationDepth\" must be a non-negative safe integer, got {raw}"
                )));
            }
        },
    };
    let agent_preset = match object.get("agentPreset") {
        None => None,
        Some(JsonValue::String(raw)) => Some(raw.clone()),
        Some(other) => {
            return Err(header_invalid(format!(
                "session header field \"agentPreset\" must be a string, got {other}"
            )));
        }
    };
    let known = [
        "version",
        "id",
        "createdAt",
        "cwd",
        "parentSession",
        "isSeeded",
        "origin",
        "delegationDepth",
        "agentPreset",
    ];
    let extra: JsonObject = object
        .iter()
        .filter(|(key, _)| !known.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    Ok(SessionHeader {
        version,
        id: id.clone(),
        created_at: UnixMillis::new(created_at),
        cwd,
        parent_session,
        is_seeded,
        origin,
        delegation_depth,
        agent_preset,
        extra,
    })
}

impl SessionHeader {
    /// 落盘 JSON 形状（缺省字段省略；未知字段原样写出）。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert(
            "version".into(),
            JsonValue::Number(u64::from(self.version).into()),
        );
        object.insert("id".into(), JsonValue::String(self.id.to_string()));
        object.insert(
            "createdAt".into(),
            JsonValue::Number(self.created_at.get().into()),
        );
        if let Some(cwd) = &self.cwd {
            object.insert("cwd".into(), JsonValue::String(cwd.clone()));
        }
        if let Some(parent) = &self.parent_session {
            object.insert(
                "parentSession".into(),
                JsonValue::String(parent.to_string()),
            );
        }
        object.insert("isSeeded".into(), JsonValue::Bool(self.is_seeded));
        if let Some(origin) = self.origin {
            object.insert("origin".into(), JsonValue::String(origin.as_str().into()));
        }
        if let Some(depth) = self.delegation_depth {
            object.insert("delegationDepth".into(), JsonValue::Number(depth.into()));
        }
        if let Some(preset) = &self.agent_preset {
            object.insert("agentPreset".into(), JsonValue::String(preset.clone()));
        }
        for (key, value) in &self.extra {
            object.entry(key.clone()).or_insert_with(|| value.clone());
        }
        JsonValue::Object(object)
    }
}

/// 当前 Unix 毫秒（`createdAt` 省略时的默认值）；超出安全整数范围时截到上限。
fn now_unix_millis() -> UnixMillis {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0);
    UnixMillis::new(millis.min(MAX_SAFE_INTEGER))
}

/// `build_session_header`：从可选字段集造一个新的会话头并校验（§5.2 构造入口）。
pub fn build_session_header(
    id: &SessionId,
    meta: &SessionHeaderMeta,
) -> Result<SessionHeader, DshError> {
    let mut object = JsonMap::new();
    object.insert(
        "version".into(),
        JsonValue::Number(u64::from(SESSION_FORMAT_VERSION).into()),
    );
    object.insert("id".into(), JsonValue::String(id.to_string()));
    let created_at = meta.created_at.unwrap_or_else(now_unix_millis);
    object.insert(
        "createdAt".into(),
        JsonValue::Number(created_at.get().into()),
    );
    if let Some(cwd) = &meta.cwd {
        object.insert("cwd".into(), JsonValue::String(cwd.clone()));
    }
    if let Some(parent) = &meta.parent_session {
        object.insert(
            "parentSession".into(),
            JsonValue::String(parent.to_string()),
        );
    }
    object.insert("isSeeded".into(), JsonValue::Bool(meta.is_seeded));
    if let Some(origin) = meta.origin {
        object.insert("origin".into(), JsonValue::String(origin.as_str().into()));
    }
    if let Some(depth) = meta.delegation_depth {
        object.insert("delegationDepth".into(), JsonValue::Number(depth.into()));
    }
    if let Some(preset) = &meta.agent_preset {
        object.insert("agentPreset".into(), JsonValue::String(preset.clone()));
    }
    validate_session_header(id, &JsonValue::Object(object))
}

/// `snapshot_session_header`：从已有会话头拷一份、重新校验（§5.2 构造入口）。
pub fn snapshot_session_header(
    id: &SessionId,
    source: &SessionHeader,
) -> Result<SessionHeader, DshError> {
    validate_session_header(id, &source.to_json())
}

fn inherited_cut_error(message: impl Into<String>) -> DshError {
    DshError::new(ErrorCode::InheritedCut, message)
}

/// 是否带标记的继承切点事件：`session/end-seed { inherited: true }`。
pub fn is_inherited_seed_marker(event: &SessionEvent) -> bool {
    match &event.payload {
        crate::session::event::EventPayload::Core(
            crate::session::event::CoreEvent::SessionEndSeed(seed),
        ) => seed.inherited == Some(true),
        _ => false,
    }
}

/// 构造模式（D-P1-01-16）：`Create`（新建，含分叉的快照种子）走严格的继承切点条；
/// `Restore`（adopted 事件）跳过「切点必须等于日志末位或切点处有标记」这一条，其余三条仍校验。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ConstructionMode {
    /// 新建（含分叉的快照种子）：继承切点必须等于日志末位、或切点处就是带标记的 `session/end-seed`。
    Create,
    /// 恢复（adopted 事件）：跳过「切点等于日志末位或有标记」这一条，其余三条仍校验。
    Restore,
}

/// 校验继承切点（§6.7 `session.inherited_cut`）：`isSeeded` 与切点一致、切点不超界、标记是最后一个；
/// 消息里带两个数字（切点与日志长度）。
///
/// 等价于 [`validate_inherited_cut_for_mode`] 的 `Create` 口径（T1 已定形的签名与行为不变）。
pub fn validate_inherited_cut(
    header: &SessionHeader,
    has_seed: bool,
    supplied: Option<SessionLogOffset>,
    log: &[SessionEvent],
) -> Result<SessionLogOffset, DshError> {
    validate_inherited_cut_for_mode(header, has_seed, supplied, log, ConstructionMode::Create)
}

/// 按构造模式校验继承切点（D-P1-01-16，T2 的加性口径函数）：
/// `Create` 走严格条（与 [`validate_inherited_cut`] 逐字一致）；`Restore` 跳过「切点必须等于日志末位
/// 或切点处有标记」这一条，其余三条仍校验。消息里带两个数字（切点与日志长度）。
pub fn validate_inherited_cut_for_mode(
    header: &SessionHeader,
    has_seed: bool,
    supplied: Option<SessionLogOffset>,
    log: &[SessionEvent],
    mode: ConstructionMode,
) -> Result<SessionLogOffset, DshError> {
    let log_len = log.len();
    let described_cut = supplied.map_or_else(|| "none".to_string(), |cut| cut.get().to_string());
    let context = format!("cut {described_cut}, log length {log_len}");
    if header.is_seeded && !has_seed {
        return Err(inherited_cut_error(format!(
            "seeded session requires an explicit constructor seed ({context})"
        )));
    }
    if header.is_seeded && supplied.is_none() {
        return Err(inherited_cut_error(format!(
            "seeded session requires an inherited event count ({context})"
        )));
    }
    let inherited = supplied.unwrap_or_else(|| SessionLogOffset::new(0));
    if !header.is_seeded && inherited.get() != 0 {
        return Err(inherited_cut_error(format!(
            "unseeded session inherited event count must be 0 ({context})"
        )));
    }
    let Ok(cut_index) = usize::try_from(inherited.get()) else {
        return Err(inherited_cut_error(format!(
            "session inherited event count exceeds its event log ({context})"
        )));
    };
    if cut_index > log_len {
        return Err(inherited_cut_error(format!(
            "session inherited event count exceeds its event log ({context})"
        )));
    }
    let marked_seed = log.get(cut_index).is_some_and(is_inherited_seed_marker);
    if matches!(mode, ConstructionMode::Create)
        && header.is_seeded
        && cut_index != log_len
        && !marked_seed
    {
        return Err(inherited_cut_error(format!(
            "seeded session constructor seed must equal its inherited prefix or mark its inherited cut ({context})"
        )));
    }
    if marked_seed
        && log
            .get(cut_index + 1..)
            .is_some_and(|rest| rest.iter().any(is_inherited_seed_marker))
    {
        return Err(inherited_cut_error(format!(
            "session inherited event count must identify the final inherited marker ({context})"
        )));
    }
    Ok(inherited)
}
