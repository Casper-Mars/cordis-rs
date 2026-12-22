//! # dyn_value_provider —— M4 / T6 的复合值动态服务**实现包**
//!
//! export `cordis:plugin-dyn/shapes@0.1.0`：`sum`（list<record> → record）与 `describe`
//! （list<record> + variant + option<string> → tuple<u32, string>）——用来看动态桥的 `Val` 搬运对
//! record / list / option / variant / tuple 是否通（评审 minor 6）。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

use exports::cordis::plugin_dyn::shapes::{Guest, Mark, Point};

/// 点列逐坐标求和。
fn total(points: &[Point]) -> Point {
    let mut x = 0u32;
    let mut y = 0u32;
    for point in points {
        x += point.x;
        y += point.y;
    }
    Point { x, y }
}

fn tag_text(tag: &Mark) -> String {
    match tag {
        Mark::Empty => "empty".to_owned(),
        Mark::Text(text) => format!("text({text})"),
        Mark::Number(number) => format!("number({number})"),
    }
}

/// shapes 动态服务的实现包插件本体。
#[derive(Debug, Default)]
pub struct DynValueProvider;

impl Plugin for DynValueProvider {
    /// 解析空配置并记一条阶段记录。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        ctx.log("dyn-value-provider").info("phase configure");
        Ok(())
    }

    /// 启动：记一条阶段记录。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("dyn-value-provider").info("phase start");
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("dyn-value-provider").info("phase stop");
    }
}

impl Guest for __CordisGuest {
    /// 点列逐坐标求和，返回一个 record。
    fn sum(points: Vec<Point>) -> Result<Point, String> {
        let point = total(&points);
        Ctx.log("dyn-value-provider")
            .info(&format!("sum -> ({}, {})", point.x, point.y));
        Ok(point)
    }

    /// 点列 + 变体 + option 一起过桥，返回 tuple<u32, string>。
    fn describe(points: Vec<Point>, tag: Mark, label: Option<String>) -> Result<(u32, String), String> {
        let point = total(&points);
        let sum = point.x + point.y;
        let label = label.unwrap_or_else(|| "none".to_owned());
        let text = format!("{label}:{}", tag_text(&tag));
        Ctx.log("dyn-value-provider")
            .info(&format!("describe -> ({sum}, {text})"));
        Ok((sum, text))
    }
}

cordis_plugin_sdk::export_plugin!(DynValueProvider);
