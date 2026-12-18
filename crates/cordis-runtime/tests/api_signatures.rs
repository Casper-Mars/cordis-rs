//! 签名用例：API-9 / API-10 / API-11（设计 §7.1 的关键签名、§7.4 的 D-M1-02 / D-M1-03 / D-M1-15）。
//!
//! 这些是**编译期**用例：类型不对就编译不过；末尾再用一次真实流程把签名走一遍。

use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use cordis_core::{Context, CordisError, FiberState, LocalBoxFuture, LogLevel, LogSink};
use cordis_runtime::{yield_now, Runtime, RuntimeBuilder, RuntimeConfig, RuntimeHandle};
use serde_json::Value;

// ---------- API-9：Runtime 的签名 ----------

fn assert_builder_shape() {
    // Runtime::builder(RuntimeConfig) -> RuntimeBuilder
    let _: fn(RuntimeConfig) -> RuntimeBuilder = Runtime::builder;
    // RuntimeBuilder::build(self) -> Result<Runtime, CordisError>
    let _: fn(RuntimeBuilder) -> Result<Runtime, CordisError> = RuntimeBuilder::build;
    // 配置可以在 builder 上再换一次
    let _: fn(RuntimeBuilder, RuntimeConfig) -> RuntimeBuilder = RuntimeBuilder::config;
}

fn assert_runtime_shape() {
    // Runtime::handle(&self) -> RuntimeHandle
    let _: fn(&Runtime) -> RuntimeHandle = Runtime::handle;
    // D-M1-02：Runtime::root_context(&self) -> Context
    let _: fn(&Runtime) -> Context = Runtime::root_context;
    // 日志 sink 的接线入口（API-8 的运行时侧）
    let _: fn(&Runtime, Rc<dyn LogSink>) = Runtime::install_log_sink;
}

/// `Runtime::shutdown` 返回「输出为 () 的未来」（§7.1 的签名示意）。
fn assert_runtime_shutdown(runtime: &Runtime) -> impl Future<Output = ()> + 'static {
    runtime.shutdown()
}

// ---------- API-10：RuntimeHandle 的签名 ----------

// 这里刻意把完整签名写出来：签名用例要的就是这个「复杂类型」（`clippy::type_complexity` 关掉）。
#[allow(clippy::type_complexity)]
fn assert_handle_shape() {
    // spawn_local(fut: impl Future<Output = ()> + 'static) -> Result<(), CordisError>
    let _: fn(&RuntimeHandle, LocalBoxFuture<'static, ()>) -> Result<(), CordisError> =
        RuntimeHandle::spawn_local::<LocalBoxFuture<'static, ()>>;
    // run_on_reactor(f: impl FnOnce() + 'static) -> Result<(), CordisError>
    let _: fn(&RuntimeHandle, fn()) -> Result<(), CordisError> =
        RuntimeHandle::run_on_reactor::<fn()>;
    // block_on<F: Future>(&self, fut: F) -> Result<F::Output, CordisError>
    let _: fn(&RuntimeHandle, std::future::Ready<u8>) -> Result<u8, CordisError> =
        RuntimeHandle::block_on::<std::future::Ready<u8>>;
}

/// `block_on` 的输出就是被包未来的输出（不是 `Result<(), _>`）。
fn assert_block_on_output<F: Future>(
    handle: &RuntimeHandle,
    fut: F,
) -> Result<F::Output, CordisError> {
    handle.block_on(fut)
}

/// `handle.shutdown()` 返回「输出为 () 的未来」（§7.1 的签名示意）。
fn assert_handle_shutdown(handle: &RuntimeHandle) -> impl Future<Output = ()> + 'static {
    handle.shutdown()
}

/// 带总超时的关闭是额外公开 API（D-M1-19 口径）：同样是「输出为 () 的未来」。
fn assert_handle_shutdown_timeout(
    handle: &RuntimeHandle,
    timeout: Duration,
) -> impl Future<Output = ()> + 'static {
    handle.shutdown_timeout(timeout)
}

/// 公开类型都带 `Debug`（crate 根的 `deny(missing_debug_implementations)` 就是这条门）。
fn assert_public_types_are_debug() {
    fn debug<T: std::fmt::Debug>() {}
    debug::<Runtime>();
    debug::<RuntimeBuilder>();
    debug::<RuntimeHandle>();
    debug::<RuntimeConfig>();
}

