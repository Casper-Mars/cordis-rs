//! 事件的条内规则（§6.7）：信封后的表面元数据（§5.5）、developer / request / tool / message 规则，
//! 以及依赖更早事件或表面状态的规则（developer 的 `headerSeq`、源事件引用）。
//!
//! 每条错误消息都以 `event "<type>" at seq <n>` 开头（或对 developer 用 `developer/message at seq <n>`），
//! 并写明违反的规则与期望值——用例断言的是「错误码 + 消息片段」，不是整句文案（§10.3）。

use std::collections::BTreeSet;

use serde_json::Value as JsonValue;

use crate::error::{DshError, ErrorCode};
use crate::session::event::{
    CoreEvent, EventPayload, RequestHeaderReason, SessionEvent, SurfaceMeta, SurfaceOp,
};
use crate::session::types::{SessionSeq, MAX_SAFE_INTEGER};
use crate::session::vocabulary::{is_known_event_type, is_surface_event_type};
use crate::values::{ContentBlock, ToolSchema};

fn subject(type_name: &str, seq: u64) -> String {
    format!("event \"{type_name}\" at seq {seq}")
}

fn rule_error(code: ErrorCode, type_name: &str, seq: u64, detail: impl AsRef<str>) -> DshError {
    DshError::new(
        code,
        format!("{}: {}", subject(type_name, seq), detail.as_ref()),
    )
}

fn safe_u64(value: &JsonValue) -> Option<u64> {
    value.as_u64().filter(|raw| *raw <= MAX_SAFE_INTEGER)
}

fn describe(value: Option<&JsonValue>) -> String {
    match value {
        None => "missing".to_string(),
        Some(value) => value.to_string(),
    }
}

fn non_empty_str(value: Option<&JsonValue>) -> bool {
    value
        .and_then(JsonValue::as_str)
        .is_some_and(|text| !text.is_empty())
}

/// 载荷必须是无损 JSON（§5.3 / §6.7 `session.not_json`）：数字必须有限且不是 `-0`
/// （与 TS 的 `isJsonValue` / `snapshotJsonValue` 同一口径；其余值类型由 `serde_json::Value` 的值域保证）。
pub fn validate_lossless_json(data: &JsonValue, type_name: &str, seq: u64) -> Result<(), DshError> {
    fn walk(value: &JsonValue) -> Result<(), String> {
        match value {
            JsonValue::Number(number) => {
                let Some(float) = number.as_f64() else {
                    return Err(format!("number {number} is not representable"));
                };
                if !float.is_finite() || (float == 0.0 && float.is_sign_negative()) {
                    return Err(format!(
                        "number {number} is not losslessly JSON-serializable"
                    ));
                }
                Ok(())
            }
            JsonValue::Array(items) => items.iter().try_for_each(walk),
            JsonValue::Object(object) => object.values().try_for_each(walk),
            _ => Ok(()),
        }
    }
    walk(data).map_err(|detail| {
        DshError::new(
            ErrorCode::NotJson,
            format!("{}: {detail}", subject(type_name, seq)),
        )
    })
}

/// 条内数据规则（§6.7）：developer 的本地规则、`request/header`、`tool/result` 的 `error` 标记、
/// assistant 结算字段。消息形状（`session.message_shape`）由 [`check_message_shape_json`] 判。
pub(crate) fn validate_event_data_json(
    type_name: &str,
    seq: u64,
    data: &JsonValue,
) -> Result<(), DshError> {
    validate_developer_local_rules(type_name, seq, data)?;
    match type_name {
        "request/header" => validate_request_header_rule(type_name, seq, data)?,
        "tool/result" => validate_tool_result_error_rule(type_name, seq, data)?,
        "assistant/attempt" | "assistant/message" => {
            validate_assistant_settlement(type_name, seq, data)?;
        }
        _ => {}
    }
    Ok(())
}

fn block_type(block: &JsonValue) -> Option<&str> {
    block.get("type").and_then(JsonValue::as_str)
}

fn is_tool_change_block(block: &JsonValue) -> bool {
    matches!(block_type(block), Some("tool-addition" | "tool-removal"))
}

