//! # dyn_provider_alt —— M4 / T6 的**改签名**实现包（B′，AC2 的类型比对对照）
//!
//! export 与 `dyn_provider` 同接口全名（`cordis:plugin-dyn/counter@0.1.0`），但 `bump` 的参数类型
//! 从 `u32` 改成了 `u64`（包正文是 `guest/wit/dynamic-changed.wit`）。拿原来的消费方 `dyn_consumer`
//! 去对它会得到激活期 `wasm.interface_mismatch`（两边类型摘要进消息）。

use std::cell::Cell;

use cordis_plugin_sdk::{Config, Ctx, Plugin};

thread_local! {
    /// `bump` 累计加出来的值。
    static TOTAL: Cell<u32> = const { Cell::new(0) };
    /// `bump` 被调过几次。
    static CALLS: Cell<u32> = const { Cell::new(0) };
}

/// 改过签名的 counter 实现包插件本体。
#[derive(Debug, Default)]
pub struct DynProviderAlt;

impl Plugin for DynProviderAlt {
    /// 解析空配置并记一条阶段记录。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        ctx.log("dyn-provider-alt").info("phase configure");
        Ok(())
    }

    /// 启动：记一条阶段记录。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("dyn-provider-alt").info("phase start");
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("dyn-provider-alt").info("phase stop");
    }
}

impl exports::cordis::plugin_dyn::counter::Guest for __CordisGuest {
    /// 累计加 `steps: u64`，返回新的累计值。
    fn bump(steps: u64) -> Result<u32, String> {
        let calls = CALLS.with(|calls| {
            let next = calls.get() + 1;
            calls.set(next);
            next
        });
        let total = TOTAL.with(|total| {
            let next = total.get() + steps as u32;
            total.set(next);
            next
        });
        Ctx.log("dyn-provider-alt")
            .info(&format!("bump #{calls} steps={steps} total={total}"));
        Ok(total)
    }

    /// 已经 `bump` 过几次。
    fn calls() -> Result<u32, String> {
        let calls = CALLS.with(Cell::get);
        Ctx.log("dyn-provider-alt").info(&format!("calls -> {calls}"));
        Ok(calls)
    }
}

cordis_plugin_sdk::export_plugin!(DynProviderAlt);
