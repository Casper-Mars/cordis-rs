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

/// 配置形状（评审 minor 3 / 第 3 轮 minor 4）：**只认这三种字面形状** ——
/// `null`、空对象 `{}`、`{"trap": true}` / `{"trap": false}`（键值对之间、冒号两边的**任何空白**
/// （空格 / 制表符 / 换行）都先被剔掉再比，所以换行写法的同一份 JSON 也认）；别的形状（例如
/// `{"trap":true,"bogus":1}`、`{"trap":"yes"}`、`[]`）一律在 `configure` 里回 `Err` —— 宿主把它判成
/// `config.invalid`，消息给出期望的形状（负向用例见 `crates/cordis-wasm/tests/failures.rs` 的
/// `w_m4_06_a_malformed_guest_config_is_reported_as_config_invalid`）。
///
/// 为什么不用 `Config::parse::<()>()` 一把梭：那一把会把 `{"trap":true}` 也拒掉（它不是 unit），
/// 所以 T8 第一版把解析跳过了 —— 评审指出那样 `{"trap":true,"bogus":1}` 也照过。这里按形状逐条认；
/// 之所以是「剔空白后比字面」而不是真解析 JSON：本夹具不依赖 serde 派生（只依赖 `cordis-plugin-sdk`，
/// 与 `timer_guest` / `dyn_provider` 同一个写法），形状只有这几种，认字面够用且可读。
fn read_config(config: &Config) -> Result<bool, String> {
    let raw = config.raw().trim();
    // 空格 / 制表符 / 换行都剔掉：宿主把 entry 的配置值序列化进来，正常是紧凑 JSON，但手写测试
    // 或多行写法也不该被误拒。
    let flat: String = raw.chars().filter(|ch| !ch.is_whitespace()).collect();
    match flat.as_str() {
        "null" | "{}" => Ok(false),
        "{\"trap\":true}" => Ok(true),
        "{\"trap\":false}" => Ok(false),
        _ => Err(format!(
            "greeter-provider: unexpected config `{raw}` (expected null, an empty object, or {{\"trap\": true|false}})"
        )),
    }
}

/// greeter 服务提供方插件本体。
#[derive(Debug, Default)]
pub struct GreeterProvider;

impl Plugin for GreeterProvider {
    /// 解析配置：形状非法就回 `Err`（宿主落 `config.invalid`）；合法就读出 `trap` 开关。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let trap = read_config(&config)?;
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
