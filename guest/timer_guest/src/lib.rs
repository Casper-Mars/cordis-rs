//! # timer_guest —— M4 / T5 的 guest 定时器示例（W-13）
//!
//! `start` 里排四类调度（全走 `Ctx::timer()` → `cordis:plugin/timers@0.1.0`）：
//!
//! | 调度 | 判据 |
//! | --- | --- |
//! | `after(100)` | 手控时钟推进 100ms 后宿主调 `callbacks::on-timer` → 回调写一条日志 |
//! | `after(50)` 后立刻 `cancel()` 两次 | 取消幂等；到点**不**触发（没有回调日志） |
//! | `every(200)` | 周期回调每 200ms 一次 |
//! | `after(10_000)` | 卸载前还挂着 → 卸载后宿主侧挂着的定时器计数归零 |
//!
//! 回调里的日志走宿主 `Logger`（不授 WASI）。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// 配置（可选 JSON 对象）：`{"trap_every": true}` 时 `start` 只排一条**回调里 trap** 的周期定时器
/// （给评审 major 1 的「周期回调 trap 之后宿主摘表 + 取消调度」用例用；空配置 / null 按原行为）。
fn traps_every(config: &Config) -> bool {
    config
        .raw()
        .replace(' ', "")
        .contains("\"trap_every\":true")
}

/// 定时器示例插件本体。
#[derive(Debug, Default)]
pub struct TimerGuest {
    /// 配置里的 `trap_every`（`configure` 记下、`start` 用）。
    trap_every: bool,
}

impl Plugin for TimerGuest {
    /// 解析配置（空配置 / null → `()`；带 `trap_every` 的对象由 `traps_every` 读走）。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        self.trap_every = traps_every(&config);
        if !self.trap_every {
            let _: () = config.parse()?;
        }
        ctx.log("timer-guest").info("phase configure");
        Ok(())
    }

    /// 启动：排四条调度（一次 / 被取消的一次 / 周期 / 远期挂着的）；`trap_every` 时只排一条会 trap 的周期。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        let ctx = *ctx;
        ctx.log("timer-guest").info("phase start");
        let timer = ctx.timer();
        if self.trap_every {
            // 周期回调每 100ms 都会 trap 一次：宿主侧应当把该 handle 摘表 + 取消调度（不再每周期重打），
            // guest SDK 也不把这条回调放回表里（评审 major 1）。
            timer.every(100, || panic!("timer callback trapped on purpose"));
            return Ok(());
        }

        let fired = ctx;
        timer.after(100, move || {
            fired.log("timer-guest").info("timer fired after100");
        });

        let cancelled = ctx;
        let handle = timer.after(50, move || {
            cancelled.log("timer-guest").info("cancelled timer fired");
        });
        // 取消幂等：连续取消两次，第二次是 no-op；到点不会再回调。
        handle.cancel();
        handle.cancel();

        let tick = ctx;
        timer.every(200, move || {
            tick.log("timer-guest").info("timer tick");
        });

        let long = ctx;
        timer.after(10_000, move || {
            long.log("timer-guest").info("long timer fired");
        });
        Ok(())
    }

    /// 卸载：记一条阶段记录（宿主随后取消还挂着的定时器）。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("timer-guest").info("phase stop");
    }
}

cordis_plugin_sdk::export_plugin!(TimerGuest);
