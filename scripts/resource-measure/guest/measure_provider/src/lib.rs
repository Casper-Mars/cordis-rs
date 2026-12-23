//! # measure_provider —— M4 / T11 资源实测的提供方（A）
//!
//! 组件 export 两条**同一个形状**的 noop 接口：`cordis:measure-typed/noop@0.1.0`（宿主绑定表认识，
//! 走类型化代理）与 `cordis:measure-dyn/noop@0.1.0`（宿主绑定表里没有，走动态桥）。
//! 两个 `noop` 都只回 `Ok(1)`：不打日志、不登记清理、不碰状态 —— 第 7 / 9 项测的就是「过桥本身」。
//!
//! 不依赖任何宿主 crate（只依赖 `cordis-plugin-sdk`），与 guest/ 里其它夹具同形。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// 提供方插件本体（四阶段都是空动作：没有日志、没有清理、没有服务 export 的登记 —— 服务由
/// 组件 export 类型决定，不看清单，见 M4 方案 §6.4 / §8.1）。
#[derive(Debug, Default)]
pub struct MeasureProvider;

impl Plugin for MeasureProvider {
    /// 空配置（`null` / `{}` / `()`）都认；别的形状回 `Err`（宿主落 `config.invalid`）。
    fn configure(&mut self, _ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        Ok(())
    }

    /// 启动：不做任何事（靶子要干净）。
    fn start(&mut self, _ctx: &Ctx) -> Result<(), String> {
        Ok(())
    }

    /// 卸载：不做任何事。
    fn stop(&mut self, _ctx: &Ctx) {}
}

impl exports::cordis::measure_typed::noop::Guest for __CordisGuest {
    /// 无操作：返回 1（类型化路径的靶子）。
    fn noop() -> Result<u32, String> {
        Ok(1)
    }
}

impl exports::cordis::measure_dyn::noop::Guest for __CordisGuest {
    /// 无操作：返回 1（动态路径的靶子）。
    fn noop() -> Result<u32, String> {
        Ok(1)
    }
}

cordis_plugin_sdk::export_plugin!(MeasureProvider);
