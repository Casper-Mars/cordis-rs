//! 会话句柄（方案 §6.2 `SessionHandle`）：`create` / `open` 的产物，所有读写都过它。
//!
//! 句柄状态机（实现归 T4 / T5，拒绝面在本卡定形）：
//! - 活跃 → `close` → 关闭；关闭后除 `close` 之外任何操作 → `session.persistence_closed`；
//! - 读句柄的 `append` / `flush` → `session.data_readonly`；
//! - 同 id 第二个写方 → `session.persistence_owned`。
//!
//! 取消（§6.1）：`read` / `append` / `flush` 都在**开始前**检查 `cancel`：已取消 → 一次存储访问都不发生，
//! 回 `session.cancelled`（reason 在 context）；`close` **不可取消**（必须能收尾）。

use std::rc::Rc;

use cordis_core::LocalBoxFuture;

use crate::cancel::CancelToken;
use crate::error::DshError;
use crate::session::{SessionEvent, SessionHeader, SessionId, SessionLogOffset};
use crate::session_persistence::SessionAccess;

/// 会话上的读写句柄（方案 §6.2）。
pub trait SessionHandle {
    /// 会话身份（与 `header().id` 同一个）。
    fn id(&self) -> &SessionId;
    /// 已校验的会话头（句柄持有的那一份）。
    fn header(&self) -> &SessionHeader;
    /// 继承前缀长度（分叉 / 恢复用；无继承为 0）。
    fn inherited_event_count(&self) -> SessionLogOffset;
    /// 本句柄的访问模式（只读 / 可写）。
    fn access(&self) -> SessionAccess;
    /// 读一段合法前缀；`offset` 越界回空、`length` 给出上限；撕裂尾永远不返回。
    fn read(
        &self,
        offset: SessionLogOffset,
        length: Option<usize>,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<Vec<Rc<SessionEvent>>, DshError>>;
    /// 追加一批连续事件（首批必须是「下一个 seq」）；关闭后 / 只读句柄 → 拒；已取消 → 不碰存储。
    fn append(
        &self,
        events: Vec<Rc<SessionEvent>>,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<(), DshError>>;
    /// 持久性屏障：把已接收的写落盘并 fsync；已取消 → 不碰存储。
    fn flush(&self, cancel: Option<&CancelToken>) -> LocalBoxFuture<'static, Result<(), DshError>>;
    /// 排空 + 落盘 + 释放（幂等；**不可取消**）。
    fn close(&self) -> LocalBoxFuture<'static, Result<(), DshError>>;
}
