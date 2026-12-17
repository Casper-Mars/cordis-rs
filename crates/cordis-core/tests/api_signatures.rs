//! 签名用例：API-1 / API-3 / API-4 / API-6 / API-7 / API-8 / API-17。
//!
//! 形态对得上 docs/tech/m1-kernel-design-v1.1.md §7.1 的签名与 §7.4 的改名：
//! - D-M1-01：`ctx.get` 返回 `Rc<T>`（`get` 属服务卡，这里只钉 `Context` 的树入口）；
//! - API-6：`await()` 改名 `await_settled()`；
//! - D-M1-05：`effect_async` 与显式 `EffectScope`；
//! - API-8：`ctx.logger(name) -> Logger`。
//!
//! 这些是**编译期**用例：类型不对就编译不过。

mod support;

use std::rc::Rc;

use cordis_core::{
    Config, ConfigError, Context, CordisError, Disposer, EffectScope, ErrorCode, Fiber, FiberState,
    Inject, InterceptValue, Label, LocalBoxFuture, LocalSpawner, Logger, LogLevel, ServiceName,
};
use serde_json::Value;

// ---------- API-7：Config trait（校验 + 默认值的最小形态） ----------

#[derive(Clone)]
struct DemoConfig {
    enabled: bool,
}

impl Config for DemoConfig {
    fn validate(raw: &Value) -> Result<Self, ConfigError> {
        match raw.get("enabled") {
            Some(Value::Bool(enabled)) => Ok(Self { enabled: *enabled }),
            Some(_) => Err(ConfigError::new("enabled 必须是布尔")),
            None => Ok(Self { enabled: true }),
        }
    }
}

fn assert_config_shape<C: Config>() {
    // fn validate(raw: &Value) -> Result<Self, ConfigError>
    let _: fn(&Value) -> Result<C, ConfigError> = C::validate;
}

// ---------- API-3：Plugin trait 的签名 ----------

struct SignaturePlugin;

impl cordis_core::Plugin for SignaturePlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "signature-plugin"
    }

    fn inject(&self) -> Inject {
        Inject::none()
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Self::Config,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            ctx.effect("signature-probe", |_scope| Ok(Disposer::noop()))?;
            Ok(())
        })
    }
}

trait PluginShape: cordis_core::Plugin {
    fn check() {
        let _: fn(&Self) -> &str = Self::name;
        let _: fn(&Self) -> Inject = Self::inject;
    }
}

impl<T: cordis_core::Plugin> PluginShape for T {}

// ---------- API-6：Fiber 的签名 ----------

fn assert_await_settled(fiber: &Fiber) -> impl std::future::Future<Output = Result<(), CordisError>> + 'static {
    fiber.await_settled()
}

fn assert_restart(fiber: &Fiber) -> impl std::future::Future<Output = Result<(), CordisError>> + 'static {
    fiber.restart()
}

fn assert_update(
    fiber: &Fiber,
    config: Value,
) -> impl std::future::Future<Output = Result<(), CordisError>> + 'static {
    fiber.update(config)
}

fn assert_dispose(fiber: &Fiber) -> impl std::future::Future<Output = ()> + 'static {
    fiber.dispose()
}

// ---------- LocalSpawner：API-10 的内核侧形态 ----------

struct NullSpawner;

impl LocalSpawner for NullSpawner {
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError> {
        // 只做签名检查：任务直接丢掉。
        drop(task);
        Ok(())
    }
}

