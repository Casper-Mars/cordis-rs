//! S-FAIL-01、S-FAIL-04：失败隔离与可观察（K7、K13 门面部分）。
//! 判据来源：docs/tech/m1-kernel-design-v1.1.md §10.1 的 S-FAIL 组，按顺序编号。
//! S-FAIL-02（internal/status 事件）与 S-FAIL-03（T-LIFE-09 的通知隔离）不在本卡。
//!
//! 不在 S-FAIL 表里的三条（来源是评审意见，编号留在 PR 描述里）：
//!
//! | 用例 | 钉的东西 |
//! | --- | --- |
//! | `sync_cleanup_panic_is_isolated_and_logged` | 同步清理 panic 被收口 + 记 `plugin.panicked`，其它清理照常（评审 M2 ①） |
//! | `async_setup_and_async_cleanup_panics_are_isolated_and_logged` | 异步 setup / 异步清理的 panic 也收口并记日志（评审 M2 ②） |
//! | `transition_task_panic_is_contained` | 转移任务 panic 收口：记日志、记 Failed、清 inertia 并回滚本轮 effect（评审 M2 ③） |

mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::{
    Config, ConfigError, Context, CordisError, Disposer, ErrorCode, FiberState, LocalBoxFuture,
    LogLevel, Plugin,
};
use serde_json::Value;
use support::{RecordingSink, TestDriver, TestPlugin};

