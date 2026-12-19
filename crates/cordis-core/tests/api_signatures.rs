//! 签名用例：API-1 / API-2 / API-3 / API-4 / API-5 / API-6 / API-7 / API-8 / API-17。
//!
//! 形态对得上 docs/tech/m1-kernel-design-v1.1.md §7.1 的签名与 §7.4 的改名：
//! - D-M1-01：`ctx.get` 返回 `Rc<T>`（服务表落地：API-2 的签名在本文件末尾钉住）；
//! - API-6：`await()` 改名 `await_settled()`；
//! - D-M1-05：`effect_async` 与显式 `EffectScope`；
//! - API-8：`ctx.logger(name) -> Logger`；
//! - API-5 / D-M1-06 / D-M1-07：事件用类型化描述符 `Event<T>`、hook 分 plain / query /
//!   waterfall 三形态、派发带显式 `EventScope`（没有 thisArg）。
//!
//! 这些是**编译期**用例：类型不对就编译不过。

mod support;

use std::rc::Rc;

use std::any::Any;

use cordis_core::internal;
use cordis_core::schema::{ConfigPath, ResolveOptions, ResolvedConfig, SchemaNode, VolatileHandle};
use cordis_core::{
    Config, ConfigOps, Context, CordisError, Disposer, EffectScope, EmitError, ErrorCode, Event,
    EventScope, Fiber, FiberState, Hook, HookOptions, Inject, InterceptValue, Label,
    LocalBoxFuture, LocalSpawner, LogLevel, Logger, Next, ServiceKey, ServiceName, ValidationError,
};
use serde_json::Value;

// ---------- API-7：Config trait（校验 + 默认值的最小形态） ----------

#[derive(Clone)]
struct DemoConfig {
    enabled: bool,
}

impl Config for DemoConfig {
    fn validate(raw: &Value) -> Result<Self, ValidationError> {
        match raw.get("enabled") {
            Some(Value::Bool(enabled)) => Ok(Self { enabled: *enabled }),
            Some(_) => Err(ValidationError::new("enabled 必须是布尔")),
            None => Ok(Self { enabled: true }),
        }
    }
}

/// `ctx.inject` 的匿名插件体形状。
type InjectApply = fn(Context) -> LocalBoxFuture<'static, Result<(), CordisError>>;
/// API-2 的 provide 形状：`(&Context, ServiceKey<T>, Rc<T>) -> Result<Disposer, CordisError>`。
type ProvideFn = fn(&Context, ServiceKey<u32>, Rc<u32>) -> Result<Disposer, CordisError>;
/// API-2 的 provide（带可用性谓词，K3 的 `impl.check`）形状。
type ProvideCheckedFn =
    fn(&Context, ServiceKey<u32>, Rc<u32>, fn(&u32) -> bool) -> Result<Disposer, CordisError>;
/// 同步 effect 的 init 形状（`ctx.effect` / `EffectScope::effect`）。
type EffectInit = fn(&EffectScope) -> Result<Disposer, CordisError>;
/// 异步 effect 的 init 形状（`ctx.effect_async` / `EffectScope::effect_async`）。
type EffectAsyncInit = std::future::Ready<Result<Disposer, CordisError>>;
/// `Plugin::apply` 的形状：`self: Rc<Self>, ctx, config` → 一段 `!Send` 未来。
type PluginApply =
    fn(Rc<SignaturePlugin>, Context, Value) -> LocalBoxFuture<'static, Result<(), CordisError>>;

fn assert_config_shape<C: Config>() {
    // API-7（v1.4）：五个方法的 fn 指针形状（schema / validate / to_raw / simplify / volatile_refs）
    let _: fn() -> SchemaNode = C::schema;
    let _: fn(&Value) -> Result<C, ValidationError> = C::validate;
    let _: fn(&C) -> Value = C::to_raw;
    let _: fn(&C) -> Value = C::simplify;
    let _: fn(&C) -> Vec<(ConfigPath, VolatileHandle)> = C::volatile_refs;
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

fn assert_await_settled(
    fiber: &Fiber,
) -> impl std::future::Future<Output = Result<(), CordisError>> + 'static {
    fiber.await_settled()
}

