//! # measure_consumer —— M4 / T11 资源实测的消费方（B）
//!
//! 组件 import 两条 noop 接口、export 两条 probe 接口（形状对称）：
//!   - `cordis:measure-typed/probe` 的 `once` 调类型化路径的 import（宿主的 `func_wrap` 代理转发）；
//!   - `cordis:measure-dyn/probe` 的 `once` 调动态路径的 import（宿主的 `func_new` + `Val` 转发）。
//!
//! 第 9 项（动态服务调用延迟）的测法：宿主调 `probe.once()` 1000 次、每次 `Instant` 记一下 ——
//! 每一下都是「宿主 → 消费方 guest → 过桥 → 提供方 guest 的 noop」的两跳，两条路径逐项可比。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// 消费方插件本体（四阶段都是空动作：不写日志、不登记清理）。
#[derive(Debug, Default)]
pub struct MeasureConsumer;

impl Plugin for MeasureConsumer {
    /// 空配置都认；别的形状回 `Err`。
    fn configure(&mut self, _ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        Ok(())
    }

    /// 启动：不做任何事（`probe.once` 由宿主调用）。
    fn start(&mut self, _ctx: &Ctx) -> Result<(), String> {
        Ok(())
    }

    /// 卸载：不做任何事。
    fn stop(&mut self, _ctx: &Ctx) {}
}

impl exports::cordis::measure_typed::probe::Guest for __CordisGuest {
    /// 调一次类型化 import 的 `noop`（宿主绑定表认识它 → `func_wrap` 类型化代理转发）。
    fn once() -> Result<u32, String> {
        cordis::measure_typed::noop::noop()
    }
}

impl exports::cordis::measure_dyn::probe::Guest for __CordisGuest {
    /// 调一次动态 import 的 `noop`（宿主绑定表里没有它 → 动态桥 `func_new` + `Val` 转发）。
    fn once() -> Result<u32, String> {
        cordis::measure_dyn::noop::noop()
    }
}

cordis_plugin_sdk::export_plugin!(MeasureConsumer);