/// S-FAIL-01 · K7、K13：单插件失败不影响其它 fiber，失败可观察（logger 记 error）。
#[test]
fn s_fail_01_single_plugin_failure_does_not_affect_other_fibers() {
    let driver = TestDriver::new();
    let root = driver.context();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));

    let cleaned = Rc::new(Cell::new(0u32));
    let cleaned_in = cleaned.clone();
    let healthy = root
        .plugin(
            TestPlugin::new("healthy", move |ctx| {
                let cleaned = cleaned_in.clone();
                Box::pin(async move {
                    ctx.effect("healthy-probe", move |_scope| {
                        let cleaned = cleaned.clone();
                        Ok(Disposer::from_fn(move || cleaned.set(cleaned.get() + 1)))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    let broken = root
        .plugin(
            TestPlugin::new("broken", |_ctx| {
                Box::pin(async { Err(CordisError::new(ErrorCode::PluginInvalid, "broken plugin")) })
            }),
            Value::Null,
        )
        .unwrap();

    assert!(driver.block_on(healthy.await_settled()).is_ok());
    assert!(driver.block_on(broken.await_settled()).is_err());

    assert_eq!(healthy.state(), FiberState::Active, "健康插件照常 Active");
    assert_eq!(healthy.effects().len(), 1, "健康插件的 effect 完好");
    assert_eq!(broken.state(), FiberState::Failed);
    assert_eq!(
        broken.error().map(|error| error.code),
        Some(ErrorCode::PluginInvalid)
    );
    assert_eq!(
        root.fiber().state(),
        FiberState::Active,
        "根 fiber 不受影响"
    );

    // 失败可观察：logger 记了一条带错误码的 error（internal/status 已在事件层卡接上：
    // apply 失败与 panic 收口都会发一条带旧状态的 internal/status，见 tests/internal_events.rs 的
    // internal_status_reports_a_failed_activation_* 两条用例）
    let records = sink.records();
    let failure = records
        .iter()
        .find(|record| record.level == LogLevel::Error && record.error_code.is_some())
        .expect("失败路径要记 logger.error");
    assert_eq!(failure.error_code, Some(ErrorCode::PluginInvalid));
    assert!(
        failure.message.contains("broken"),
        "日志带上插件名: {}",
        failure.message
    );
    assert_eq!(failure.fiber_uid, broken.uid(), "日志带上 fiber 身份");

    // 健康插件的清理照常进行
    driver.block_on(healthy.dispose());
    assert_eq!(cleaned.get(), 1);
    assert_eq!(healthy.state(), FiberState::Disposed);
}

/// S-FAIL-04 · K7：apply 里的 panic 在 fiber 边界被捕获，转 Failed，内核继续工作。
///
/// M4：两种时序都验——(a) apply 直接 panic；(b) apply 先注册 effect 再 panic（B1 / M2 的缺口）。
/// 两种都必须收敛到 Failed（不是挂住）、清理跑过、并且下一个插件照常装载。
#[test]
fn s_fail_04_apply_panic_becomes_failed_and_kernel_keeps_working() {
    let driver = TestDriver::new();
    let root = driver.context();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));

    // (a) apply 直接 panic
    let panicking = root
        .plugin(
            TestPlugin::new("panics", |_ctx| {
                Box::pin(async {
                    panic!("boom inside apply");
                })
            }),
            Value::Null,
        )
        .unwrap();
    let error = driver
        .block_on(panicking.await_settled())
        .expect_err("panic 要变成错误");
    assert_eq!(error.code, ErrorCode::PluginPanicked);
    assert_eq!(panicking.state(), FiberState::Failed);

    // (b) apply 注册了 effect 之后 panic：effect 要回滚，fiber 要收敛到 Failed（不是挂住）
    let cleaned = Rc::new(Cell::new(0u32));
    let cleaned_in = cleaned.clone();
    let panicking_with_effect = root
        .plugin(
            TestPlugin::new("panics-after-effect", move |ctx| {
                let cleaned = cleaned_in.clone();
                Box::pin(async move {
                    ctx.effect("doomed", move |_scope| {
                        let cleaned = cleaned.clone();
                        Ok(Disposer::from_fn(move || cleaned.set(cleaned.get() + 1)))
                    })?;
                    panic!("boom after effect");
                })
            }),
            Value::Null,
        )
        .unwrap();
    let error = driver
        .block_on(panicking_with_effect.await_settled())
        .expect_err("注册 effect 之后再 panic 同样转成错误");
    assert_eq!(error.code, ErrorCode::PluginPanicked);
    assert_eq!(
        panicking_with_effect.state(),
        FiberState::Failed,
        "收敛到 Failed，不是挂在 Loading"
    );
    assert_eq!(cleaned.get(), 1, "本轮注册的 effect 已经回滚");
    assert!(
        panicking_with_effect.effects().is_empty(),
        "失败之后不留 effect 条目"
    );

    // 内核还在工作：下一个插件照常激活，根 fiber 也还是 Active
    let healthy = root
        .plugin(
            TestPlugin::new("after-panic", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(healthy.await_settled()).is_ok());
    assert_eq!(healthy.state(), FiberState::Active);
    assert_eq!(root.fiber().state(), FiberState::Active);
    assert!(
        sink.count_code(ErrorCode::PluginPanicked) >= 2,
        "两次 panic 都记了 plugin.panicked: {:?}",
        sink.records()
    );
}

/// 同步清理里的 panic 被收口、记 `plugin.panicked`，其它清理照常跑（评审 M2 ①）。
#[test]
fn sync_cleanup_panic_is_isolated_and_logged() {
    let driver = TestDriver::new();
    let root = driver.context();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));
    let survivors = Rc::new(Cell::new(0u32));
    let survivors_in = survivors.clone();

    let fiber = root
        .plugin(
            TestPlugin::new("cleanup-panics", move |ctx| {
                let survivors = survivors_in.clone();
                Box::pin(async move {
                    ctx.effect("panicking", |_scope| {
                        Ok(Disposer::from_fn(|| panic!("cleanup boom")))
                    })?;
                    ctx.effect("survivor", move |_scope| {
                        let survivors = survivors.clone();
                        Ok(Disposer::from_fn(move || {
                            survivors.set(survivors.get() + 1)
                        }))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    assert!(driver.block_on(fiber.await_settled()).is_ok());
    driver.block_on(fiber.dispose());
    assert_eq!(
        fiber.state(),
        FiberState::Disposed,
        "清理 panic 不影响卸载收敛"
    );
    assert_eq!(survivors.get(), 1, "其它清理照常跑（失败隔离）");
    assert!(
        sink.count_code(ErrorCode::PluginPanicked) >= 1,
        "清理 panic 记一条 plugin.panicked: {:?}",
        sink.records()
    );
}

/// 异步清理 future 与异步 setup 任务里的 panic 也要被收口并记日志（评审 M2 ②）。
#[test]
fn async_setup_and_async_cleanup_panics_are_isolated_and_logged() {
    let driver = TestDriver::new();
    let root = driver.context();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));

    // 异步 setup panic：收敛成「setup 失败」+ 回滚 + 日志，不改 fiber 状态，
    // 而且同作用域的兄弟 effect 不受影响（返工 3 minor：原来那条 `<= 1` 断言恒真）。
    let sibling_cleaned = Rc::new(Cell::new(0u32));
    let sibling_in = sibling_cleaned.clone();
    let with_bad_setup = root
        .plugin(
            TestPlugin::new("bad-async-setup", move |ctx| {
                let sibling = sibling_in.clone();
                Box::pin(async move {
                    // 兄弟 A：异步 setup 会 panic
                    let _ = ctx.effect_async("bad-async", async { panic!("async setup booms") })?;
                    // 兄弟 B：普通 effect，清理时记数
                    ctx.effect("sibling", move |_scope| {
                        let sibling = sibling.clone();
                        Ok(Disposer::from_fn(move || sibling.set(sibling.get() + 1)))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    assert!(driver.block_on(with_bad_setup.await_settled()).is_ok());
    assert_eq!(
        with_bad_setup.state(),
        FiberState::Active,
        "异步 setup 失败不改 fiber 状态（§6.5）"
    );
    assert_eq!(
        sibling_cleaned.get(),
        0,
        "兄弟 effect 不受 panic 影响：没被误清"
    );
    assert_eq!(
        with_bad_setup.effects().len(),
        1,
        "panic 的那个节点摘表了，兄弟还在: {:?}",
        with_bad_setup.effects()
    );
    assert_eq!(with_bad_setup.effects()[0].label(), "sibling");
    assert!(
        sink.count_code(ErrorCode::PluginPanicked) >= 1,
        "异步 setup panic 记 plugin.panicked: {:?}",
        sink.records()
    );
    // 之后正常卸载：兄弟 effect 照常清理
    driver.block_on(with_bad_setup.dispose());
    assert_eq!(sibling_cleaned.get(), 1, "卸载时兄弟 effect 照常清理");
    assert_eq!(with_bad_setup.state(), FiberState::Disposed);

    // 异步清理 panic：卸载时收口 + 记日志，卸载仍然收敛
    let with_bad_cleanup = root
        .plugin(
            TestPlugin::new("bad-async-cleanup", |ctx| {
                Box::pin(async move {
                    let _ = ctx.effect_async("cleanup-panics", async {
                        Ok(Disposer::from_future(async {
                            panic!("async cleanup booms");
                        }))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(with_bad_cleanup.await_settled()).is_ok());
    driver.block_on(with_bad_cleanup.dispose());
    assert_eq!(
        with_bad_cleanup.state(),
        FiberState::Disposed,
        "异步清理 panic 之后卸载照样收敛"
    );
    assert!(
        sink.count_code(ErrorCode::PluginPanicked) >= 2,
        "异步清理 panic 也记 plugin.panicked: {:?}",
        sink.records()
    );
}

/// 转移任务里的一次 unwind 也要收口——记日志、把 fiber 记成 Failed（评审 M2 ③），
/// 并且不能把 inertia 永久留成 Some（否则后续 `await_settled` 全挂）。
///
/// 触发的入口是真实的公共 API：`Config::to_raw` 在激活收尾时被调用，它一 panic 就落在
/// 转移任务里。
#[test]
fn transition_task_panic_is_contained() {
    #[derive(Clone)]
    struct ExplodingConfig;

    impl Config for ExplodingConfig {
        fn validate(_raw: &Value) -> Result<Self, ConfigError> {
            Ok(Self)
        }

        fn to_raw(&self) -> Value {
            panic!("to_raw booms inside the transition task");
        }
    }

    /// apply 先注册一条 effect，再让导出（`to_raw`）在转移任务里 panic：
    /// 这条 effect 必须被回滚（PR §4 第 10 条：失败先卸本轮 effect 再置 Failed）。
    struct ExplodingPlugin {
        cleaned: Rc<Cell<u32>>,
    }

    impl Plugin for ExplodingPlugin {
        type Config = ExplodingConfig;

        fn name(&self) -> &str {
            "export-panics"
        }

        fn apply(
            self: Rc<Self>,
            ctx: Context,
            _config: Self::Config,
        ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
            let cleaned = self.cleaned.clone();
            Box::pin(async move {
                ctx.effect("doomed-by-transition-panic", move |_scope| {
                    let cleaned = cleaned.clone();
                    Ok(Disposer::from_fn(move || cleaned.set(cleaned.get() + 1)))
                })?;
                Ok(())
            })
        }
    }

    let driver = TestDriver::new();
    let root = driver.context();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));

    let cleaned = Rc::new(Cell::new(0u32));
    let exploding = root
        .plugin(
            ExplodingPlugin {
                cleaned: cleaned.clone(),
            },
            ExplodingConfig,
        )
        .unwrap();
    let error = driver
        .block_on(exploding.await_settled())
        .expect_err("转移任务里的 panic 要变成 fiber 的错误");
    assert_eq!(error.code, ErrorCode::PluginPanicked);
    assert_eq!(exploding.state(), FiberState::Failed);
    assert_eq!(
        cleaned.get(),
        1,
        "本轮注册的 effect 也要回滚（与 apply 失败同一口径）"
    );
    assert!(
        exploding.effects().is_empty(),
        "失败之后不留 effect 条目: {:?}",
        exploding.effects()
    );
    assert!(
        sink.count_code(ErrorCode::PluginPanicked) >= 1,
        "转移任务 panic 记 plugin.panicked: {:?}",
        sink.records()
    );

    // inertia 没有被留成 Some：再 await 一次立刻返回（不是挂住）
    let again = driver.block_on(exploding.await_settled());
    assert!(again.is_err());

    // 内核照常工作
    let healthy = root
        .plugin(
            TestPlugin::new("after-transition-panic", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(healthy.await_settled()).is_ok());
    assert_eq!(healthy.state(), FiberState::Active);
    let _ = RefCell::new(0u32);
}
