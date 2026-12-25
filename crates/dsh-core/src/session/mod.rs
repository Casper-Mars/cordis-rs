//! 会话的纯定义层（方案 §4.1 / §5 / §6.7 / 附录 A·B·C.1·C.2）。
//!
//! - [`vocabulary`]：66 个已知事件名、14 个核心、5 个表面、4 个 retired、`image/offload` 需要投影；
//! - [`types`]：身份与序号新类型（`SessionId` / `SessionSeq` / `SessionLogOffset` / `UnixMillis` /
//!   `MessageId` / `ToolCallId`）、会话头与继承切点；
//! - [`event`]：事件信封、14 个核心 payload 的强类型、`EventPayload` / `SurfaceIntent` / `EventInput`
//!   与 `SessionEvent::from_json` / `to_json`；
//! - [`validation`]：条内规则（`session.*` 码，消息都带事件类型与 seq）、表面元数据、源引用、
//!   developer 的 `headerSeq` 解析；
//! - [`surface`]：`fold_surface`（附录 C.2）、`derive_event_message` / `derive_messages`（附录 C.1）
//!   与消息投影缝（§6.6，零个内置定义）。
//!
//! JSON 形状按 session v4 的 camelCase 建模（D-P1-01-13）；未知字段保留（header / `CallConfig` /
//! 未知内容块 / 核心载荷的 `extra`）；可选字段的显式 `null` 规范化为省略（TS 生产者不写 null）。

pub mod event;
pub mod surface;
pub mod types;
pub mod validation;
pub mod vocabulary;

pub use event::{
    AssistantAttemptEvent, AssistantMessageEvent, CoreEvent, DeveloperMessageEvent, EventInput,
    EventPayload, LlmFailure, RequestContextEvent, RequestHeaderEvent, RequestHeaderReason,
    SessionEndSeedEvent, SessionEvent, StepEndEvent, StepStartEvent, SurfaceIntent, SurfaceMeta,
    SurfaceOp, SystemMessageEvent, ToolCallEvent, ToolResultError, ToolResultEvent,
    TurnEndCancelCause, TurnEndEvent, TurnEndReason, TurnStartEvent, ENVELOPE_KEYS,
};
pub use surface::{
    derive_event_message, derive_messages, fold_surface, MessageUpdates, ProjectionContext,
    SessionMessageProjection, SurfaceFold, SurfaceFoldReplacement,
};
pub use types::{
    build_session_header, is_inherited_seed_marker, snapshot_session_header,
    validate_inherited_cut, validate_inherited_cut_for_mode, validate_session_header,
    ConstructionMode, MessageId, SessionHeader, SessionHeaderMeta, SessionId, SessionLogOffset,
    SessionOrigin, SessionSeq, ToolCallId, UnixMillis, MAX_SAFE_INTEGER, SESSION_FORMAT_VERSION,
};
pub use validation::{
    assert_developer_header, assert_message_event_shape, assert_source_event_references,
    validate_event_local, validate_lossless_json, validate_session_event_data,
    validate_surface_metadata,
};
pub use vocabulary::{
    is_core_event_type, is_known_event_type, is_plugin_record_type, is_retired_event_type,
    is_surface_event_type, requires_message_projection, CORE_EVENT_TYPES,
    KNOWN_SESSION_EVENT_TYPES, MESSAGE_PROJECTION_EVENT_TYPES, RETIRED_EVENT_TYPES,
    SURFACE_EVENT_TYPES,
};
