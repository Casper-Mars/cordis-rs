//! 会话存储层（方案 §6.2 / §6.3 / §6.5 / §6.8 / §7 / §10.4；对应 TS `@deepseek-ai/dsh-session-store`）。
//!
//! - [`session`]：`Session`（append / 批 append / 派生 / 请求头·上下文·工具历史 / 表面视图）；
//! - [`surface`]：增量表面折叠（计划 → 提交两步）与 `SurfaceView`；
//! - [`request_header`]：`requestHeader` / `requestContext` 状态定义、规范化与请求序列边界；
//! - [`tool_history`]：`toolHistory` 状态定义与工具历史折叠；
//! - [`lifecycle`]：`SessionsService`（`ctx.sessions`）与生命周期 + `SessionsPlugin`；
//! - [`dispatch`]：四个 `session/*` 事件的监听表、作用域准入与四个订阅入口；
//! - [`projection`]：消息投影注册表（零个内置定义，D-P1-01-06）。
//!
//! 四个 `session/*` 事件由本模块自持分派（D-P1-01-02），**不注册到内核事件总线**；fiber 卸载靠
//! `ctx.effect` 自动摘监听，泄漏由 [`SessionsService::diagnostics`] 的四个计数兜（§10.4）。

pub mod dispatch;
pub mod lifecycle;
pub mod projection;
pub mod request_header;
pub mod session;
pub mod surface;
pub mod tool_history;

pub use dispatch::{on_session_created, on_session_disposed, on_session_event, on_session_flush};
pub use lifecycle::{
    Entered, SessionDiagnostics, SessionsDiagnostics, SessionsPlugin, SessionsService, SESSIONS,
};
pub use request_header::{
    canonical_header, header_equals, request_context_state_definition,
    request_header_state_definition, request_series, RequestContextState, RequestHeaderState,
    RequestSeries, REQUEST_CONTEXT_STATE_KEY, REQUEST_HEADER_STATE_KEY,
};
pub use session::Session;
pub use surface::{SurfaceView, SystemSurfaceNode};
pub use tool_history::{
    advance_tool_history, snapshot_tool_history, tool_history_state_definition, ToolHistory,
    ToolHistoryFold, ToolHistoryState, ToolHistoryUpdate, TOOL_HISTORY_STATE_KEY,
};
