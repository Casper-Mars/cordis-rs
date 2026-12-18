//! 驱动不变量（评审 X1 / X2 / X3）：一轮转移必须始终**有且只有一个驱动者**，驱动权交接要带 wake。
//!
//! 这个文件里的等待方一律用 `support::poll_until_woken` 驱动——**只在被 waker 唤醒时才复 poll**。
//! 无条件复 poll 的 `block_on` / `run_until_stalled` 会把「该 wake 时没 wake」掩盖过去：
//! X1 就是这么漏过去的（一轮跑完时没有再认领刚排出的下一轮，可是重试一次就过）。
//!
//! | 用例 | 钉的东西 |
//! | --- | --- |
//! | `a_waiter_after_an_aborted_round_is_woken_and_converges` | 等待方被丢 → abort 重排一轮 → 下一个等待方必须认领并收敛（X1 abort 支 + X3 重跑） |
//! | `a_waiter_after_a_transition_panic_is_woken_and_converges` | 转移级 panic → `retrigger_for_cleanup` 再排一轮 → 等待方必须接着认领（X1 panic 支） |
//! | `dropping_the_executor_mid_round_does_not_strand_the_waiter` | 执行器中途被丢 → 在飞那一轮收口 + 重排 → 等待方仍能被 wake（X2） |
//! | `dropping_a_waiter_with_an_executor_does_not_replay_apply` | 有执行器时丢弃等待方不中止那一轮、apply 不重跑（X3 的另一半） |
//! | `a_waiter_survives_an_executor_that_drops_the_task_before_polling_it` | 执行器在任务**首 poll 之前**就丢掉它（接收即丢型 spawner）时，等待方仍能收敛（Y1） |
//! | `a_rejected_spawn_is_reported_as_failed_and_handed_to_the_waiter` | 执行器拒绝任务时 `state()` 当场就是 `Failed`、等待方拿到同一条错误（Z-b） |

mod support;

use std::cell::Cell;
use std::rc::Rc;

use cordis_core::{
    Config, ConfigError, Context, CordisError, Disposer, ErrorCode, FiberState, LocalBoxFuture,
    LocalSpawner, Plugin,
};
use serde_json::Value;
use support::{flag_waker, poll_once, poll_until_woken, Gate, RecordingSink, TestDriver};

/// 记数 + 闸门插件：apply 起来就 +1、注册一条会记数的 effect，然后卡在闸上。
struct GatedCountingPlugin {
    applies: Rc<Cell<u32>>,
    cleaned: Rc<Cell<u32>>,
    gate: Gate,
}

impl Plugin for GatedCountingPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "gated-counting"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        let applies = self.applies.clone();
        let cleaned = self.cleaned.clone();
        let gate = self.gate.clone();
        Box::pin(async move {
            applies.set(applies.get() + 1);
            ctx.effect("counted", move |_scope| {
                Ok(Disposer::from_fn(move || {
                    cleaned.set(cleaned.get() + 1);
                }))
            })?;
            gate.wait().await;
            Ok(())
        })
    }
}

/// 转移级 panic：apply 正常返回并注册一条 effect，随后导出（`Config::to_raw`）在转移任务里 panic。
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
                Ok(Disposer::from_fn(move || {
                    cleaned.set(cleaned.get() + 1);
                }))
            })?;
            Ok(())
        })
    }
}

/// X1 · abort 支（顺带钉 X3 的重跑口径）：等待方被丢 → abort 重排一轮 → 下一个等待方
/// 必须认领并收敛（按 waker 复 poll，不给它「无条件重试」遮掩的机会）。
#[test]
fn a_waiter_after_an_aborted_round_is_woken_and_converges() {
    let applies = Rc::new(Cell::new(0u32));
    let cleaned = Rc::new(Cell::new(0u32));
    let root = Context::root(); // 无执行器：等待点是唯一的驱动点
    let gate = Gate::new();
    let fiber = root
        .plugin(
            GatedCountingPlugin {
                applies: applies.clone(),
                cleaned: cleaned.clone(),
                gate: gate.clone(),
            },
            Value::Null,
        )
        .unwrap();
    let (waker, woken) = flag_waker();

    // 等待方 A：poll 一次 → 认领并发起 apply #1（卡在闸上）
    let mut a = Box::pin(fiber.await_settled());
    assert!(poll_once(&mut a, &waker).is_pending());
    assert_eq!(applies.get(), 1);
    assert_eq!(fiber.state(), FiberState::Loading);
    // 丢掉 A：中止在飞一轮 + 重排一轮
    drop(a);
    gate.open();

    // 等待方 B：只在被 wake 时才复 poll
    let mut b = Box::pin(fiber.await_settled());
    let outcome = poll_until_woken(
        &mut b,
        &waker,
        &woken,
        32,
        "abort 之后新的等待方必须被 wake 到收敛（X1 abort 支）",
    );
    assert!(outcome.is_ok(), "重排的那一轮应当成功: {outcome:?}");
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(applies.get(), 2, "无执行器时 apply 重跑一次");
    assert_eq!(cleaned.get(), 1, "重跑之前先清掉半注册的 effect");
    assert_eq!(fiber.effects().len(), 1, "重跑后只剩一条 effect");
}

