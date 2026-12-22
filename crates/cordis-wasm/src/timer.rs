//! 定时器端口（M4 方案 §7.3 的 `TimerPort`）：宿主能力注入的**唯一**时间面。
//!
//! 内核不认识时间（不变式 6）：定时器接口（`cordis:plugin/timers`）的宿主实现经这个端口排期，
//! 默认实现由宿主用 M3 的 `cordis_plugin_timer::TimerService` 给（T4 接线）。
//! 本卡只落 trait 与 [`crate::Contract`] 的注入位 —— guest 的 `after` / `every` / `cancel` 绑定在适配器那半。

use std::rc::Rc;

use cordis_core::{Context, CordisError};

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