/// API-10 的错线程路径要可测：句柄必须是 `Send + Sync + Clone` 的纯数据。
fn assert_handle_is_send_sync_clone() {
    fn send_sync<T: Send + Sync>() {}
    fn clone<T: Clone>() {}
    send_sync::<RuntimeHandle>();
    clone::<RuntimeHandle>();
}

// ---------- API-11：RuntimeConfig 的签名 ----------

fn assert_config_shape() {
    // 字段直达（宿主用结构体字面量写配置）
    let config = RuntimeConfig {
        log_level: LogLevel::Warn,
    };
    assert_eq!(config.log_level, LogLevel::Warn);
    // D-M1-03：M1 只有 log_level 一个字段，默认是 info（§9.2）
    assert_eq!(RuntimeConfig::default().log_level, LogLevel::Info);
    assert_eq!(RuntimeConfig::new().log_level, LogLevel::Info);
    assert_eq!(
        RuntimeConfig::new()
            .with_log_level(LogLevel::Debug)
            .log_level,
        LogLevel::Debug
    );
    // 配置是纯数据（可以离开内核线程、可以 Copy）
    let copied = config;
    assert_eq!(copied, config);
    let _: RuntimeConfig = config;
}

/// 上面的签名断言都跑一遍（它们本身是编译期检查，这里只保证用例被执行）。
#[test]
fn api_9_api_10_api_11_signatures_hold() {
    assert_config_shape();
    assert_builder_shape();
    assert_runtime_shape();
    assert_handle_shape();
    assert_handle_is_send_sync_clone();
    assert_public_types_are_debug();
}

/// 真实流程走一遍 API-9：builder → root_context → handle → block_on → shutdown。
#[test]
fn api_9_flow_builds_sets_up_and_shuts_down() {
    let runtime = Runtime::builder(RuntimeConfig::default())
        .build()
        .expect("建 Runtime");
    assert!(format!("{runtime:?}").contains("Runtime"));

    let handle = runtime.handle();
    let root = runtime.root_context();

    // 宿主装自己的插件（API-3）
    let fiber = root
        .plugin(
            support::TestPlugin::new("api-9-flow", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .expect("装插件");
    let settled: Result<(), CordisError> =
        assert_block_on_output(&handle, fiber.await_settled()).expect("驱动");
    assert!(settled.is_ok());
    assert_eq!(fiber.state(), FiberState::Active);

    // 三个入口与两个关闭入口的签名都在
    // 三个关闭入口的未来都在（这里只验它们造得出来；真正 await 的是最后那个 shutdown）
    drop(assert_runtime_shutdown(&runtime));
    drop(assert_handle_shutdown(&handle));
    drop(assert_handle_shutdown_timeout(
        &handle,
        Duration::from_millis(50),
    ));

    handle.block_on(handle.shutdown()).expect("驱动关闭");
    assert_eq!(fiber.state(), FiberState::Disposed);
}

/// 额外公开的驱动辅助（D-M1-19 口径）：`yield_now()` 让出一次逻辑环——宿主没有 tokio 依赖时
/// 用它把投在环上的活跑一轮。
fn assert_yield_now_shape() -> impl Future<Output = ()> + 'static {
    yield_now()
}

/// `yield_now()` 真的驱动一轮：投在环上的闭包在 `block_on(yield_now())` 之后跑掉。
#[test]
fn yield_now_drives_one_round_of_the_reactor() {
    let runtime = Runtime::builder(RuntimeConfig::default())
        .build()
        .expect("建 Runtime");
    let handle = runtime.handle();
    let ran = Rc::new(Cell::new(false));
    let ran_in = ran.clone();
    handle
        .run_on_reactor(move || ran_in.set(true))
        .expect("投闭包");
    assert!(!ran.get(), "投出去不等于立刻跑（环还没被驱动）");
    handle.block_on(yield_now()).expect("驱动一轮");
    assert!(ran.get(), "yield_now 驱动了一轮，闭包跑了");
    drop(assert_yield_now_shape());
}

mod support;
