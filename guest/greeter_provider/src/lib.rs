//! # greeter_provider —— M4 / T5 的类型化服务提供方
//!
//! 组件 export `cordis:plugin-services/greeter@0.1.0`（`greet` / `calls`，都返回 `result<_, string>`）。
//! 宿主绑定表认识这个接口 → `start` 成功后宿主构造类型化代理（`ctx.provide` 登记），原生消费者与
//! 另一个 guest 的 import 都调到这两个函数（AC-02 第一条路径 / W-M4-02）。
//!
//! 调用计数存在 wasm 实例里（每次激活一份；重激活 = 重新实例化 = 归零）。
//!
//! 配置 `{"trap": true}`（M4 / T8）：`greet` 一进来就 trap —— 运行期「服务调用」故障的夹具
//! （宿主或另一个 guest 调过来时宿主侧拿到 `wasm.trap`，§8.5 的故障路径把实例落到 fiber `Failed`）。

use std::cell::Cell;

use cordis_plugin_sdk::{Config, Ctx, Plugin};

thread_local! {
    /// `greet` 被调过几次（供 `calls` 读回）。
    static CALLS: Cell<u32> = const { Cell::new(0) };
    /// `{"trap": true}`：`greet` 一进来就 trap（M4 / T8 的运行期服务调用故障用例）。
    static TRAP: Cell<bool> = const { Cell::new(false) };
}

/// 配置里的 `trap` 开关（与 `dyn_provider` 的 `trap` 同一个最简读法）。
fn traps_on_call(config: &Config) -> bool {
    config.raw().replace(' ', "").contains("\"trap\":true")
}

/// greeter 服务提供方插件本体。
#[derive(Debug, Default)]
pub struct GreeterProvider;

impl Plugin for GreeterProvider {
    /// 解析配置（空配置 / null → `()`；`trap` 开关由 `traps_on_call` 读走）。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let trap = traps_on_call(&config);
        if !trap {
            let _: () = config.parse()?;
        }
        TRAP.with(|flag| flag.set(trap));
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
    /// 打一次招呼：计数 +1，返回 `hello <name>`；`{"trap": true}` 时直接 trap（运行期服务调用故障）。
    fn greet(name: String) -> Result<String, String> {
        if TRAP.with(Cell::get) {
            panic!("greeter-provider greet trapped on purpose");
        }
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
