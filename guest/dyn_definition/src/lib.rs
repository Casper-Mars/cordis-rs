//! # dyn_definition —— M4 / T6 的动态服务**定义包**（A）
//!
//! 只发布接口包 `cordis:plugin-dyn@0.1.0` 的正文（`build.rs` 把它拼进 inline WIT），不 import 也
//! 不 export 任何服务接口；宿主绑定表里没有这个包里的接口（W-15：接口由插件定义、宿主不参与）。
//! 它自己是个普通插件：照样走四阶段。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// 定义包插件本体。
#[derive(Debug, Default)]
pub struct DynDefinition;

impl Plugin for DynDefinition {
    /// 解析空配置并记一条阶段记录。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        ctx.log("dyn-definition").info("phase configure");
        Ok(())
    }

    /// 启动：记一条阶段记录。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("dyn-definition").info("phase start");
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("dyn-definition").info("phase stop");
    }
}

cordis_plugin_sdk::export_plugin!(DynDefinition);
