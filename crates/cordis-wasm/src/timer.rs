//! 定时器端口（M4 方案 §7.3 的 `TimerPort`）：宿主能力注入的**唯一**时间面。
//!
//! 内核不认识时间（不变式 6）：定时器接口（`cordis:plugin/timers`）的宿主实现经这个端口排期，
//! 默认实现由宿主用 M3 的 `cordis_plugin_timer::TimerService` 给（T4 接线）。
//! 本卡只落 trait 与 [`crate::Contract`] 的注入位 —— guest 的 `after` / `every` / `cancel` 绑定在适配器那半。

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;

use cordis_core::{Context, CordisError};
use cordis_plugin_timer::{Scheduled, TimerService};

/// 定时器端口（§7.3）：`after` / `every` 各排一次，`cancel` 取消（幂等）。
///
/// 三个方法都挂在当前 `ctx` 上（同原生定时器挂在当前 fiber 的 effect 上）：`ctx` 释放时到期任务
/// 一并清理是实现的职责（宿主用 `TimerService` 实现时天然成立）。
pub trait TimerPort {
    /// 排一次定时（`delay_ms` 毫秒后调 `fire`），返回这次调度的 id。
    fn after(&self, ctx: &Context, delay_ms: u64, fire: Rc<dyn Fn()>) -> Result<u64, CordisError>;
    /// 排周期定时（每 `period_ms` 毫秒调一次 `fire`），返回这次调度的 id。
    fn every(&self, ctx: &Context, period_ms: u64, fire: Rc<dyn Fn()>) -> Result<u64, CordisError>;
    /// 取消一次调度（幂等：重复取消无副作用）。
    fn cancel(&self, job: u64);
}

/// 用 M3 的 `TimerService` 实现的默认 `TimerPort`（§6.4 的「两个宿主要给的注入物」之一）。
///
/// 宿主装上 `cordis-plugin-timer`（`TimerPlugin` + 任一 `TimerDriver`：生产用 `TokioTimerDriver`、
/// 测试用 `ManualClock`）后从 `ctx.get(&TIMER_KEY)` 拿到 `Rc<TimerService>`，交给
/// `TimerServicePort::new` 再作为 `ContractBuilder::timer` 的注入物。调度挂在适配器传进来的 `ctx`
/// 上（= 那个 guest 插件的 fiber），所以 guest 卸载时 effect 的 LIFO 清理会把还挂着的定时器一并
/// 取消（`TimerService::ledger().pending` 归零）。
///
/// **job id 由这个端口发**（`u64` 自增），与 `TimerService` 内部的槽号无关：`cancel(job)` 查自己
/// 那张表、把对应 `Scheduled` 释放掉（幂等：不在表里就什么都不做）。
pub struct TimerServicePort {
    service: Rc<TimerService>,
    jobs: RefCell<BTreeMap<u64, Scheduled>>,
    next_job: Cell<u64>,
}

impl fmt::Debug for TimerServicePort {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TimerServicePort")
            .field("pending", &self.pending())
            .field("next_job", &self.next_job.get())
            .finish()
    }
}

impl TimerServicePort {
    /// 造一个端口：`service` 是宿主已装好的 `TimerService`（`ctx.get(&TIMER_KEY)` 的那个 `Rc`）。
    pub fn new(service: Rc<TimerService>) -> Self {
        Self {
            service,
            jobs: RefCell::new(BTreeMap::new()),
            next_job: Cell::new(0),
        }
    }

    /// 还挂着（未触发、未取消、未随 fiber 释放）的调度数。
    ///
    /// 「卸载后宿主侧还挂着的定时器计数为 0」这条判据就看它（`TimerService::ledger().pending` 是同一
    /// 口径的服务侧读数）。读之前顺手清掉已经 disposed 的条目（评审 minor 3）。
    pub fn pending(&self) -> usize {
        self.prune_disposed();
        self.jobs.borrow().len()
    }

    /// 把已经 disposed 的 job 条目从表里摘掉（评审 minor 3）：单次 `after` 到点后、或者实例卸载 /
    /// 随 fiber 释放后，`Scheduled` 会变 disposed 而 `cancel` 不会被调用 —— 表项留着就是长跑宿主的
    /// 单调增长。`cancel` 自己会显式摘表，这里给「没有 cancel 的到点 / 释放」兜底。
    fn prune_disposed(&self) {
        self.jobs
            .borrow_mut()
            .retain(|_, scheduled| !scheduled.is_disposed());
    }

    fn alloc_job(&self) -> u64 {
        let job = self.next_job.get() + 1;
        self.next_job.set(job);
        job
    }
}

impl TimerPort for TimerServicePort {
    fn after(&self, ctx: &Context, delay_ms: u64, fire: Rc<dyn Fn()>) -> Result<u64, CordisError> {
        // 排新的之前顺手清掉已 disposed 的（不靠 pending() 被调过）。
        self.prune_disposed();
        let scheduled = self.service.timeout(ctx, move || fire(), delay_ms)?;
        let job = self.alloc_job();
        self.jobs.borrow_mut().insert(job, scheduled);
        Ok(job)
    }

    fn every(&self, ctx: &Context, period_ms: u64, fire: Rc<dyn Fn()>) -> Result<u64, CordisError> {
        self.prune_disposed();
        let scheduled = self
            .service
            .interval_callback(ctx, move || fire(), period_ms)?;
        let job = self.alloc_job();
        self.jobs.borrow_mut().insert(job, scheduled);
        Ok(job)
    }

    fn cancel(&self, job: u64) {
        // 幂等：不在表里（不存在 / 已取消 / 已随 fiber 释放）就什么都不做。
        let removed = self.jobs.borrow_mut().remove(&job);
        if let Some(scheduled) = removed {
            scheduled.dispose();
        }
    }
}
