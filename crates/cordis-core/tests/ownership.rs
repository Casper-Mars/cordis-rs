//! 句柄丢光之后的释放：停放 / 排队的任务不得持有它驱动的 fiber（M1 的回归网）。
//!
//! 判据：`FiberCell` / `EffectNode` 的图里不能出现「自己 → 停放任务 → 自己」的强引用环，
//! 否则 `Context` / `Fiber` 句柄丢光也不会释放插件体。四个场景：
//! ① 无执行器、转移停在停放表里；② 无执行器、异步 effect 的 setup 停在屏障上；
//! ③ 有执行器、但队列里的驱动任务没被驱动；④ 对照组：驱动到收敛再丢句柄（应当释放）。

mod support;

use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;
use std::task::Poll;

use cordis_core::{Context, CordisError, Disposer, FiberState, LocalBoxFuture, Plugin};
use serde_json::Value;
use support::{flag_waker, poll_once, Gate, TestDriver};

/// 用 Drop 计数判断「插件体 / setup 捕获物有没有被释放」。
struct DropProbe(Rc<Cell<u32>>);

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

/// 插件体自己就握着探针：fiber 释放（连带它持有的 apply 闭包）时探针落地。
struct ProbePlugin {
    probe: DropProbe,
}

impl Plugin for ProbePlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "probe-plugin"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            // 探针只用来观察 Drop（不读值）：它跟着 `Rc<Self>`（fiber 持有的 apply 闭包）一起释放。
            let _ = &self.probe;
            ctx.effect("probe", |_scope| Ok(Disposer::noop()))?;
            Ok(())
        })
    }
}

/// apply 里排一个**停在 setup 屏障上**的异步 effect，探针进它的 init future。
struct AsyncProbePlugin {
    dropped: Rc<Cell<u32>>,
    gate: Gate,
}

impl Plugin for AsyncProbePlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "async-probe-plugin"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        let dropped = self.dropped.clone();
        let gate = self.gate.clone();
        Box::pin(async move {
            let probe = DropProbe(dropped);
            let _ = ctx.effect_async("parked-setup", async move {
                // 探针跟着 setup 的 init future 走；它停在屏障上时不该被释放，句柄丢光后要释放。
                let _keep = probe;
                gate.wait().await;
                Ok(Disposer::noop())
            })?;
            Ok(())
        })
    }
}

/// 没有执行器时的最小驱动：反复 poll 一个未来（等待点会自己推进停放的转移）。
fn drive<F: Future>(fut: F) -> F::Output {
    let mut fut = Box::pin(fut);
    let (waker, _) = flag_waker();
    for _ in 0..10_000 {
        if let Poll::Ready(value) = poll_once(&mut fut, &waker) {
            return value;
        }
    }
    panic!("drive: 未来在 10000 次轮询内没有完成");
}

/// ① 无执行器：`ctx.plugin` 之后从不等，转移停在停放表里——丢句柄要释放插件体。
#[test]
fn dropping_handles_releases_a_parked_transition() {
    let dropped = Rc::new(Cell::new(0));
    {
        let root = Context::root();
        let fiber = root
            .plugin(
                ProbePlugin {
                    probe: DropProbe(dropped.clone()),
                },
                Value::Null,
            )
            .unwrap();
        assert_eq!(dropped.get(), 0, "句柄还在");
        drop(fiber);
        drop(root);
    }
    assert_eq!(
        dropped.get(),
        1,
        "停放着的转移只持 Weak，不该把插件体钉在内存里"
    );
}

/// ② 无执行器：异步 effect 的 setup 停在屏障上——丢句柄要释放它捕获的东西。
#[test]
fn dropping_handles_releases_a_parked_effect_setup() {
    let dropped = Rc::new(Cell::new(0));
    {
        let root = Context::root();
        let fiber = root
            .plugin(
                AsyncProbePlugin {
                    dropped: dropped.clone(),
                    gate: Gate::new(),
                },
                Value::Null,
            )
            .unwrap();
        assert!(
            drive(fiber.await_settled()).is_ok(),
            "apply 被等待点推到收敛"
        );
        assert_eq!(fiber.state(), FiberState::Active);
        assert_eq!(dropped.get(), 0, "setup 还停在屏障上，探针还在");
        drop(fiber);
        drop(root);
    }
    assert_eq!(
        dropped.get(),
        1,
        "停放的 setup 任务只持 Weak，不该把它的捕获物钉在内存里"
    );
}

/// ③ 有执行器但队列里的驱动任务没被跑过——丢句柄同样要释放，驱动队列不该钉住 fiber。
#[test]
fn dropping_handles_releases_a_queued_transition_the_executor_never_ran() {
    let dropped = Rc::new(Cell::new(0));
    let driver = TestDriver::new();
    {
        let root = driver.context();
        let fiber = root
            .plugin(
                ProbePlugin {
                    probe: DropProbe(dropped.clone()),
                },
                Value::Null,
            )
            .unwrap();
        assert!(driver.pending_tasks() > 0, "驱动任务还在执行器队列里");
        drop(fiber);
        drop(root);
    }
    assert_eq!(
        dropped.get(),
        1,
        "队列里的驱动任务只持 Weak，不该把插件体钉在内存里"
    );
    // 驱动任务之后被跑到时是空操作：停放表已经不在了。
    driver.run_until_stalled();
    assert_eq!(driver.pending_tasks(), 0, "驱动任务自己收尾，不重排");
}

/// ④ 对照组：驱动到收敛之后再丢句柄——同样释放（说明上面三条不是靠「永远不释放」蒙对的）。
#[test]
fn dropping_handles_releases_a_converged_fiber() {
    let dropped = Rc::new(Cell::new(0));
    {
        let driver = TestDriver::new();
        let root = driver.context();
        let fiber = root
            .plugin(
                ProbePlugin {
                    probe: DropProbe(dropped.clone()),
                },
                Value::Null,
            )
            .unwrap();
        assert!(driver.block_on(fiber.await_settled()).is_ok());
        assert_eq!(fiber.state(), FiberState::Active);
        assert_eq!(dropped.get(), 0, "句柄还在");
        drop(fiber);
        drop(root);
    }
    assert_eq!(dropped.get(), 1, "驱动到收敛后丢句柄即释放");
}
