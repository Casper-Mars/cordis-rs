//! # dyn_alpha —— M4 / T6 的动态服务 `alpha` 提供方（W-17 的 A）
//!
//! 组件 export `cordis:plugin-dyn/alpha@0.1.0`（`ping`）并 import `cordis:plugin-dyn/counter@0.1.0`
//! （`bump`，提供方是 `dyn_provider`）。`ping` 的实现里先调一次 `bump` 再返回 —— 宿主在 `bump` 的
//! 日志回调里同步再调一次 `ping` 时，这一次就是 **A→B→A 的重入**（A 的 Store 还在外层调用里），
//! 动态桥把它挡成 `err("… reentrant …")`（W-17 的边界，不级联）。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// `alpha` 动态服务的提供方插件本体。
#[derive(Debug, Default)]
pub struct DynAlpha;

impl Plugin for DynAlpha {
    /// 解析空配置并记一条阶段记录。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        ctx.log("dyn-alpha").info("phase configure");
        Ok(())
    }

    /// 启动：记一条阶段记录（`ping` 由宿主的动态桥 / 测试直接调）。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("dyn-alpha").info("phase start");
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("dyn-alpha").info("phase stop");
    }
}

impl exports::cordis::plugin_dyn::alpha::Guest for __CordisGuest {
    /// 先调一次 `counter::bump(1)`，拿到的累计值拼成返回串（`alpha ping total=<v>`）。
    fn ping() -> Result<String, String> {
        Ctx.log("dyn-alpha").info("alpha ping -> counter bump");
        let total = cordis::plugin_dyn::counter::bump(1)?;
        Ctx.log("dyn-alpha")
            .info(&format!("alpha ping done total={total}"));
        Ok(format!("alpha ping total={total}"))
    }
}

cordis_plugin_sdk::export_plugin!(DynAlpha);
