//! `sandbox/mode` 的写入面与 `sandboxMode` 投影（方案 v1.0 §5.4 / §6.7 + v1.2 修订页 §2 / §3；账本 P107-B57 / B58）。
//!
//! | 面 | 语义 |
//! |---|---|
//! | 事件 `sandbox/mode`（**log-only，非表面**） | 载荷 `{ "mode": "<3 值之一>" }`（委托时可带 `"source": "delegation"`）；按 [`EventPayload::Opaque`] 写、`surface: None` |
//! | 写入口 [`set_sandbox_mode`] / [`set_delegated_sandbox_mode`] | 一次调用**恰写一条**：委托 [`Session::append`]（`session_store/session.rs`）；本模块**不动 `session` 模块**（事件名与载荷是 Opaque 透传） |
//! | 投影 `sandboxMode`（[`sandbox_mode_projection`]） | 键 `sandboxMode` / `state_version: 1` / `init` 返回 `None`（= 上游的 `null`）/ `apply` 只认 `sandbox/mode`（取载荷 `mode` 转 [`SandboxMode`]，否则原样返回） |
//! | 读法 | 由 `sandbox_policy::SandboxPolicyService::override_of` 读 `state_of`：`None` ⇒ 无覆盖（**不套部署默认**，默认在 `resolve` 里兜） |
//!
//! **状态类型 = `Option<SandboxMode>`**（v1.2 修订页 §2 / §3：`ProjectionDefinition` 只有泛型 `S`，**没有**
//! `state_schema` 槽位）。键名 `sandboxMode` / `stateVersion 1` / init null / fold 语义与上游不动。
//!
//! **载荷读回校验**（方案 §4.4 ⑨）：`apply` 遇到 `sandbox/mode` 时校验键集与取值（只许 `mode` 与可选的
//! `source`；`mode` 必是闭集三值、`source` 是 `"delegation"`），非法 ⇒ `DshError(EventEnvelope)`
//! （与 P1-01 的载荷校验同口径）。

use std::rc::Rc;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{DshError, ErrorCode};
use crate::sandbox::SandboxMode;
use crate::session::{EventInput, EventPayload, SessionEvent, SessionHeader, SessionLogOffset};
use crate::session_projection::ProjectionDefinition;
use crate::session_store::Session;

/// 事件名（落盘形状的 `type`；66 个已知事件之一）。
pub const SANDBOX_MODE_EVENT: &str = "sandbox/mode";

/// 投影键（方案 §5.4；本模块只注册这一次 —— I10）。
pub const SANDBOX_MODE_KEY: &str = "sandboxMode";

/// 投影的持久化形态版本（方案 §5.4：`stateVersion 1`）。
pub const SANDBOX_MODE_STATE_VERSION: u64 = 1;

/// 委托来源的拼写：载荷里 `source` 的唯一可取值（方案 §5.4）。
pub const DELEGATION_SOURCE: &str = "delegation";

/// 写一条 `sandbox/mode`（`{ "mode": "<3 值之一>" }`）：一次调用**恰写一条**，`surface` 恒 `None`。
///
/// 这是 `sandbox/mode` 的正式写入口（方案 §5.4 / §6.7）：委托 [`Session::append`]，被拒时事件的任何状态
/// 都不落地（append 的既有语义）。
///
/// # Errors
///
/// [`Session::append`] 的全部拒绝面（生命周期码 `session.not_live` / 写入边界闸 / 表面守卫）。
pub fn set_sandbox_mode(
    session: &Session,
    mode: SandboxMode,
) -> Result<Rc<SessionEvent>, DshError> {
    write_mode(session, mode, false)
}

/// 同 [`set_sandbox_mode`]，但载荷带 `"source": "delegation"`（委托路径写的模式变更）。
///
/// # Errors
///
/// 同 [`set_sandbox_mode`]。
pub fn set_delegated_sandbox_mode(
    session: &Session,
    mode: SandboxMode,
) -> Result<Rc<SessionEvent>, DshError> {
    write_mode(session, mode, true)
}

