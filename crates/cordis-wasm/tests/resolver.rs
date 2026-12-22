//! WasmResolver 的加载流程与加载前校验（AC2 / AC4）——全部走注入的 `MemoryFileStore`，
//! 组件字节用 WAT 文本（`Component::new` 在 `wat` feature 下直接吃文本；不依赖已编好的 .wasm）。
//!
//! 判据来源：方案 §5.7、§6.1、§6.5、§7.5、§8.1 第 1–3 步与 AC2 的五类拒绝。

use std::path::Path;
use std::rc::Rc;

use cordis_core::{Context, ErrorCode, FiberState};
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::resolve::{
    plugin_factory, PluginResolver, ResolveError, ScopeKey, StaticResolver,
};
use cordis_wasm::{
    artifact_fingerprint, bind_event, Contract, Manifest, WasmConfig, WasmHost, WasmResolver,
};
use serde_json::Value;

const BASE_MANIFEST: &str = r#"manifest: 1
name: hello
version: 0.1.0
runtime: wasm-component
api: ">=0.1.0 <0.2.0"
entry: hello.wasm
subscribe: []
emit: []
capabilities: [log]
"#;

const EMPTY_COMPONENT: &str = "(component)";

const LOGS_COMPONENT: &str = r#"(component
  (import "cordis:plugin/logs@0.1.0" (instance
    (export "debug" (func (param "message" string)))
    (export "info" (func (param "message" string)))
    (export "warn" (func (param "message" string)))
    (export "error" (func (param "message" string)))
  ))
)"#;

const UNKNOWN_HOST_COMPONENT: &str = r#"(component
  (import "cordis:plugin/nope@0.1.0" (instance
    (export "ping" (func))
  ))
)"#;

const WASI_COMPONENT: &str = r#"(component
  (import "wasi:cli/stdout@0.2.0" (instance))
)"#;

const SERVICE_WITH_RESOURCE: &str = r#"(component
  (import "example:svc/api@0.1.0" (instance
    (export "scheduled" (type (sub resource)))
    (export "get" (func (result (result (error string)))))
  ))
)"#;

const SERVICE_BAD_RESULT: &str = r#"(component
  (import "example:svc/greeter@0.1.0" (instance
    (export "greet" (func (param "name" string) (result u32)))
  ))
)"#;

const SERVICE_OK_RESULT: &str = r#"(component
  (import "example:svc/greeter@0.1.0" (instance
    (export "greet" (func (param "name" string) (result (result (error string)))))
  ))
)"#;

/// 一个导出了 `cordis:plugin/on-events@0.1.0`（instance）的组件：核心模块 lift 一个 on-event 函数。
const SUBSCRIBE_COMPONENT: &str = r#"(component
  (core module $m (func (export "on-event") (param i32)))
  (core instance $i (instantiate $m))
  (type $f (func (param "payload" u32)))
  (func $f (type $f) (canon lift (core func $i "on-event")))
  (instance $inst (export "on-event" (func $f)))
  (export "cordis:plugin/on-events@0.1.0" (instance $inst))
)"#;

const EMIT_COMPONENT: &str = r#"(component
  (import "cordis:plugin/events-in@0.1.0" (instance
    (export "emit" (func (param "payload" u32) (result (result (error string)))))
  ))
)"#;

fn contract() -> Rc<Contract> {
    bind_event!(HELLO_PING: "hello/ping" => "hello-ping");
    Rc::new(Contract::builder().event(HELLO_PING).build())
}

fn host() -> Rc<WasmHost> {
    WasmHost::new(WasmConfig::default())
}

/// 预置 `/plugins/hello/manifest.yaml` + `/plugins/hello/hello.wasm` 的存储。
fn store_with(manifest: &str, component: &str) -> Rc<MemoryFileStore> {
    let store = MemoryFileStore::new();
    store.set_file("/plugins/hello/manifest.yaml", manifest);
    store.set_file_bytes("/plugins/hello/hello.wasm", component.as_bytes().to_vec());
    Rc::new(store)
}

fn resolver_with(manifest: &str, component: &str) -> Rc<WasmResolver> {
    host().resolver(store_with(manifest, component), contract())
}

