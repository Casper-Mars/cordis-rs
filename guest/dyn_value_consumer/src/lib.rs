//! # dyn_value_consumer —— M4 / T6 的复合值动态服务**消费包**
//!
//! import `cordis:plugin-dyn/shapes@0.1.0`：`start` 里过一遍 record / list / option / variant / tuple
//! 的 `Val` 搬运，结果写日志（ok / err 都写、不因 err 失败）——供 `w_m4_13_dynamic_bridge_carries_composite_values`
//! 断言（评审 minor 6）。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// shapes 动态服务的消费方插件本体。
#[derive(Debug, Default)]
pub struct DynValueConsumer;

impl Plugin for DynValueConsumer {
    /// 解析空配置并记一条阶段记录。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        ctx.log("dyn-value-consumer").info("phase configure");
        Ok(())
    }

    /// 启动：调两次 `sum` / `describe`（record、list、option、variant、tuple 都过桥），结果写日志。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("dyn-value-consumer").info("phase start");
        let points = vec![
            cordis::plugin_dyn::shapes::Point { x: 1, y: 2 },
            cordis::plugin_dyn::shapes::Point { x: 3, y: 4 },
        ];
        match cordis::plugin_dyn::shapes::sum(&points) {
            Ok(point) => ctx
                .log("dyn-value-consumer")
                .info(&format!("value sum=ok ({}, {})", point.x, point.y)),
            Err(error) => ctx
                .log("dyn-value-consumer")
                .info(&format!("value sum=err {error}")),
        }
        match cordis::plugin_dyn::shapes::describe(
            &points,
            &cordis::plugin_dyn::shapes::Mark::Text("t".to_owned()),
            Some("l"),
        ) {
            Ok((sum, text)) => ctx
                .log("dyn-value-consumer")
                .info(&format!("value describe=ok {sum} {text}")),
            Err(error) => ctx
                .log("dyn-value-consumer")
                .info(&format!("value describe=err {error}")),
        }
        match cordis::plugin_dyn::shapes::describe(
            &points,
            &cordis::plugin_dyn::shapes::Mark::Number(7),
            None,
        ) {
            Ok((sum, text)) => ctx
                .log("dyn-value-consumer")
                .info(&format!("value describe2=ok {sum} {text}")),
            Err(error) => ctx
                .log("dyn-value-consumer")
                .info(&format!("value describe2=err {error}")),
        }
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("dyn-value-consumer").info("phase stop");
    }
}

cordis_plugin_sdk::export_plugin!(DynValueConsumer);
