//! 请求头重建与比较（附录 C.3）、请求序列边界（附录 C.4）与两个状态定义（§5.7）。
//!
//! - `requestHeader`：遇 `request/header` → 该 header 的**规范化**快照（`canonical`）；其它事件原样；
//! - `requestContext`：遇 `request/context` → 该事件数据的拷贝；其它事件原样；
//! - [`request_series`]：把日志切成系列（首个 header + 之后每个 `reason = series` 或 `startsSeries` 的 header）。
//!
//! 比较口径照抄 TS：`config` 按 6 个字段（`CallConfig::equals`）、`adapterDefaults` 两个标记逐项、
//! `tools` 逐项 JSON 文本相等且顺序敏感（`EpochHeader::equals`，D-P1-01-12）。

use std::rc::Rc;

use crate::error::DshError;
use crate::session::event::{CoreEvent, EventPayload, RequestContextEvent, RequestHeaderReason};
use crate::session::{SessionEvent, SessionHeader, SessionLogOffset, SessionSeq};
use crate::session_data::SessionStateDefinition;
use crate::values::EpochHeader;

/// `requestHeader` 状态键（`Session::request_header()` 读它）。
pub const REQUEST_HEADER_STATE_KEY: &str = "requestHeader";

/// `requestContext` 状态键（`Session::request_context()` 读它）。
pub const REQUEST_CONTEXT_STATE_KEY: &str = "requestContext";

/// `requestHeader` 的状态类型：最新 `request/header` 的规范化快照，首个之前是 `None`。
pub type RequestHeaderState = Option<Rc<EpochHeader>>;

/// `requestContext` 的状态类型：最新 `request/context` 的数据拷贝，首个之前是 `None`。
pub type RequestContextState = Option<Rc<RequestContextEvent>>;

/// 规范化请求头（附录 C.3）：`adapterDefaults` 只保留为 `true` 的字段、`tools` 为空就整字段省略、
/// 只留 `{ config, adapterDefaults?, tools? }`。
pub fn canonical_header(header: &EpochHeader) -> EpochHeader {
    header.canonical()
}

/// 规范化请求头的字段级比较（附录 C.3 / D-P1-01-12）。
pub fn header_equals(left: &EpochHeader, right: &EpochHeader) -> bool {
    left.equals(right)
}

/// `requestHeader` 状态定义（§5.7）：遇 `request/header` → 规范化快照；其它事件原样。
pub fn request_header_state_definition() -> SessionStateDefinition<RequestHeaderState> {
    SessionStateDefinition::new(
        REQUEST_HEADER_STATE_KEY,
        |_header: &SessionHeader, _inherited: SessionLogOffset| None,
        |state: &RequestHeaderState,
         event: &SessionEvent|
         -> Result<RequestHeaderState, DshError> {
            match &event.payload {
                EventPayload::Core(CoreEvent::RequestHeader(payload)) => {
                    Ok(Some(Rc::new(payload.header.canonical())))
                }
                _ => Ok(state.clone()),
            }
        },
    )
}

/// `requestContext` 状态定义（§5.7）：遇 `request/context` → 数据拷贝；其它事件原样。
pub fn request_context_state_definition() -> SessionStateDefinition<RequestContextState> {
    SessionStateDefinition::new(
        REQUEST_CONTEXT_STATE_KEY,
        |_header: &SessionHeader, _inherited: SessionLogOffset| None,
        |state: &RequestContextState,
         event: &SessionEvent|
         -> Result<RequestContextState, DshError> {
            match &event.payload {
                EventPayload::Core(CoreEvent::RequestContext(payload)) => {
                    Ok(Some(Rc::new(payload.clone())))
                }
                _ => Ok(state.clone()),
            }
        },
    )
}

/// 一个请求系列（附录 C.4）：起点 seq、规范化 header、开启它的原因。
#[derive(Debug, Clone, PartialEq)]
pub struct RequestSeries {
    /// 系列起点（开启本系列的那条 `request/header` 的 seq）。
    pub start_seq: SessionSeq,
    /// 该 header 的规范化快照。
    pub header: Rc<EpochHeader>,
    /// 追加原因（四值之一）。
    pub reason: RequestHeaderReason,
}

/// 请求序列边界（附录 C.4）：系列起点 = 第一个 `request/header` + 之后每个
/// `reason == "series"` 或 `startsSeries == true` 的 `request/header`；每个系列输出
/// `{ start_seq, header(规范化), reason }`。同一系列内的步骤、重试与后续普通轮次共享最新快照。
pub fn request_series(events: &[Rc<SessionEvent>]) -> Vec<RequestSeries> {
    let mut series: Vec<RequestSeries> = Vec::new();
    for event in events {
        let EventPayload::Core(CoreEvent::RequestHeader(payload)) = &event.payload else {
            continue;
        };
        let starts = series.is_empty()
            || payload.reason == RequestHeaderReason::Series
            || payload.starts_series == Some(true);
        if starts {
            series.push(RequestSeries {
                start_seq: event.seq,
                header: Rc::new(payload.header.canonical()),
                reason: payload.reason,
            });
        }
    }
    series
}