/// 最小的单线程驱动（同 core 的 doctest 写法；本文件要用它把 fiber 推到收敛）。
fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    let waker: &std::task::Waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    let mut fut = Box::pin(fut);
    for _ in 0..10_000 {
        if let std::task::Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
            return value;
        }
    }
    panic!("block_on: the future did not settle within 10000 polls");
}

fn resolve_path(
    resolver: &WasmResolver,
    name: &str,
) -> Result<Rc<dyn cordis_loader::resolve::PluginFactory>, ResolveError> {
    resolver.resolve(&ScopeKey::new("/plugins"), name)
}

/// 把 `ResolveError::Other` 拆开，断言是 `wasm.*` 码出现在消息开头（§5.7：解析期错是 Other 带码）。
fn other_message(
    result: Result<Rc<dyn cordis_loader::resolve::PluginFactory>, ResolveError>,
) -> String {
    match result {
        Err(ResolveError::Other(message)) => message,
        Err(other) => panic!("期望 ResolveError::Other，得到 {other:?}"),
        Ok(_) => panic!("期望解析失败，却成功了"),
    }
}

/// AC4 / §8.1 第 1–3 步：读清单 → 读组件字节（`FileStore::read_bytes`）→ 编译 → 校验 → 给出工厂。
#[test]
fn resolve_reads_manifest_and_component_bytes_and_returns_a_factory() {
    let host = host();
    let store = store_with(BASE_MANIFEST, LOGS_COMPONENT);
    let resolver = host.resolver(store.clone(), contract());
    let scope = resolver.scope_of(Path::new("/plugins/config.yaml"));
    assert_eq!(
        scope,
        ScopeKey::new("/plugins"),
        "没有内层时 scope 根 = base 目录"
    );

    // 经 PluginResolver 入口拿到工厂。
    let factory = resolver
        .resolve(&scope, "/plugins/hello")
        .expect("合法清单 + 合法组件要能解析出工厂");
    // T4 起 spawn 装的是真适配器（`WasmPlugin`）：签名返回 `Ok(Fiber)`，fiber 名 = 清单名。
    // 这份 fixture 只 import 了 logs、没有导出 lifecycle —— 所以激活在 init 那一步就失败，
    // 错误落到 fiber（wasm.interface_missing），不是 spawn 自己报错（解析期 / 激活期分得开，§8.1）。
    let root = Context::root();
    let fiber = factory
        .spawn(&root, Value::Null)
        .expect("spawn 装 WasmPlugin");
    assert_eq!(fiber.name(), "hello");
    assert!(
        block_on(fiber.await_settled()).is_err(),
        "缺 lifecycle 导出要失败"
    );
    assert_eq!(fiber.state(), FiberState::Failed);
    let error = fiber.error().expect("fiber.error() 可读");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(
        error.message.contains("lifecycle") && error.message.contains("hello"),
        "消息指出缺的是哪个导出与哪个插件：{}",
        error.message
    );

    // 具体工厂面：清单 / 组件 / 产物指纹（从字节算出来的）都在。
    let loaded = resolver.load("/plugins/hello").expect("load");
    assert_eq!(loaded.manifest().name, "hello");
    assert_eq!(loaded.manifest().entry, "hello.wasm");
    assert_eq!(loaded.manifest().version.to_string(), "0.1.0");
    assert_eq!(
        loaded.artifact(),
        Some(artifact_fingerprint(LOGS_COMPONENT.as_bytes()).as_str()),
        "产物指纹 = 读到的组件字节的指纹（read_bytes 读回来的字节）"
    );
    assert!(
        Rc::ptr_eq(loaded.host(), &host),
        "工厂与解析器共享同一个宿主（同一份 Engine 与账本）"
    );
    let _ = loaded.component().component_type();

    // name 直接指向 manifest.yaml 也认（§5.7 的目录形态之外的一条）。
    let loaded_direct = resolver
        .load("/plugins/hello/manifest.yaml")
        .expect("直接给 manifest 路径也要能 load");
    assert_eq!(loaded_direct.manifest().name, "hello");

    // 存储读的是注入的 FileStore（`read` 读清单、`read_bytes` 读组件）。
    assert_eq!(
        store.snapshot(Path::new("/plugins/hello/manifest.yaml")),
        Some(BASE_MANIFEST.to_string())
    );
}

