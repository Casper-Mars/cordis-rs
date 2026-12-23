//! # reload_provider —— M4 / T9 的热换夹具：`greeter-provider` 的新版 0.2.0
//!
//! 与 `guest/greeter_provider` 同一个清单名（`greeter-provider`）、同一个服务接口
//! （`cordis:plugin-services/greeter@0.1.0`），只有清单 `version`（0.1.0 → 0.2.0）与组件字节变了：
//! `greet` 的回应里带版本标记（`hello <name> from 0.2.0`）—— 于是「换版之后服务由**新版**提供」
//! 能从**服务本身的返回值**读出来（AC-08 / W-M4-08a 的判据），不只靠账本的 `version` 字段。
//!
//! 只依赖 `cordis-plugin-sdk`（AC-10 的同一条约束）。

use std::cell::Cell;

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// 这一版的身份标记（与清单 `version: 0.2.0` 同一档；写死是刻意的：夹具要能自证身份）。
const VERSION: &str = "0.2.0";

thread_local! {
    /// `greet` 被调过几次（每次激活一份；热换后的新实例从 0 起）。
    static CALLS: Cell<u32> = const { Cell::new(0) };
}

/// greeter 的新版（0.2.0）插件本体。
#[derive(Debug, Default)]
pub struct ReloadProvider;

impl Plugin for ReloadProvider {
    /// 解析空配置（宿主 entry 没写 config → JSON null → `()`）并记一条阶段记录。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        ctx.log("reload-provider").info("phase configure");
        Ok(())
    }

    /// 启动：记一条阶段记录（服务接口的 export 由组件类型决定，不看清单）。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("reload-provider").info("phase start");
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("reload-provider").info("phase stop");
    }
}

impl exports::cordis::plugin_services::greeter::Guest for __CordisGuest {
    /// 打一次招呼：计数 +1，回应里带本版本身的版本标记（0.2.0）。
    fn greet(name: String) -> Result<String, String> {
        let count = CALLS.with(|calls| {
            let next = calls.get() + 1;
            calls.set(next);
            next
        });
        Ctx.log("reload-provider").info(&format!("greet #{count} {name}"));
        Ok(format!("hello {name} from {VERSION}"))
    }

    /// 已经打过几次招呼。
    fn calls() -> Result<u32, String> {
        Ok(CALLS.with(Cell::get))
    }
}

cordis_plugin_sdk::export_plugin!(ReloadProvider);
