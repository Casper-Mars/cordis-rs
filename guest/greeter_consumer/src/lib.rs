//! # greeter_consumer —— M4 / T5 的类型化服务消费方（另一个 guest 用 import 调通）
//!
//! 组件 import `cordis:plugin-services/greeter@0.1.0`：宿主把接口全名推导进 `Inject`（不看清单），
//! 提供方没就绪时 fiber `Pending`、就绪后自动激活；激活时宿主把提供方的类型化代理绑进 `Linker`，
//! 本插件的 `start` 直接调生成的 import 函数 `greet` / `calls`（W-M4-02 的第二个消费者）。
//!
//! 服务函数统一 `result<_, string>`：调用失败拿到的就是 `Err(String)`，这里原样 `? ` 给 `start`
//! （宿主把它判成 `wasm.trap`）。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// greeter 服务的消费方插件本体。
#[derive(Debug, Default)]
pub struct GreeterConsumer;

impl Plugin for GreeterConsumer {
    /// 解析空配置（宿主 entry 没写 config → JSON null → `()`）。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        ctx.log("greeter-consumer").info("phase configure");
        Ok(())
    }

    /// 启动：调提供方的 `greet`（返回值写日志 + 计数）、再调 `calls` 把调用计数写日志。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("greeter-consumer").info("phase start");
        let greeting = cordis::plugin_services::greeter::greet("guest")?;
        ctx.log("greeter-consumer")
            .info(&format!("consumer greet={greeting}"));
        let calls = cordis::plugin_services::greeter::calls()?;
        ctx.log("greeter-consumer")
            .info(&format!("consumer calls={calls}"));
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("greeter-consumer").info("phase stop");
    }
}

cordis_plugin_sdk::export_plugin!(GreeterConsumer);