/// AC2 / §6.5：`api` 范围不覆盖宿主契约版本 → `wasm.api_version`（消息给插件范围 + 宿主版本）。
#[test]
fn api_range_not_covering_the_host_contract_is_wasm_api_version() {
    let manifest = BASE_MANIFEST.replace("api: \">=0.1.0 <0.2.0\"", "api: \">=0.2.0 <0.3.0\"");
    let resolver = resolver_with(&manifest, EMPTY_COMPONENT);
    let error = resolver
        .load("/plugins/hello")
        .expect_err("不覆盖 0.1.0 的范围要拒");
    assert_eq!(error.code, ErrorCode::WasmApiVersion);
    assert!(
        error.message.contains(">=0.2.0 <0.3.0"),
        "消息给插件范围：{}",
        error.message
    );
    assert!(
        error.message.contains("0.1.0"),
        "消息给宿主契约版本：{}",
        error.message
    );
    assert!(
        error.message.contains("hello"),
        "消息带插件名：{}",
        error.message
    );

    // 经 PluginResolver：ResolveError::Other，带 wasm.api_version 码（不是 ModuleNotFound）。
    let message = other_message(resolve_path(&resolver, "/plugins/hello"));
    assert!(
        message.starts_with("wasm.api_version"),
        "解析期错带码：{message}"
    );
}

/// AC2 / §8.1 ②③：组件 import 了宿主不认识的宿主接口 → `wasm.interface_missing`。
#[test]
fn unknown_host_interface_is_wasm_interface_missing() {
    let manifest = BASE_MANIFEST.replace("capabilities: [log]", "capabilities: []");
    let resolver = resolver_with(&manifest, UNKNOWN_HOST_COMPONENT);
    let error = resolver
        .load("/plugins/hello")
        .expect_err("不认识的宿主接口要拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(
        error.message.contains("cordis:plugin/nope@0.1.0"),
        "消息指出缺的是哪个接口：{}",
        error.message
    );
    assert!(error.message.contains("hello"));
}

/// AC2 / §8.1 ④：组件 import 的宿主接口没被清单 `capabilities` 覆盖 → `wasm.capability_denied`。
#[test]
fn host_import_not_covered_by_capabilities_is_wasm_capability_denied() {
    let manifest = BASE_MANIFEST.replace("capabilities: [log]", "capabilities: []");
    let resolver = resolver_with(&manifest, LOGS_COMPONENT);
    let error = resolver
        .load("/plugins/hello")
        .expect_err("缺 capability 要拒");
    assert_eq!(error.code, ErrorCode::WasmCapabilityDenied);
    assert!(
        error.message.contains("cordis:plugin/logs@0.1.0"),
        "消息指出哪个接口：{}",
        error.message
    );
    assert!(
        error.message.contains("log"),
        "消息指出要加哪一项 capability：{}",
        error.message
    );
    let message = other_message(resolve_path(&resolver, "/plugins/hello"));
    assert!(message.starts_with("wasm.capability_denied"), "{message}");

    // 同一个组件，清单声明了 log 就通过（不是组件本身的问题）。
    let ok = resolver_with(BASE_MANIFEST, LOGS_COMPONENT);
    assert!(ok.load("/plugins/hello").is_ok(), "声明了 capability 就过");
}

/// AC2 / §7.5：组件字节不是合法 component → `wasm.artifact`（消息带路径与解析错误摘要）。
#[test]
fn invalid_component_bytes_are_wasm_artifact() {
    let resolver = resolver_with(BASE_MANIFEST, "this is definitely not wasm");
    let error = resolver.load("/plugins/hello").expect_err("非法组件要拒");
    assert_eq!(error.code, ErrorCode::WasmArtifact);
    assert!(
        error.message.contains("/plugins/hello/hello.wasm"),
        "消息带路径：{}",
        error.message
    );
    let message = other_message(resolve_path(&resolver, "/plugins/hello"));
    assert!(message.starts_with("wasm.artifact"), "{message}");

    // 组件字节读不到（存储里只有清单）→ 也是 wasm.artifact。
    let store = MemoryFileStore::new();
    store.set_file("/plugins/hello/manifest.yaml", BASE_MANIFEST);
    let resolver = host().resolver(Rc::new(store), contract());
    let error = resolver
        .load("/plugins/hello")
        .expect_err("组件字节读不到要拒");
    assert_eq!(error.code, ErrorCode::WasmArtifact);
    assert!(error.message.contains("/plugins/hello/hello.wasm"));
}

