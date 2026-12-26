//! `create` / `open` 的选项结构（方案 §6.2）：**取消与 fork 的字段一开始就带上，不留第二个入口**。
//!
//! 两个结构都是加性的（`Default` 可用、字段全公开）：后来的卡要加东西只能加字段、不改签名。

use std::rc::Rc;

use crate::cancel::CancelToken;
use crate::session::{SessionEvent, SessionId, SessionLogOffset};

/// `open` 的选项（§6.2）：目前只有取消令牌。
#[derive(Debug, Clone, Default)]
pub struct SessionPersistenceOpenOptions {
    /// 取消令牌：已触发 → 不碰存储，回 `session.cancelled`。
    pub cancel: Option<CancelToken>,
}

/// `create` 的选项（§6.2）：取消 + 继承计数（`isSeeded` 时必填）+ fork 的父来源。
#[derive(Debug, Clone, Default)]
pub struct SessionPersistenceCreateOptions {
    /// 取消令牌：已触发 → 不碰存储，回 `session.cancelled`。
    pub cancel: Option<CancelToken>,
    /// 继承前缀长度（`header.is_seeded == true` 时必填；缺省说明会话没有继承前缀）。
    pub inherited_event_count: Option<SessionLogOffset>,
    /// fork 的父来源（§7.6：父会话 id + 切点 seq + 续写的前缀事件）。
    pub parent_source: Option<ParentSource>,
}

/// fork 的父来源（§6.2 / §7.6）：子会话从父会话的 `end_seq` 切点继承 `continuation`。
#[derive(Debug, Clone, PartialEq)]
pub struct ParentSource {
    /// 父会话 id。
    pub session_id: SessionId,
    /// 父会话的切点（`session/end-seed` 的 seq 之后那一条的下标）。
    pub end_seq: SessionLogOffset,
    /// 续写进子会话的前缀事件（必须是连续的一段，首批从子会话的下一个 seq 起）。
    pub continuation: Vec<Rc<SessionEvent>>,
}
