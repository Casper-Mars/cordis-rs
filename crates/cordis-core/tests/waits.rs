//! core 的等待原语必须能被真实执行器唤醒（评审 M3）。
//!
//! 这里用一个「只在被 wake 时才复 poll」的迷你执行器：第一次 poll 等不到，只有当 core 在信号
//! 触发时真的 wake 了登记过的 waker，这个测试才会走到 Ready。若 `Signal` 不注册 waker，
//! 这条测试会一直停在那次 poll 上（迭代上限里 panic）。
//!
//! | 用例 | 钉的东西 |
//! | --- | --- |
//! | `waits_are_woken_when_the_inertia_signal_fires` | await_settled 挂在 inertia 信号上，转移完成时被 wake（含没有执行器时等待点自己推进） |
//! | `dispose_waits_are_woken_by_the_executor` | dispose 的等待方同样被 wake |
//! | `update_schedules_a_single_transition_round` | 一次 update 只排一轮转移 |

mod support;

use std::future::Future;
use std::task::{Context as TaskContext, Poll};

use cordis_core::{Disposer, FiberState};
use serde_json::Value;
use support::{flag_waker, TestDriver, TestPlugin};

/// 只在被 wake 过之后才允许复 poll 的执行器。
struct WakeOnlyExecutor {
    woken: std::sync::Arc<std::sync::atomic::AtomicBool>,
    waker: std::task::Waker,
}

impl WakeOnlyExecutor {
    fn new() -> Self {
        let (waker, woken) = flag_waker();
        Self { woken, waker }
    }
}

/// M3：`await_settled` 挂在 inertia 信号上，转移完成时被 wake 才继续。
#[test]
fn waits_are_woken_when_the_inertia_signal_fires() {
    let driver = TestDriver::new();
    let root = driver.context();
    let fiber = root
        .plugin(
            TestPlugin::new("wake-me", |ctx| {
                Box::pin(async move {
                    ctx.effect("probe", |_scope| Ok(Disposer::noop()))?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    let executor = WakeOnlyExecutor::new();
    let mut waiting = Box::pin(fiber.await_settled());
    let mut cx = TaskContext::from_waker(&executor.waker);

    // 第一次 poll：转移还在排队，等待方挂在信号上 → Pending
    assert!(
        waiting.as_mut().poll(&mut cx).is_pending(),
        "转移没跑完之前等待方应当是 Pending"
    );
    executor
        .woken
        .store(false, std::sync::atomic::Ordering::SeqCst);

    // 执行器把任务跑完：core 必须在信号触发时 wake 登记过的 waker
    driver.run_until_stalled();
    assert!(
        executor.woken.load(std::sync::atomic::Ordering::SeqCst),
        "信号触发后必须 wake 等待方（否则真实执行器不会再 poll 它）"
    );

    // 被 wake 之后复 poll 就收敛
    let outcome = match waiting.as_mut().poll(&mut cx) {
        Poll::Ready(outcome) => outcome,
        Poll::Pending => panic!("被 wake 之后复 poll 应当是 Ready"),
    };
    assert!(outcome.is_ok());
    assert_eq!(fiber.state(), FiberState::Active);
}

/// M3：`dispose` 也一样能被执行器唤醒（effect 清理 join 挂在信号上）。
#[test]
fn dispose_waits_are_woken_by_the_executor() {
    let driver = TestDriver::new();
    let root = driver.context();
    let fiber = root
        .plugin(
            TestPlugin::new("slow-cleanup", |ctx| {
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

    let executor = WakeOnlyExecutor::new();
    let mut disposing = Box::pin(fiber.dispose());
    let mut cx = TaskContext::from_waker(&executor.waker);
    assert!(
        disposing.as_mut().poll(&mut cx).is_pending(),
        "异步清理没跑完之前 dispose 应当是 Pending"
    );
    executor
        .woken
        .store(false, std::sync::atomic::Ordering::SeqCst);

    driver.run_until_stalled();
    assert!(
        executor.woken.load(std::sync::atomic::Ordering::SeqCst),
        "dispose 的等待方必须被 wake"
    );
    match disposing.as_mut().poll(&mut cx) {
        Poll::Ready(()) => {}
        Poll::Pending => panic!("被 wake 之后 dispose 应当是 Ready"),
    }
    assert_eq!(fiber.state(), FiberState::Disposed);

    // 没有执行器（Context::root）时：没有 spawner，转移停在原地，但等待点能自己推进
    let plain = cordis_core::Context::root();
    let fiber = plain
        .plugin(
            TestPlugin::new("no-executor", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    let mut waiting = Box::pin(fiber.await_settled());
    let (waker, _) = flag_waker();
    let mut cx = TaskContext::from_waker(&waker);
    for _ in 0..16 {
        if let Poll::Ready(outcome) = waiting.as_mut().poll(&mut cx) {
            assert!(outcome.is_ok());
            assert_eq!(fiber.state(), FiberState::Active);
            return;
        }
    }
    panic!("没有执行器时，等待点自己应当能把停放的转移推到收敛");
}

/// 返工 3（minor）：一次 `update()` 只排一轮转移——`refresh()` 已经排了转移时不再补排，
/// 不会因为「refresh + 无条件 schedule」多跑一条空轮次。
#[test]
fn update_schedules_a_single_transition_round() {
    let driver = TestDriver::new();
    let root = driver.context();
    let fiber = root
        .plugin(
            TestPlugin::new("update-cadence", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());

    let before = driver.spawns();
    assert!(driver
        .block_on(fiber.update(serde_json::json!({ "v": 1 })))
        .is_ok());
    assert_eq!(driver.spawns() - before, 1, "一次 update 只排一轮转移");
    assert_eq!(fiber.state(), FiberState::Active);
}
