//! # dyn_consumer_alt —— M4 / T6 的**改签名**消费包（C′，AC2 的类型比对对照）
//!
//! import `cordis:plugin-dyn/counter@0.1.0`，但 `bump` 的参数类型是 `u64`（`guest/wit/dynamic-changed.wit`）。
//! 对上一个没改签名的提供方 `dyn_provider`（`bump(u32)`）时，激活期结构比对失败 →
//! `wasm.interface_mismatch`（消息给接口全名与两边类型摘要），旧实例不动。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// 改过签名的 counter 消费包插件本体。
#[derive(Debug, Default)]
pub struct DynConsumerAlt;

impl Plugin for DynConsumerAlt {
    /// 解析空配置并记一条阶段记录。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        ctx.log("dyn-consumer-alt").info("phase configure");
        Ok(())
    }

    /// 启动：调一次改了签名的 `bump(1u64)`（类型对得上时才会走到这里）。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("dyn-consumer-alt").info("phase start");
        let outcome = cordis::plugin_dyn::counter::bump(1);
        ctx.log("dyn-consumer-alt")
            .info(&format!("consumer-alt bump={outcome:?}"));
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("dyn-consumer-alt").info("phase stop");
    }
}

cordis_plugin_sdk::export_plugin!(DynConsumerAlt);
