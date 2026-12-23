//! # early_dispose —— 评审返工的两条用例的夹具
//!
//! 一份组件干两件事，由宿主 entry 的配置决定走哪条路：
//!
//! | 配置 | 走的路 | 判什么 |
//! | --- | --- | --- |
//! | 空（`null`） | `configure` 登记 `early/configure`；`start` 登记 `early/a` 与 `early/b` 后**立刻 `dispose` 掉 `early/b`**，返回 `Ok` | `effects::dispose` **真的把清理跑了一次**（不是静默空操作）、卸载时 `early/b` **不再重复**跑、重复 `dispose` 幂等 |
//! | `{"fail": true}` | `configure` 照旧登记 `early/configure`；`start` 返回 `Err` | 激活失败时内核按 LIFO 回滚已登记的 effect → **guest 清理仍各跑一次**（不许提前丢 Store 让它空跑） |
//!
//! 配置只认一个开关，所以不引 `serde` 派生（夹具 crate 依旧只依赖 `cordis-plugin-sdk`）：
//! 直接看原始 JSON 文本里有没有 `"fail":true`。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// 夹具插件本体（状态只有一个「start 要不要失败」的开关）。
#[derive(Debug, Default)]
pub struct EarlyDispose {
    /// `start` 要不要返回 `Err`（由 `configure` 从配置里读出来）。
    fail_on_start: bool,
}

impl Plugin for EarlyDispose {
    /// 第一段：照常记一条。
    fn init(&mut self, ctx: &Ctx) {
        ctx.log("early-dispose").info("phase init");
    }

    /// 第二段：读开关 + 登记一条清理 `early/configure`（这条留到卸载 / 回滚时跑）。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        self.fail_on_start = config.raw().contains("\"fail\":true");
        ctx.log("early-dispose").info("phase configure");
        let ctx = *ctx;
        ctx.effect("early/configure", move || {
            ctx.log("early-dispose").info("cleanup early/configure");
        });
        Ok(())
    }

    /// 第三段：开关打开就返回 `Err`（回滚那条路）；否则登记两条清理并**立刻注销**第二条。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("early-dispose").info("phase start");
        if self.fail_on_start {
            return Err("start failed on purpose".to_owned());
        }

        let ctx_a = *ctx;
        ctx.effect("early/a", move || {
            ctx_a.log("early-dispose").info("cleanup early/a");
        });

        let ctx_b = *ctx;
        let handle = ctx.effect("early/b", move || {
            ctx_b.log("early-dispose").info("cleanup early/b");
        });
        // 提前注销：宿主把那条内核 effect 推到完成 → 回调 guest 的 run-effect → 上面这个闭包跑一次。
        // 跑完那条 effect 就不在内核的 effect 树上了，卸载时不会再跑第二次。
        handle.dispose();
        // 幂等：再来一次（宿主那边已经没有这个句柄，空操作）。
        handle.dispose();
        Ok(())
    }

    /// 第四段：卸载时记一条。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("early-dispose").info("phase stop");
    }
}

cordis_plugin_sdk::export_plugin!(EarlyDispose);
