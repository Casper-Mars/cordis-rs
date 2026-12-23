//! WasmHost / wasm 服务 / 实例账本端到端（AC1 / AC3 / AC4）与 WIT 包、guest 骨架的形状断言。
//!
//! 账本的状态机与 `snapshot` 字段的单测在 `registry.rs` 的 `#[cfg(test)]`（纯函数级）；这里验的是
//! 「宿主 + `wasm` 服务 + 账本」装得起来、观察面读得到，以及 `bind_event!` / `TimerPort` / `Contract`。

use std::future::Future;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, FiberState};
use cordis_wasm::{
    bind_event, Contract, ContractBuilder, InstancePhase, TimerPort, WasmConfig, WasmHost,
    WasmLimits, WasmRegistry, WASM_SERVICE,
};
use serde_json::Value;

/// 最小的单线程驱动（同 core 的 doctest 写法）：内核没有执行器时空转等待方就能推进转移。
fn block_on<F: Future>(fut: F) -> F::Output {
    let waker: &Waker = Waker::noop();
    let mut cx = TaskContext::from_waker(waker);
    let mut fut = Box::pin(fut);
    for _ in 0..10_000 {
        if let Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
            return value;
        }
    }
    panic!("block_on: 未来在 10000 次轮询内没有完成");
}

/// AC1 / §7.3：`WasmHost` 建得起来，限额与配置按给的值生效，`advance_epoch` 可手动推进。
#[test]
fn wasm_host_keeps_limits_and_config_and_can_advance_epoch() {
    let config = WasmConfig {
        limits: WasmLimits {
            fuel: 7,
            time_ms: 80,
            tick_ms: 8,
            memory_bytes: 1024 * 1024,
            max_handles: 3,
            max_stack_bytes: 128 * 1024,
            max_instances: 2,
        },
        auto_tick: None,
        label: "wasm-test".to_string(),
        dynamic_services: false,
    };
    let host = WasmHost::new(config.clone());
    assert_eq!(host.config(), &config);
    assert_eq!(host.limits(), &config.limits);
    assert_eq!(host.registry().count(), 0);
    assert!(host.engine().get_consume_fuel());
    assert!(host.engine().get_epoch_interruption());
    assert_eq!(host.engine().get_max_wasm_stack(), 128 * 1024);

    // 手动推进 epoch（auto_tick = None 时的确定性口径，§5.2）：能推、不 panic。
    host.advance_epoch();
    host.advance_epoch();

    // 配置非法回 config.invalid（不 panic 的入口是 try_new）。
    let bad = WasmConfig {
        limits: WasmLimits {
            max_stack_bytes: 0,
            ..WasmLimits::default()
        },
        ..WasmConfig::default()
    };
    let error = WasmHost::try_new(bad).expect_err("0 栈上限要拒");
    assert_eq!(error.code.as_str(), "config.invalid");
}

/// AC4 / §10.3：`wasm` 服务插件装上后提供 `wasm` 服务，服务查到的账本就是宿主那份，`snapshot` /
/// `find` / `count` 可用；卸掉 fiber 之后服务退役。
#[test]
fn wasm_service_plugin_provides_the_registry_snapshot() {
    let host = WasmHost::new(WasmConfig::default());
    let root = Context::root();
    let fiber = root
        .plugin(host.host_plugin(), Value::Null)
        .expect("装 wasm 服务插件");
    block_on(fiber.await_settled()).expect("wasm 服务插件要激活");
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(fiber.name(), "wasm");

    let service = root.service(WASM_SERVICE).expect("wasm 服务要提供");
    let registry = service
        .downcast_ref::<WasmRegistry>()
        .expect("wasm 服务是 WasmRegistry");
    assert_eq!(registry.count(), 0);

    // 宿主的 registry 句柄与服务给的是同一份账本（Rc 共享）。
    let id = host
        .registry()
        .spawn("hello", "0.1.0", "artifact-1", WasmLimits::default());
    assert_eq!(registry.count(), 1, "宿主登记后服务立刻看得见");
    let snapshot = registry.snapshot();
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0].id, id);
    assert_eq!(snapshot[0].name, "hello");
    assert_eq!(snapshot[0].phase, InstancePhase::Loading);
    assert_eq!(registry.find("hello").map(|entry| entry.id), Some(id));
    assert_eq!(registry.find("nope"), None);

    // 走一次状态机（账本由适配器驱动，T3 用账本 API 直接推）。
    assert!(registry.transition(id, InstancePhase::Configuring));
    assert!(registry.transition(id, InstancePhase::Starting));
    assert!(registry.transition(id, InstancePhase::Active));
    assert_eq!(
        registry.find("hello").map(|entry| entry.phase),
        Some(InstancePhase::Active)
    );

    // 卸载 fiber：`provide` 的 effect 随 fiber 退役，`wasm` 服务不再在表里。
    block_on(fiber.dispose());
    assert_eq!(fiber.state(), FiberState::Disposed);
    assert!(
        root.service(WASM_SERVICE).is_none(),
        "fiber 卸掉后 wasm 服务要退表"
    );
}