fn assert_restart(
    fiber: &Fiber,
) -> impl std::future::Future<Output = Result<(), CordisError>> + 'static {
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

    // API-2：ServiceKey<T> / provide / get / service（K2；D-M1-01：get 返回 Rc<T>）
    let key: ServiceKey<u32> = ServiceKey::new("api-signature/u32");
    let _: &'static str = key.name();
    fn assert_service_key_shape<T: Copy + Clone + std::fmt::Debug>() {}
    assert_service_key_shape::<ServiceKey<u32>>();
    let _: ProvideFn = Context::provide::<u32>;
    let _: fn(&Context, &ServiceKey<u32>) -> Option<Rc<u32>> = Context::get::<u32>;
    let _: fn(&Context, &str) -> Option<Rc<dyn Any>> = Context::service;
    // 带可用性谓词的 provide（K3 的 impl.check；D-M1-19 的额外公开 API）
    let _: ProvideCheckedFn = Context::provide_with_check::<u32>;

    // API-3：ctx.plugin / ctx.inject
    let _: fn(&Context, SignaturePlugin, Value) -> Result<Fiber, CordisError> =
        Context::plugin::<SignaturePlugin>;
    let _: fn(&Context, Inject, InjectApply) -> Result<Fiber, CordisError> =
        Context::inject::<InjectApply>;
    // apply(self: Rc<Self>, ctx, config) -> LocalBoxFuture<Result<(), CordisError>>
    let _: PluginApply = <SignaturePlugin as cordis_core::Plugin>::apply;

    // API-4：ctx.effect / ctx.effect_async / EffectScope
    let _: fn(&Context, &str, EffectInit) -> Result<Disposer, CordisError> =
        Context::effect::<EffectInit>;
    // 注册门要能被调用方观察到（M1）：effect_async 与 effect 一样返回 Result。
    let _: fn(&Context, &str, EffectAsyncInit) -> Result<Disposer, CordisError> =
        Context::effect_async::<EffectAsyncInit>;
    let _: fn(&EffectScope, &str, EffectInit) -> Result<Disposer, CordisError> =
        EffectScope::effect::<EffectInit>;
    let _: fn(&EffectScope, &str, EffectAsyncInit) -> Result<Disposer, CordisError> =
        EffectScope::effect_async::<EffectAsyncInit>;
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

    // API-19：配置两段式（M2）—— resolve_config / config_raw / config_effective / config_ops
    // 与 ConfigOps 五操作（D-M2-13、设计 §5.4）。
    let _: fn(&Fiber, &Value) -> Result<ResolvedConfig, ValidationError> = Fiber::resolve_config;
    let _: fn(&Fiber) -> Value = Fiber::config_raw;
    let _: fn(&Fiber) -> Option<Value> = Fiber::config_effective;
    let _: fn(&Fiber) -> Option<Rc<ConfigOps>> = Fiber::config_ops;
    fn assert_config_ops_shape(ops: &ConfigOps) {
        let _: &SchemaNode = ops.schema();
        let _: Result<Rc<dyn Any>, ValidationError> =
            ops.resolve(&Value::Null, &ResolveOptions::default());
        let typed: Rc<dyn Any> = Rc::new(0u32);
        let _: Value = ops.export(&typed);
        let _: Value = ops.simplify(&typed);
        let _: Vec<(ConfigPath, VolatileHandle)> = ops.volatile_refs(&typed);
    }
    let _ = assert_config_ops_shape;
    fn assert_resolved_config_shape(resolved: &ResolvedConfig) {
        let _: Rc<dyn Any> = resolved.typed_any();
        let _: &Value = resolved.ordinary();
        let _: &[(ConfigPath, VolatileHandle)] = resolved.refs();
        let _: &Value = resolved.effective_raw();
    }
    let _ = assert_resolved_config_shape;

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

// ---------- API-5：事件与派发（K8、K9；D-M1-06 三形态、D-M1-07 显式 EventScope） ----------

/// 本文件用的事件参数类型。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Ping {
    n: i32,
}

/// plain hook 的形状：`Fn(&T) -> Result<(), CordisError>`。
type PlainFn = fn(&Ping) -> Result<(), CordisError>;
/// query hook 的形状：`Fn(&T) -> Result<Option<R>, CordisError>`（`Some` 即 bail 值）。
type QueryFn = fn(&Ping) -> Result<Option<i32>, CordisError>;
/// waterfall hook 的形状：`Fn(&T, Next<R>) -> Result<R, CordisError>`。
type WaterfallFn = fn(&Ping, Next<i32>) -> Result<i32, CordisError>;