/// `validateSessionEventData` 的表面消息部分（TS `session/src/surface.ts`）：
/// developer/message 与 developer role 同进同出、tool 变更块要求 developer role、
/// `toolName` 非空、`tool-addition` 不带内联定义、`headerSeq` 与工具新增互为充要。
fn validate_developer_local_rules(
    type_name: &str,
    seq: u64,
    data: &JsonValue,
) -> Result<(), DshError> {
    if !is_surface_event_type(type_name) {
        return Ok(());
    }
    let Some(record) = data.as_object() else {
        return Ok(());
    };
    let message = if type_name == "user/message" {
        Some(record)
    } else {
        record.get("message").and_then(JsonValue::as_object)
    };
    let Some(message) = message else {
        return Ok(());
    };
    let is_developer_event = type_name == "developer/message";
    let role = message.get("role").and_then(JsonValue::as_str);
    if is_developer_event != (role == Some("developer")) {
        return Err(rule_error(
            ErrorCode::DeveloperHeader,
            type_name,
            seq,
            format!(
                "developer/message and developer role must occur together (event type \"{type_name}\", message.role {})",
                describe(message.get("role"))
            ),
        ));
    }
    let content = message.get("content").and_then(JsonValue::as_array);
    if role != Some("developer") {
        if let Some(blocks) = content {
            if let Some(block) = blocks.iter().find(|block| is_tool_change_block(block)) {
                return Err(rule_error(
                    ErrorCode::DeveloperHeader,
                    type_name,
                    seq,
                    format!(
                        "tool-change blocks require developer role (found \"{}\" on role {})",
                        block_type(block).unwrap_or("tool-change"),
                        describe(message.get("role"))
                    ),
                ));
            }
        }
    }
    if is_developer_event {
        if let Some(blocks) = content {
            let mut has_additions = false;
            for block in blocks {
                let Some(block) = block.as_object() else {
                    continue;
                };
                let kind = block.get("type").and_then(JsonValue::as_str);
                if kind != Some("tool-addition") && kind != Some("tool-removal") {
                    continue;
                }
                let tool_name = block.get("toolName");
                let Some(name) = tool_name.and_then(JsonValue::as_str) else {
                    return Err(rule_error(
                        ErrorCode::DeveloperHeader,
                        type_name,
                        seq,
                        format!(
                            "{} requires a nonempty toolName (got {})",
                            kind.unwrap_or("tool-change"),
                            describe(tool_name)
                        ),
                    ));
                };
                if name.is_empty() {
                    return Err(rule_error(
                        ErrorCode::DeveloperHeader,
                        type_name,
                        seq,
                        format!(
                            "{} requires a nonempty toolName (got \"\")",
                            kind.unwrap_or("tool-change")
                        ),
                    ));
                }
                if kind == Some("tool-addition") {
                    has_additions = true;
                    if block.contains_key("tool") {
                        return Err(rule_error(
                            ErrorCode::DeveloperHeader,
                            type_name,
                            seq,
                            format!(
                                "tool-addition must omit inline tool definitions (toolName \"{name}\", got inline tool {})",
                                describe(block.get("tool"))
                            ),
                        ));
                    }
                }
            }
            let header_seq = record.get("headerSeq");
            let header_seq_valid = header_seq.and_then(safe_u64).is_some();
            if has_additions && !header_seq_valid {
                return Err(rule_error(
                    ErrorCode::DeveloperHeader,
                    type_name,
                    seq,
                    format!(
                        "requires headerSeq exactly when tool additions are present (tool additions present, headerSeq {})",
                        describe(header_seq)
                    ),
                ));
            }
            if !has_additions && header_seq.is_some() {
                return Err(rule_error(
                    ErrorCode::DeveloperHeader,
                    type_name,
                    seq,
                    format!(
                        "requires headerSeq exactly when tool additions are present (no tool additions, headerSeq {})",
                        describe(header_seq)
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// `request/header` 的非规范字段（§6.7 `session.request_header`）。
fn validate_request_header_rule(
    type_name: &str,
    seq: u64,
    data: &JsonValue,
) -> Result<(), DshError> {
    let Some(record) = data.as_object() else {
        return Err(rule_error(
            ErrorCode::RequestHeader,
            type_name,
            seq,
            format!("data must be an object, got {}", describe(Some(data))),
        ));
    };
    let Some(header) = record.get("header").and_then(JsonValue::as_object) else {
        return Err(rule_error(
            ErrorCode::RequestHeader,
            type_name,
            seq,
            format!(
                "header must be an object, got {}",
                describe(record.get("header"))
            ),
        ));
    };
    if let Some(system) = header.get("system") {
        return Err(rule_error(
            ErrorCode::RequestHeader,
            type_name,
            seq,
            format!("must omit header.system; use system/message (got header.system {system})"),
        ));
    }
    if let Some(tools) = header.get("tools").and_then(JsonValue::as_array) {
        if tools.is_empty() {
            return Err(rule_error(
                ErrorCode::RequestHeader,
                type_name,
                seq,
                "must omit empty tools (got tools [])",
            ));
        }
    }
    if let Some(defaults) = header.get("adapterDefaults").and_then(JsonValue::as_object) {
        if defaults.is_empty() {
            return Err(rule_error(
                ErrorCode::RequestHeader,
                type_name,
                seq,
                "must omit empty adapterDefaults (got {})",
            ));
        }
    }
    let Some(config) = header.get("config").and_then(JsonValue::as_object) else {
        return Err(rule_error(
            ErrorCode::RequestHeader,
            type_name,
            seq,
            format!(
                "lacks provider/model (config must be an object, got {})",
                describe(header.get("config"))
            ),
        ));
    };
    if !non_empty_str(config.get("provider")) || !non_empty_str(config.get("model")) {
        return Err(rule_error(
            ErrorCode::RequestHeader,
            type_name,
            seq,
            format!(
                "lacks provider/model (provider {}, model {})",
                describe(config.get("provider")),
                describe(config.get("model"))
            ),
        ));
    }
    if let Some(effort) = config.get("reasoningEffort") {
        if !non_empty_str(Some(effort)) {
            return Err(rule_error(
                ErrorCode::RequestHeader,
                type_name,
                seq,
                format!("has an invalid reasoningEffort (got {effort})"),
            ));
        }
    }
    if let Some(defaults_value) = header.get("adapterDefaults") {
        let Some(defaults) = defaults_value.as_object() else {
            return Err(rule_error(
                ErrorCode::RequestHeader,
                type_name,
                seq,
                format!("has invalid adapterDefaults (got {defaults_value})"),
            ));
        };
        for (key, value) in defaults {
            let allowed = matches!(key.as_str(), "reasoningEffort" | "maxTokens");
            if !allowed || *value != JsonValue::Bool(true) {
                return Err(rule_error(
                    ErrorCode::RequestHeader,
                    type_name,
                    seq,
                    format!("has invalid adapterDefaults (entry \"{key}\": {value})"),
                ));
            }
            if !config.contains_key(key.as_str()) {
                return Err(rule_error(
                    ErrorCode::RequestHeader,
                    type_name,
                    seq,
                    format!(
                        "has invalid adapterDefaults (\"{key}\" is true but config has no \"{key}\")"
                    ),
                ));
            }
        }
    }
    match record.get("reason").and_then(JsonValue::as_str) {
        Some(reason) if RequestHeaderReason::parse(reason).is_some() => {}
        _ => {
            return Err(rule_error(
                ErrorCode::RequestHeader,
                type_name,
                seq,
                format!(
                    "has an invalid reason (expected one of \"initial\" / \"resume\" / \"change\" / \"series\", got {})",
                    describe(record.get("reason"))
                ),
            ));
        }
    }
    if let Some(starts) = record.get("startsSeries") {
        if *starts != JsonValue::Bool(true) {
            return Err(rule_error(
                ErrorCode::RequestHeader,
                type_name,
                seq,
                format!("has an invalid startsSeries marker (only true is allowed, got {starts})"),
            ));
        }
    }
    Ok(())
}

/// `tool/result` 带 `error` 时 `message.isError` 必须为 `true`（§6.7 `session.tool_result_error`）。
fn validate_tool_result_error_rule(
    type_name: &str,
    seq: u64,
    data: &JsonValue,
) -> Result<(), DshError> {
    let Some(record) = data.as_object() else {
        return Err(rule_error(
            ErrorCode::ToolResultError,
            type_name,
            seq,
            format!("data must be an object, got {}", describe(Some(data))),
        ));
    };
    let Some(error) = record.get("error") else {
        return Ok(());
    };
    let is_error = record
        .get("message")
        .and_then(JsonValue::as_object)
        .and_then(|message| message.get("isError"));
    if is_error != Some(&JsonValue::Bool(true)) {
        return Err(rule_error(
            ErrorCode::ToolResultError,
            type_name,
            seq,
            format!(
                "error requires message.isError === true (got message.isError {}, error {error})",
                describe(is_error)
            ),
        ));
    }
    Ok(())
}

/// assistant 结算字段：`turn` / `step` 非负安全整数、`stream` 是数组（TS `assertAssistantSettlementShape`）。
fn validate_assistant_settlement(
    type_name: &str,
    seq: u64,
    data: &JsonValue,
) -> Result<(), DshError> {
    let Some(record) = data.as_object() else {
        return Err(rule_error(
            ErrorCode::EventEnvelope,
            type_name,
            seq,
            format!(
                "invalid settlement fields (data must be an object, got {})",
                describe(Some(data))
            ),
        ));
    };
    let turn_ok = record.get("turn").and_then(safe_u64).is_some();
    let step_ok = record.get("step").and_then(safe_u64).is_some();
    let stream_ok = record.get("stream").is_some_and(JsonValue::is_array);
    if !turn_ok || !step_ok || !stream_ok {
        return Err(rule_error(
            ErrorCode::EventEnvelope,
            type_name,
            seq,
            format!(
                "invalid settlement fields (turn {}, step {}, stream {})",
                describe(record.get("turn")),
                describe(record.get("step")),
                describe(record.get("stream"))
            ),
        ));
    }
    Ok(())
}

fn is_message_event_type(type_name: &str) -> bool {
    matches!(
        type_name,
        "system/message"
            | "developer/message"
            | "user/message"
            | "assistant/message"
            | "tool/result"
    )
}

fn expected_role(type_name: &str) -> &'static str {
    match type_name {
        "system/message" => "system",
        "developer/message" => "developer",
        "user/message" => "user",
        "assistant/message" => "assistant",
        "tool/result" => "tool",
        _ => "",
    }
}

/// `assertMessageEventShape`（§6.7 `session.message_shape`）：消息必须有 id、role 与事件类型相符、
/// `source` 合法、`content` 是数组、`toolCallId` 与 `source.callId` 一致。
pub(crate) fn check_message_shape_json(
    type_name: &str,
    seq: u64,
    data: &JsonValue,
) -> Result<(), DshError> {
    if !is_message_event_type(type_name) {
        return Ok(());
    }
    let record = data.as_object();
    let message = if type_name == "user/message" {
        record
    } else {
        record
            .and_then(|record| record.get("message"))
            .and_then(JsonValue::as_object)
    };
    let Some(message) = message else {
        return Err(rule_error(
            ErrorCode::MessageShape,
            type_name,
            seq,
            format!(
                "lacks an identified message (missing message object, data {})",
                describe(Some(data))
            ),
        ));
    };
    match message.get("id").and_then(JsonValue::as_str) {
        Some(id) if !id.is_empty() => {}
        Some(_) => {
            return Err(rule_error(
                ErrorCode::MessageShape,
                type_name,
                seq,
                "lacks an identified message (message id is empty)",
            ));
        }
        None => {
            return Err(rule_error(
                ErrorCode::MessageShape,
                type_name,
                seq,
                format!(
                    "lacks an identified message (message id {}, must be a non-empty string)",
                    describe(message.get("id"))
                ),
            ));
        }
    }
    let expected = expected_role(type_name);
    if message.get("role").and_then(JsonValue::as_str) != Some(expected) {
        return Err(rule_error(
            ErrorCode::MessageShape,
            type_name,
            seq,
            format!(
                "message must have role \"{expected}\" (got {})",
                describe(message.get("role"))
            ),
        ));
    }
    let Some(source) = message.get("source").and_then(JsonValue::as_object) else {
        return Err(rule_error(
            ErrorCode::MessageShape,
            type_name,
            seq,
            format!(
                "message has invalid source (source must be an object with a non-empty kind, got {})",
                describe(message.get("source"))
            ),
        ));
    };
    let kind = source.get("kind").and_then(JsonValue::as_str);
    if kind.is_none_or(str::is_empty) {
        return Err(rule_error(
            ErrorCode::MessageShape,
            type_name,
            seq,
            format!(
                "message has invalid source (source.kind must be a non-empty string, got {})",
                describe(source.get("kind"))
            ),
        ));
    }
    let Some(content) = message.get("content").and_then(JsonValue::as_array) else {
        return Err(rule_error(
            ErrorCode::MessageShape,
            type_name,
            seq,
            format!(
                "message has invalid content (content must be an array, got {})",
                describe(message.get("content"))
            ),
        ));
    };
    let kind = kind.unwrap_or("");
    match type_name {
        "system/message" => {
            if kind != "system-prompt" {
                return Err(rule_error(
                    ErrorCode::MessageShape,
                    type_name,
                    seq,
                    format!("message must have system-prompt source (got source.kind \"{kind}\")"),
                ));
            }
            validate_system_sections(source, content, type_name, seq)?;
        }
        "assistant/message" => {
            if kind != "model"
                || !non_empty_str(source.get("provider"))
                || !non_empty_str(source.get("model"))
            {
                return Err(rule_error(
                    ErrorCode::MessageShape,
                    type_name,
                    seq,
                    format!(
                        "message must have model source (kind \"model\" + provider + model; got kind \"{kind}\", provider {}, model {})",
                        describe(source.get("provider")),
                        describe(source.get("model"))
                    ),
                ));
            }
        }
        "tool/result" => {
            let call_id = source.get("callId").and_then(JsonValue::as_str);
            if kind != "tool" || call_id.is_none_or(str::is_empty) {
                return Err(rule_error(
                    ErrorCode::MessageShape,
                    type_name,
                    seq,
                    format!(
                        "message must have tool source (kind \"tool\" + callId; got kind \"{kind}\", callId {})",
                        describe(source.get("callId"))
                    ),
                ));
            }
            let source_call_id = call_id.unwrap_or("");
            match message.get("toolCallId").and_then(JsonValue::as_str) {
                Some(tool_call_id) if tool_call_id == source_call_id => {}
                _ => {
                    return Err(rule_error(
                        ErrorCode::MessageShape,
                        type_name,
                        seq,
                        format!(
                            "message has mismatched tool call ids (toolCallId {}, source.callId \"{source_call_id}\")",
                            describe(message.get("toolCallId"))
                        ),
                    ));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// system 消息的 `source.sections` 归属校验（TS `assertSystemSectionMetadata`）。
fn validate_system_sections(
    source: &serde_json::Map<String, JsonValue>,
    content: &[JsonValue],
    type_name: &str,
    seq: u64,
) -> Result<(), DshError> {
    let invalid = |detail: &str| {
        rule_error(
            ErrorCode::MessageShape,
            type_name,
            seq,
            format!("has invalid system section attribution ({detail})"),
        )
    };
    for marker in ["complete", "reset"] {
        if let Some(value) = source.get(marker) {
            if *value != JsonValue::Bool(true) {
                return Err(invalid(&format!(
                    "system prompt marker \"{marker}\" must be true when present, got {value}"
                )));
            }
        }
    }
    let Some(sections_value) = source.get("sections") else {
        if source.contains_key("reset") {
            return Err(invalid("reset requires system section attribution"));
        }
        return Ok(());
    };
    let Some(sections) = sections_value.as_array() else {
        return Err(invalid("sections must be an array"));
    };
    let all_text = content.iter().all(|block| {
        block.as_object().is_some_and(|block| {
            block.get("type").and_then(JsonValue::as_str) == Some("text")
                && block.get("text").is_some_and(JsonValue::is_string)
        })
    });
    if !all_text {
        return Err(invalid(
            "section attribution requires text-only content blocks",
        ));
    }
    let mut names = BTreeSet::new();
    let mut indices = BTreeSet::new();
    for section in sections {
        let Some(section) = section.as_object() else {
            return Err(invalid("each section must be an object"));
        };
        let Some(name) = section.get("name").and_then(JsonValue::as_str) else {
            return Err(invalid("each section requires a string name"));
        };
        if name.is_empty() {
            return Err(invalid("section name must not be empty"));
        }
        let state = section.get("state").and_then(JsonValue::as_str);
        if state != Some("active") && state != Some("retired") {
            return Err(invalid(&format!(
                "section \"{name}\" state must be \"active\" or \"retired\", got {}",
                describe(section.get("state"))
            )));
        }
        let active = state == Some("active");
        if active {
            let order_ok = section
                .get("order")
                .and_then(JsonValue::as_f64)
                .is_some_and(f64::is_finite);
            if !order_ok {
                return Err(invalid(&format!(
                    "active section \"{name}\" requires a finite numeric order, got {}",
                    describe(section.get("order"))
                )));
            }
        }
        let content_index = section.get("contentIndex");
        if !active && content_index.is_some() {
            return Err(invalid(&format!(
                "retired section \"{name}\" must not carry contentIndex"
            )));
        }
        if !names.insert(name.to_string()) {
            return Err(invalid(&format!("duplicate section name \"{name}\"")));
        }
        let mut references: Vec<&JsonValue> = Vec::new();
        if active {
            match content_index {
                Some(index) => references.push(index),
                None => {
                    return Err(invalid(&format!(
                        "active section \"{name}\" requires contentIndex"
                    )));
                }
            }
        }
        if let Some(notices) = section.get("noticeIndex") {
            let Some(notices) = notices.as_array() else {
                return Err(invalid(&format!(
                    "section \"{name}\" noticeIndex must be an array"
                )));
            };
            references.extend(notices.iter());
        }
        for reference in references {
            let Some(index) = safe_u64(reference) else {
                return Err(invalid(&format!(
                    "section \"{name}\" references a non-integer content index {reference}"
                )));
            };
            if index as usize >= content.len() {
                return Err(invalid(&format!(
                    "section \"{name}\" content index {index} is out of range (content length {})",
                    content.len()
                )));
            }
            if !indices.insert(index) {
                return Err(invalid(&format!(
                    "content index {index} is attributed more than once"
                )));
            }
        }
    }
    Ok(())
}

/// 解析 `surfaceOp` 的 JSON 形状（`"append"` 或 `{"op":"replace","startSeq":n,"endSeq":m}`，键恰好三个）。
pub(crate) fn parse_surface_op(value: &JsonValue) -> Option<SurfaceOp> {
    match value {
        JsonValue::String(raw) if raw == "append" => Some(SurfaceOp::Append),
        JsonValue::Object(object) => {
            if object.len() != 3 {
                return None;
            }
            if object.get("op").and_then(JsonValue::as_str) != Some("replace") {
                return None;
            }
            let start = safe_u64(object.get("startSeq")?)?;
            let end = safe_u64(object.get("endSeq")?)?;
            Some(SurfaceOp::Replace {
                start: SessionSeq::new(start),
                end: SessionSeq::new(end),
            })
        }
        _ => None,
    }
}

/// 表面元数据规则（§5.5 / §6.7 `session.surface_metadata`）：表面类型必带 `surfaceOp`、
/// 非表面类型不得带表面元数据、`surfaceOp` 形状、replace 的两端必须更早、`sourceEventSeqs` 的形状与
/// 「引用更早事件 / 非空 / 无重复 / `assistant/message` 禁止」。
///
/// 未知但带 `ignorable` 的记录上的表面元数据按 TS 口径原样忽略（返回 `None`，不进表面）。
pub(crate) fn validate_surface_metadata_raw(
    type_name: &str,
    seq: u64,
    ignorable: bool,
    surface_op: Option<&JsonValue>,
    source_seqs: Option<&JsonValue>,
) -> Result<Option<SurfaceMeta>, DshError> {
    if !is_surface_event_type(type_name) {
        if !is_known_event_type(type_name) && ignorable {
            return Ok(None);
        }
        if let Some(op) = surface_op {
            return Err(rule_error(
                ErrorCode::SurfaceMetadata,
                type_name,
                seq,
                format!("is not surface-eligible and cannot carry surfaceOp (got {op})"),
            ));
        }
        if let Some(sources) = source_seqs {
            return Err(rule_error(
                ErrorCode::SurfaceMetadata,
                type_name,
                seq,
                format!("is not surface-eligible and cannot carry sourceEventSeqs (got {sources})"),
            ));
        }
        return Ok(None);
    }
    let Some(op_raw) = surface_op else {
        return Err(rule_error(
            ErrorCode::SurfaceMetadata,
            type_name,
            seq,
            "is surface-eligible and requires a surfaceOp marker",
        ));
    };
    let Some(op) = parse_surface_op(op_raw) else {
        return Err(rule_error(
            ErrorCode::SurfaceMetadata,
            type_name,
            seq,
            format!(
                "carries an invalid surfaceOp (expected \"append\" or {{\"op\":\"replace\",\"startSeq\":n,\"endSeq\":m}}, got {op_raw})"
            ),
        ));
    };
    if let SurfaceOp::Replace { start, end } = op {
        if start.get() >= seq || end.get() >= seq {
            return Err(rule_error(
                ErrorCode::SurfaceMetadata,
                type_name,
                seq,
                format!(
                    "surface replace startSeq {start} / endSeq {end} must reference earlier events (< seq {seq})"
                ),
            ));
        }
    }
    if type_name == "assistant/message" && source_seqs.is_some() {
        return Err(rule_error(
            ErrorCode::SurfaceMetadata,
            type_name,
            seq,
            "assistant/message embeds its source stream and cannot carry sourceEventSeqs",
        ));
    }
    let mut sources = Vec::new();
    if let Some(raw) = source_seqs {
        let Some(array) = raw.as_array() else {
            return Err(rule_error(
                ErrorCode::SurfaceMetadata,
                type_name,
                seq,
                format!("sourceEventSeqs must be an array when present, got {raw}"),
            ));
        };
        if array.is_empty() {
            return Err(rule_error(
                ErrorCode::SurfaceMetadata,
                type_name,
                seq,
                "sourceEventSeqs must not be empty",
            ));
        }
        let mut seen = BTreeSet::new();
        for item in array {
            let Some(value) = safe_u64(item) else {
                return Err(rule_error(
                    ErrorCode::SurfaceMetadata,
                    type_name,
                    seq,
                    format!(
                        "sourceEventSeqs must densely contain non-negative safe integers, got {item}"
                    ),
                ));
            };
            if !seen.insert(value) {
                return Err(rule_error(
                    ErrorCode::SurfaceMetadata,
                    type_name,
                    seq,
                    format!("sourceEventSeqs must not contain duplicates (repeated {value})"),
                ));
            }
            if value >= seq {
                return Err(rule_error(
                    ErrorCode::SurfaceMetadata,
                    type_name,
                    seq,
                    format!(
                        "sourceEventSeqs must reference earlier events: {value} >= current seq {seq}"
                    ),
                ));
            }
            sources.push(SessionSeq::new(value));
        }
    }
    Ok(Some(SurfaceMeta {
        op,
        source_event_seqs: sources,
    }))
}

/// 对一条已构造的事件校验表面元数据（§5.5）；返回它的表面操作（非表面类型 / 未知 ignorable 为 `None`）。
pub fn validate_surface_metadata(event: &SessionEvent) -> Result<Option<SurfaceOp>, DshError> {
    let (op_raw, sources_raw) = match &event.surface {
        None => (None, None),
        Some(meta) => {
            let (op, sources) = meta.to_raw();
            (Some(op), sources)
        }
    };
    validate_surface_metadata_raw(
        event.type_name(),
        event.seq.get(),
        event.ignorable,
        op_raw.as_ref(),
        sources_raw.as_ref(),
    )
    .map(|meta| meta.map(|meta| meta.op))
}

/// 对一条已构造的事件校验条内数据规则（§6.7，不含消息形状）。
pub fn validate_session_event_data(event: &SessionEvent) -> Result<(), DshError> {
    validate_event_data_json(event.type_name(), event.seq.get(), &event.data_json())
}

/// 对一条已构造的事件校验消息形状（§6.7 `session.message_shape`）。
pub fn assert_message_event_shape(event: &SessionEvent) -> Result<(), DshError> {
    check_message_shape_json(event.type_name(), event.seq.get(), &event.data_json())
}

/// 一条事件的**全部条内校验**（表面元数据 + 数据规则 + 消息形状）；不依赖更早事件或表面状态。
pub fn validate_event_local(event: &SessionEvent) -> Result<(), DshError> {
    validate_surface_metadata(event)?;
    validate_session_event_data(event)?;
    assert_message_event_shape(event)?;
    Ok(())
}

/// 源事件引用覆盖（§5.5 / §6.7 `session.surface_replace`）：`sourceEventSeqs` 必须包含 `shadowed` 里的
/// 每一个被遮蔽节点；`assistant/message` 不得携带源引用。
pub fn assert_source_event_references(
    event: &SessionEvent,
    shadowed: &[SessionSeq],
) -> Result<(), DshError> {
    let type_name = event.type_name();
    let seq = event.seq.get();
    let sources: BTreeSet<u64> = event
        .surface
        .as_ref()
        .map(|meta| {
            meta.source_event_seqs
                .iter()
                .map(|item| item.get())
                .collect()
        })
        .unwrap_or_default();
    if type_name == "assistant/message" && !sources.is_empty() {
        return Err(rule_error(
            ErrorCode::SurfaceMetadata,
            type_name,
            seq,
            "assistant/message embeds its source stream and cannot carry sourceEventSeqs",
        ));
    }
    let missing: Vec<u64> = shadowed
        .iter()
        .map(|item| item.get())
        .filter(|item| !sources.contains(item))
        .collect();
    if !missing.is_empty() {
        let missing_list = missing
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(rule_error(
            ErrorCode::SurfaceReplace,
            type_name,
            seq,
            format!(
                "surface replace: sourceEventSeqs must include every shadowed surface node; missing {missing_list}"
            ),
        ));
    }
    Ok(())
}

/// developer 的 `headerSeq` 解析（§6.7 `session.developer_header`）：`headerSeq` 必须指向**更早**的
/// `request/header`，且每个 `tool-addition` 在那个 header 的 `tools` 里**恰好**命中一个完整定义
/// （`description` 是字符串、`parameters` 是对象）；被引用的定义带 `deferLoading` 时必须为 `true`。
///
/// `log` 是**更早事件的日志**（按 `seq` 从 0 起连续；调用方传前缀切片或整份日志均可）。
pub fn assert_developer_header(event: &SessionEvent, log: &[SessionEvent]) -> Result<(), DshError> {
    if event.type_name() != "developer/message" {
        return Ok(());
    }
    validate_session_event_data(event)?;
    let EventPayload::Core(CoreEvent::DeveloperMessage(payload)) = &event.payload else {
        return Ok(());
    };
    let Some(header_seq) = payload.header_seq else {
        return Ok(());
    };
    let seq = event.seq.get();
    let header_seq_value = header_seq.get();
    let developer_error = |detail: String| {
        DshError::new(
            ErrorCode::DeveloperHeader,
            format!("developer/message at seq {seq}: {detail}"),
        )
    };
    if header_seq_value >= seq {
        return Err(developer_error(format!(
            "headerSeq {header_seq_value} must reference an earlier request/header (current seq {seq})"
        )));
    }
    let header_event = usize::try_from(header_seq_value)
        .ok()
        .and_then(|index| log.get(index));
    let header = match header_event {
        Some(earlier) if earlier.seq == header_seq => match &earlier.payload {
            EventPayload::Core(CoreEvent::RequestHeader(header)) => Some(header),
            _ => None,
        },
        _ => None,
    };
    let Some(header) = header else {
        let got = header_event.map_or("no event".to_string(), |earlier| {
            format!("\"{}\" at seq {}", earlier.type_name(), earlier.seq)
        });
        return Err(developer_error(format!(
            "headerSeq {header_seq_value} must reference an earlier request/header (got {got})"
        )));
    };
    let tools: &[ToolSchema] = header.header.tools.as_deref().unwrap_or(&[]);
    for block in &payload.message.content {
        let ContentBlock::ToolAddition(block) = block else {
            continue;
        };
        let tool_name = &block.tool_name;
        let matches: Vec<&ToolSchema> = tools
            .iter()
            .filter(|tool| tool.name == *tool_name)
            .collect();
        if matches.len() != 1 {
            return Err(developer_error(format!(
                "tool-addition \"{tool_name}\" must name exactly one tool in headerSeq {header_seq_value} (found {})",
                matches.len()
            )));
        }
        let definition = matches[0];
        let parameters_ok = definition
            .parameters
            .as_ref()
            .is_some_and(JsonValue::is_object);
        if definition.description.is_none() || !parameters_ok {
            return Err(developer_error(format!(
                "tool-addition \"{tool_name}\" requires a complete tool definition (description string + parameters object) in headerSeq {header_seq_value}"
            )));
        }
        if definition.defer_loading == Some(false) {
            return Err(developer_error(format!(
                "referenced tool \"{tool_name}\" deferLoading must be true when present (headerSeq {header_seq_value}, got false)"
            )));
        }
    }
    Ok(())
}
