//! # dyn_provider —— M4 / T6 的动态服务**实现包**（B）
//!
//! 组件 export `cordis:plugin-dyn/counter@0.1.0`（`bump` / `calls`，都返回 `result<_, string>`）。
//! 宿主绑定表里**没有**这个接口 → 走动态桥：`ctx.provide_named(接口全名, WasmService 句柄)`。
//!
//! 调用计数与累计值存在 wasm 实例里（每次激活一份；重激活 = 重新实例化 = 归零）。
//! 配置 `{"trap": true}` 时 `bump` 直接 trap（AC4：provider 陷阱被桥接层接住给 consumer 一个 `err`）。

use std::cell::Cell;

use cordis_plugin_sdk::{Config, Ctx, Plugin};

thread_local! {
    /// `bump` 累计加出来的值（供返回值与日志）。
    static TOTAL: Cell<u32> = const { Cell::new(0) };
    /// `bump` 被调过几次（供 `calls` 读回）。
    static CALLS: Cell<u32> = const { Cell::new(0) };
    /// `{"trap": true}`：`bump` 一进来就 trap（AC4 的测试开关）。
    static TRAP: Cell<bool> = const { Cell::new(false) };
}

/// 配置里的 `trap` 开关（与 timer_guest 的 `trap_every` 同一个最简读法）。
fn traps_on_call(config: &Config) -> bool {
    config.raw().replace(' ', "").contains("\"trap\":true")
}

/// counter 动态服务的实现包插件本体。
#[derive(Debug, Default)]
pub struct DynProvider;

impl Plugin for DynProvider {
    /// 解析配置（空配置 / null → `()`；`trap` 开关由 `traps_on_call` 读走）。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let trap = traps_on_call(&config);
        if !trap {
            let _: () = config.parse()?;
        }
        TRAP.with(|flag| flag.set(trap));
        ctx.log("dyn-provider").info("phase configure");
        Ok(())
    }

    /// 启动：记一条阶段记录（服务接口的 export 由组件类型决定，不看清单）。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("dyn-provider").info("phase start");
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("dyn-provider").info("phase stop");
    }
}

impl exports::cordis::plugin_dyn::counter::Guest for __CordisGuest {
    /// 累计加 `steps`，返回新的累计值；每次调用记一条日志（调用序号 + 参数 + 累计）。
    fn bump(steps: u32) -> Result<u32, String> {
        if TRAP.with(Cell::get) {
            panic!("dyn-provider bump trapped on purpose");
        }
        let calls = CALLS.with(|calls| {
            let next = calls.get() + 1;
            calls.set(next);
            next
        });
        let total = TOTAL.with(|total| {
            let next = total.get() + steps;
            total.set(next);
            next
        });
        Ctx.log("dyn-provider")
            .info(&format!("bump #{calls} steps={steps} total={total}"));
        Ok(total)
    }

    /// 已经 `bump` 过几次。
    fn calls() -> Result<u32, String> {
        let calls = CALLS.with(Cell::get);
        Ctx.log("dyn-provider").info(&format!("calls -> {calls}"));
        Ok(calls)
    }
}

cordis_plugin_sdk::export_plugin!(DynProvider);
