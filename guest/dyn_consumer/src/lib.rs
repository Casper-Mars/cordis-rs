//! # dyn_consumer —— M4 / T6 的动态服务**消费包**（C）
//!
//! 组件 import `cordis:plugin-dyn/counter@0.1.0`：宿主绑定表里没有它 → 动态桥按接口全名把 import 的
//! 每个函数建成 `func_new` 转发函数，`Val` 转给提供方的 export；`inject` 仍由组件 import 推导
//! （提供方没就绪时 fiber `Pending`，就绪后自动激活）。
//!
//! `start` 里调 `bump(1)` / `bump(2)` / `calls()` 并**把结果（ok 或 err）写日志**——拿不到就返回
//! `Ok`，这样提供方 trap 之后消费方仍是 `Active`（AC4 的「不级联」）；调用是否成功用日志断言。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// 把一次动态服务调用的结果写成一条日志（`consumer <label>=ok <v>` / `consumer <label>=err <e>`）。
fn log_result(ctx: &Ctx, label: &str, outcome: Result<u32, String>) {
    match outcome {
        Ok(value) => ctx
            .log("dyn-consumer")
            .info(&format!("consumer {label}=ok {value}")),
        Err(error) => ctx
            .log("dyn-consumer")
            .info(&format!("consumer {label}=err {error}")),
    }
}

/// counter 动态服务的消费方插件本体。
#[derive(Debug, Default)]
pub struct DynConsumer;

impl Plugin for DynConsumer {
    /// 解析空配置并记一条阶段记录。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        ctx.log("dyn-consumer").info("phase configure");
        Ok(())
    }

    /// 启动：调两次 `bump`（参数不同）+ 一次 `calls`，结果都写日志；不因出错而失败（AC4 不级联）。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("dyn-consumer").info("phase start");
        log_result(ctx, "bump1", cordis::plugin_dyn::counter::bump(1));
        log_result(ctx, "bump2", cordis::plugin_dyn::counter::bump(2));
        log_result(ctx, "calls", cordis::plugin_dyn::counter::calls());
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("dyn-consumer").info("phase stop");
    }
}

cordis_plugin_sdk::export_plugin!(DynConsumer);