/// X1 · panic 支：转移级 panic 之后 `retrigger_for_cleanup` 会再排一轮（清残留），
/// 等待方必须接着认领那一轮——不能挂在它的信号上返回 Pending。
#[test]
fn a_waiter_after_a_transition_panic_is_woken_and_converges() {
    let root = Context::root();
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
    let (waker, woken) = flag_waker();
    let mut waiting = Box::pin(exploding.await_settled());
    let outcome = poll_until_woken(
        &mut waiting,
        &waker,
        &woken,
        32,
        "转移级 panic 之后等待方必须被 wake 到收敛（X1 panic 支）",
    );
    let error = outcome.expect_err("转移级 panic 要变成 fiber 的错误");
    assert_eq!(error.code, ErrorCode::PluginPanicked);
    assert_eq!(exploding.state(), FiberState::Failed);
    assert_eq!(cleaned.get(), 1, "失败回滚清掉了本轮 effect");
    assert!(exploding.effects().is_empty(), "effect 树空了");
    assert!(
        sink.count_code(ErrorCode::PluginPanicked) >= 1,
        "记了 plugin.panicked"
    );
}

/// X2：执行器中途被丢 → 队列里那一轮（含在飞 apply）消失。执行器那一支的 Drop 收口
/// 必须和等待方那一支对称：清 inertia、唤醒等待方、重排一轮（这一轮归等待方驱动）。
#[test]
fn dropping_the_executor_mid_round_does_not_strand_the_waiter() {
    let driver = TestDriver::new();
    let root = driver.context();
    let applies = Rc::new(Cell::new(0u32));
    let cleaned = Rc::new(Cell::new(0u32));
    let gate = Gate::new();
    let fiber = root
        .plugin(
            GatedCountingPlugin {
                applies: applies.clone(),
                cleaned: cleaned.clone(),
                gate: gate.clone(),
            },
            Value::Null,
        )
        .unwrap();
    let (waker, woken) = flag_waker();
    let mut waiting = Box::pin(fiber.await_settled());
    // 第一次 poll：等待方自己不驱动（有执行器），把这一轮交给执行器队列
    assert!(poll_once(&mut waiting, &waker).is_pending());
    assert_eq!(driver.pending_tasks(), 1, "这一轮排进执行器队列");
    driver.run_until_stalled();
    assert_eq!(applies.get(), 1, "执行器把 apply 跑起来了");
    assert_eq!(fiber.state(), FiberState::Loading);

    // 宿主把执行器丢掉（关执行器）：队列里那一轮连同在飞 apply 一起消失
    drop(driver);
    gate.open();

    // 等待方仍要被 wake 到（执行器那一支的 Drop 收口重排了一轮，归等待方驱动）
    let outcome = poll_until_woken(
        &mut waiting,
        &waker,
        &woken,
        32,
        "执行器被丢之后等待方必须仍被 wake 到收敛（X2）",
    );
    assert!(outcome.is_ok(), "重排的那一轮应当成功: {outcome:?}");
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(applies.get(), 2, "归等待方重排的那一轮又 apply 了一次");
    assert_eq!(cleaned.get(), 1, "在飞那一轮半注册的 effect 先被清掉");
    assert_eq!(fiber.effects().len(), 1);
}

/// X3 的另一半：有执行器时丢弃等待方**不中止**那一轮（它归执行器队列），apply 不重跑。
#[test]
fn dropping_a_waiter_with_an_executor_does_not_replay_apply() {
    let driver = TestDriver::new();
    let root = driver.context();
    let applies = Rc::new(Cell::new(0u32));
    let cleaned = Rc::new(Cell::new(0u32));
    let gate = Gate::new();
    let fiber = root
        .plugin(
            GatedCountingPlugin {
                applies: applies.clone(),
                cleaned: cleaned.clone(),
                gate: gate.clone(),
            },
            Value::Null,
        )
        .unwrap();
    let (waker, _woken) = flag_waker();
    let mut waiting = Box::pin(fiber.await_settled());
    assert!(poll_once(&mut waiting, &waker).is_pending());
    driver.run_until_stalled();
    assert_eq!(applies.get(), 1);
    // 丢等待方：这一轮还在执行器队列里，不该被中止
    drop(waiting);
    gate.open();
    driver.run_until_stalled();
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(applies.get(), 1, "有执行器时丢等待方不重跑 apply");
    assert_eq!(cleaned.get(), 0, "没有半注册的 effect 要清");
    assert_eq!(fiber.effects().len(), 1);
}
/// 接收即丢型执行器：接受任务但从不 poll、立刻丢掉（Y1 的触发方式之一；仓库自己的
/// `api_signatures.rs::NullSpawner` 也是这种形态）。
struct DropAllSpawner;