/// AC4 / §6.4：`bind_event!` 宏 + `Contract` 事件表 + `TimerPort` 端口都落库。
#[test]
fn bind_event_macro_and_timer_port_are_part_of_the_contract() {
    bind_event!(pub HELLO_PING: "hello/ping" => "hello-ping");
    bind_event!(pub HELLO_PONG: "hello/pong" => "hello-pong");

    struct Countdown(std::cell::Cell<u64>);
    impl TimerPort for Countdown {
        fn after(
            &self,
            _ctx: &Context,
            _delay_ms: u64,
            _fire: Rc<dyn Fn()>,
        ) -> Result<u64, cordis_core::CordisError> {
            let job = self.0.get() + 1;
            self.0.set(job);
            Ok(job)
        }
        fn every(
            &self,
            _ctx: &Context,
            _period_ms: u64,
            _fire: Rc<dyn Fn()>,
        ) -> Result<u64, cordis_core::CordisError> {
            let job = self.0.get() + 1;
            self.0.set(job);
            Ok(job)
        }
        fn cancel(&self, _job: u64) {}
    }

    let port: Rc<dyn TimerPort> = Rc::new(Countdown(std::cell::Cell::new(0)));
    let builder: ContractBuilder = Contract::builder()
        .event(HELLO_PING)
        .events([HELLO_PONG])
        .timer(port.clone());
    let contract = builder.build();
    assert_eq!(contract.contract_version(), "0.1.0");
    assert_eq!(
        contract.event("hello/ping").map(|event| event.variant),
        Some("hello-ping")
    );
    assert_eq!(
        contract.event("hello/pong").map(|event| event.variant),
        Some("hello-pong")
    );
    assert_eq!(contract.events().count(), 2);
    assert!(contract.timer_port().is_some());

    // 端口真的能排期（签名与 §7.3 一致：after / every / cancel）。
    let root = Context::root();
    let job = contract
        .timer_port()
        .expect("port")
        .after(&root, 10, Rc::new(|| {}))
        .expect("after");
    assert_eq!(job, 1);
    let port = port;
    assert_eq!(port.every(&root, 20, Rc::new(|| {})).expect("every"), 2);
    port.cancel(job);
}

/// AC4 / §7.1：`cordis:plugin@0.1.0` WIT 包落库——五个宿主给插件的接口（logs / timers / effects /
/// events-in / event-types）+ 三个插件给宿主的接口（lifecycle / callbacks / on-events），服务接口
/// 不在包里（v1.1）。
#[test]
fn wit_package_has_the_documented_shape() {
    let wit = include_str!("../wit/cordis-plugin.wit");
    assert!(wit.contains("package cordis:plugin@0.1.0;"), "包名与版本");
    for iface in [
        "interface logs",
        "interface timers",
        "interface effects",
        "interface events-in",
        "interface event-types",
        "interface lifecycle",
        "interface callbacks",
        "interface on-events",
    ] {
        assert!(wit.contains(iface), "WIT 包缺接口：{iface}");
    }
    assert!(
        !wit.contains("interface greeter"),
        "服务接口不在 cordis:plugin 包里（v1.1）"
    );

    // 五个宿主接口的函数面（§7.1 的形状）。
    for func in ["debug: func", "info: func", "warn: func", "error: func"] {
        assert!(wit.contains(func), "logs 缺函数：{func}");
    }
    for func in [
        "after: func",
        "every: func",
        "cancel: func",
        "resource scheduled",
    ] {
        assert!(wit.contains(func), "timers 缺：{func}");
    }
    assert!(
        wit.contains("register: func") && wit.contains("dispose: func"),
        "effects 两个函数"
    );
    assert!(wit.contains("emit: func"), "events-in::emit");
    for func in ["init: func", "configure: func", "start: func", "stop: func"] {
        assert!(wit.contains(func), "lifecycle 缺：{func}");
    }
    for func in ["run-effect: func", "on-timer: func"] {
        assert!(wit.contains(func), "callbacks 缺：{func}");
    }
    assert!(wit.contains("on-event: func"), "on-events::on-event");
    assert!(wit.contains("variant event-payload"), "事件载荷是 WIT 变体");
    assert!(
        wit.contains("hello-ping") && wit.contains("hello-pong"),
        "本期两个示例事件分支"
    );
    assert!(
        wit.contains("-> result<_, string>"),
        "服务函数统一 result<_, string>（emit 也带错误通道）"
    );
}

