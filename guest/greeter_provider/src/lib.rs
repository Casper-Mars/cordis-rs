//! # greeter_provider —— M4 / T5 的类型化服务提供方
//!
//! 组件 export `cordis:plugin-services/greeter@0.1.0`（`greet` / `calls`，都返回 `result<_, string>`）。
//! 宿主绑定表认识这个接口 → `start` 成功后宿主构造类型化代理（`ctx.provide` 登记），原生消费者与
//! 另一个 guest 的 import 都调到这两个函数（AC-02 第一条路径 / W-M4-02）。
//!
//! 调用计数存在 wasm 实例里（每次激活一份；重激活 = 重新实例化 = 归零）。

use std::cell::Cell;

use cordis_plugin_sdk::{Config, Ctx, Plugin};

thread_local! {
    /// `greet` 被调过几次（供 `calls` 读回）。
    static CALLS: Cell<u32> = const { Cell::new(0) };
}

/// greeter 服务提供方插件本体。
#[derive(Debug, Default)]
pub struct GreeterProvider;

impl Plugin for GreeterProvider {
    /// 解析空配置（宿主 entry 没写 config → JSON null → `()`）。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        ctx.log("greeter-provider").info("phase configure");
        Ok(())
    }

    /// 启动：记一条阶段记录（服务接口的 export 由组件类型决定，不看清单）。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("greeter-provider").info("phase start");
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("greeter-provider").info("phase stop");
    }
}

impl exports::cordis::plugin_services::greeter::Guest for __CordisGuest {
    /// 打一次招呼：计数 +1，返回 `hello <name>`。
    fn greet(name: String) -> Result<String, String> {
        let count = CALLS.with(|calls| {
            let next = calls.get() + 1;
            calls.set(next);
            next
        });
        Ctx.log("greeter-provider")
            .info(&format!("greet #{count} {name}"));
        Ok(format!("hello {name}"))
    }

    /// 已经打过几次招呼。
    fn calls() -> Result<u32, String> {
        Ok(CALLS.with(Cell::get))
    }
}

cordis_plugin_sdk::export_plugin!(GreeterProvider);
