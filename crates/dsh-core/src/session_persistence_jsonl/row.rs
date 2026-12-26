//! v4 行型（方案 §5.2 / §5.3）：header 行的 10 个键、事件行的 7 个键、键白名单、`seq` 连续、
//! `sourceEventSeqs` 的 RLE 落盘形状，以及「版本先于结构校验」的拒绝顺序（§5.12 第 5 步）。
//!
//! 基线：`session-persistence-jsonl/src/format.ts`（`isHeaderLine` / `parseHeaderRecord` /
//! `eventLine`）与 `session-format-v1-to-v2/src/codec.ts`（`EVENT_KEYS` / `decodeEvent`）。
//! 条内规则（载荷字段、消息形状、表面元数据）由 P1-01 的 `SessionEvent::from_json` 判，本模块只补
//! **落盘形状**：header 行的键白名单与版本闸、事件行的 RLE 解码 / 编码。

use std::path::Path;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{DshError, ErrorCode};
use crate::session::{SessionEvent, SessionHeader, SessionId, SESSION_FORMAT_VERSION};

use super::seq_ranges::{decode_seq_ranges, encode_seq_ranges};

/// header 行的必填键（§5.2；`type` 的值必须是 `"session"`）。
pub const HEADER_REQUIRED_KEYS: [&str; 6] = [
    "type",
    "version",
    "id",
    "createdAt",
    "isSeeded",
    "delegationDepth",
];

/// header 行的可选键（缺省**省略**，不写 `null`）。
pub const HEADER_OPTIONAL_KEYS: [&str; 4] = ["cwd", "parentSession", "origin", "agentPreset"];

/// header 行的全部 10 个允许键（白名单之外 → `session.log_corrupt`）。
pub const HEADER_KEYS: [&str; 10] = [
    "type",
    "version",
    "id",
    "createdAt",
    "isSeeded",
    "delegationDepth",
    "cwd",
    "parentSession",
    "origin",
    "agentPreset",
];

/// 已退休的策略基线字段：出现即拒，消息额外一句 `retired policy baseline fields`（§5.2）。
pub const RETIRED_HEADER_FIELDS: [&str; 2] = ["sandboxMode", "approvalPolicy"];