/// AC2 / §6.1：清单侧失败（读不到 / 未知字段 / `entry` 越界）在解析器里都是 `wasm.manifest`。
#[test]
fn manifest_problems_are_wasm_manifest() {
    // 清单读不到。
    let store = Rc::new(MemoryFileStore::new());
    let resolver = host().resolver(store, contract());
    let error = resolver.load("/plugins/hello").expect_err("清单读不到要拒");
    assert_eq!(error.code, ErrorCode::WasmManifest);
    assert!(error.message.contains("/plugins/hello/manifest.yaml"));

    // 未知字段（清单是安全边界，§6.1）。
    let with_unknown = format!("{BASE_MANIFEST}bogus: 1\n");
    let resolver = resolver_with(&with_unknown, EMPTY_COMPONENT);
    let error = resolver.load("/plugins/hello").expect_err("未知字段要拒");
    assert_eq!(error.code, ErrorCode::WasmManifest);
    assert!(error.message.contains("bogus"));

    // entry 越界（不能跳出清单所在目录）。
    let escaping = BASE_MANIFEST.replace("entry: hello.wasm", "entry: \"../evil.wasm\"");
    let resolver = resolver_with(&escaping, EMPTY_COMPONENT);
    let error = resolver.load("/plugins/hello").expect_err("entry 越界要拒");
    assert_eq!(error.code, ErrorCode::WasmManifest);
    assert!(error.message.contains("entry"));

    // runtime 写错。
    let bad_runtime = BASE_MANIFEST.replace("runtime: wasm-component", "runtime: node");
    let resolver = resolver_with(&bad_runtime, EMPTY_COMPONENT);
    let error = resolver
        .load("/plugins/hello")
        .expect_err("runtime 写错要拒");
    assert_eq!(error.code, ErrorCode::WasmManifest);
    assert!(error.message.contains("runtime") && error.message.contains("wasm-component"));

    // 经 PluginResolver：带 wasm.manifest 码的 Other。
    let message = other_message(resolve_path(&resolver, "/plugins/hello"));
    assert!(message.starts_with("wasm.manifest"), "{message}");
}

