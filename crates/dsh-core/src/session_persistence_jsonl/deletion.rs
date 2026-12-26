//! 删除预约（方案 §5.9 / §7.8 / AC8）：`reserveDeletion` 的产物。
//!
//! 基线 `session-persistence-jsonl/src/deletion.ts`（`JsonlSessionDeletionReservation`）：`delete()` 先把
//! 会话目录**改名到一边**（`<dir>~deleting-<token>`），一步之内让所有查找都看不见它，然后释放进程内
//! claim 与文件锁、再递归删那堆残渣；`release()` 只释放（**幂等**，`delete` 之后再调是**空操作**）。
//!
//! 崩溃在改名之后只留下残渣，**下一次列目录会把它清掉**（[`super::backend`] 的 `list` 认出
//! [`is_deletion_residue`] 之后直接递归删）。残渣名带 `~deleting-` 这个中缀：
//! `encodeSegment` 的 `~` 后面必跟四位大写十六进制数字，所以任何被编码的会话 id 都不含它
//! （残渣目录因此与真的会话目录不会混淆）。
//!
//! 与 TS 的差异（§5.11）：`randomBytes(6)` → 后端给的计数器 + 纳秒档时间戳（本 crate 不引随机数
//! crate；同一个会话目录只会产生一个残渣 —— 改名成功后原目录已不在，锁也在我们手里）。

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_core::LocalBoxFuture;

use crate::error::{DshError, ErrorCode};
use crate::session::SessionId;
use crate::session_persistence::SessionDeletionReservation;

use super::lease::SessionWriteLease;
use super::JsonlFileStore;

/// 已改名、待递归删的会话目录名里的中缀（TS 的 `DELETION_RESIDUE_INFIX`）。
pub const DELETION_RESIDUE_INFIX: &str = "~deleting-";

/// 一个目录项名是不是删除残渣（而不是会话目录）。
pub fn is_deletion_residue(name: &str) -> bool {
    name.contains(DELETION_RESIDUE_INFIX)
}

/// 预约结束时要回去更新的后端记账（进程内 claim / 文件锁 / 残渣上报）。
///
/// 由 [`super::backend`] 的记账对象实现；本模块不认识后端别的部分。
pub trait JsonlDeletionOwner {
    /// 放掉进程内写 claim 与文件锁（`lease` 为 `None` 表示这份预约没有目录 / 没有锁）。
    fn end_reservation(&self, id: &SessionId, lease: Option<SessionWriteLease>);
    /// 上报一块删不掉的残渣（已经在所有查找里消失；下一次列目录 / 收尾再删）。
    fn report_residue(&self, path: &Path, error: &DshError);
    /// 残渣名的唯一后缀（同一后端内单调；本 crate 不引随机数 crate）。
    fn next_residue_token(&self) -> String;
}

/// 预约的状态机：`held` → `released` / `deleted`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReservationState {
    /// 还拿着 claim + 锁。
    Held,
    /// `release()` 过（只释放，没动目录）。
    Released,
    /// `delete()` 过（目录已改名走）。
    Deleted,
}

impl ReservationState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Held => "held",
            Self::Released => "released",
            Self::Deleted => "deleted",
        }
    }
}

/// 一份删除预约（§5.9 `SessionDeletionReservation`）。
pub struct JsonlDeletionReservation {
    owner: Rc<dyn JsonlDeletionOwner>,
    store: Rc<dyn JsonlFileStore>,
    id: SessionId,
    /// 会话目录（会话从未落盘时为 `None`：只拿着 claim，没有目录可动）。
    dir: Option<PathBuf>,
    lease: RefCell<Option<SessionWriteLease>>,
    state: Cell<ReservationState>,
}

impl std::fmt::Debug for JsonlDeletionReservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsonlDeletionReservation")
            .field("id", &self.id)
            .field("dir", &self.dir)
            .field("state", &self.state.get().as_str())
            .field("lease_held", &self.lease.borrow().is_some())
            .finish()
    }
}

/// 预约已经结束（`delete` / `release`）之后再 `delete`：按上游同样拒绝（TS 抛 plain Error）。
///
/// 码用 `session.persistence_closed`（§6.6 的码表里唯一「对已结束的对象再操作」的码）；文案点名 id 与
/// 当前状态，并说清 `release` 才是幂等的那个。
fn reservation_ended(id: &SessionId, state: ReservationState) -> DshError {
    DshError::new(
        ErrorCode::PersistenceClosed,
        format!(
            "session \"{id}\": the deletion reservation already ended (state: {}); delete is allowed once per reservation (release is idempotent and a no-op after delete)",
            state.as_str()
        ),
    )
}

impl JsonlDeletionReservation {
    /// 造一份预约（只有后端会调；`lease` 是 `reserve_deletion` 已经拿到的文件锁）。
    pub(crate) fn new(
        owner: Rc<dyn JsonlDeletionOwner>,
        store: Rc<dyn JsonlFileStore>,
        id: SessionId,
        dir: Option<PathBuf>,
        lease: Option<SessionWriteLease>,
    ) -> Self {
        Self {
            owner,
            store,
            id,
            dir,
            lease: RefCell::new(lease),
            state: Cell::new(ReservationState::Held),
        }
    }

    /// 当前状态名（`"held"` / `"released"` / `"deleted"`；诊断 / 断言用）。
    pub fn state_name(&self) -> &'static str {
        self.state.get().as_str()
    }

    /// 这份预约是否还拿着文件锁（诊断 / 断言用）。
    pub fn lease_held(&self) -> bool {
        self.lease
            .borrow()
            .as_ref()
            .is_some_and(SessionWriteLease::is_held)
    }

    /// 释放进程内 claim 与文件锁（幂等；`delete` 之后再调是空操作）。
    fn end(&self) {
        let lease = self.lease.borrow_mut().take();
        self.owner.end_reservation(&self.id, lease);
    }
}

impl SessionDeletionReservation for JsonlDeletionReservation {
    fn delete(&self) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let outcome = self.run_delete();
        Box::pin(async move { outcome })
    }

    fn release(&self) -> LocalBoxFuture<'static, Result<(), DshError>> {
        if self.state.get() == ReservationState::Held {
            self.state.set(ReservationState::Released);
            self.end();
        }
        Box::pin(async { Ok(()) })
    }
}

impl JsonlDeletionReservation {
    /// `delete()` 的本体（同步做完：单线程 crate，没有交错）。
    fn run_delete(&self) -> Result<(), DshError> {
        let state = self.state.get();
        if state != ReservationState::Held {
            return Err(reservation_ended(&self.id, state));
        }
        let Some(dir) = self.dir.clone() else {
            // 从未落盘的会话：只有进程内 claim，没有目录可动。
            self.state.set(ReservationState::Deleted);
            self.end();
            return Ok(());
        };
        let mut residue = dir.clone().into_os_string();
        residue.push(DELETION_RESIDUE_INFIX);
        residue.push(self.owner.next_residue_token());
        let residue = PathBuf::from(residue);
        // 改名失败：会话原样留着、预约仍 held（调用方自己 release）；错误原样上抛。
        self.store.rename(&dir, &residue)?;
        self.state.set(ReservationState::Deleted);
        // 改名之后的顺序照 TS：先放 claim 与锁（锁要盖到改名之后），再删残渣。
        self.end();
        if let Err(error) = self.store.remove_dir_all(&residue) {
            // 会话已经在所有查找里消失；残渣留给下一次列目录 / 收尾。
            self.owner.report_residue(&residue, &error);
        }
        Ok(())
    }
}