fn log_corrupt(path: &Path, detail: impl AsRef<str>) -> DshError {
    DshError::new(
        ErrorCode::LogCorrupt,
        format!(r#"session file "{}": {}"#, path.display(), detail.as_ref()),
    )
}

/// 读回 header 行（第一个换行之前的那一段，不含换行）。
///
/// 拒绝顺序固定（§5.12 第 5 步）：**版本先于结构校验**——`version` 是一个数且不等于 4 → 先给
/// `session.format_unsupported`（方向：升级），绝不报 `log_corrupt`（未来的格式不必满足本版的
/// 结构规则）；版本通过之后才判退休字段、10 键白名单与字段规则。
///
/// # Errors
///
/// `session.format_unsupported`（`version` ≠ 4）、`session.log_corrupt`（不是 JSON 对象 / 缺键 /
/// 多键 / `type` 不是 `session` / 字段规则不合）。
pub fn decode_header_row(line: &str, path: &Path) -> Result<SessionHeader, DshError> {
    let value: JsonValue = serde_json::from_str(line).map_err(|err| {
        log_corrupt(
            path,
            format!("header row is not valid JSON ({err}); expected one JSON object"),
        )
    })?;
    let JsonValue::Object(object) = &value else {
        return Err(log_corrupt(
            path,
            format!("header row must be a JSON object, got {value}"),
        ));
    };
    refuse_foreign_version(object, path)?;
    for field in RETIRED_HEADER_FIELDS {
        if let Some(got) = object.get(field) {
            return Err(log_corrupt(
                path,
                format!(
                    "session header uses retired policy baseline fields ({field} = {got}); expected one of the 10 current header keys"
                ),
            ));
        }
    }
    for key in HEADER_REQUIRED_KEYS {
        if !object.contains_key(key) {
            return Err(log_corrupt(
                path,
                format!("header row lacks required field {key}; expected all of {HEADER_REQUIRED_KEYS:?}"),
            ));
        }
    }
    for key in object.keys() {
        if !HEADER_KEYS.contains(&key.as_str()) {
            return Err(log_corrupt(
                path,
                format!("header row has unexpected field {key}; expected one of the 10 current header keys {HEADER_KEYS:?}"),
            ));
        }
    }
    match object.get("type") {
        Some(JsonValue::String(kind)) if kind == "session" => {}
        other => {
            return Err(log_corrupt(
                path,
                format!(
                    "header row field type must be session, got {}",
                    other.map_or_else(|| "missing".to_string(), JsonValue::to_string)
                ),
            ));
        }
    }
    let id = match object.get("id") {
        Some(JsonValue::String(raw)) => SessionId::new(raw.clone())
            .map_err(|_| log_corrupt(path, "header row field id must be a non-empty string"))?,
        other => {
            return Err(log_corrupt(
                path,
                format!(
                    "header row field id must be a string, got {}",
                    other.map_or_else(|| "missing".to_string(), JsonValue::to_string)
                ),
            ));
        }
    };
    // `type` 是**行**的标签（逻辑 header 没有它）；交给 P1-01 之前摘掉，免得落进 `extra`。
    let mut logical = object.clone();
    logical.remove("type");
    let header = crate::session::validate_session_header(&id, &JsonValue::Object(logical))
        .map_err(|err| {
            log_corrupt(
                path,
                format!(
                    "header row fails the session header rules: {}",
                    err.message()
                ),
            )
        })?;
    if header.delegation_depth.is_none() {
        return Err(log_corrupt(
            path,
            "header row field delegationDepth must be a non-negative safe integer (expected the 10-key header row)",
        ));
    }
    Ok(header)
}

/// 「文件是 v4 但 `version` 字段不是 4」的升级方向拒绝（§5.12 第 5 步，先于结构校验）。
fn refuse_foreign_version(
    object: &JsonMap<String, JsonValue>,
    path: &Path,
) -> Result<(), DshError> {
    let Some(JsonValue::Number(version)) = object.get("version") else {
        return Ok(());
    };
    // 当期版本按**数值**判（TS 的 4.0 === 4）：`{"version":4.0}` 归到结构校验那条（`log_corrupt`），
    // 不能被报成「外来版本 → 升级方向」——那是给更新的 harness 写的日志才有的结论。
    let current = u64::from(SESSION_FORMAT_VERSION);
    let is_current = version.as_u64() == Some(current)
        || version.as_f64().is_some_and(|raw| raw == current as f64);
    if is_current {
        return Ok(());
    }
    let id = object
        .get("id")
        .and_then(JsonValue::as_str)
        .unwrap_or("<missing>");
    Err(
        crate::session_persistence::errors::format_unsupported(
            path,
            &format!("session {id} header declares version {version} but this build reads format v{SESSION_FORMAT_VERSION}"),
            "the log was written by a newer harness; upgrade the harness to read it (no structural rule of v4 applies to a foreign version)",
        ),
    )
}

/// header 行的落盘 JSON 形状（10 个键；`delegationDepth` 缺省写 0，可选键缺省省略）。
///
/// 未知字段（`extra`）非空即拒（`session.header_invalid`）：TS 的 header 是严格白名单，写进去 TS 就读不回。
///
/// # Errors
///
/// `session.header_invalid`。
pub fn encode_header_row_json(header: &SessionHeader) -> Result<JsonValue, DshError> {
    if !header.extra.is_empty() {
        let keys = header.extra.keys().cloned().collect::<Vec<_>>().join(", ");
        return Err(DshError::new(
            ErrorCode::HeaderInvalid,
            format!("session {} header carries unknown fields ({keys}); the on-disk header is a strict 10-key whitelist", header.id),
        ));
    }
    if header.version != SESSION_FORMAT_VERSION {
        return Err(DshError::new(
            ErrorCode::HeaderInvalid,
            format!(
                "session {} header version must be {SESSION_FORMAT_VERSION}, got {}",
                header.id, header.version
            ),
        ));
    }
    let mut object = JsonMap::new();
    object.insert("type".into(), JsonValue::String("session".to_string()));
    object.insert(
        "version".into(),
        JsonValue::Number(u64::from(header.version).into()),
    );
    object.insert("id".into(), JsonValue::String(header.id.to_string()));
    object.insert(
        "createdAt".into(),
        JsonValue::Number(header.created_at.get().into()),
    );
    if let Some(cwd) = &header.cwd {
        object.insert("cwd".into(), JsonValue::String(cwd.clone()));
    }
    if let Some(parent) = &header.parent_session {
        object.insert(
            "parentSession".into(),
            JsonValue::String(parent.to_string()),
        );
    }
    object.insert("isSeeded".into(), JsonValue::Bool(header.is_seeded));
    if let Some(origin) = header.origin {
        object.insert(
            "origin".into(),
            JsonValue::String(origin.as_str().to_string()),
        );
    }
    object.insert(
        "delegationDepth".into(),
        JsonValue::Number(header.delegation_depth.unwrap_or(0).into()),
    );
    if let Some(preset) = &header.agent_preset {
        object.insert("agentPreset".into(), JsonValue::String(preset.clone()));
    }
    Ok(JsonValue::Object(object))
}

/// header 行的一整行字节（`encode_header_row_json` + 换行）。
///
/// # Errors
///
/// 同 [`encode_header_row_json`]。
pub fn encode_header_row_line(header: &SessionHeader) -> Result<String, DshError> {
    let mut line = encode_header_row_json(header)?.to_string();
    line.push('\n');
    Ok(line)
}

/// 读回一条事件行（一整行，不含换行）；`index` 是它在日志里的下标（期望的 `seq`）。
///
/// 先解 `sourceEventSeqs` 的 RLE（落盘形状 → 展平），再交给 P1-01 的 `SessionEvent::from_json` 判
/// 信封 / `seq` 连续 / `ignorable` / 载荷 / 表面元数据。
///
/// # Errors
///
/// `session.log_corrupt`（不是合法 JSON）、`session.event_envelope`（RLE / 信封 / 载荷）、
/// `session.seq_gap`（`seq` ≠ `index`）、`session.unknown_event_type`、表面 / 消息形状 / 条内规则的码。
pub fn decode_event_row(line: &str, index: usize) -> Result<SessionEvent, DshError> {
    let value: JsonValue = serde_json::from_str(line).map_err(|err| {
        DshError::new(
            ErrorCode::LogCorrupt,
            format!("unparsable committed event at row {index} (no \"type\" to classify): {err}"),
        )
    })?;
    decode_event_value(&value, index)
}

/// 同 [`decode_event_row`]，输入是已经解析好的 JSON 值（扫描器先解析一次、再判行型）。
///
/// # Errors
///
/// 同 [`decode_event_row`]。
pub fn decode_event_value(value: &JsonValue, index: usize) -> Result<SessionEvent, DshError> {
    let normalized = normalize_source_event_seqs(value, index)?;
    SessionEvent::from_json(&normalized, index)
}

/// 落盘的 `sourceEventSeqs` 是 RLE；`SessionEvent::from_json` 吃的是展平形式，所以这里先解开。
///
/// **展开的上界绑在行下标上**（§5.3 的 `seq == 行下标`）：`max_entries` 取 `index`，不取行里那个
/// 还没校验的 `seq`——否则一条 `{"seq":9007199254740991,...}` 的坏行就能换到无界展开（OOM）。
/// `seq` 与行下标不一致 / 不是整数时**不展开**，原样交给 `from_json`（它先报 `seq_gap` / 信封形状错）；
/// `seq` 一致时把 RLE 自己的拒绝（`session.event_envelope`，§5.5）原样抛出去。
fn normalize_source_event_seqs(value: &JsonValue, index: usize) -> Result<JsonValue, DshError> {
    let Some(object) = value.as_object() else {
        return Ok(value.clone());
    };
    let Some(raw) = object.get("sourceEventSeqs") else {
        return Ok(value.clone());
    };
    let max_entries = index as u64;
    if object.get("seq").and_then(JsonValue::as_u64) != Some(max_entries) {
        return Ok(value.clone());
    }
    let decoded = decode_seq_ranges(raw, max_entries)?;
    let mut normalized = object.clone();
    normalized.insert(
        "sourceEventSeqs".into(),
        JsonValue::Array(
            decoded
                .into_iter()
                .map(|value| JsonValue::Number(value.into()))
                .collect(),
        ),
    );
    Ok(JsonValue::Object(normalized))
}

/// 一条事件的落盘 JSON 形状（`sourceEventSeqs` 编回 RLE；其余键同 `SessionEvent::to_json`）。
pub fn encode_event_row_json(event: &SessionEvent) -> JsonValue {
    let mut value = event.to_json();
    let flat: Option<Vec<u64>> = match value.get("sourceEventSeqs") {
        Some(JsonValue::Array(items)) => Some(
            items
                .iter()
                .filter_map(JsonValue::as_u64)
                .collect::<Vec<u64>>(),
        ),
        _ => None,
    };
    if let Some(flat) = flat {
        if let Some(object) = value.as_object_mut() {
            object.insert(
                "sourceEventSeqs".into(),
                JsonValue::Array(encode_seq_ranges(&flat)),
            );
        }
    }
    value
}

/// 一条事件行的一整行字节（`encode_event_row_json` + 换行）。
pub fn encode_event_row_line(event: &SessionEvent) -> String {
    let mut line = encode_event_row_json(event).to_string();
    line.push('\n');
    line
}