/// 两个写入口共用的一份拼装（`surface: None`、`EventPayload::Opaque`）与那一次 `append`。
fn write_mode(
    session: &Session,
    mode: SandboxMode,
    delegated: bool,
) -> Result<Rc<SessionEvent>, DshError> {
    let mut payload = JsonMap::new();
    payload.insert(
        "mode".to_string(),
        JsonValue::String(mode.as_str().to_string()),
    );
    if delegated {
        payload.insert(
            "source".to_string(),
            JsonValue::String(DELEGATION_SOURCE.to_string()),
        );
    }
    let input = EventInput::new(
        EventPayload::Opaque {
            type_name: SANDBOX_MODE_EVENT.to_string(),
            data: JsonValue::Object(payload),
        },
        None,
    )?;
    session.append(input)
}

/// `sandboxMode` 的投影定义（方案 §5.4 + v1.2 修订页 §2 / §3）：键 `sandboxMode` / `stateVersion 1`。
///
/// 状态类型 = `Option<SandboxMode>`：`init` 返回 `None`（= 上游的 `null`，即「没有覆盖」），`apply` 只认
/// `sandbox/mode`（见 `apply_sandbox_mode_event`），其余事件原样返回。**没有 schema 槽位**（v1.2：
/// `ProjectionDefinition` 只有泛型 `S`）；`wire` 留 `None`（只保形不消费）。
pub fn sandbox_mode_projection() -> ProjectionDefinition<Option<SandboxMode>> {
    ProjectionDefinition::new(
        SANDBOX_MODE_KEY,
        |_header: &SessionHeader, _offset: SessionLogOffset| None,
        |state: &Option<SandboxMode>, event: &SessionEvent| apply_sandbox_mode_event(*state, event),
    )
    .with_state_version(SANDBOX_MODE_STATE_VERSION)
}

/// `sandboxMode` 的 fold 一步：`sandbox/mode` ⇒ 载荷里的 `mode`；其余事件 ⇒ 原样返回。
///
/// # Errors
///
/// `session.event_envelope`：`sandbox/mode` 的载荷不是 `{ "mode": <3 值之一>, "source"?: "delegation" }`
/// 的形状（方案 §4.4 ⑨：读回时校验键集与取值）。
pub(crate) fn apply_sandbox_mode_event(
    state: Option<SandboxMode>,
    event: &SessionEvent,
) -> Result<Option<SandboxMode>, DshError> {
    if event.type_name() != SANDBOX_MODE_EVENT {
        return Ok(state);
    }
    let data = event.data_json();
    let mode = parse_sandbox_mode_payload(&data, event.seq.get())?;
    Ok(Some(mode))
}

/// `sandbox/mode` 的载荷校验（键集 + 取值）：`{ "mode": <3 值之一>, "source"?: "delegation" }`。
fn parse_sandbox_mode_payload(data: &JsonValue, index: u64) -> Result<SandboxMode, DshError> {
    let Some(object) = data.as_object() else {
        return Err(payload_error(
            index,
            format!("the payload must be an object, got {data}"),
        ));
    };
    for key in object.keys() {
        if !matches!(key.as_str(), "mode" | "source") {
            return Err(payload_error(
                index,
                format!(
                    "unexpected payload key \"{key}\" (only \"mode\" and an optional \"source\" are allowed)"
                ),
            ));
        }
    }
    match object.get("source") {
        None => {}
        Some(JsonValue::String(source)) if source == DELEGATION_SOURCE => {}
        Some(other) => {
            return Err(payload_error(
                index,
                format!("\"source\" must be \"{DELEGATION_SOURCE}\", got {other}"),
            ))
        }
    }
    let Some(mode) = object
        .get("mode")
        .and_then(JsonValue::as_str)
        .and_then(SandboxMode::parse)
    else {
        return Err(payload_error(
            index,
            format!(
                "\"mode\" must be one of \"read-only\", \"workspace-write\" or \"danger-full-access\", got {}",
                object.get("mode").map_or_else(|| "missing".to_string(), JsonValue::to_string)
            ),
        ));
    };
    Ok(mode)
}

/// 载荷校验失败的错（与 P1-01 的信封错同口径：`event "<type>" at index <seq>: <detail>`）。
fn payload_error(index: u64, detail: String) -> DshError {
    DshError::new(
        ErrorCode::EventEnvelope,
        format!("event \"{SANDBOX_MODE_EVENT}\" at index {index}: {detail}"),
    )
}