/// AC4 / §7.1（评审 minor 4）：WIT 包不只是 `include_str!` + `contains` —— **用 `wit-parser` 真解析一遍**：
/// 语法错 / 接口重名 / `use` 路径写错都会红。`Resolve::push_str` 只解析文本（不碰文件系统）。
#[test]
fn wit_package_parses_with_wit_parser() {
    use wit_parser::{Handle, Resolve, Type, TypeDefKind};

    let mut resolve = Resolve::new();
    let package_id = resolve
        .push_str(
            "cordis-plugin.wit",
            include_str!("../wit/cordis-plugin.wit"),
        )
        .expect("WIT 包要能被 wit-parser 解析");
    let package = &resolve.packages[package_id];
    assert_eq!(package.name.namespace, "cordis");
    assert_eq!(package.name.name, "plugin");
    assert_eq!(
        package
            .name
            .version
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("0.1.0")
    );
    let mut interfaces: Vec<&str> = package.interfaces.keys().map(String::as_str).collect();
    interfaces.sort_unstable();
    assert_eq!(
        interfaces,
        [
            "callbacks",
            "effects",
            "event-types",
            "events-in",
            "lifecycle",
            "logs",
            "on-events",
            "timers"
        ],
        "八个接口：五个宿主给插件的 + 三个插件给宿主的"
    );
    assert!(
        package.worlds.is_empty(),
        "world 由 cordis-plugin-sdk 的 build.rs 生成（§7.1），包里不写 world"
    );

    let interface = |name: &str| -> &wit_parser::Interface {
        let id = package.interfaces[name];
        &resolve.interfaces[id]
    };
    let assert_result_string = |func: &wit_parser::Function, what: &str| {
        let result = func.result.unwrap_or_else(|| panic!("{what} 要有返回值"));
        let Type::Id(id) = result else {
            panic!("{what} 的返回类型不是 result，得到 {result:?}");
        };
        match &resolve.types[id].kind {
            TypeDefKind::Result(result) => {
                assert_eq!(
                    result.err.as_ref(),
                    Some(&Type::String),
                    "{what} 的错误通道要是 string"
                );
            }
            other => panic!("{what} 的返回类型不是 result，得到 {other:?}"),
        }
    };

    // logs：四个日志函数。
    let logs = interface("logs");
    for func in ["debug", "info", "warn", "error"] {
        assert!(logs.functions.contains_key(func), "logs 缺函数：{func}");
    }

    // timers：after / every 返回 scheduled（resource）、cancel 接 borrow<scheduled>。
    let timers = interface("timers");
    for func in ["after", "every", "cancel"] {
        assert!(timers.functions.contains_key(func), "timers 缺函数：{func}");
    }
    let scheduled = timers.types["scheduled"];
    assert_eq!(resolve.types[scheduled].kind, TypeDefKind::Resource);
    for func in ["after", "every"] {
        let result = timers.functions[func]
            .result
            .unwrap_or_else(|| panic!("{func} 要有返回值"));
        let Type::Id(handle_id) = result else {
            panic!("{func} 的返回类型要是 scheduled 的 own 句柄，得到 {result:?}");
        };
        match &resolve.types[handle_id].kind {
            TypeDefKind::Handle(Handle::Own(target)) => {
                assert_eq!(*target, scheduled, "{func} 要返回 own<scheduled>");
            }
            other => panic!("{func} 的返回类型要是 own<scheduled>，得到 {other:?}"),
        }
    }
    let cancel_param = &timers.functions["cancel"].params[0];
    assert_eq!(timers.functions["cancel"].params.len(), 1);
    let Type::Id(handle_id) = cancel_param.ty else {
        panic!(
            "cancel 的参数要是 borrow<scheduled>，得到 {:?}",
            cancel_param.ty
        );
    };
    match &resolve.types[handle_id].kind {
        TypeDefKind::Handle(Handle::Borrow(target)) => {
            assert_eq!(*target, scheduled, "cancel 接 borrow<scheduled>");
        }
        other => panic!("cancel 的参数要是 borrow<scheduled>，得到 {other:?}"),
    }

    // effects：register / dispose。
    let effects = interface("effects");
    assert!(effects.functions.contains_key("register"));
    assert!(effects.functions.contains_key("dispose"));

    // event-types：event-payload 变体两个分支（hello-ping / hello-pong）。
    let event_types = interface("event-types");
    let payload = event_types.types["event-payload"];
    match &resolve.types[payload].kind {
        TypeDefKind::Variant(variant) => {
            let cases: Vec<&str> = variant
                .cases
                .iter()
                .map(|case| case.name.as_str())
                .collect();
            assert_eq!(cases, ["hello-ping", "hello-pong"]);
        }
        other => panic!("event-payload 要是 variant，得到 {other:?}"),
    }

    // 服务函数统一 result<_, string>：emit / configure / start 带 string 错误通道；init / stop 无返回值。
    let events_in = interface("events-in");
    assert_result_string(&events_in.functions["emit"], "events-in::emit");
    let lifecycle = interface("lifecycle");
    assert_result_string(&lifecycle.functions["configure"], "lifecycle::configure");
    assert_result_string(&lifecycle.functions["start"], "lifecycle::start");
    assert!(
        lifecycle.functions["init"].result.is_none(),
        "init 无返回值"
    );
    assert!(
        lifecycle.functions["stop"].result.is_none(),
        "stop 无返回值"
    );

    // callbacks：run-effect / on-timer。
    let callbacks = interface("callbacks");
    assert!(callbacks.functions.contains_key("run-effect"));
    assert!(callbacks.functions.contains_key("on-timer"));

    // on-events：on-event 接一个 event-payload 参数（\`use event-types.{event-payload}\` 在 on-events 里是
    // 一条 type 别名，顺着 `TypeDefKind::Type` 链追到 event-types 的 payload）。
    fn chase_alias(resolve: &Resolve, ty: Type) -> Type {
        match ty {
            Type::Id(id) => match &resolve.types[id].kind {
                TypeDefKind::Type(inner) => chase_alias(resolve, *inner),
                _ => Type::Id(id),
            },
            other => other,
        }
    }
    let on_events = interface("on-events");
    let on_event = &on_events.functions["on-event"];
    assert_eq!(on_event.params.len(), 1);
    assert_eq!(on_event.params[0].name, "payload");
    assert_eq!(
        chase_alias(&resolve, on_event.params[0].ty),
        Type::Id(payload),
        "on-event 收 event-types 的 event-payload"
    );
}

