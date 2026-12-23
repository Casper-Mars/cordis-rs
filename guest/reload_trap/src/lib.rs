//! # reload_trap —— M4 / T9 的热换失败夹具：`greeter-provider` 的「`start` 里 trap」版本 0.3.0
//!
//! 清单名、清单版本范围、服务接口都与旧版（`greeter_provider`）对得上 —— 解析期（读清单 / 校验 /
//! 编译 / 接口）**全过**，失败只发生在激活期的 `start`（panic → `wasm.trap`）。这正是 §8.6 第 5 步
//! 「新版本装不上 → 用旧工厂装回」要的那条路（AC-08 / W-M4-08b）。
//!
//! `start` 在 trap **之前不登记任何 guest 清理**：失败实例的那条清理记录才不会和「旧实例没被清掉」
//! 的判据混在一起（账本里失败实例停在 `Failed`、不落 `Disposed`，卸载日志只来自旧实例那一次）。
//!
//! 只依赖 `cordis-plugin-sdk`（AC-10 的同一条约束）。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// greeter 的「起不来」版本（0.3.0）插件本体。
#[derive(Debug, Default)]
pub struct ReloadTrap;

impl Plugin for ReloadTrap {
    /// 解析空配置并记一条阶段记录（到这里还一切正常）。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        ctx.log("reload-trap").info("phase configure");
        Ok(())
    }

    /// 启动：记一条阶段记录之后直接 panic → 宿主侧 `wasm.trap`（激活期失败）。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("reload-trap").info("phase start");
        panic!("reload-trap trapped on purpose in start");
    }

    /// 卸载：记一条阶段记录（这条版本起不来，正常路径走不到）。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("reload-trap").info("phase stop");
    }
}

impl exports::cordis::plugin_services::greeter::Guest for __CordisGuest {
    /// 这份夹具激活不了，服务接口调不到（实现成 `Err` 免得看起来像正常服务）。
    fn greet(_name: String) -> Result<String, String> {
        Err("reload-trap (0.3.0) is not supposed to activate".to_string())
    }

    /// 从未激活过，计数恒 0。
    fn calls() -> Result<u32, String> {
        Ok(0)
    }
}

cordis_plugin_sdk::export_plugin!(ReloadTrap);
