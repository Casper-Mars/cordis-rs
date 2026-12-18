//! S-EXEC-01–03（设计 §10.1；API-9、API-10）：关闭的逆序清理、API-10 三个入口的线程约束、
//! 两个 Runtime 互不干扰。
//!
//! 判据来源：`docs/tech/m1-kernel-design-v1.1.md` §10.1 的 S-EXEC 组（按顺序编号）、§5.3
//! （线程模型）、§9.3（启动与关闭顺序）、§7.3（错误码）。

mod support;

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use cordis_core::internal::{self, PluginEvent, PluginPhase};
use cordis_core::{Disposer, ErrorCode, FiberState, Hook};
use cordis_runtime::{yield_now, Runtime, RuntimeConfig};
use serde_json::Value;
use support::{yield_n, RecordingSink, TestPlugin};

/// 建一个默认配置的 Runtime（测试里反复用）。
fn runtime() -> Runtime {
    Runtime::builder(RuntimeConfig::default())
        .build()
        .expect("建 Runtime")
}

/// S-EXEC-01 · API-9：关闭按根 fiber 的 effect 逆序卸载，并等清理全部完成。
#[test]
fn s_exec_01_shutdown_unloads_root_effects_in_reverse_and_waits_for_cleanup() {
    let runtime = runtime();
    let handle = runtime.handle();
    let root = runtime.root_context();

    // 根 fiber 上按 A → B → C 注册三个 effect：逆序卸载就是 C → B → A。
    let order: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    for label in ["A", "B", "C"] {
        let order = order.clone();
        root.effect(label, move |_scope| {
            Ok(Disposer::from_fn(move || order.borrow_mut().push(label)))
        })
        .expect("注册同步 effect");
    }

    // 跨插件层的逆序：后注册的子插件**先被拆**。那一下用 `internal/plugin` 的 disposed 视图看——
    // 不放进它自己的清理函数里，因为子插件的清理要走它自己 fiber 的转移（排到环上），比根自己的
    // 同步 effect 晚跑完（§8.3：顶层 effect 并发清、各自内部逆序）。所以「逆序」的可观察形态是：
    // 子插件的 dispose 通知早于根自己的 C，而它的**清理完成**在最后。
    let disposed_order = order.clone();
    root.on(
        internal::plugin(),
        Hook::plain(move |event: &PluginEvent| {
            if event.phase() == PluginPhase::Disposed {
                disposed_order.borrow_mut().push("child-disposed");
            }
            Ok(())
        }),
    )
    .expect("订阅 internal/plugin");

    // 子插件：它的清理是**异步**的（要让出几次才跑完），证明 shutdown 会等它，不是看一眼就走。
    let cleaned = Rc::new(Cell::new(0u32));
    let cleaned_in = cleaned.clone();
    let order_in = order.clone();
    let child = root
        .plugin(
            TestPlugin::new("child", move |ctx| {
                let cleaned = cleaned_in.clone();
                let order = order_in.clone();
                Box::pin(async move {
                    ctx.effect("async-cleanup", move |_scope| {
                        let cleaned = cleaned.clone();
                        let order = order.clone();
                        Ok(Disposer::from_future(async move {
                            yield_n(3).await;
                            cleaned.set(cleaned.get() + 1);
                            order.borrow_mut().push("child-cleaned");
                        }))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .expect("装子插件");
    handle
        .block_on(child.await_settled())
        .expect("驱动")
        .expect("子插件激活不了");
    assert_eq!(child.state(), FiberState::Active);
    assert!(order.borrow().is_empty(), "shutdown 之前不该有清理跑过");

    handle.block_on(handle.shutdown()).expect("驱动关闭");

    assert_eq!(
        &*order.borrow(),
        &["child-disposed", "C", "B", "A", "child-cleaned"],
        "根 effect 栈逆序：后注册的子插件先被拆，根自己的 C → B → A 逆序清，子插件的异步清理最后跑完"
    );
    assert_eq!(
        cleaned.get(),
        1,
        "异步清理在 shutdown 返回前跑完（不留下悬挂清理）"
    );
    assert_eq!(child.state(), FiberState::Disposed, "子插件被卸载");
    assert!(
        root.fiber().effects().is_empty(),
        "根 fiber 不留 effect 条目：{:?}",
        root.fiber().effects()
    );
    assert_eq!(
        root.fiber().state(),
        FiberState::Active,
        "根 fiber 的 dispose 等于 restart（K4）：卸载完 effect 之后回到 Active"
    );
    assert_eq!(
        handle
            .spawn_local(async {})
            .expect_err("关闭之后执行器不再收任务")
            .code,
        ErrorCode::Internal,
        "shutdown 之后执行器被释放"
    );
}

/// S-EXEC-01 · §9.3：宿主可以给总超时——清理卡住时 `shutdown_timeout` 到点就返回，不无限期挂住。
#[test]
fn s_exec_01_shutdown_timeout_gives_up_on_a_stuck_cleanup() {
    let runtime = runtime();
    let handle = runtime.handle();
    let root = runtime.root_context();

    // 一个永不开的闸：清理会开始，但永远不完成。
    let cleanup_started = Rc::new(Cell::new(false));
    let cleanup_started_in = cleanup_started.clone();
    root.effect("stuck", move |_scope| {
        let cleanup_started = cleanup_started_in.clone();
        Ok(Disposer::from_future(async move {
            cleanup_started.set(true);
            std::future::pending::<()>().await;
        }))
    })
    .expect("注册卡住的 effect");

    let returned = Rc::new(Cell::new(false));
    let returned_in = returned.clone();
    handle
        .block_on(async move {
            handle.shutdown_timeout(Duration::from_millis(20)).await;
            returned_in.set(true);
        })
        .expect("驱动带超时的关闭");
    assert!(cleanup_started.get(), "清理已经开始（超时的是它的完成）");
    assert!(
        returned.get(),
        "到点就返回：不无限期挂在一个永不完成的清理上"
    );
    // 总超时放弃的那一路**不关执行器**（§8.4：纤维停在 `Unloading`，宿主还能接着等）：
    assert!(
        handle.spawn_local(async {}).is_ok(),
        "超时放弃之后执行器仍然收任务（宿主可以再调 shutdown 接着等）"
    );
    assert_eq!(
        root.fiber().state(),
        FiberState::Unloading,
        "根 fiber 停在转移中态 Unloading（清理还没跑完）"
    );
}

/// S-EXEC-01 · §9.3 + §8.4：总超时放弃之后，宿主开闸再调一次 `shutdown()` 能接着把清理等完
/// （超时那一路不关执行器、也不丢下纤维的状态）。
#[test]
fn s_exec_01_shutdown_timeout_keeps_the_runtime_waitable() {
    let runtime = runtime();
    let handle = runtime.handle();
    let root = runtime.root_context();

    // 闸：清理要等一个 oneshot，测试在超时之后才开——清理只能在那之后完成。
    let (gate_tx, gate_rx) = tokio::sync::oneshot::channel::<()>();
    let cleaned = Rc::new(Cell::new(false));
    let cleaned_in = cleaned.clone();
    root.effect("gated", move |_scope| {
        let cleaned = cleaned_in.clone();
        Ok(Disposer::from_future(async move {
            let _ = gate_rx.await;
            cleaned.set(true);
        }))
    })
    .expect("注册要开闸的 effect");

    // 第一次：带 20ms 总超时——到点返回，清理还没完成，执行器没被关。
    handle
        .block_on(handle.shutdown_timeout(Duration::from_millis(20)))
        .expect("驱动带超时的关闭");
    assert!(!cleaned.get(), "闸还没开：清理没跑完");
    assert!(
        handle.spawn_local(async {}).is_ok(),
        "超时放弃之后执行器仍然收任务"
    );

    // 开闸 + 再调一次 shutdown()：这一次没有超时，清理被等完、执行器被释放。
    gate_tx.send(()).expect("开闸");
    handle.block_on(handle.shutdown()).expect("驱动关闭");
    assert!(cleaned.get(), "第二次 shutdown 把剩下的清理等完了");
    assert!(
        root.fiber().effects().is_empty(),
        "清完之后根 fiber 不留 effect 条目：{:?}",
        root.fiber().effects()
    );
    assert_eq!(
        handle
            .spawn_local(async {})
            .expect_err("清理跑完之后执行器被释放")
            .code,
        ErrorCode::Internal
    );
}

/// S-EXEC-01 · §9.3：**不经过 `block_on`**、在内核线程上手动 poll `shutdown()` 也真的会推进——这个
/// 未来自己用 `LocalSet::block_on` 把环推到清理完成（回归：以前这种驱动方式下永远 Pending）。
#[test]
fn s_exec_01_shutdown_completes_when_polled_by_hand_on_the_kernel_thread() {
    let runtime = runtime();
    let handle = runtime.handle();
    let root = runtime.root_context();

    let cleaned: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let cleaned_in = cleaned.clone();
    root.effect("sync", move |_scope| {
        let cleaned = cleaned_in.clone();
        Ok(Disposer::from_fn(move || {
            cleaned.borrow_mut().push("sync");
        }))
    })
    .expect("注册同步 effect");
    let cleaned_in = cleaned.clone();
    let child = root
        .plugin(
            TestPlugin::new("child", move |ctx| {
                let cleaned = cleaned_in.clone();
                Box::pin(async move {
                    ctx.effect("child-cleanup", move |_scope| {
                        let cleaned = cleaned.clone();
                        Ok(Disposer::from_fn(move || {
                            cleaned.borrow_mut().push("child");
                        }))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .expect("装子插件");
    handle
        .block_on(child.await_settled())
        .expect("驱动")
        .expect("插件激活");
    assert_eq!(child.state(), FiberState::Active);

    // 手动 poll（宿主自己的执行器就是这么驱动的）：没有外层的 block_on 在驱动环。
    let mut shutdown = Box::pin(handle.shutdown());
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(
        shutdown.as_mut().poll(&mut cx).is_ready(),
        "手动 poll 的 shutdown 自己把环推到清理完成，不通 Pending 挂住"
    );

    assert_eq!(
        child.state(),
        FiberState::Disposed,
        "手动 poll 也把子插件卸了"
    );
    assert_eq!(
        &*cleaned.borrow(),
        &["sync", "child"],
        "根自己的同步 effect 先清，子插件的清理随它的转移跟上"
    );
    assert!(root.fiber().effects().is_empty());
    assert_eq!(
        handle
            .spawn_local(async {})
            .expect_err("清理跑完之后执行器被释放")
            .code,
        ErrorCode::Internal
    );
}

/// S-EXEC-01 · §9.3：手动 poll（不经过 `block_on`）时**总超时也生效**：到点返回、不无限期挂住，
/// 而且超时放弃不关执行器。
#[test]
fn s_exec_01_shutdown_timeout_applies_when_polled_by_hand() {
    let runtime = runtime();
    let handle = runtime.handle();
    let root = runtime.root_context();

    let started = Rc::new(Cell::new(false));
    let started_in = started.clone();
    root.effect("stuck", move |_scope| {
        let started = started_in.clone();
        Ok(Disposer::from_future(async move {
            started.set(true);
            std::future::pending::<()>().await;
        }))
    })
    .expect("注册卡住的 effect");

    let began = std::time::Instant::now();
    let mut shutdown = Box::pin(handle.shutdown_timeout(Duration::from_millis(20)));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(
        shutdown.as_mut().poll(&mut cx).is_ready(),
        "手动 poll 的带超时关闭到点就返回"
    );
    assert!(started.get(), "清理已经开始（超时的是它的完成）");
    assert!(
        began.elapsed() >= Duration::from_millis(19),
        "真的等了那 20ms：时间轮在自驱动那一轮里生效（elapsed={:?}）",
        began.elapsed()
    );
    assert!(
        handle.spawn_local(async {}).is_ok(),
        "超时放弃不关执行器（宿主还能接着等）"
    );
}

/// S-EXEC-02 · API-10 · §5.3：`spawn_local` / `run_on_reactor` / `block_on` 在内核线程上都可用，
/// 投出去的活在环被驱动时跑掉。
#[test]
fn s_exec_02_api_10_entries_work_on_the_kernel_thread() {
    let runtime = runtime();
    let handle = runtime.handle();

    // spawn_local：任务排在环上，驱动时跑
    let spawned = Rc::new(Cell::new(false));
    let spawned_in = spawned.clone();
    handle
        .spawn_local(async move {
            spawned_in.set(true);
        })
        .expect("spawn_local 在内核线程上可用");
    assert!(!spawned.get(), "投出去不等于立刻跑（环还没被驱动）");

    // run_on_reactor：闭包同样排在环上，驱动时跑
    let closure_ran = Rc::new(Cell::new(false));
    let closure_ran_in = closure_ran.clone();
    handle
        .run_on_reactor(move || closure_ran_in.set(true))
        .expect("run_on_reactor 在内核线程上可用");

    // block_on：把一段 !Send 的未来跑到完成，同时驱动环
    let value = handle
        .block_on(async { 40 + 2 })
        .expect("block_on 在内核线程上可用");
    assert_eq!(value, 42, "block_on 把未来的输出交回来");
    assert!(
        !spawned.get(),
        "被包的未来立刻就绪时不顺带驱动环（tokio 的口径）"
    );

    // 让出一次（用本 crate 公开的 yield_now，宿主不必自己依赖 tokio）：这一轮环把排着队的两件
    // 活都跑完
    handle.block_on(yield_now()).expect("驱动环");
    assert!(spawned.get(), "spawn_local 的任务被环驱动");
    assert!(closure_ran.get(), "run_on_reactor 的闭包被环驱动");
}

/// S-EXEC-02 · API-10 · §5.3：错线程调用回 `lifecycle.wrong_thread`，不 panic。
#[test]
fn s_exec_02_wrong_thread_calls_return_lifecycle_wrong_thread() {
    let runtime = runtime();
    let handle = runtime.handle();
    let root = runtime.root_context();

    // 句柄是 Send 的纯数据：搬到别的线程上，三个入口都拒绝（不 panic、不动内核）。
    let other = std::thread::spawn(move || {
        let spawn = handle
            .spawn_local(async {})
            .expect_err("错线程 spawn_local");
        let reactor = handle
            .run_on_reactor(|| panic!("错线程不该真的跑这个闭包"))
            .expect_err("错线程 run_on_reactor");
        let block = handle.block_on(async { 1 }).expect_err("错线程 block_on");
        (spawn.code, reactor.code, block.code)
    })
    .join()
    .expect("错线程调用不该 panic（它回错误）");
    assert_eq!(
        other,
        (
            ErrorCode::LifecycleWrongThread,
            ErrorCode::LifecycleWrongThread,
            ErrorCode::LifecycleWrongThread,
        ),
        "三个入口都回 lifecycle.wrong_thread"
    );

    // 内核线程上这个 Runtime 照常可用（上面那三次没有动到它）
    assert!(handle.block_on(async { 7 }).is_ok());
    let fiber = root
        .plugin(
            TestPlugin::new("after-wrong-thread", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .expect("装插件");
    handle
        .block_on(fiber.await_settled())
        .expect("驱动")
        .expect("插件照常激活");
    assert_eq!(fiber.state(), FiberState::Active);
}

/// API-10 · §5.3：嵌套 `block_on`（在已经跑在环上的任务里再调）回错误，不 panic。
#[test]
fn nested_block_on_reports_an_error_instead_of_panicking() {
    let runtime = runtime();
    let handle = runtime.handle();

    // 在 block_on 包的未来里再调一次 block_on：tokio 的 block_on 在异步上下文里会 panic，
    // 这里必须回错误。
    let code = handle
        .block_on(async move {
            handle
                .block_on(async { 1 })
                .expect_err("嵌套 block_on")
                .code
        })
        .expect("外层 block_on 正常返回");
    assert_eq!(
        code,
        ErrorCode::Internal,
        "嵌套 block_on 回 internal，不是 panic"
    );

    // 同样的道理：run_on_reactor 的闭包里也不该炸
    let nested_code = Rc::new(Cell::new(None));
    let nested_code_in = nested_code.clone();
    handle
        .run_on_reactor(move || {
            nested_code_in.set(Some(
                handle
                    .block_on(async { 1 })
                    .expect_err("闭包里的 block_on")
                    .code,
            ))
        })
        .expect("投闭包");
    handle.block_on(yield_now()).expect("驱动环");
    assert_eq!(
        nested_code.get(),
        Some(ErrorCode::Internal),
        "run_on_reactor 闭包里的 block_on 同样回错误"
    );
}

/// API-10 · §5.3 + S-EXEC-03：同一线程上两个 Runtime，「在 A 的 block_on 里调 B 的 block_on」也回
/// 错误、不 panic —— 嵌套守卫看的是 tokio 的运行时上下文，不是「同一个 Runtime」。
#[test]
fn nested_block_on_across_two_runtimes_returns_an_error_instead_of_panicking() {
    let a = runtime();
    let b = runtime();
    let handle_a = a.handle();
    let handle_b = b.handle();

    // A 的 block_on 里调 B 的 block_on：B 那边必须挡住（否则 tokio 会 panic）。
    let code = handle_a
        .block_on(async move {
            handle_b
                .block_on(async { 1 })
                .expect_err("跨 Runtime 的嵌套 block_on")
                .code
        })
        .expect("外层 block_on 正常返回");
    assert_eq!(
        code,
        ErrorCode::Internal,
        "跨 Runtime 嵌套 block_on 回 internal，不是 panic"
    );

    // 反过来也一样。
    let code = handle_b
        .block_on(async move {
            handle_a
                .block_on(async { 2 })
                .expect_err("反方向的跨 Runtime 嵌套 block_on")
                .code
        })
        .expect("外层 block_on 正常返回");
    assert_eq!(code, ErrorCode::Internal);

    // 两个 Runtime 都没被弄坏：各自照常能驱动。
    assert_eq!(handle_a.block_on(async { 11 }).expect("A 还能驱动"), 11);
    assert_eq!(handle_b.block_on(async { 22 }).expect("B 还能驱动"), 22);
}

/// API-9 · §5.3：`shutdown()` 在别的线程上被创建 / poll 时**什么都不做就完成**（契约 §7.1 的签名
/// `-> impl Future<Output = ()>` 没有错误通道；句柄是 `Send + Copy`，别的线程确实造得出来），
/// 内核线程上的关闭照常工作。
#[test]
fn shutdown_polled_on_another_thread_does_nothing() {
    let runtime = runtime();
    let handle = runtime.handle();
    let root = runtime.root_context();

    // 内核上挂一个 effect + 一个插件，用来观察「有没有被清」。
    let cleaned = Rc::new(Cell::new(false));
    let cleaned_in = cleaned.clone();
    root.effect("cleanup", move |_scope| {
        let cleaned = cleaned_in.clone();
        Ok(Disposer::from_fn(move || cleaned.set(true)))
    })
    .expect("注册 effect");
    let fiber = root
        .plugin(
            TestPlugin::new("keep", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .expect("装插件");
    handle
        .block_on(fiber.await_settled())
        .expect("驱动")
        .expect("插件激活");
    assert_eq!(fiber.state(), FiberState::Active);

    // 句柄搬到别的线程，在那里造出 shutdown 的未来并 poll 它：第一次 poll 就完成。
    let ready = std::thread::spawn(move || {
        let mut shutdown = Box::pin(handle.shutdown());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        shutdown.as_mut().poll(&mut cx).is_ready()
    })
    .join()
    .expect("错线程 poll shutdown 不该 panic");
    assert!(ready, "错线程 poll shutdown：第一次 poll 就完成");

    // 一次都没动到内核：effect 还在、插件还是 Active、执行器也还收任务。
    assert!(!cleaned.get(), "错线程的 shutdown 一条 effect 都没清");
    assert_eq!(
        fiber.state(),
        FiberState::Active,
        "错线程的 shutdown 没卸载插件"
    );
    assert!(
        handle.spawn_local(async {}).is_ok(),
        "错线程的 shutdown 没关执行器"
    );

    // 内核线程上再关一次：这才真的清掉。
    handle.block_on(handle.shutdown()).expect("驱动关闭");
    assert!(cleaned.get(), "内核线程上的 shutdown 才真的清理");
    assert_eq!(fiber.state(), FiberState::Disposed);
}

/// S-EXEC-03 · API-9、API-10：两个 Runtime 互不干扰——各自的环只驱动自己的任务，各自的日志 sink、
/// 关闭与句柄互不影响。
#[test]
fn s_exec_03_two_runtimes_do_not_interfere() {
    let a = runtime();
    let b = runtime();
    let handle_a = a.handle();
    let handle_b = b.handle();
    let root_a = a.root_context();
    let root_b = b.root_context();

    let sink_a = RecordingSink::new();
    let sink_b = RecordingSink::new();
    a.install_log_sink(Rc::new(sink_a.clone()));
    b.install_log_sink(Rc::new(sink_b.clone()));

    // 两个 Runtime 各自装一个插件
    let fiber_a = root_a
        .plugin(
            TestPlugin::new("plugin-a", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .expect("装 A 的插件");
    let fiber_b = root_b
        .plugin(
            TestPlugin::new("plugin-b", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .expect("装 B 的插件");

    // 只驱动 A：A 的插件激活，B 的转移还在 B 的环里没人驱动（Loading）
    handle_a
        .block_on(fiber_a.await_settled())
        .expect("驱动")
        .expect("A 的插件激活");
    assert_eq!(fiber_a.state(), FiberState::Active);
    assert_eq!(
        fiber_b.state(),
        FiberState::Loading,
        "驱动 A 不会推进 B 的转移"
    );

    // 投到 A 的环上的活，只在驱动 A 时跑
    let ran_a = Rc::new(Cell::new(false));
    let ran_a_in = ran_a.clone();
    handle_a
        .spawn_local(async move {
            ran_a_in.set(true);
        })
        .expect("投到 A 的环上");
    handle_b.block_on(yield_n(3)).expect("驱动 B 的环");
    assert!(!ran_a.get(), "驱动 B 不会跑 A 的任务");
    assert_eq!(
        fiber_b.state(),
        FiberState::Active,
        "驱动 B 把 B 的插件激活了"
    );
    handle_a.block_on(yield_n(1)).expect("驱动 A 的环");
    assert!(ran_a.get(), "驱动 A 才跑 A 的任务");

    // 日志各进各的 sink
    root_a.logger("a").info("a-only");
    root_b.logger("b").info("b-only");
    assert_eq!(sink_a.messages(), vec!["a-only".to_string()]);
    assert_eq!(sink_b.messages(), vec!["b-only".to_string()]);

    // 关掉 A：A 的插件被卸载、A 的执行器不再收任务；B 照常工作
    handle_a.block_on(handle_a.shutdown()).expect("驱动关闭");
    assert_eq!(fiber_a.state(), FiberState::Disposed);
    assert_eq!(
        handle_a
            .spawn_local(async {})
            .expect_err("A 的执行器已经释放")
            .code,
        ErrorCode::Internal
    );
    assert_eq!(fiber_b.state(), FiberState::Active, "关 A 不影响 B");
    let fiber_b2 = root_b
        .plugin(
            TestPlugin::new("plugin-b2", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .expect("B 还能装新插件");
    handle_b
        .block_on(fiber_b2.await_settled())
        .expect("驱动")
        .expect("B 的插件照常激活");
    assert_eq!(fiber_b2.state(), FiberState::Active);

    handle_b.block_on(handle_b.shutdown()).expect("驱动关闭");
    assert_eq!(fiber_b.state(), FiberState::Disposed);
}