/// AC5：guest 是**独立 workspace**（不在宿主 workspace 的 members 里），只有骨架。
#[test]
fn guest_is_a_separate_workspace_skeleton() {
    let root_manifest = include_str!("../../../Cargo.toml");
    assert!(
        root_manifest.contains("crates/cordis-wasm"),
        "cordis-wasm 是宿主 workspace 成员"
    );
    assert!(
        !root_manifest.contains("guest/cordis-plugin-sdk") && !root_manifest.contains("\"guest\""),
        "guest 不进宿主 workspace 的 members"
    );

    let guest_manifest = include_str!("../../../guest/Cargo.toml");
    assert!(guest_manifest.contains("[workspace]"));
    assert!(guest_manifest.contains("cordis-plugin-sdk"));
    assert!(guest_manifest.contains("hello"));

    let sdk_manifest = include_str!("../../../guest/cordis-plugin-sdk/Cargo.toml");
    assert!(sdk_manifest.contains("name = \"cordis-plugin-sdk\""));
    assert!(
        !sdk_manifest.contains("cordis-core"),
        "guest SDK 不依赖任何宿主 crate"
    );
    let hello_manifest = include_str!("../../../guest/hello/Cargo.toml");
    assert!(hello_manifest.contains("name = \"hello\""));
    assert!(
        hello_manifest.contains("cordis-plugin-sdk"),
        "hello 只依赖插件开发包"
    );
    assert!(
        !hello_manifest.contains("cordis-core"),
        "hello 不依赖宿主 crate"
    );
}

/// AC5：`cordis-runtime` 的 `wasm` feature 默认关（默认 feature 表里没有 wasm；`wasm = ["dep:cordis-wasm"]`）。
#[test]
fn runtime_wasm_feature_is_off_by_default() {
    let runtime_manifest = include_str!("../../../crates/cordis-runtime/Cargo.toml");
    assert!(
        runtime_manifest.contains("default = [\"std-fs\", \"std-watch\"]"),
        "默认 feature 表不含 wasm"
    );
    assert!(runtime_manifest.contains("wasm = [\"dep:cordis-wasm\"]"));
    assert!(
        runtime_manifest.contains("cordis-wasm = { path = \"../cordis-wasm\", optional = true }")
    );
}