/// 编译期签名用例（只断言类型，不断言行为）。
#[test]
fn api_signatures_match_design_v1_1() {
    // API-1：Context::root / extend / isolate / intercept（root_with_spawner 是执行器注入点）
    let _: fn() -> Context = Context::root;
    let _: fn(&Context) -> Context = Context::extend;
    let _: fn(&Context, ServiceName, Option<Label>) -> Context = Context::isolate;
    let _: fn(&Context, ServiceName, InterceptValue) -> Context = Context::intercept;
    let _: fn(Rc<dyn LocalSpawner>) -> Context = Context::root_with_spawner;
    let _: fn(&Context) -> Fiber = Context::fiber;

    // API-3：ctx.plugin / ctx.inject
    let _: fn(&Context, SignaturePlugin, Value) -> Result<Fiber, CordisError> =
        Context::plugin::<SignaturePlugin>;
    let _: fn(
        &Context,
        Inject,
        fn(Context) -> LocalBoxFuture<'static, Result<(), CordisError>>,
    ) -> Result<Fiber, CordisError> =
        Context::inject::<fn(Context) -> LocalBoxFuture<'static, Result<(), CordisError>>>;
    // apply(self: Rc<Self>, ctx, config) -> LocalBoxFuture<Result<(), CordisError>>
    let _: fn(
        Rc<SignaturePlugin>,
        Context,
        Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> =
        <SignaturePlugin as cordis_core::Plugin>::apply;

    // API-4：ctx.effect / ctx.effect_async / EffectScope
    let _: fn(
        &Context,
        &str,
        fn(&EffectScope) -> Result<Disposer, CordisError>,
    ) -> Result<Disposer, CordisError> =
        Context::effect::<fn(&EffectScope) -> Result<Disposer, CordisError>>;
    // 注册门要能被调用方观察到（M1）：effect_async 与 effect 一样返回 Result。
    let _: fn(
        &Context,
        &str,
        std::future::Ready<Result<Disposer, CordisError>>,
    ) -> Result<Disposer, CordisError> =
        Context::effect_async::<std::future::Ready<Result<Disposer, CordisError>>>;
    let _: fn(&EffectScope, &str, fn(&EffectScope) -> Result<Disposer, CordisError>) -> Result<Disposer, CordisError> =
        EffectScope::effect::<fn(&EffectScope) -> Result<Disposer, CordisError>>;
    let _: fn(
        &EffectScope,
        &str,
        std::future::Ready<Result<Disposer, CordisError>>,
    ) -> Result<Disposer, CordisError> =
        EffectScope::effect_async::<std::future::Ready<Result<Disposer, CordisError>>>;
    let _: fn(&EffectScope) -> &str = EffectScope::label;
    let _: fn(&Disposer) -> cordis_core::DisposerFuture = Disposer::dispose;

    // API-6：Fiber 的 state / error / await_settled / restart / update / dispose
    let _: fn(&Fiber) -> FiberState = Fiber::state;
    let _: fn(&Fiber) -> Option<CordisError> = Fiber::error;
    let _: fn(&Fiber) -> Option<u64> = Fiber::uid;
    let _ = assert_await_settled;
    let _ = assert_restart;
    let _ = assert_update;
    let _ = assert_dispose;
    fn assert_fiber_is_clone<T: Clone>() {}
    assert_fiber_is_clone::<Fiber>();

    // API-7：Config trait
    assert_config_shape::<DemoConfig>();
    assert_config_shape::<Value>();

    // API-8：ctx.logger(name) -> Logger（四级）
    let _: fn(&Context, &str) -> Logger = Context::logger;
    fn assert_logger_shape(logger: &Logger) {
        logger.error("e");
        logger.warn("w");
        logger.info("i");
        logger.debug("d");
        logger.log(LogLevel::Info, String::from("m"));
        let _: &str = logger.name();
    }
    let _ = assert_logger_shape;
    let _: fn(&Context, Rc<dyn cordis_core::LogSink>) = Context::install_log_sink;

    // API-17：CordisError / ErrorCode
    fn assert_error_shape() {
        let error = CordisError::new(ErrorCode::LifecycleInactiveEffect, "message");
        let _: ErrorCode = error.code;
        let _: String = error.message;
        let _: Vec<String> = error.details;
        let _: CordisError = error.clone().with_detail("detail");
        fn assert_send_sync<T: Send + Sync + 'static>() {}
        assert_send_sync::<CordisError>();
        assert_send_sync::<ErrorCode>();
        let _: fn(ErrorCode) -> &'static str = ErrorCode::as_str;
    }
    let _ = assert_error_shape;

    // 插件形态检查（Plugin trait 的方法签名）
    SignaturePlugin::check();
    fn check_generic<P: cordis_core::Plugin>() {
        P::check();
    }
    check_generic::<SignaturePlugin>();

    // LocalSpawner 必须是对象安全的（`Rc<dyn LocalSpawner>`）
    let _: Rc<dyn LocalSpawner> = Rc::new(NullSpawner);
}

/// 签名不是死代码：按上面的形状真的跑一遍（§7.4 的四条改名各走一次）。
#[test]
fn api_signatures_are_usable_end_to_end() {
    // 测试侧的最小驱动实现 `LocalSpawner`（core 只声明 trait，不带执行器，M3）
    let driver = support::TestDriver::new();
    let root = driver.context();
    let logger = root.logger("api-signatures");
    logger.info("start");

    // API-3 + API-6：plugin → await_settled（不是 await）
    let fiber = root
        .plugin(SignaturePlugin, Value::Null)
        .expect("插件装载成功");
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active);

    // API-1：作用域树
    let scoped = root.isolate("svc".into(), None).intercept("svc".into(), Rc::new(1u32));
    assert!(scoped.scope_label("svc").is_some());

    // API-4：同步 effect + 异步 effect（D-M1-05 的 EffectScope 与 effect_async）
    let sync_disposer = root
        .effect("api-sync", |_scope| Ok(Disposer::noop()))
        .expect("同步 effect");
    let async_disposer = root
        .effect_async("api-async", async { Ok(Disposer::noop()) })
        .expect("异步 effect 注册成功（注册门拒绝时是 Err，见 M1）");
    assert!(!sync_disposer.is_disposed());
    assert!(!async_disposer.is_disposed());

    // API-7：配置校验失败 → config.invalid
    let good = DemoConfig::validate(&serde_json::json!({"enabled": false})).expect("缺省与显式值都合法");
    assert!(!good.enabled);
    let bad = DemoConfig::validate(&serde_json::json!({"enabled": "nope"}));
    assert!(bad.is_err());
    assert_eq!(
        CordisError::from(bad.err().unwrap()).code,
        ErrorCode::ConfigInvalid
    );

    // API-17：错误码可机读
    assert_eq!(
        ErrorCode::LifecycleInactiveEffect.as_str(),
        "lifecycle.inactive_effect"
    );

    // API-6：restart / update / dispose
    assert!(driver.block_on(fiber.restart()).is_ok());
    assert!(driver.block_on(fiber.update(serde_json::json!({"v": 1}))).is_ok());
    driver.block_on(fiber.dispose());
    assert_eq!(fiber.state(), FiberState::Disposed);
}
