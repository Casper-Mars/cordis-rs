//! S-STATE-01–06：Fiber 六态与转移（K4、K3）。
//! 判据来源：docs/tech/m1-kernel-design-v1.1.md §10.1 的 S-STATE 组，按顺序编号。
//!
//! | 用例 | 钉的东西 |
//! | --- | --- |
//! | `s_state_01_six_state_transition_matrix` | 六态转移矩阵（可达转移逐条断言） |
//! | `s_state_02_superseded_activation_does_not_overwrite_new_target` | 被取代的激活不覆盖新目标 |
//! | `s_state_03_failed_recovers_only_through_update` | Failed 只能 update() 恢复 |
//! | `s_state_04_restart_and_dispose_semantics` | restart / dispose 语义与 dispose 之后的拒绝 |
//! | `s_state_05_root_fiber_dispose_equals_restart` | 根 fiber 的 dispose == restart |
//! | `s_state_06_await_settled_rethrows_startup_error` | await_settled 重抛启动错误 |
//! | `dispose_reports_disposed_before_the_transition_task_runs` | dispose 清 uid 后、转移没跑完时 state() 就给 Disposed |
//!
//! 配置两段式（K10 / API-19；上游 `scripts/cordis-config-access.spec.ts` 4 条 + T-LV-12 的配置钩子面）
//! 在本文件末尾（`config_access_*`）：raw 保留 / 候选解析纯 / 发布点唯一 / 惰性解析 / 依赖替换后重解析
//! / `ConfigOps` 五操作。判据来源：docs/tech/m2-config-loader-design-v1.0.md §6.2 / §7.1.1 / §8.1。

mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::internal::{self, ConfigEvent, StatusEvent, UpdateDecision, UpdateEvent};
use cordis_core::schema::{
    resolve, ConfigPath, PathSeg, ResolveOptions, SchemaNode, Volatile, VolatileHandle,
};
use cordis_core::{
    Config, ConfigOps, Context, CordisError, Disposer, ErrorCode, FiberState, Hook, Inject,
    LocalBoxFuture, Next, Plugin, ServiceKey, ValidationError,
};
use serde_json::{json, Value};
use support::{flag_waker, poll_once, spin_until, Gate, RecordingSink, TestDriver, TestPlugin};

/// 带探针 effect 的测试插件：apply 里记录状态、清理里也记录状态。
fn probe_plugin(
    seen: Rc<RefCell<Vec<&'static str>>>,
    name: &'static str,
) -> TestPlugin<
    impl Fn(Context) -> cordis_core::LocalBoxFuture<'static, Result<(), CordisError>> + 'static,
> {
    let apply_seen = seen.clone();
    let cleanup_seen = seen.clone();
    TestPlugin::new(name, move |ctx| {
        let apply_seen = apply_seen.clone();
        let cleanup_seen = cleanup_seen.clone();
        let state = ctx.fiber().state();
        Box::pin(async move {
            apply_seen.borrow_mut().push(match state {
                FiberState::Loading => "apply:Loading",
                FiberState::Pending => "apply:Pending",
                _ => "apply:other",
            });
            let fiber = ctx.fiber();
            ctx.effect("probe", move |_scope| {
                Ok(Disposer::from_fn(move || {
                    let during = fiber.state();
                    cleanup_seen.borrow_mut().push(match during {
                        FiberState::Unloading => "cleanup:Unloading",
                        _ => "cleanup:other",
                    });
                }))
            })?;
            Ok(())
        })
    })
}