impl LocalSpawner for DropAllSpawner {
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError> {
        // 连首 poll 都没跑到就丢掉
        drop(task);
        Ok(())
    }
}

/// Y1：执行器在任务的**首 poll 之前**就把它丢了（接收即丢型 spawner / 执行器还没跑到就被关）。
/// 交给执行器的就是 `InertiaDriver` 本身，所以这时候也走它的 Drop 收口：清 `inertia`、
/// 重排一轮（归等待点），等待方被 wake 到并收敛；`state()` 不会停在 `Loading`。
#[test]
fn a_waiter_survives_an_executor_that_drops_the_task_before_polling_it() {
    // 宿主留着执行器（内核只持 `Weak`）：`spawner` 这个绑定要活到这个用例结束。
    let spawner: Rc<dyn LocalSpawner> = Rc::new(DropAllSpawner);
    let root = Context::root_with_spawner(spawner.clone());
    let applies = Rc::new(Cell::new(0u32));
    let cleaned = Rc::new(Cell::new(0u32));
    let gate = Gate::new();
    let fiber = root
        .plugin(
            GatedCountingPlugin {
                applies: applies.clone(),
                cleaned: cleaned.clone(),
                gate: gate.clone(),
            },
            Value::Null,
        )
        .unwrap();
    // 创建插件时这一轮就被交给了执行器，执行器立刻丢了它 → Drop 收口把这一轮重排给等待点。
    gate.open();
    let (waker, woken) = flag_waker();
    let mut waiting = Box::pin(fiber.await_settled());
    let outcome = poll_until_woken(
        &mut waiting,
        &waker,
        &woken,
        32,
        "执行器在首 poll 之前丢掉任务时，等待方仍要被 wake 到收敛（Y1）",
    );
    assert!(outcome.is_ok(), "重排的那一轮应当成功: {outcome:?}");
    assert_eq!(fiber.state(), FiberState::Active, "不会停在 Loading");
    assert_eq!(applies.get(), 1, "apply 跑了一次");
    assert_eq!(fiber.effects().len(), 1);

    // dispose 同样要收敛（Y1 的另一半：dispose 也会永久 Pending）。
    let mut disposing = Box::pin(fiber.dispose());
    poll_until_woken(
        &mut disposing,
        &waker,
        &woken,
        32,
        "执行器在首 poll 之前丢掉任务时，dispose 也要收敛（Y1）",
    );
    assert_eq!(fiber.state(), FiberState::Disposed);
    assert_eq!(cleaned.get(), 1, "卸载把 effect 清掉了");
}

/// 拒绝型执行器：任务被丢掉并回 `Err`（例如执行器已关闭）。
struct RejectingSpawner;

impl LocalSpawner for RejectingSpawner {
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError> {
        drop(task);
        Err(CordisError::new(ErrorCode::Internal, "executor is closed"))
    }
}

/// Z-b：执行器拒绝任务时，`state()` 当场就是 `Failed`（`6.4` 判定顺序第 2 条：error 有值），
/// 不能留着 abort 那一步写回的 `Loading`；等待方也要被 wake 到并拿到同一条错误。
#[test]
fn a_rejected_spawn_is_reported_as_failed_and_handed_to_the_waiter() {
    // 宿主留着执行器（内核只持 Weak）
    let spawner: Rc<dyn LocalSpawner> = Rc::new(RejectingSpawner);
    let root = Context::root_with_spawner(spawner.clone());
    let applies = Rc::new(Cell::new(0u32));
    let cleaned = Rc::new(Cell::new(0u32));
    let gate = Gate::new();
    let fiber = root
        .plugin(
            GatedCountingPlugin {
                applies: applies.clone(),
                cleaned: cleaned.clone(),
                gate: gate.clone(),
            },
            Value::Null,
        )
        .unwrap();
    assert_eq!(
        fiber.state(),
        FiberState::Failed,
        "拒绝之后当场就是 Failed（Z-b）"
    );
    let recorded = fiber.error().expect("拒绝的错误要记在 fiber 上");
    assert_eq!(recorded.code, ErrorCode::Internal);

    // 等待方也要拿到同一条错误（不能永久 Pending）。
    gate.open();
    let (waker, woken) = flag_waker();
    let mut waiting = Box::pin(fiber.await_settled());
    let outcome = poll_until_woken(
        &mut waiting,
        &waker,
        &woken,
        32,
        "执行器拒绝任务时，等待方也要被 wake 到并把错误上抛（Z-b）",
    );
    assert_eq!(
        outcome.expect_err("拒绝要上抛给等待方").code,
        ErrorCode::Internal
    );
    assert_eq!(fiber.state(), FiberState::Failed);
    assert_eq!(applies.get(), 0, "被拒绝的那一轮没有 apply 过");
    assert_eq!(cleaned.get(), 0, "没有 effect 注册过，也就没有清理");
}
