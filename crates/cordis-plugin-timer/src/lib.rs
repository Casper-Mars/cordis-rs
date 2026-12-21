//! # cordis-plugin-timer
//!
//! M3 的 timer 插件包（API-28）：timeout / interval / debounce / throttle，与「释放后惰性」那一半语义。
//!
//! ## 定位与边界
//!
//! - **插件包，不是内核的一部分**：时间源「Clock 不进内核」（不变式 6，D-M3-05）。[`TimerDriver`] 定义在
//!   本 crate；默认实现（tokio time）在 cordis-runtime，测试用手控的 [`ManualClock`]。所以时间语义
//!   全部可确定性判定，不靠 sleep。
//! - **调度挂在调用方 fiber 的 effect 上**（注册即 effect）：谁排的期由调用方给 [`cordis_core::Context`]，
//!   fiber 释放就取消、挂着的读以 timer.disposed 完成、包装再调用静默 no-op（AC-02 / AC-04）。
//! - **单线程**：全部状态是 Rc / RefCell（不变式 1）；驱动回调 sink 只能在内核线程上被调用。
//! - **只依赖 cordis-core**：依赖树里没有异步运行时 / HTTP / fs crate（scripts/check-deps.sh 有断言）。
//!
//! ## 面（方案 §6.3 写死的那一份）
//!
//! | 项 | 是什么 |
//! | --- | --- |
//! | [`TimerPlugin::new`] | 插件入口；装上后提供 timer 服务（服务名 [`NAME`]） |
//! | [`TimerService`] | timeout_once / timeout / interval / interval_callback / debounce / throttle / ledger |
//! | [`Scheduled`] | 回调形态的句柄：[`Scheduled::is_disposed`] / [`Scheduled::dispose`] / [`Scheduled::trigger`]（包装再调用） |
//! | [`Interval`] | 间隔读的句柄：[`Interval::next`] / [`Interval::close`] / [`Interval::is_disposed`] |
//! | [`TimerLedger`] | 只读账本：pending / fired / disposed_reads |
//! | [`TimerDriver`] | 注入端口：now / schedule / cancel / set_sink |
//! | [`ManualClock`] | 测试驱动：advance / pending / scheduled_at |
//! | [`TIMER_KEY`] | 服务的类型化查询键（`ServiceKey<TimerService>`，名字 timer） |
//!
//! 两个 JS 重载在 Rust 侧各有一个名字：[`TimerService::timeout`]（带回调）与
//! [`TimerService::timeout_once`]（等一个结果）；[`TimerService::interval`]（迭代读）与
//! [`TimerService::interval_callback`]（每 tick 回调）。deprecated 的 setTimeout / setInterval 别名
//! **不移植**（D-M3-11：Rust 侧没有 JS profile 要兼容），所以公开面上没有这两个名字。
//!
//! ## 写死的几条语义
//!
//! - **释放顺序「先置 disposed，再取消」**（§8.1）：清理期内进来的回调一律静默；[`Scheduled::is_disposed`]
//!   独立于「取消定时器」，包装入口先看它，为真就静默返回（不抛错、不查驱动）。
//! - **回调先摘表再执行**：fire 里先把回调从表项取出、放开状态借用，再调 —— 回调里再 dispose /
//!   trigger 自己不会重入双执行。
//! - **interval 的排队语义**：等待者是队列，每 tick 弹队首完成一个；没有等待者的 tick 丢弃（不补发）。
//! - **throttle**：remaining = last_call + delay - now()；no_trailing 为真时丢弃延迟调用。
//! - **debounce**：每次触发先取消旧调度再排新的。
//! - **不转发回调返回值**：[`Scheduled`] 没有返回值通道（回调返回什么都在内部丢掉）。
//!
//! ## 失败路径（§8.1 的表）
//!
//! | 场景 | 行为 |
//! | --- | --- |
//! | 驱动排期失败 | 原样上抛驱动给的 [`cordis_core::CordisError`]；不建表项、不注册 effect |
//! | 驱动回调来的身份已被取消 / 不在表里 | 静默丢（幂等） |
//! | 回调 panic | catch_unwind 兜住 → 记一条 timer warn → interval 继续排下一 tick |
//! | 卸载期再注册（ctx.effect 拒绝） | 原样上抛 lifecycle.inactive_effect；刚排的期回滚掉 |
//! | 到期时刻已过（时钟快进多格） | 只触发一次（不追补），fired 计 1 |
//! | 驱动在 `schedule` 返回前就同步调 sink（违约，见 [`TimerDriver::schedule`]） | 那个 id 按「不在表里」丢弃；那一次 arming 被拒绝提交并把该 id 取消掉（不 panic、不留孤儿，但那一 tick 丢了） |
//!
//! ## 错误码
//!
//! owner 释放后挂着的读以 `cordis_core::ErrorCode::TimerDisposed`（`timer.disposed`，方案 §6.5 的
//! 加性变体，落在 cordis-core 的 `error.rs`）完成，message = `context has been disposed`
//! （Display：`timer.disposed: context has been disposed`）。[`DISPOSED_CODE`] 是同一个码字符串的
//! 常量（与 `as_str()` 相等，用例里有断言）。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
// 本 crate 没有 unsafe：状态是 Rc / RefCell，不碰裸指针（不变式 1）。
#![forbid(unsafe_code)]

mod driver;
mod plugin;
mod read;
mod service;

pub use driver::{ManualClock, ScheduleId, TimerDriver};
pub use plugin::TimerPlugin;
pub use service::{Interval, Scheduled, TimerLedger, TimerService, DISPOSED_CODE, NAME, TIMER_KEY};