#[test]
fn api5_event_signatures_match_the_contract() {
    // 事件描述符（D-M1-06）：名字是 `&'static str`，句柄是 `Copy` 的轻量值
    let event: Event<Ping> = Event::new("api-signature/ping");
    let _: &'static str = event.name();
    fn assert_event_shape<T: Copy + Clone + std::fmt::Debug>() {}
    assert_event_shape::<Event<Ping>>();

    // 三形态（D-M1-06）：一份 hook 列表服务全部派发方式
    let _: fn(PlainFn) -> Hook<Ping> = Hook::plain::<PlainFn>;
    let _: fn(QueryFn) -> Hook<Ping> = Hook::query::<i32, QueryFn>;
    let _: fn(WaterfallFn) -> Hook<Ping> = Hook::waterfall::<i32, WaterfallFn>;
    fn assert_clone_debug<T: Clone + std::fmt::Debug>() {}
    assert_clone_debug::<cordis_core::HookForm>();
    fn assert_hook_shape<T: std::fmt::Debug>() {}
    assert_hook_shape::<Hook<Ping>>();
    let _: fn(&Next<i32>) -> Result<i32, CordisError> = Next::call;

    // 注册（API-5：on / once，外加带 prepend / global 的 on_with）
    type RegisterFn = fn(&Context, Event<Ping>, Hook<Ping>) -> Result<Disposer, CordisError>;
    type RegisterWithFn =
        fn(&Context, Event<Ping>, Hook<Ping>, HookOptions) -> Result<Disposer, CordisError>;
    let _: RegisterFn = Context::on::<Ping>;
    let _: RegisterFn = Context::once::<Ping>;
    let _: RegisterWithFn = Context::on_with::<Ping>;
    let _: fn() -> HookOptions = HookOptions::new;
    let _: fn(HookOptions) -> HookOptions = HookOptions::prepend;
    let _: fn(HookOptions) -> HookOptions = HookOptions::global;

    // 派发（API-5：emit / bail 是可取函数指针的同步入口）
    type EmitFn = fn(&Context, &Event<Ping>, Ping, EventScope) -> Result<(), EmitError>;
    type BailFn = fn(&Context, &Event<Ping>, Ping, EventScope) -> Result<Option<i32>, EmitError>;
    let _: EmitFn = Context::emit::<Ping>;
    let _: BailFn = Context::bail::<Ping, i32>;
    // parallel / serial / waterfall / waterfall_async 返回 impl Future：按形状钉一遍
    fn assert_parallel(
        ctx: &Context,
        event: &Event<Ping>,
        payload: Ping,
        scope: EventScope,
    ) -> impl std::future::Future<Output = Result<(), EmitError>> + 'static {
        ctx.parallel(event, payload, scope)
    }
    fn assert_serial(
        ctx: &Context,
        event: &Event<Ping>,
        payload: Ping,
        scope: EventScope,
    ) -> impl std::future::Future<Output = Result<Option<i32>, EmitError>> + 'static {
        ctx.serial::<Ping, i32>(event, payload, scope)
    }
    fn assert_waterfall(
        ctx: &Context,
        event: &Event<Ping>,
        payload: Ping,
        scope: EventScope,
    ) -> Result<i32, CordisError> {
        ctx.waterfall(event, payload, scope, || 0)
    }
    fn assert_waterfall_async(
        ctx: &Context,
        event: &Event<Ping>,
        payload: Ping,
        scope: EventScope,
    ) -> impl std::future::Future<Output = Result<i32, CordisError>> + 'static {
        ctx.waterfall_async(event, payload, scope, || 0)
    }
    let _ = (
        assert_parallel,
        assert_serial,
        assert_waterfall,
        assert_waterfall_async,
    );

    // EventScope（D-M1-07）：显式作用域，没有 thisArg
    let _: EventScope = EventScope::Unfiltered;
    let filtered = EventScope::Filtered {
        ctx: Context::root(),
    };
    fn assert_scope_shape<T: Clone + std::fmt::Debug>() {}
    assert_scope_shape::<EventScope>();
    let _ = filtered;

    // 错误聚合（§7.2 的「聚成一个 EmitError」）与诊断面
    let _: fn(&EmitError) -> &'static str = EmitError::event;
    let _: fn(&EmitError) -> &[CordisError] = EmitError::errors;
    let _: fn(EmitError) -> CordisError = CordisError::from;
    let _: fn(&Context) -> usize = Context::event_hook_count;
    let _: fn(&Context, u64) -> usize = Context::event_hook_count_of;

    // K9：内置事件的描述符也是同一种类型化句柄，名字是 ABI
    assert_eq!(internal::plugin().name(), "internal/plugin");
    assert_eq!(internal::status().name(), "internal/status");
    assert_eq!(internal::service().name(), "internal/service");
    assert_eq!(internal::update().name(), "internal/update");
    assert_eq!(internal::commit().name(), "internal/commit");
    assert_eq!(internal::config().name(), "internal/config");
    assert_eq!(internal::get().name(), "internal/get");
    assert_eq!(internal::set().name(), "internal/set");
    assert_eq!(internal::listener().name(), "internal/listener");
    assert_eq!(internal::dispatch().name(), "internal/dispatch");
}