/// §8.1 ⑤ / D-M4-25：动态服务接口含 resource → `wasm.interface_unsupported`（消息带接口全名与触发点）。
#[test]
fn service_interface_with_resource_is_wasm_interface_unsupported() {
    let resolver = resolver_with(
        &BASE_MANIFEST.replace("capabilities: [log]", "capabilities: []"),
        SERVICE_WITH_RESOURCE,
    );
    let error = resolver
        .load("/plugins/hello")
        .expect_err("含 resource 的动态接口要拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceUnsupported);
    assert!(
        error.message.contains("example:svc/api@0.1.0"),
        "消息带接口全名：{}",
        error.message
    );
    assert!(
        error.message.contains("scheduled"),
        "消息指出哪个 resource 触发的：{}",
        error.message
    );
}

/// §8.1 ⑤ / §7.5：服务函数返回类型不是 `result<_, string>`（没有 string 错误通道）→
/// `wasm.interface_unsupported`。
#[test]
fn service_function_without_string_error_channel_is_wasm_interface_unsupported() {
    let resolver = resolver_with(
        &BASE_MANIFEST.replace("capabilities: [log]", "capabilities: []"),
        SERVICE_BAD_RESULT,
    );
    let error = resolver
        .load("/plugins/hello")
        .expect_err("没有错误通道要拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceUnsupported);
    assert!(
        error.message.contains("example:svc/greeter@0.1.0"),
        "消息带接口全名：{}",
        error.message
    );
    assert!(
        error.message.contains("greet"),
        "消息指出哪个函数：{}",
        error.message
    );
}

/// 正路径：返回 `result<_, string>` 的动态服务接口能过；关掉 `dynamic_services`（D-M4-27 回退开关）
/// 时同一组件以 `wasm.interface_missing` 被拒（v1.0 的「宿主认识所有服务接口」）。
#[test]
fn dynamic_service_interfaces_pass_by_default_and_are_rejected_when_dynamic_services_is_off() {
    let manifest = BASE_MANIFEST.replace("capabilities: [log]", "capabilities: []");
    let resolver = resolver_with(&manifest, SERVICE_OK_RESULT);
    let loaded = resolver
        .load("/plugins/hello")
        .expect("result<_, string> 的动态接口要能过");
    assert_eq!(loaded.manifest().name, "hello");

    let strict = WasmHost::new(WasmConfig {
        dynamic_services: false,
        ..WasmConfig::default()
    });
    let resolver = strict.resolver(store_with(&manifest, SERVICE_OK_RESULT), contract());
    let error = resolver
        .load("/plugins/hello")
        .expect_err("dynamic_services = false 要拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(error.message.contains("example:svc/greeter@0.1.0"));
    assert!(error.message.contains("dynamic_services"));
}

/// §8.1 ⑥⑦：`subscribe` 非空要有 on-events 导出、`emit` 非空要有 events-in import，事件名要在宿主事件表里。
#[test]
fn subscribe_and_emit_require_the_matching_component_interfaces_and_known_events() {
    // subscribe 非空但组件没导出 on-events → interface_missing。
    let subscribe_manifest = BASE_MANIFEST
        .replace("subscribe: []", "subscribe: [hello/ping]")
        .replace("capabilities: [log]", "capabilities: []");
    let resolver = resolver_with(&subscribe_manifest, EMPTY_COMPONENT);
    let error = resolver
        .load("/plugins/hello")
        .expect_err("缺 on-events 导出要拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(
        error.message.contains("cordis:plugin/on-events@0.1.0"),
        "消息指出缺的接口：{}",
        error.message
    );

    // subscribe 非空 + 组件导出了 on-events → 过。
    let resolver = resolver_with(&subscribe_manifest, SUBSCRIBE_COMPONENT);
    assert!(
        resolver.load("/plugins/hello").is_ok(),
        "有 on-events 导出就过"
    );

    // 事件名不在宿主事件表里 → interface_missing（消息指出事件名）。
    let unknown_event = BASE_MANIFEST
        .replace("subscribe: []", "subscribe: [hello/nope]")
        .replace("capabilities: [log]", "capabilities: []");
    let resolver = resolver_with(&unknown_event, SUBSCRIBE_COMPONENT);
    let error = resolver.load("/plugins/hello").expect_err("未知事件名要拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(error.message.contains("hello/nope"), "{}", error.message);

    // emit 非空但组件没 import events-in → interface_missing。
    let emit_manifest = BASE_MANIFEST
        .replace("emit: []", "emit: [hello/ping]")
        .replace("capabilities: [log]", "capabilities: [event]");
    let resolver = resolver_with(&emit_manifest, EMPTY_COMPONENT);
    let error = resolver
        .load("/plugins/hello")
        .expect_err("缺 events-in import 要拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(
        error.message.contains("cordis:plugin/events-in@0.1.0"),
        "消息指出缺的接口：{}",
        error.message
    );

    // emit 非空 + 组件 import 了 events-in + 清单声明 event → 过。
    let resolver = resolver_with(&emit_manifest, EMIT_COMPONENT);
    assert!(
        resolver.load("/plugins/hello").is_ok(),
        "有 events-in import 就过"
    );
}

/// §5.7 第 1 条：先问内层原生解析器；内层 `ModuleNotFound` 且 name 是路径才走 Wasm 路径；
/// 非路径的裸名字仍回 `ModuleNotFound`（「没有这个名字」与「文件在、但不合法」分得开）。
#[test]
fn resolve_asks_the_inner_resolver_first_and_keeps_module_not_found_for_bare_names() {
    struct Native;
    impl cordis_core::Plugin for Native {
        type Config = Value;
        fn name(&self) -> &str {
            "native"
        }
        fn apply(
            self: Rc<Self>,
            _ctx: Context,
            _config: Value,
        ) -> cordis_core::LocalBoxFuture<'static, Result<(), cordis_core::CordisError>> {
            Box::pin(async { Ok(()) })
        }
    }

    let native = Rc::new(StaticResolver::new(|_: &Path| false));
    native.register("native", plugin_factory(|| Native));

    let host = host();
    let resolver = host
        .resolver(store_with(BASE_MANIFEST, EMPTY_COMPONENT), contract())
        .with_inner(native.clone());
    let scope = ScopeKey::new("/plugins");

    // 内层命中的名字回原生工厂（不碰 Wasm 路径）。
    let factory = resolver.resolve(&scope, "native").expect("内层命中的名字");
    assert!(
        factory.spawn(&Context::root(), Value::Null).is_ok(),
        "原生工厂照旧能 spawn"
    );

    // 裸名字没命中：ModuleNotFound（不是 wasm.manifest）。
    match resolver.resolve(&scope, "nope") {
        Err(ResolveError::ModuleNotFound { name }) => assert_eq!(name, "nope"),
        other => panic!("裸名字要回 ModuleNotFound，得到 {:?}", other.err()),
    }

    // 路径名字内层找不到 → 走 Wasm 路径。
    let factory = resolver
        .resolve(&scope, "/plugins/hello")
        .expect("路径走 Wasm");
    // T4 起 `spawn` 装的是真适配器：签名返回 `Ok(Fiber)`（fiber 名 = 清单名）。
    let fiber = factory
        .spawn(&Context::root(), Value::Null)
        .expect("spawn 装 WasmPlugin");
    assert_eq!(fiber.name(), "hello");

    // scope_of 委派给内层。
    assert_eq!(
        resolver.scope_of(Path::new("/plugins/config.yaml")),
        native.scope_of(Path::new("/plugins/config.yaml"))
    );
    assert!(resolver.inner().is_some());
}

/// D-M4-11 / T4 改准：组件 import `wasi:*` **放行**（guest 按 wasm32-wasip2 编，那套 std 必然带进
/// 十几个 `wasi:*` import；在加载前拒会让任何 wasm32-wasip2 插件都装不上），但宿主**一个都不绑**
/// ——「不授 WASI」的口径落在「绑不绑 + 调了就怎样」上（真调用 → `wasm.trap`，见
/// `crates/cordis-wasm/tests/adapter.rs` 的 `w_m4_12_`）。这里判三件事：
///
/// 1. `wasi:*` 的 import 不是加载前的拒绝面（`load` 通过）；
/// 2. 它也不被当成**服务接口**走动态路径检查（含 resource 的 `wasi:io/poll` 不会报
///    `wasm.interface_unsupported`）；
/// 3. 清单 `capabilities` 不必为 `wasi:*` 声明任何能力（它不是宿主给的能力，是 guest 自带的 std）。
///
/// **口径变更记录**（T3 的这条用例原本要求 `wasm.interface_missing` + 「WASI is not granted」）：
/// T4 落地真组件时发现 `--target wasm32-wasip2` 的 std 必然带 16 个 `wasi:*` import，两条要求
/// 互斥；按「不授 WASI」的本意把落点从「import 层拒」挪到「能力层不绑 + 调用即 trap」。
#[test]
fn wasi_imports_are_accepted_but_never_granted() {
    let manifest = BASE_MANIFEST.replace("capabilities: [log]", "capabilities: []");
    let resolver = resolver_with(&manifest, WASI_COMPONENT);
    let factory = resolver
        .load("/plugins/hello")
        .expect("wasi:* 的 import 放行（不授能力落在宿主侧：不绑 + 调用即 trap）");
    assert_eq!(factory.manifest().name, "hello", "拿到的还是这份清单的工厂");

    // ② 不走动态服务接口那条路：含 resource 的 wasi:io/poll 也不该报 interface_unsupported。
    let with_resource = WASI_COMPONENT.replace(
        "(import \"wasi:cli/stdout@0.2.0\" (instance))",
        "(import \"wasi:io/poll@0.2.12\" (instance (export \"pollable\" (type (sub resource))) (export \"poll\" (func (param \"list\" (list u32)) (result (list u32))))))",
    );
    assert_ne!(
        with_resource, WASI_COMPONENT,
        "测试要真的换成含 resource 的 wasi import"
    );
    let resolver = resolver_with(&manifest, &with_resource);
    assert!(
        resolver.load("/plugins/hello").is_ok(),
        "wasi:* 的接口不进动态路径检查（不报 wasm.interface_unsupported）"
    );
}

/// 评审 minor 3：清单允许 `entry: ./hello.wasm`，解析器要把 CurDir 段剔掉再拼路径（归一成
/// `<dir>/hello.wasm`）——读得到归一后的键，缺组件时错误消息里的路径也不带 `/./`。
#[test]
fn manifest_entry_with_curdir_prefix_is_read_from_the_normalized_path() {
    let manifest = BASE_MANIFEST.replace("entry: hello.wasm", "entry: \"./hello.wasm\"");
    // 存储里只有归一后的键：/plugins/hello/hello.wasm（没有 "/./" 那条）。
    let store = MemoryFileStore::new();
    store.set_file("/plugins/hello/manifest.yaml", &manifest);
    store.set_file_bytes(
        "/plugins/hello/hello.wasm",
        LOGS_COMPONENT.as_bytes().to_vec(),
    );
    let resolver = host().resolver(Rc::new(store), contract());
    let loaded = resolver
        .load("/plugins/hello")
        .expect("`./hello.wasm` 要能按归一后的路径读到");
    assert_eq!(
        loaded.manifest().entry,
        "./hello.wasm",
        "清单原文保留（不改写清单，只在拼读路径时归一）"
    );
    assert_eq!(
        loaded.artifact(),
        Some(artifact_fingerprint(LOGS_COMPONENT.as_bytes()).as_str())
    );

    // 组件缺字节：错误消息里的路径是归一后的（没有 `/./`）。
    let store = MemoryFileStore::new();
    store.set_file("/plugins/hello/manifest.yaml", &manifest);
    let resolver = host().resolver(Rc::new(store), contract());
    let error = resolver.load("/plugins/hello").expect_err("组件缺字节要拒");
    assert_eq!(error.code, ErrorCode::WasmArtifact);
    assert!(
        error.message.contains("/plugins/hello/hello.wasm"),
        "路径要归一：{}",
        error.message
    );
    assert!(
        !error.message.contains("/./"),
        "错误消息里不该出现 /./：{}",
        error.message
    );
}

/// `WasmHost::factory`（§7.3）能直接拿现成清单 + 组件建工厂；没有字节面，产物指纹是 `None`。
#[test]
fn host_factory_wraps_manifest_and_component_without_byte_fingerprint() {
    let host = host();
    let manifest = Manifest::parse(BASE_MANIFEST, "/p/manifest.yaml").expect("清单");
    let component = cordis_wasm::Component::new(host.engine(), EMPTY_COMPONENT).expect("组件");
    let factory = host.factory(manifest, component, contract());
    // T4 起 `spawn` 装的是真适配器（`WasmPlugin`），返回 `Ok(Fiber)`；这条 `(component)` 空组件
    // 没有 lifecycle 导出，所以激活失败、fiber 名仍是清单名。
    let fiber = factory
        .spawn(&Context::root(), Value::Null)
        .expect("spawn 装 WasmPlugin");
    assert_eq!(fiber.name(), "hello");
}

/// 存储里 `read` 失败（不是 NotFound）也要归 `wasm.manifest`，不静默。
#[test]
fn manifest_read_failures_are_wasm_manifest() {
    let store = MemoryFileStore::new();
    store.set_file("/plugins/hello/manifest.yaml", BASE_MANIFEST);
    store.fail_next_read(cordis_loader::fs::FileError::PermissionDenied);
    let resolver = host().resolver(Rc::new(store), contract());
    let error = resolver.load("/plugins/hello").expect_err("读失败要拒");
    assert_eq!(error.code, ErrorCode::WasmManifest);
    assert!(
        error.message.contains("permission denied"),
        "{}",
        error.message
    );
}