/// S-STATE-01 · K4：六态转移矩阵（本文件走得到的转移逐条断言）。
///
/// 依赖就绪 / 失去依赖后的结果态由 `tests/services.rs` 断言；这里断言的是其余的转移。
#[test]
fn s_state_01_six_state_transition_matrix() {
    let driver = TestDriver::new();
    let root = driver.context();

    // ① 停在 Pending：声明的依赖查不到实现
    let pending = root
        .plugin(
            TestPlugin::with_inject("needs-service", Inject::of(&["svc"]), |_ctx| {
                Box::pin(async { Ok(()) })
            }),
            Value::Null,
        )
        .unwrap();
    driver.run_until_stalled();
    assert_eq!(pending.state(), FiberState::Pending, "缺依赖 → Pending");

    // ② Pending → Loading → Active
    let seen = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let fiber = root
        .plugin(
            probe_plugin(seen.clone(), "matrix"),
            json!({ "tag": "activation" }),
        )
        .unwrap();
    assert_eq!(
        fiber.state(),
        FiberState::Loading,
        "转移排好、还没被驱动：已经是 Loading（激活进行中）"
    );
    assert!(
        fiber.config_effective().is_none(),
        "还没激活过就没有有效配置"
    );
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active, "apply 成功 → Active");
    assert_eq!(
        seen.borrow().as_slice(),
        &["apply:Loading"],
        "apply 期间是 Loading"
    );
    assert_eq!(
        fiber.config_effective(),
        Some(json!({ "tag": "activation" })),
        "激活时也写 config_effective（§6.4）"
    );

    // ③ Active → Unloading → Active（restart）：清理期间是 Unloading
    assert!(driver.block_on(fiber.restart()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active, "restart 之后回到 Active");
    assert_eq!(
        seen.borrow().as_slice(),
        &["apply:Loading", "cleanup:Unloading", "apply:Loading"],
        "restart 走 Active → Unloading → Active"
    );

    // ④ Active → Unloading → Disposed（dispose）
    seen.borrow_mut().clear();
    driver.block_on(fiber.dispose());
    assert_eq!(
        fiber.state(),
        FiberState::Disposed,
        "dispose 之后是 Disposed"
    );
    assert_eq!(seen.borrow().as_slice(), &["cleanup:Unloading"]);

    // ⑤ Loading → Failed，然后 Failed → Loading → Active（只有 update 能恢复）
    let calls = Rc::new(Cell::new(0u32));
    let calls_in = calls.clone();
    // 观察到的状态带出来断言（apply 里的 assert 会被 panic 收口吃掉）。
    let observed = Rc::new(RefCell::new(Vec::<FiberState>::new()));
    let observed_in = observed.clone();
    let failing = root
        .plugin(
            TestPlugin::new("fails-once", move |ctx| {
                let calls = calls_in.clone();
                let observed = observed_in.clone();
                let state = ctx.fiber().state();
                Box::pin(async move {
                    observed.borrow_mut().push(state);
                    let n = calls.get() + 1;
                    calls.set(n);
                    if n == 1 {
                        Err(CordisError::new(
                            ErrorCode::Internal,
                            "first activation fails",
                        ))
                    } else {
                        Ok(())
                    }
                })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(failing.await_settled()).is_err());
    assert_eq!(
        observed.borrow().as_slice(),
        &[FiberState::Loading],
        "apply 期间是 Loading"
    );
    assert_eq!(failing.state(), FiberState::Failed, "apply 失败 → Failed");
    assert!(driver.block_on(failing.update(json!({ "v": 1 }))).is_ok());
    assert_eq!(
        failing.state(),
        FiberState::Active,
        "update 清 error 后重新激活"
    );
    assert_eq!(calls.get(), 2);
}

/// S-STATE-02 · K4：被取代的激活要清理，但不覆盖新目标。
#[test]
fn s_state_02_superseded_activation_does_not_overwrite_new_target() {
    let driver = TestDriver::new();
    let root = driver.context();
    let gate = support::Gate::new();
    let gate_in = gate.clone();
    // 每次激活记录「开跑时看到的 config_revision」
    let seen_config = Rc::new(RefCell::new(Vec::<u64>::new()));
    let seen_in = seen_config.clone();

    let fiber = root
        .plugin(
            TestPlugin::new("gated", move |ctx| {
                let gate = gate_in.clone();
                let seen = seen_in.clone();
                let fiber = ctx.fiber();
                let first = fiber.config_revision() == 0;
                let snapshot = fiber.config_effective();
                Box::pin(async move {
                    seen.borrow_mut().push(
                        snapshot
                            .as_ref()
                            .map(|value| value["v"].as_u64().unwrap_or(0))
                            .unwrap_or(0),
                    );
                    if first {
                        // 第一次激活卡在闸上，等着被 update 取代
                        gate.wait().await;
                    }
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    // 让第一次激活起来并停在 Loading（apply 卡在闸上）：等它真的进了 apply
    let mut settle = driver.spin(fiber.await_settled());
    spin_until(&mut settle, || !seen_config.borrow().is_empty());
    assert_eq!(
        fiber.state(),
        FiberState::Loading,
        "apply 卡在闸上时是 Loading"
    );
    assert_eq!(
        seen_config.borrow().as_slice(),
        &[0],
        "第一次激活先用原配置"
    );

    // 更新：换配置 → 配置轮次变 → 正在跑的那次激活被取代（epoch 不含 config_revision）
    let mut update = driver.spin(fiber.update(json!({ "v": 2 })));
    update.step();
    assert_eq!(fiber.config_revision(), 1);
    assert_eq!(
        fiber.config_effective(),
        Some(json!({ "v": 2 })),
        "更新先写缓存：被取代的激活不能拿旧配置盖掉它"
    );

    gate.open();
    assert!(update.run().is_ok());
    assert!(settle.run().is_ok());

    assert_eq!(fiber.state(), FiberState::Active, "新目标照常就绪");
    assert_eq!(fiber.error(), None, "被取代的激活不写 error");
    assert_eq!(
        seen_config.borrow().as_slice(),
        &[0, 2],
        "被取代的激活不覆盖新目标：新一次激活用的是最新配置"
    );
    assert_eq!(fiber.config_raw(), json!({ "v": 2 }));
}

/// S-STATE-03 · K3、K4：Failed 只能靠 update() 恢复（restart 不清 error）。
#[test]
fn s_state_03_failed_recovers_only_through_update() {
    let driver = TestDriver::new();
    let root = driver.context();
    let calls = Rc::new(Cell::new(0u32));
    let calls_in = calls.clone();
    let fiber = root
        .plugin(
            TestPlugin::new("fails-once", move |_ctx| {
                let calls = calls_in.clone();
                Box::pin(async move {
                    let n = calls.get() + 1;
                    calls.set(n);
                    if n == 1 {
                        Err(CordisError::new(
                            ErrorCode::Internal,
                            "first activation fails",
                        ))
                    } else {
                        Ok(())
                    }
                })
            }),
            Value::Null,
        )
        .unwrap();

    let outcome = driver.block_on(fiber.await_settled());
    assert!(outcome.is_err(), "await_settled 重抛启动错误");
    assert_eq!(fiber.state(), FiberState::Failed);
    assert_eq!(calls.get(), 1);

    // restart() 不清 error：Failed 的 fiber 不会重试。
    // 而且 restart 途中状态也要是 Failed：§6.4 的转移表里
    // Failed → Loading 只有「update() 清 error 后重算」一条。
    let mut restarting = Box::pin(fiber.restart());
    let (waker, _) = support::flag_waker();
    assert!(
        support::poll_once(&mut restarting, &waker).is_pending(),
        "restart 还没有收敛"
    );
    assert_eq!(
        fiber.state(),
        FiberState::Failed,
        "Failed 的 fiber 在 restart 途中仍报 Failed"
    );
    let outcome = driver.block_on(restarting);
    assert!(outcome.is_err(), "restart 不清 error，仍然重抛");
    assert_eq!(fiber.state(), FiberState::Failed);
    assert_eq!(calls.get(), 1, "Failed 之后 restart 不重跑 apply");
    assert_eq!(
        fiber.revision(),
        1,
        "restart 只递增一次（不会因为 Failed 反复重算）"
    );
    let before = fiber.revision();
    let _ = driver.block_on(fiber.restart());
    assert_eq!(fiber.revision(), before + 1, "每次 restart 恰好 +1");

    // update() 是唯一清 error 的入口：清完必须真的重新走一次激活（epoch 没变也要重挂）
    let outcome = driver.block_on(fiber.update(json!({ "v": 1 })));
    assert!(outcome.is_ok());
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(fiber.error(), None);
    assert_eq!(fiber.config_revision(), 1);
    assert_eq!(calls.get(), 2, "update 清 error 后重算并重新激活");
}

/// S-STATE-04 · K4：restart 与 dispose 的语义（revision、清理、拒绝）。
#[test]
fn s_state_04_restart_and_dispose_semantics() {
    let driver = TestDriver::new();
    let root = driver.context();
    let applies = Rc::new(Cell::new(0u32));
    let cleaned = Rc::new(Cell::new(0u32));
    let applies_in = applies.clone();
    let cleaned_in = cleaned.clone();

    let fiber = root
        .plugin(
            TestPlugin::new("restartable", move |ctx| {
                let applies = applies_in.clone();
                let cleaned = cleaned_in.clone();
                Box::pin(async move {
                    applies.set(applies.get() + 1);
                    ctx.effect("probe", move |_scope| {
                        let cleaned = cleaned.clone();
                        Ok(Disposer::from_fn(move || cleaned.set(cleaned.get() + 1)))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(applies.get(), 1);
    assert_eq!(fiber.revision(), 0);
    assert_eq!(fiber.effects().len(), 1, "激活后有一条顶层 effect");

    // restart：revision+1 → 卸载上一代 → 重新激活
    assert!(driver.block_on(fiber.restart()).is_ok());
    assert_eq!(fiber.revision(), 1);
    assert_eq!(applies.get(), 2);
    assert_eq!(cleaned.get(), 1, "restart 清掉上一代的 effect");
    assert_eq!(fiber.state(), FiberState::Active);

    // dispose：uid 清空；返回时清理已经完成
    driver.block_on(fiber.dispose());
    assert_eq!(fiber.uid(), None);
    assert_eq!(fiber.state(), FiberState::Disposed);
    assert_eq!(cleaned.get(), 2, "dispose 等清理完成才返回");
    assert!(fiber.effects().is_empty(), "卸载后顶层 effect 清空");

    // dispose 之后：restart / update / effect 全部拒绝
    let error = driver.block_on(fiber.restart()).unwrap_err();
    assert_eq!(error.code, ErrorCode::LifecycleInactiveContext);
    let error = driver.block_on(fiber.update(json!({}))).unwrap_err();
    assert_eq!(error.code, ErrorCode::LifecycleInactiveContext);
    let error = fiber
        .ctx()
        .effect("late", |_scope| Ok(Disposer::noop()))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::LifecycleInactiveEffect);
}

/// dispose 把 `uid` 置 `None` 之后、转移任务还没跑完时，`state()` 要按 §6.4 的
/// 判定顺序第一条给出 `Disposed` —— 不能被一个过期的 `Pending`（`transient` 的初值）盖住。
///
/// 做法：poll 一次 `dispose()` 但不推进执行器——此刻 uid 已经清了，转移任务还在队列里。
#[test]
fn dispose_reports_disposed_before_the_transition_task_runs() {
    let driver = TestDriver::new();
    let root = driver.context();
    let fiber = root
        .plugin(
            TestPlugin::new("dispose-window", |ctx| {
                Box::pin(async move {
                    ctx.effect("slow", |_scope| {
                        Ok(Disposer::from_future(async {
                            support::pending_once().await;
                        }))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active);

    let (waker, _) = support::flag_waker();
    let mut disposing = Box::pin(fiber.dispose());
    assert!(
        support::poll_once(&mut disposing, &waker).is_pending(),
        "清理还没跑完 → dispose 是 Pending"
    );
    // 不推进执行器：转移任务还在队列里，但 uid 已经清了
    assert_eq!(fiber.uid(), None);
    assert_eq!(
        fiber.state(),
        FiberState::Disposed,
        "uid 已清 → 判定顺序第一条给 Disposed（不是过期的 Pending）"
    );

    // 推完：卸载期间是 Unloading，收尾之后回到 Disposed
    driver.run_until_stalled();
    assert_eq!(fiber.state(), FiberState::Disposed);
    driver.block_on(disposing);
    assert_eq!(fiber.state(), FiberState::Disposed);
    assert!(fiber.effects().is_empty());
}

/// S-STATE-05 · K4：根 fiber 的 dispose() 等于 restart()。
#[test]
fn s_state_05_root_fiber_dispose_equals_restart() {
    let driver = TestDriver::new();
    let root = driver.context();
    let root_fiber = root.fiber();
    assert_eq!(root_fiber.uid(), Some(0), "根 fiber uid = 0");
    assert_eq!(root_fiber.state(), FiberState::Active);
    assert_eq!(root_fiber.revision(), 0);

    // 根 fiber 下挂一个插件，它有可观察的清理
    let cleaned = Rc::new(Cell::new(0u32));
    let cleaned_in = cleaned.clone();
    let child = root
        .plugin(
            TestPlugin::new("child", move |ctx| {
                let cleaned = cleaned_in.clone();
                Box::pin(async move {
                    ctx.effect("child-probe", move |_scope| {
                        let cleaned = cleaned.clone();
                        Ok(Disposer::from_fn(move || cleaned.set(cleaned.get() + 1)))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(child.await_settled()).is_ok());

    // 根 fiber 的 dispose 不是「置 Disposed」，而是 restart：revision 递增、根继续 Active
    driver.block_on(root_fiber.dispose());
    assert_eq!(
        root_fiber.state(),
        FiberState::Active,
        "根 fiber 不会被 dispose 掉"
    );
    assert_eq!(root_fiber.uid(), Some(0));
    assert_eq!(root_fiber.revision(), 1, "dispose 等价于 restart");
    assert_eq!(
        cleaned.get(),
        1,
        "restart 卸载根 fiber 名下的 effect（子 fiber）"
    );

    // 再来一次 restart：效果相同
    assert!(driver.block_on(root_fiber.restart()).is_ok());
    assert_eq!(root_fiber.revision(), 2);
    assert_eq!(root_fiber.state(), FiberState::Active);
    assert_eq!(
        child.state(),
        FiberState::Disposed,
        "子 fiber 已随父的卸载被 dispose"
    );
    assert!(root_fiber.effects().is_empty());
}

/// S-STATE-06 · K4：await_settled 把启动错误重抛，成功后返回 Ok。
#[test]
fn s_state_06_await_settled_rethrows_startup_error() {
    let driver = TestDriver::new();
    let root = driver.context();
    let fiber = root
        .plugin(
            TestPlugin::new("bad", |_ctx| {
                Box::pin(async {
                    Err(CordisError::new(ErrorCode::PluginInvalid, "bad plugin")
                        .with_detail("phase: apply"))
                })
            }),
            Value::Null,
        )
        .unwrap();

    let error = driver.block_on(fiber.await_settled()).unwrap_err();
    assert_eq!(error.code, ErrorCode::PluginInvalid);
    assert_eq!(error.message, "bad plugin");
    assert_eq!(error.details, vec!["phase: apply".to_string()]);
    assert_eq!(
        fiber.error().map(|item| item.code),
        Some(ErrorCode::PluginInvalid)
    );

    // error 不清（只有 update() 清）：再 await 一次还是同一条
    let again = driver.block_on(fiber.await_settled()).unwrap_err();
    assert_eq!(again, error);

    let fine = root
        .plugin(
            TestPlugin::new("fine", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(fine.await_settled()).is_ok());
    assert_eq!(fine.state(), FiberState::Active);
}

// ---------- 配置两段式（K10、API-19）：上游 cordis-config-access.spec.ts 4 条 + T-LV-12 配置钩子面 ----------

thread_local! {
    /// `CountingConfig::validate` 的调用次数（每条测试一个线程，thread_local 天然隔离）。
    static VALIDATE_CALLS: Cell<usize> = const { Cell::new(0) };
}

/// 带计数与 min 校验的配置：数 `validate` 被调了几次（「未激活更新不解析、激活后只解析一次」）。
#[derive(Clone, Debug, PartialEq)]
struct CountingConfig {
    value: u32,
}

impl Config for CountingConfig {
    fn schema() -> SchemaNode {
        SchemaNode::object([(
            "value",
            SchemaNode::number().min(0.0).default_value(json!(0)),
        )])
    }

    fn validate(raw: &Value) -> Result<Self, ValidationError> {
        VALIDATE_CALLS.with(|calls| calls.set(calls.get() + 1));
        let resolved = resolve(&Self::schema(), raw, &ResolveOptions::default())?;
        Ok(Self {
            value: resolved["value"].as_u64().unwrap_or(0) as u32,
        })
    }

    fn to_raw(&self) -> Value {
        json!({ "value": self.value })
    }
}

/// 带 volatile 字段、min 校验与引用枚举的配置（上游 #1 的 `z.object({ value: z.number().min(0).volatile() })`）。
#[derive(Clone, Debug)]
struct AccessConfig {
    value: Volatile<u32>,
}

impl Config for AccessConfig {
    fn schema() -> SchemaNode {
        SchemaNode::object([(
            "value",
            SchemaNode::number()
                .min(0.0)
                .default_value(json!(0))
                .volatile(),
        )])
    }

    fn validate(raw: &Value) -> Result<Self, ValidationError> {
        let resolved = resolve(&Self::schema(), raw, &ResolveOptions::default())?;
        Ok(Self {
            value: Volatile::new(resolved["value"].as_u64().unwrap_or(0) as u32),
        })
    }

    fn to_raw(&self) -> Value {
        json!({ "value": *self.value.get() })
    }

    fn simplify(&self) -> Value {
        // 故意与 trait 默认实现不同：证明 `ConfigOps::simplify` 走的是 `C::simplify`。
        json!({ "simplified": *self.value.get() })
    }

    fn volatile_refs(&self) -> Vec<(ConfigPath, VolatileHandle)> {
        let path = ConfigPath::from_segments([PathSeg::Key("value".into())]);
        vec![(path.clone(), self.value.handle(path))]
    }
}

/// 记录 `apply` 收到的配置的插件（配置类型可变）。
struct RecordingPlugin<C: Config> {
    name: &'static str,
    inject: Inject,
    applied: Rc<RefCell<Vec<C>>>,
}

impl<C: Config> Plugin for RecordingPlugin<C> {
    type Config = C;

    fn name(&self) -> &str {
        self.name
    }

    fn inject(&self) -> Inject {
        self.inject.clone()
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        config: C,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        let applied = self.applied.clone();
        Box::pin(async move {
            applied.borrow_mut().push(config);
            Ok(())
        })
    }
}

/// D-M2-13、设计 §5.4：`ConfigOps` 五操作（schema / resolve / export / simplify / volatile_refs）
/// 都委托给 `P::Config`；类型对不上时不 panic、给安全兜底。
#[test]
fn config_ops_exposes_the_five_schema_driven_operations() {
    let ops = ConfigOps::new::<AccessConfig>();

    // schema：配置的 SchemaNode（带 volatile 元数据与默认值）
    let schema = ops.schema();
    let field = schema.field("value").expect("value 字段");
    assert!(field.meta.volatile, "schema 里 value 是 volatile");
    assert_eq!(field.meta.default, Some(json!(0)));

    // resolve：raw → 类型化配置（C::validate）
    let typed = ops
        .resolve(&json!({ "value": 2 }), &ResolveOptions::default())
        .expect("合法配置");
    assert_eq!(
        typed
            .downcast_ref::<AccessConfig>()
            .map(|config| *config.value.get()),
        Some(2)
    );
    assert!(
        ops.resolve(&json!({ "value": -1 }), &ResolveOptions::default())
            .is_err(),
        "min 0 拒绝 -1"
    );

    // export：类型化配置 → 可序列化形状（C::to_raw）
    assert_eq!(ops.export(&typed), json!({ "value": 2 }));

    // simplify：类型化配置 → 回写形状（C::simplify，不是 trait 默认实现）
    assert_eq!(ops.simplify(&typed), json!({ "simplified": 2 }));

    // volatile_refs：类型化配置 → volatile 引用枚举（C::volatile_refs）
    let refs = ops.volatile_refs(&typed);
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].0.to_string(), "$.value");
    assert_eq!(refs[0].1.plain_value(), json!(2));

    // 类型对不上（不是本适配器的配置类型）：不 panic，给安全兜底
    let foreign: Rc<dyn std::any::Any> = Rc::new(7u32);
    assert_eq!(ops.export(&foreign), Value::Null);
    assert_eq!(ops.simplify(&foreign), Value::Null);
    assert!(ops.volatile_refs(&foreign).is_empty());
}

/// 上游 `cordis-config-access.spec.ts` #1 的 Rust 映射（K10、API-19）：
/// raw 与运行中的引用在解析合法 / 非法候选时都不变；候选解析是纯的、不重挂。
#[test]
fn config_access_raw_and_running_references_survive_candidate_resolution() {
    let driver = TestDriver::new();
    let root = driver.context();
    let applied = Rc::new(RefCell::new(Vec::<AccessConfig>::new()));
    let fiber = root
        .plugin(
            RecordingPlugin {
                name: "config-access",
                inject: Inject::of(&["config-access"]),
                applied: applied.clone(),
            },
            AccessConfig {
                value: Volatile::new(0),
            },
        )
        .unwrap();

    // 缺依赖：停在 Pending；未激活时给 raw（不解析）
    let raw = json!({ "value": 1 });
    assert!(driver.block_on(fiber.update(raw.clone())).is_ok());
    assert_eq!(fiber.config_effective(), None, "未激活没有有效值");
    let _dep = root
        .provide(ServiceKey::<u32>::new("config-access"), Rc::new(0u32))
        .unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active);

    // 激活成功：raw 保留、effective 是激活实际用的值、apply 收到同一份
    let running = applied.borrow()[0].clone();
    assert_eq!(*running.value.get(), 1);
    assert_eq!(fiber.config_raw(), raw, "raw 保留");
    assert_eq!(
        fiber.config_effective(),
        Some(raw.clone()),
        "effective 是激活用的值"
    );
    assert_eq!(applied.borrow().len(), 1);

    // 合法候选：给出独立的引用（不等于运行中的那份），不发布
    let candidate = fiber
        .resolve_config(&json!({ "value": 2 }))
        .expect("合法候选");
    let typed = candidate.typed::<AccessConfig>().expect("类型化候选");
    assert_eq!(*typed.value.get(), 2);
    assert_eq!(candidate.refs().len(), 1);
    assert_eq!(candidate.refs()[0].0.to_string(), "$.value");
    assert_eq!(candidate.refs()[0].1.plain_value(), json!(2));
    // 候选与运行中的引用是两个槽：改用候选的引用不改变运行中的那份
    let other = Volatile::<u32>::new(9);
    assert!(candidate.refs()[0]
        .1
        .assign(&other.handle(ConfigPath::new())));
    assert_eq!(*typed.value.get(), 9, "候选引用被换了内容");
    assert_eq!(*running.value.get(), 1, "运行中的引用不受候选解析影响");
    assert_eq!(fiber.config_effective(), Some(raw.clone()));
    assert_eq!(fiber.config_raw(), raw);

    // 非法候选：带路径的 ValidationError；raw / effective / 运行中的引用都不变
    let error = fiber
        .resolve_config(&json!({ "value": -1 }))
        .expect_err("min 0 拒绝 -1");
    assert_eq!(error.issues[0].path.to_string(), "$.value");
    assert!(
        error.to_string().contains("expected number >="),
        "错误消息：{error}"
    );
    assert_eq!(fiber.config_raw(), raw, "失败的候选解析不换 raw");
    assert_eq!(
        fiber.config_effective(),
        Some(raw.clone()),
        "失败的候选解析不换有效值"
    );
    assert_eq!(*running.value.get(), 1);
    assert_eq!(applied.borrow().len(), 1, "候选解析不重挂");

    // 活跃 fiber 的 update 候选非法：返回 config.invalid，一个字段都不改（K10 的「候选失败不污染」）
    let error = driver
        .block_on(fiber.update(json!({ "value": -1 })))
        .expect_err("update 拒绝非法候选");
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert_eq!(fiber.config_raw(), raw, "失败的 update 不换 raw");
    assert_eq!(
        fiber.config_effective(),
        Some(raw.clone()),
        "失败的 update 不污染有效值"
    );
    assert_eq!(fiber.config_revision(), 1, "失败的 update 不推进配置轮次");
    assert_eq!(
        fiber.state(),
        FiberState::Active,
        "失败的 update 不让 fiber 掉出 Active"
    );
    assert_eq!(applied.borrow().len(), 1, "失败的 update 不重挂");
}

/// 上游 `cordis-config-access.spec.ts` #3 的 Rust 映射：`update` 通过同一个 canonical fiber 发布；
/// 重挂后的 `apply` 收到新配置。
///
/// Rust 没有 registry wrapper：`Fiber` 是 `Rc` 句柄，`clone` 出来的就是同一个 cell。
#[test]
fn config_access_update_publishes_through_the_canonical_fiber() {
    let driver = TestDriver::new();
    let root = driver.context();
    let applied = Rc::new(RefCell::new(Vec::<Value>::new()));
    let fiber = root
        .plugin(
            RecordingPlugin {
                name: "config-access-update",
                inject: Inject::none(),
                applied: applied.clone(),
            },
            json!({ "value": 1 }),
        )
        .unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(applied.borrow().as_slice(), &[json!({ "value": 1 })]);
    assert_eq!(fiber.config_effective(), Some(json!({ "value": 1 })));

    let raw = json!({ "value": 2 });
    let handle = fiber.clone();
    assert!(driver.block_on(handle.update(raw.clone())).is_ok());
    assert_eq!(fiber.config_raw(), raw, "raw 换成新输入");
    assert_eq!(
        fiber.config_effective(),
        Some(raw.clone()),
        "有效值发布到同一个 fiber"
    );
    assert_eq!(
        applied.borrow().as_slice(),
        &[json!({ "value": 1 }), raw.clone()],
        "重挂后的 apply 收到新配置"
    );
    assert_eq!(fiber.state(), FiberState::Active);
}

/// 上游 `cordis-config-access.spec.ts` #2 / #4 的 Rust 映射：未激活的 fiber 上的 raw 更新被保留到
/// inject 就绪；`resolve_config` 只经 `internal/config` hook 解析、不发布任何结果。
///
/// 不适用的一面：Rust 没有 registry wrapper，也没有不带重挂的 `rawConfig` 写口——raw 只经
/// `Fiber::update` 进来（`rawConfig = …` 的等价写口归 loader 的 entry 更新路径）。
#[test]
fn config_access_pending_raw_update_is_retained_until_injection() {
    let driver = TestDriver::new();
    let root = driver.context();
    let hook_calls = Rc::new(Cell::new(0usize));
    {
        let hook_calls = hook_calls.clone();
        root.on(
            internal::config(),
            Hook::waterfall::<Value, _>(move |_event: &ConfigEvent, next: Next<Value>| {
                hook_calls.set(hook_calls.get() + 1);
                let mut raw = next.call()?;
                raw["hook"] = json!(true);
                Ok(raw)
            }),
        )
        .unwrap();
    }
    let applied = Rc::new(RefCell::new(Vec::<Value>::new()));
    let fiber = root
        .plugin(
            RecordingPlugin {
                name: "config-access-pending",
                inject: Inject::of(&["config-access-pending"]),
                applied: applied.clone(),
            },
            Value::Null,
        )
        .unwrap();
    let raw = json!({ "value": 2 });
    assert!(driver.block_on(fiber.update(raw.clone())).is_ok());

    // 未激活更新：只落 raw + config_revision，不解析（hook 不跑）、不写有效值
    assert_eq!(fiber.config_raw(), raw);
    assert_eq!(fiber.config_effective(), None);
    assert_eq!(hook_calls.get(), 0, "未激活更新不解析");
    assert_eq!(fiber.config_revision(), 1);
    assert_eq!(fiber.state(), FiberState::Pending);
    assert_eq!(applied.borrow().len(), 0);

    // resolve_config：走 internal/config hook，返回解析结果，但不发布 / 不换 raw
    let candidate = fiber.resolve_config(&raw).expect("候选解析");
    assert_eq!(
        candidate.effective_raw(),
        &json!({ "value": 2, "hook": true })
    );
    assert_eq!(hook_calls.get(), 1);
    assert_eq!(fiber.config_raw(), raw, "resolve_config 不换 raw");
    assert_eq!(
        fiber.config_effective(),
        None,
        "resolve_config 不发布有效值"
    );
    assert_eq!(fiber.config_revision(), 1);
    assert_eq!(fiber.state(), FiberState::Pending);
    assert_eq!(fiber.error(), None);
    assert_eq!(applied.borrow().len(), 0);

    // 再调一次：可观察字段一个都不变（纯函数）；结果与第一次一致
    let again = fiber.resolve_config(&raw).expect("再次候选解析");
    assert_eq!(again.effective_raw(), candidate.effective_raw());
    assert_eq!(again.ordinary(), candidate.ordinary());
    assert_eq!(hook_calls.get(), 2);
    assert_eq!(fiber.config_raw(), raw);
    assert_eq!(fiber.config_effective(), None);
    assert_eq!(fiber.config_revision(), 1);
    assert_eq!(fiber.state(), FiberState::Pending);
    assert_eq!(fiber.error(), None);
    assert_eq!(applied.borrow().len(), 0);

    // 依赖就绪 → 激活：按保留的 raw 解析一次并发布；apply 只跑一次
    let _dep = root
        .provide(
            ServiceKey::<u32>::new("config-access-pending"),
            Rc::new(0u32),
        )
        .unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(fiber.config_raw(), raw);
    assert_eq!(
        fiber.config_effective(),
        Some(json!({ "value": 2, "hook": true })),
        "激活后有效值 = 解析结果"
    );
    assert_eq!(
        applied.borrow().as_slice(),
        &[json!({ "value": 2, "hook": true })]
    );
    assert_eq!(hook_calls.get(), 3, "两次 resolve_config + 激活一次");
}

/// K10 的惰性 + D-M2-12：未激活的更新不解析（连续两次都不），激活后只解析一次；
/// `resolve_config` 每次恰好解析一次、不发布。
#[test]
fn config_access_pending_updates_do_not_resolve_and_activation_resolves_once() {
    let driver = TestDriver::new();
    let root = driver.context();
    VALIDATE_CALLS.with(|calls| calls.set(0));
    let applied = Rc::new(RefCell::new(Vec::<CountingConfig>::new()));
    let fiber = root
        .plugin(
            RecordingPlugin {
                name: "config-access-once",
                inject: Inject::of(&["config-access-once"]),
                applied: applied.clone(),
            },
            CountingConfig { value: 9 },
        )
        .unwrap();

    assert!(driver.block_on(fiber.update(json!({ "value": 1 }))).is_ok());
    assert!(driver.block_on(fiber.update(json!({ "value": 2 }))).is_ok());
    assert_eq!(
        VALIDATE_CALLS.with(|calls| calls.get()),
        0,
        "未激活更新不解析（两次都不）"
    );
    assert_eq!(fiber.config_effective(), None);
    assert_eq!(
        fiber.config_raw(),
        json!({ "value": 2 }),
        "raw 是最后一次输入"
    );
    assert_eq!(fiber.config_revision(), 2, "每次未激活更新都推进配置轮次");
    assert_eq!(fiber.state(), FiberState::Pending);

    let _dep = root
        .provide(ServiceKey::<u32>::new("config-access-once"), Rc::new(0u32))
        .unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(
        VALIDATE_CALLS.with(|calls| calls.get()),
        1,
        "激活后只解析一次"
    );
    assert_eq!(applied.borrow().len(), 1, "apply 只跑一次");
    assert_eq!(applied.borrow()[0].value, 2, "激活用的是最后一次 raw");
    assert_eq!(fiber.config_effective(), Some(json!({ "value": 2 })));

    // resolve_config 每次恰好解析一次、不发布
    let first = fiber
        .resolve_config(&json!({ "value": 2 }))
        .expect("合法候选");
    let second = fiber
        .resolve_config(&json!({ "value": 2 }))
        .expect("再次合法候选");
    assert_eq!(first.effective_raw(), second.effective_raw());
    assert_eq!(VALIDATE_CALLS.with(|calls| calls.get()), 3);
    assert_eq!(applied.borrow().len(), 1);
    assert_eq!(fiber.config_effective(), Some(json!({ "value": 2 })));
    assert_eq!(fiber.config_raw(), json!({ "value": 2 }));
}

/// 激活时非法配置：fiber 失败，错误码 `config.invalid`；从没发布过有效值；
/// `update`（唯一清 error 的入口）换成合法配置后救回。
#[test]
fn config_access_invalid_config_at_activation_fails_with_config_invalid() {
    let driver = TestDriver::new();
    let root = driver.context();
    VALIDATE_CALLS.with(|calls| calls.set(0));
    let applied = Rc::new(RefCell::new(Vec::<CountingConfig>::new()));
    let fiber = root
        .plugin(
            RecordingPlugin {
                name: "config-access-invalid",
                inject: Inject::of(&["config-access-invalid"]),
                applied: applied.clone(),
            },
            CountingConfig { value: 1 },
        )
        .unwrap();

    // 未激活时放入非法配置：update 不报错、不解析、不写有效值
    let bad = json!({ "value": -1 });
    assert!(
        driver.block_on(fiber.update(bad.clone())).is_ok(),
        "未激活更新不解析：非法配置也不报错"
    );
    assert_eq!(fiber.config_raw(), bad);
    assert_eq!(fiber.config_effective(), None);
    assert_eq!(VALIDATE_CALLS.with(|calls| calls.get()), 0);

    // 依赖就绪 → 激活按 raw 解析一次 → 失败（config.invalid），旧有效值仍没有
    let _dep = root
        .provide(
            ServiceKey::<u32>::new("config-access-invalid"),
            Rc::new(0u32),
        )
        .unwrap();
    let error = driver
        .block_on(fiber.await_settled())
        .expect_err("激活时非法配置要失败");
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert_eq!(fiber.state(), FiberState::Failed);
    assert_eq!(
        fiber.error().map(|error| error.code),
        Some(ErrorCode::ConfigInvalid)
    );
    assert_eq!(fiber.config_effective(), None, "从没发布过有效值");
    assert_eq!(fiber.config_raw(), bad, "raw 保留给下次激活");
    assert_eq!(fiber.config_revision(), 1, "解析失败不改配置轮次");
    assert_eq!(
        VALIDATE_CALLS.with(|calls| calls.get()),
        1,
        "激活时只解析一次"
    );
    assert!(applied.borrow().is_empty(), "失败不跑 apply");

    // 改成合法配置：Failed 只能靠 update 救回；活跃 fiber 的 update 先解析候选，
    // 随后重挂的激活按 raw 再解析一次（K10：每次激活都解析）。
    let good = json!({ "value": 2 });
    assert!(driver.block_on(fiber.update(good.clone())).is_ok());
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(fiber.config_effective(), Some(good.clone()));
    assert_eq!(fiber.config_raw(), good);
    assert_eq!(applied.borrow().len(), 1, "救回后 apply 跑一次");
    assert_eq!(applied.borrow()[0].value, 2);
    assert_eq!(
        VALIDATE_CALLS.with(|calls| calls.get()),
        3,
        "激活失败 1 次 + update 解析 1 次 + 重挂激活 1 次"
    );
}

/// K10 边界：激活时非法配置**不得污染旧有效值**（依赖失而复得 / 上一次激活有值的情况）。
#[test]
fn config_access_failed_activation_keeps_the_old_effective_value() {
    let driver = TestDriver::new();
    let root = driver.context();
    let key: ServiceKey<u32> = ServiceKey::new("config-access-keep");
    let applied = Rc::new(RefCell::new(Vec::<AccessConfig>::new()));
    let fiber = root
        .plugin(
            RecordingPlugin {
                name: "config-access-keep",
                inject: Inject::of(&["config-access-keep"]),
                applied: applied.clone(),
            },
            AccessConfig {
                value: Volatile::new(0),
            },
        )
        .unwrap();
    let first = root.provide(key, Rc::new(1u32)).unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.config_effective(), Some(json!({ "value": 0 })));
    assert_eq!(applied.borrow().len(), 1);

    // 撤掉依赖 → 回到 Pending；有效值仍是上次激活的值（卸载不清它）
    driver.block_on(first.dispose());
    assert_eq!(fiber.state(), FiberState::Pending);
    assert_eq!(fiber.config_effective(), Some(json!({ "value": 0 })));

    // 未激活时换成非法 raw：不解析、不报错，有效值不动
    let bad = json!({ "value": -5 });
    assert!(driver.block_on(fiber.update(bad.clone())).is_ok());
    assert_eq!(fiber.config_raw(), bad);
    assert_eq!(fiber.config_effective(), Some(json!({ "value": 0 })));

    // 依赖回来 → 激活按新 raw 解析 → 失败（config.invalid）；旧有效值不被污染
    let _second = root.provide(key, Rc::new(2u32)).unwrap();
    let error = driver
        .block_on(fiber.await_settled())
        .expect_err("激活时非法配置要失败");
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert_eq!(fiber.state(), FiberState::Failed);
    assert_eq!(
        fiber.config_effective(),
        Some(json!({ "value": 0 })),
        "旧有效值不被污染的候选污染"
    );
    assert_eq!(fiber.config_raw(), bad);
    assert_eq!(applied.borrow().len(), 1, "失败不重跑 apply");
}

/// K10 / P10：依赖被替换后重挂时按**新的依赖**重新解析（inject 依赖替换 → 收敛 → 重解析）。
#[test]
fn config_access_dependency_replacement_resolves_against_the_new_provider() {
    let driver = TestDriver::new();
    let root = driver.context();
    let key: ServiceKey<u32> = ServiceKey::new("config-access-provider");
    let hook_calls = Rc::new(Cell::new(0usize));
    {
        let hook_calls = hook_calls.clone();
        root.on(
            internal::config(),
            Hook::waterfall::<Value, _>(move |event: &ConfigEvent, next: Next<Value>| {
                hook_calls.set(hook_calls.get() + 1);
                let mut raw = next.call()?;
                // 解析期可读依赖：把当前 provider 的值并进候选（P10 的语义）
                raw["provider"] = json!(event.fiber().ctx().get(&key).map(|value| *value));
                Ok(raw)
            }),
        )
        .unwrap();
    }
    let applied = Rc::new(RefCell::new(Vec::<Value>::new()));
    let fiber = root
        .plugin(
            RecordingPlugin {
                name: "config-access-provider",
                inject: Inject::of(&["config-access-provider"]),
                applied: applied.clone(),
            },
            Value::Null,
        )
        .unwrap();
    // 未激活时给 raw：不解析（hook 不跑）
    let raw = json!({ "value": 1 });
    assert!(driver.block_on(fiber.update(raw.clone())).is_ok());
    assert_eq!(hook_calls.get(), 0);

    let first = root.provide(key, Rc::new(10u32)).unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(
        fiber.config_effective(),
        Some(json!({ "value": 1, "provider": 10 })),
        "首次激活按第一个 provider 解析"
    );
    assert_eq!(applied.borrow().len(), 1);

    // 换一份 provider：依赖方整棵重挂，重挂时按新依赖重新解析
    driver.block_on(first.dispose());
    assert_eq!(fiber.state(), FiberState::Pending);
    let _second = root.provide(key, Rc::new(20u32)).unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(
        fiber.config_effective(),
        Some(json!({ "value": 1, "provider": 20 })),
        "依赖替换后按新的 provider 重新解析"
    );
    assert_eq!(fiber.config_raw(), raw, "raw 不变（还是同一份原始输入）");
    assert_eq!(applied.borrow().len(), 2, "重挂再 apply 一次");
    assert_eq!(
        applied.borrow()[1],
        json!({ "value": 1, "provider": 20 }),
        "apply 拿到的也是新依赖解析出的配置"
    );
    assert_eq!(
        hook_calls.get(),
        2,
        "两次激活各解析一次（未激活更新不解析）"
    );
}

/// T-LV-12 的「只经配置钩子解析」面（K10、T-VOL-06）：`resolve_config` 只走 `internal/config`，
/// 不走 `internal/update`（不重挂、不保留实例），也不发布任何字段；对比一次真实 `update`
/// 会走 `internal/update`。
///
/// T-LV-12 的另一半（volatile 提交路径 / `loader/volatile-update` / 不 patch entry context）归 loader 的实现。
#[test]
fn config_access_resolve_config_runs_only_the_config_hook() {
    let driver = TestDriver::new();
    let root = driver.context();
    let applied = Rc::new(RefCell::new(Vec::<Value>::new()));
    let fiber = root
        .plugin(
            RecordingPlugin {
                name: "config-access-hooks",
                inject: Inject::none(),
                applied: applied.clone(),
            },
            json!({ "value": 1 }),
        )
        .unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());

    let config_hits = Rc::new(Cell::new(0usize));
    {
        let config_hits = config_hits.clone();
        root.on(
            internal::config(),
            Hook::waterfall::<Value, _>(move |_event: &ConfigEvent, next: Next<Value>| {
                config_hits.set(config_hits.get() + 1);
                let mut raw = next.call()?;
                raw["resolved"] = json!(true);
                Ok(raw)
            }),
        )
        .unwrap();
    }
    let update_hits = Rc::new(Cell::new(0usize));
    {
        let update_hits = update_hits.clone();
        fiber
            .ctx()
            .on(
                internal::update(),
                Hook::waterfall::<UpdateDecision, _>(
                    move |_event: &UpdateEvent, next: Next<UpdateDecision>| {
                        update_hits.set(update_hits.get() + 1);
                        next.call()
                    },
                ),
            )
            .unwrap();
    }

    // 候选解析：只走 config hook；update hook / 任何字段都不动
    let candidate = fiber
        .resolve_config(&json!({ "value": 2 }))
        .expect("候选解析");
    assert_eq!(
        candidate.effective_raw(),
        &json!({ "value": 2, "resolved": true })
    );
    assert_eq!(config_hits.get(), 1, "只经 internal/config 钩子解析");
    assert_eq!(update_hits.get(), 0, "resolve_config 不走 internal/update");
    assert_eq!(fiber.config_effective(), Some(json!({ "value": 1 })));
    assert_eq!(fiber.config_raw(), Value::Null);
    assert_eq!(fiber.config_revision(), 0);
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(applied.borrow().len(), 1);

    let again = fiber
        .resolve_config(&json!({ "value": 2 }))
        .expect("再次候选解析");
    assert_eq!(again.effective_raw(), candidate.effective_raw());
    assert_eq!(config_hits.get(), 2);
    assert_eq!(update_hits.get(), 0);
    assert_eq!(fiber.config_effective(), Some(json!({ "value": 1 })));
    assert_eq!(fiber.config_raw(), Value::Null);
    assert_eq!(fiber.config_revision(), 0);
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(fiber.error(), None);
    assert_eq!(applied.borrow().len(), 1);

    // 对照：真实 update 会走 internal/update（这里 hook 让过 → 重挂，apply 第二次）
    assert!(driver.block_on(fiber.update(json!({ "value": 3 }))).is_ok());
    assert_eq!(update_hits.get(), 1, "update 走 internal/update waterfall");
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(
        fiber.config_effective(),
        Some(json!({ "value": 3, "resolved": true }))
    );
    assert_eq!(applied.borrow().len(), 2);
}

/// 每次激活注册一个带闸的异步清理 effect：给「重挂的清理挂起期间目标被取代」造窗口。
struct GatedConfigPlugin {
    applied: Rc<RefCell<Vec<Value>>>,
    gate: Gate,
    inject: Inject,
}

impl Plugin for GatedConfigPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "config-access-gated"
    }

    fn inject(&self) -> Inject {
        self.inject.clone()
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        let applied = self.applied.clone();
        let gate = self.gate.clone();
        Box::pin(async move {
            applied.borrow_mut().push(config);
            ctx.effect("gated-cleanup", move |_scope| {
                Ok(Disposer::from_future(async move {
                    gate.wait().await;
                }))
            })?;
            Ok(())
        })
    }
}

/// 一个只记状态的 internal/status 观察者：返回「每次事件时观察到的 fiber 状态」列表。
fn status_states(root: &Context) -> Rc<RefCell<Vec<FiberState>>> {
    let states = Rc::new(RefCell::new(Vec::new()));
    let sink = states.clone();
    root.on(
        internal::status(),
        Hook::plain(move |event: &StatusEvent| {
            sink.borrow_mut().push(event.fiber().state());
            Ok(())
        }),
    )
    .unwrap();
    states
}

/// 配置解析钩子：第 `fail_at` 次调用报错（其余让过），返回调用计数。
fn failing_config_hook(root: &Context, fail_at: usize) -> Rc<Cell<usize>> {
    let calls = Rc::new(Cell::new(0usize));
    let counter = calls.clone();
    root.on(
        internal::config(),
        Hook::waterfall::<Value, _>(move |_event: &ConfigEvent, next: Next<Value>| {
            counter.set(counter.get() + 1);
            if counter.get() == fail_at {
                return Err(CordisError::new(
                    ErrorCode::PluginInvalid,
                    "config hook rejected the candidate",
                ));
            }
            next.call()
        }),
    )
    .unwrap();
    calls
}

/// Major 修复的回归网（K10、D-M1-29）：重挂的清理挂起（`run_unload` await）期间 fiber 被 dispose，
/// 被取代那一轮的激活配置解析失败**不得**写 error / 报 Failed（debug 下也不得触发
/// `notify_status` 的自检 panic）；状态收敛为 Disposed、`applied_epoch` 不记成过期快照。
#[test]
fn config_access_config_failure_superseded_by_dispose_reports_no_failed() {
    let driver = TestDriver::new();
    let root = driver.context();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));
    let transitions = status_states(&root);
    // 第 2 次调用（被取代那一轮激活的解析）失败
    let hook_calls = failing_config_hook(&root, 2);
    let gate = Gate::new();
    let applied = Rc::new(RefCell::new(Vec::<Value>::new()));
    let fiber = root
        .plugin(
            GatedConfigPlugin {
                applied: applied.clone(),
                gate: gate.clone(),
                inject: Inject::none(),
            },
            json!({ "value": 0 }),
        )
        .unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(applied.borrow().len(), 1);
    assert_eq!(hook_calls.get(), 0, "初始激活用类型化配置直通，不解析");

    // 第一次 update：解析候选（hook #1）→ 排重挂；重挂先等上一代的清理（闸关着）→ 挂起
    let mut update = driver.spin(fiber.update(json!({ "value": 1 })));
    update.step();
    assert_eq!(hook_calls.get(), 1);
    assert_eq!(fiber.config_revision(), 1);

    // 清理挂起期间 dispose：uid 清空、epoch 变 Inactive
    let (waker, _) = flag_waker();
    let mut dispose = Box::pin(fiber.dispose());
    assert!(
        poll_once(&mut dispose, &waker).is_pending(),
        "dispose 还在等清理收尾"
    );
    assert_eq!(fiber.uid(), None);

    // 开闸：被取代那一轮的激活继续 → 解析失败（hook #2），但 fiber 已经 dispose
    gate.open();
    driver.run_until_stalled();
    driver.block_on(dispose);
    assert!(update.run().is_ok(), "被取代的更新本身不报错");

    assert_eq!(fiber.state(), FiberState::Disposed);
    assert_eq!(fiber.error(), None, "被取代的配置解析失败不写 error");
    assert_eq!(
        hook_calls.get(),
        2,
        "update 解析 1 次 + 被取代的激活解析 1 次"
    );
    assert_eq!(applied.borrow().len(), 1, "被取代的激活不跑 apply");
    assert!(
        !transitions.borrow().contains(&FiberState::Failed),
        "被取代的失败不报 Failed：{:?}",
        transitions.borrow()
    );
    assert_eq!(
        transitions.borrow().last().copied(),
        Some(FiberState::Disposed)
    );
    assert_eq!(
        sink.count_code(ErrorCode::PluginPanicked),
        0,
        "没有 panic 收口：{:?}",
        sink.records()
    );
}

/// Major 修复的回归网（K10）：清理挂起期间来了一次**新的 update** 取代旧轮次；被取代那一轮的
/// 激活按旧 snapshot 解析失败（hook 报错）时**不得**写 error / 报 Failed；循环按新 raw 再激活，
/// 最终 Active、有效值是新值、只有最终那一轮跑 apply。
#[test]
fn config_access_config_failure_superseded_by_a_new_update_reports_no_failed() {
    let driver = TestDriver::new();
    let root = driver.context();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));
    let transitions = status_states(&root);
    // 第 3 次调用（被取代那一轮激活的解析）失败
    let hook_calls = failing_config_hook(&root, 3);
    let gate = Gate::new();
    let applied = Rc::new(RefCell::new(Vec::<Value>::new()));
    let fiber = root
        .plugin(
            GatedConfigPlugin {
                applied: applied.clone(),
                gate: gate.clone(),
                inject: Inject::none(),
            },
            json!({ "value": 0 }),
        )
        .unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(applied.borrow().len(), 1);

    // 第一次 update：hook #1 → 重挂，卡在上一代的清理闸上
    let mut first_update = driver.spin(fiber.update(json!({ "value": 1 })));
    first_update.step();
    assert_eq!(hook_calls.get(), 1);
    assert_eq!(fiber.config_revision(), 1);

    // 清理还挂着时再来一次 update：hook #2 → 写新 raw / 发布新有效值 / 配置轮次 2
    let mut second_update = driver.spin(fiber.update(json!({ "value": 2 })));
    second_update.step();
    assert_eq!(hook_calls.get(), 2);
    assert_eq!(fiber.config_revision(), 2);
    assert_eq!(fiber.config_effective(), Some(json!({ "value": 2 })));

    // 开闸：旧 snapshot（revision 1）那一轮激活解析失败（hook #3）→ 代际复检发现已被取代 →
    // 不写 error、不报 Failed；循环按新 raw 再激活（hook #4）→ Active。
    gate.open();
    assert!(first_update.run().is_ok(), "被取代的更新本身不报错");
    assert!(second_update.run().is_ok());

    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(fiber.error(), None, "被取代的配置解析失败不写 error");
    assert_eq!(fiber.config_raw(), json!({ "value": 2 }));
    assert_eq!(fiber.config_effective(), Some(json!({ "value": 2 })));
    assert_eq!(fiber.config_revision(), 2);
    assert_eq!(applied.borrow().len(), 2, "只有最终那一轮激活跑了 apply");
    assert_eq!(applied.borrow()[1], json!({ "value": 2 }));
    assert_eq!(
        hook_calls.get(),
        4,
        "update ×2 + 被取代的激活解析 1 次（拒绝）+ 最终激活解析 1 次"
    );
    assert!(
        !transitions.borrow().contains(&FiberState::Failed),
        "被取代的失败不报 Failed：{:?}",
        transitions.borrow()
    );
    assert_eq!(
        sink.count_code(ErrorCode::PluginPanicked),
        0,
        "没有 panic 收口：{:?}",
        sink.records()
    );
}

/// Major 修复的回归网（K10）：清理挂起期间发生**纯依赖变化**（provider 被替换，epoch 变、非 dispose），
/// 旧 snapshot 那一轮激活的配置解析失败**不得**写 error / 报 Failed；循环按新依赖重新解析，
/// 最终 Active、有效值是每次解析 merge 进来的新 provider 值，只有最终那一轮跑 apply。
#[test]
fn config_access_config_failure_superseded_by_a_provider_replacement_reports_no_failed() {
    let driver = TestDriver::new();
    let root = driver.context();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));
    let transitions = status_states(&root);
    let key: ServiceKey<u32> = ServiceKey::new("config-access-provider-cfg");
    // 解析期可读依赖：把当前 provider 的值并进候选；第 2 次调用（被取代那一轮的解析）失败
    let hook_calls = Rc::new(Cell::new(0usize));
    {
        let hook_calls = hook_calls.clone();
        root.on(
            internal::config(),
            Hook::waterfall::<Value, _>(move |event: &ConfigEvent, next: Next<Value>| {
                hook_calls.set(hook_calls.get() + 1);
                if hook_calls.get() == 2 {
                    return Err(CordisError::new(
                        ErrorCode::PluginInvalid,
                        "config hook rejected the old round",
                    ));
                }
                let mut raw = next.call()?;
                raw["provider"] = json!(event.fiber().ctx().get(&key).map(|value| *value));
                Ok(raw)
            }),
        )
        .unwrap();
    }
    let gate = Gate::new();
    let applied = Rc::new(RefCell::new(Vec::<Value>::new()));
    let fiber = root
        .plugin(
            GatedConfigPlugin {
                applied: applied.clone(),
                gate: gate.clone(),
                inject: Inject::of(&["config-access-provider-cfg"]),
            },
            Value::Null,
        )
        .unwrap();
    assert_eq!(fiber.state(), FiberState::Pending);
    // 未激活时给 raw（不解析：hook 不跑）→ 第一个 provider 就绪 → 激活解析（hook #1）
    let raw = json!({ "value": 1 });
    assert!(driver.block_on(fiber.update(raw.clone())).is_ok());
    assert_eq!(hook_calls.get(), 0, "未激活更新不解析");
    let first = root.provide(key, Rc::new(10u32)).unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(hook_calls.get(), 1);
    assert_eq!(
        applied.borrow().as_slice(),
        &[json!({ "value": 1, "provider": 10 })]
    );
    assert_eq!(
        fiber.config_effective(),
        Some(json!({ "value": 1, "provider": 10 }))
    );

    // restart：revision+1 → 重挂；先等上一代的清理（闸关着）→ 挂起
    let mut restart = driver.spin(fiber.restart());
    restart.step();
    assert_eq!(fiber.revision(), 1);
    assert_eq!(
        fiber.state(),
        FiberState::Unloading,
        "重挂先等上一代的清理（挂起在 Unloading）"
    );

    // 挂起期间换 provider：撤下旧的一份（等依赖方清完，先挂起）→ 立刻提供新的一份
    let mut first_dispose = driver.spin(first.dispose());
    first_dispose.step();
    assert!(!first_dispose.is_done(), "旧 provider 还在等依赖方卸载");
    let second = root.provide(key, Rc::new(20u32)).unwrap();

    // 开闸：旧 snapshot（dep uid = 第一份）那一轮激活解析失败（hook #2）→ 代际复检发现 epoch
    // 已被纯依赖变化取代 → 不写 error、不报 Failed；循环按新 provider 重新解析（hook #3）→ Active。
    gate.open();
    assert!(restart.run().is_ok(), "被取代的 restart 不报错");
    first_dispose.run();

    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(fiber.error(), None, "被取代的配置解析失败不写 error");
    assert_eq!(fiber.config_raw(), raw, "raw 不变（还是同一份原始输入）");
    assert_eq!(
        fiber.config_effective(),
        Some(json!({ "value": 1, "provider": 20 })),
        "按新 provider 重新解析并发布"
    );
    assert_eq!(fiber.config_revision(), 1);
    assert_eq!(fiber.revision(), 1);
    assert_eq!(
        applied.borrow().as_slice(),
        &[
            json!({ "value": 1, "provider": 10 }),
            json!({ "value": 1, "provider": 20 })
        ],
        "只有最终那一轮按新依赖跑了 apply"
    );
    assert_eq!(
        hook_calls.get(),
        3,
        "初次激活 + 被取代旧轮解析 1 次（拒绝）+ 新依赖激活解析 1 次"
    );
    assert!(
        !transitions.borrow().contains(&FiberState::Failed),
        "被取代的失败不报 Failed：{:?}",
        transitions.borrow()
    );
    assert_eq!(
        sink.count_code(ErrorCode::PluginPanicked),
        0,
        "没有 panic 收口：{:?}",
        sink.records()
    );
    let _second = second;
}