/// 签名不是死代码：API-5 的注册与派发按上面的形状真跑一遍。
#[test]
fn api5_event_surface_is_usable_end_to_end() {
    let root = Context::root();
    let event = Event::new("api-signature/round-trip");
    let seen = Rc::new(std::cell::Cell::new(0));
    let calls = seen.clone();
    root.on(
        event,
        Hook::plain(move |_: &Ping| {
            calls.set(calls.get() + 1);
            Ok(())
        }),
    )
    .expect("注册监听");
    root.emit(&event, Ping { n: 1 }, EventScope::Unfiltered)
        .expect("同步派发");
    assert_eq!(seen.get(), 1);

    // query 形态：bail 拿得到首个 bail 值
    let ask = Event::new("api-signature/ask");
    root.on(
        ask,
        Hook::query::<i32, _>(|payload: &Ping| Ok(Some(payload.n))),
    )
    .expect("注册 query 监听");
    let bailed: Option<i32> = root
        .bail(&ask, Ping { n: 5 }, EventScope::Unfiltered)
        .expect("bail 形态可用");
    assert_eq!(bailed, Some(5));

    // waterfall 形态：终端 value 由 next 一路带回
    let pipe = Event::new("api-signature/pipe");
    root.on(
        pipe,
        Hook::waterfall::<i32, _>(|_payload: &Ping, next: Next<i32>| Ok(next.call()? + 1)),
    )
    .expect("注册 waterfall 监听");
    let out = root
        .waterfall(&pipe, Ping { n: 0 }, EventScope::Unfiltered, || 41)
        .expect("waterfall 形态可用");
    assert_eq!(out, 42);
    assert_eq!(
        root.event_hook_count_of(0),
        3,
        "三条监听都挂在 root fiber 名下"
    );
}

/// 签名不是死代码：按上面的形状真的跑一遍（§7.4 的四条改名各走一次）。
#[test]
fn api_signatures_are_usable_end_to_end() {
    // 测试侧的最小驱动实现 `LocalSpawner`（core 只声明 trait，不带执行器）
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
    let scoped = root
        .isolate("svc".into(), None)
        .intercept("svc".into(), Rc::new(1u32));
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
    let good =
        DemoConfig::validate(&serde_json::json!({"enabled": false})).expect("缺省与显式值都合法");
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
    assert!(driver
        .block_on(fiber.update(serde_json::json!({"v": 1})))
        .is_ok());
    driver.block_on(fiber.dispose());
    assert_eq!(fiber.state(), FiberState::Disposed);
}

/// 签名不是死代码：API-2 的服务面按上面的形状真跑一遍（provide / get / service / disposer）。
#[test]
fn api2_service_surface_is_usable_end_to_end() {
    let driver = support::TestDriver::new();
    let root = driver.context();
    let key: ServiceKey<u32> = ServiceKey::new("api-signature/service");

    assert!(root.get(&key).is_none(), "还没 provide");
    let disposer = root
        .provide(key, Rc::new(7u32))
        .expect("provide 成功时给的是 Disposer");
    assert_eq!(root.get(&key).map(|value| *value), Some(7));
    assert_eq!(
        root.service("api-signature/service")
            .and_then(|value| value.downcast_ref::<u32>().copied()),
        Some(7),
        "字符串动态查询读到同一个实现"
    );

    // 同 label 重复 provide -> lifecycle.service_conflict（K2 边界）
    let conflict = root
        .provide(key, Rc::new(8u32))
        .expect_err("重复 provide 必须报错");
    assert_eq!(conflict.code, ErrorCode::LifecycleServiceConflict);
    assert_eq!(root.get(&key).map(|value| *value), Some(7), "表没被改");

    driver.block_on(disposer.dispose());
    assert!(root.get(&key).is_none(), "退役之后读不到");
}
