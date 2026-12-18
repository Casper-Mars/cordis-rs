//! S-SVC-01–06 与 DI 端到端：服务注册表与依赖收敛（K2、K3）。
//! 判据来源：docs/tech/m1-kernel-design-v1.1.md §10.1 的 S-SVC 组（按顺序编号）与 §8.2 的依赖收敛。

mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::internal;
use cordis_core::internal::ServiceEvent;
use cordis_core::{Disposer, ErrorCode, FiberState, Hook, HookOptions, Inject, ServiceKey};
use serde_json::Value;
use support::{spin_until, Gate, TestDriver, TestPlugin};

/// S-SVC-01 · K2：同一个隔离标签上重复 provide 报 lifecycle.service_conflict，且不改表。
#[test]
fn s_svc_01_duplicate_provide_is_rejected_and_leaves_the_table_untouched() {
    let driver = TestDriver::new();
    let root = driver.context();
    let key: ServiceKey<u32> = ServiceKey::new("cache");

    let first = root.provide(key, Rc::new(1u32)).expect("第一次 provide");
    let conflict = root
        .provide(key, Rc::new(2u32))
        .expect_err("同 label 重复 provide 必须报错");
    assert_eq!(conflict.code, ErrorCode::LifecycleServiceConflict);
    assert_eq!(
        root.get(&key).map(|value| *value),
        Some(1),
        "表没被改：读到的还是第一份"
    );
    assert_eq!(
        root.fiber().effects().len(),
        1,
        "失败的 provide 回滚干净，不留半条 effect"
    );

    // 退役之后同 label 才能再 provide（表里那份被摘掉了）
    driver.block_on(first.dispose());
    assert!(root.get(&key).is_none(), "退役之后读不到");
    let again = root
        .provide(key, Rc::new(3u32))
        .expect("退役后可再 provide");
    assert_eq!(root.get(&key).map(|value| *value), Some(3));
    driver.block_on(again.dispose());
    assert!(root.get(&key).is_none());
}

/// S-SVC-02 · K2：strict 查询只在提供方 fiber Active 时返回（非 Active 一律不给）。
#[test]
fn s_svc_02_strict_query_hides_a_provider_that_is_not_active() {
    let driver = TestDriver::new();
    let root = driver.context();
    let key: ServiceKey<u32> = ServiceKey::new("late");
    let gate = Gate::new();

    // 提供方：apply 里先 provide，再卡在闸上（这段时间 fiber 是 Loading，服务不该可见）
    let gate_in = gate.clone();
    let provider = root
        .plugin(
            TestPlugin::new("late-provider", move |ctx| {
                let gate = gate_in.clone();
                Box::pin(async move {
                    ctx.provide(key, Rc::new(9u32))?;
                    gate.wait().await;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .expect("装载提供方");

    let mut spin = driver.spin(provider.await_settled());
    spin_until(&mut spin, || provider.state() == FiberState::Loading);
    assert!(
        root.get(&key).is_none(),
        "提供方还在 Loading：严格查询不给（表里已经有条目，但不算可用）"
    );
    assert!(root.service("late").is_none(), "动态查询同一条口径");

    gate.open();
    assert!(spin.run().is_ok(), "提供方收敛到 Active");
    assert_eq!(provider.state(), FiberState::Active);
    assert_eq!(
        root.get(&key).map(|value| *value),
        Some(9),
        "提供方 Active 之后才读得到"
    );
    assert!(root.service("late").is_some());

    // 提供方卸载（dispose）之后又读不到：状态翻了，严格查询跟着翻
    driver.block_on(provider.dispose());
    assert!(root.get(&key).is_none(), "提供方已 dispose：读不到");
}

/// S-SVC-03 · K2、K6：退役等 dependents（依赖方 teardown 期间仍能读服务；清完才移除 provision）。
#[test]
fn s_svc_03_retirement_waits_for_dependents() {
    let driver = TestDriver::new();
    let root = driver.context();
    let key: ServiceKey<u32> = ServiceKey::new("res");

    // 提供方是根 fiber（它不会卸载）：provide 的 disposer 直接跑，次序看得最清楚
    let disposer = root.provide(key, Rc::new(42u32)).expect("provide");

    // 依赖方：cleanup 卡在闸上，好观察 teardown 期间还能不能读服务
    let gate = Gate::new();
    let teardown_started = Rc::new(Cell::new(false));
    let started_in = teardown_started.clone();
    let gate_in = gate.clone();
    let dependent = root
        .inject(Inject::of(&["res"]), move |ctx| {
            let gate = gate_in.clone();
            let started = started_in.clone();
            Box::pin(async move {
                ctx.effect("use-res", |_scope| {
                    let gate = gate.clone();
                    let started = started.clone();
                    Ok(Disposer::from_future(async move {
                        started.set(true);
                        gate.wait().await;
                    }))
                })?;
                Ok(())
            })
        })
        .expect("装载依赖方");
    assert!(
        driver.block_on(dependent.await_settled()).is_ok(),
        "依赖就绪：依赖方自动激活"
    );
    assert_eq!(dependent.state(), FiberState::Active);
    let dependent_ctx = dependent.ctx();

    // 撤下服务：disposer 先摘 store 并 notify，再等依赖方清完
    let mut spin = driver.spin(disposer.dispose());
    spin_until(&mut spin, || teardown_started.get());
    assert!(!spin.is_done(), "依赖方还没清完：disposer 不能收尾");
    assert!(root.get(&key).is_none(), "store 已经摘掉了（退役的第一步）");
    assert_eq!(
        dependent_ctx.get(&key).map(|value| *value),
        Some(42),
        "依赖方 teardown 期间仍能读服务（本轮 committed 的那份还在它手里）"
    );

    gate.open();
    spin.run();
    assert_eq!(
        dependent.state(),
        FiberState::Pending,
        "依赖被撤：依赖方卸载回到 Pending"
    );
    assert!(
        dependent_ctx.get(&key).is_none(),
        "依赖方清完之后 committed 也放掉了"
    );
}

/// S-SVC-04 · K2、K3：服务替换（impl uid 变）触发依赖方重挂。
#[test]
fn s_svc_04_replacing_the_service_remounts_dependents() {
    let driver = TestDriver::new();
    let root = driver.context();
    let key: ServiceKey<u32> = ServiceKey::new("svc");

    let calls = Rc::new(Cell::new(0));
    let seen = Rc::new(RefCell::new(Vec::new()));
    let calls_in = calls.clone();
    let seen_in = seen.clone();
    let dependent = root
        .inject(Inject::of(&["svc"]), move |ctx| {
            let calls = calls_in.clone();
            let seen = seen_in.clone();
            Box::pin(async move {
                calls.set(calls.get() + 1);
                seen.borrow_mut().push(ctx.get(&key).map(|value| *value));
                Ok(())
            })
        })
        .expect("装载依赖方");
    assert_eq!(
        dependent.state(),
        FiberState::Pending,
        "缺依赖：停在 Pending"
    );

    // 依赖就绪：自动 apply
    let first = root.provide(key, Rc::new(1u32)).expect("第一份");
    assert!(driver.block_on(dependent.await_settled()).is_ok());
    assert_eq!(dependent.state(), FiberState::Active);
    assert_eq!(calls.get(), 1);
    assert_eq!(seen.borrow().clone(), vec![Some(1)]);

    // 换一份服务：impl uid 变，epoch 跟着变，依赖方整棵重挂
    driver.block_on(first.dispose());
    assert_eq!(
        dependent.state(),
        FiberState::Pending,
        "旧的一份撤掉之后回到 Pending"
    );
    let second = root.provide(key, Rc::new(2u32)).expect("第二份");
    assert!(driver.block_on(dependent.await_settled()).is_ok());
    assert_eq!(dependent.state(), FiberState::Active);
    assert_eq!(calls.get(), 2, "替换之后重挂（apply 又跑了一次）");
    assert_eq!(seen.borrow().clone(), vec![Some(1), Some(2)]);

    driver.block_on(second.dispose());
    assert_eq!(dependent.state(), FiberState::Pending);
}

/// S-SVC-05 · K2：动态字符串查询与类型化查询读同一个实现，并存不打架。
#[test]
fn s_svc_05_dynamic_and_typed_queries_read_the_same_implementation() {
    let driver = TestDriver::new();
    let root = driver.context();
    let key: ServiceKey<u32> = ServiceKey::new("counter");

    assert!(root.get(&key).is_none(), "还没 provide：类型化查询是 None");
    assert!(root.service("counter").is_none(), "动态查询也是 None");

    let disposer = root.provide(key, Rc::new(5u32)).expect("provide");
    assert_eq!(root.get(&key).map(|value| *value), Some(5));

    let dynamic = root.service("counter").expect("动态查询读得到同一个实现");
    assert_eq!(
        dynamic.downcast_ref::<u32>(),
        Some(&5),
        "动态查询拿到的是同一个值的类型擦除句柄"
    );

    // 类型不对的键读到同一个名字：None（不 panic、不重新解释值）
    let wrong: ServiceKey<String> = ServiceKey::new("counter");
    assert!(root.get(&wrong).is_none());
    // 没提供过的名字：None
    assert!(root.service("nope").is_none());

    driver.block_on(disposer.dispose());
    assert!(root.get(&key).is_none());
    assert!(root.service("counter").is_none());
}

/// S-SVC-06 · K2：隔离不回退——隔离作用域里没有提供方时读不到，不回落父作用域那一份。
#[test]
fn s_svc_06_an_isolated_scope_does_not_fall_back_to_the_parent_view() {
    let driver = TestDriver::new();
    let root = driver.context();
    let key: ServiceKey<u32> = ServiceKey::new("view");

    let outer = root
        .provide(key, Rc::new(1u32))
        .expect("根作用域的 provide");
    assert_eq!(root.get(&key).map(|value| *value), Some(1));

    // 同作用域：子上下文沿覆盖链/根表解析到同一个标签，读得到
    assert_eq!(
        root.extend().get(&key).map(|value| *value),
        Some(1),
        "同 label 即同作用域"
    );

    // 隔离边界：换了一个新标签，那个标签上没有提供方 -> 读不到，不回落到根那份
    let isolated = root.isolate("view".into(), None);
    assert!(
        isolated.get(&key).is_none(),
        "隔离不回退（K2 的 does not inherit the injected view across an isolation boundary）"
    );
    assert!(isolated.service("view").is_none(), "动态查询同样不回退");

    // 隔离作用域里自己 provide 一份：同一 label 合并，读到的是新的一份
    let inner = isolated
        .provide(key, Rc::new(2u32))
        .expect("隔离作用域里 provide");
    assert_eq!(isolated.get(&key).map(|value| *value), Some(2));
    assert_eq!(
        root.get(&key).map(|value| *value),
        Some(1),
        "根那一份没被动过"
    );

    driver.block_on(inner.dispose());
    assert!(isolated.get(&key).is_none(), "隔离作用域那份也撤掉了");
    assert_eq!(root.get(&key).map(|value| *value), Some(1));
    driver.block_on(outer.dispose());
}

/// DI 端到端（K2、K3；§8.2）：缺依赖 Pending -> 依赖就绪自动 apply -> 撤下依赖 unload ->
/// 替换后重挂；顺带验三级链（提供方 -> 中间层 -> 依赖方）的级联收敛与 internal/service 触发。
#[test]
fn di_end_to_end_pending_activate_unload_and_remount() {
    let driver = TestDriver::new();
    let root = driver.context();

    // internal/service（触发点在本卡接上）：挂在根上下文上的监听收得到
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    root.on(
        internal::service(),
        Hook::plain(move |event: &ServiceEvent| {
            sink.borrow_mut().push(event.name().to_string());
            Ok(())
        }),
    )
    .expect("监听 internal/service");

    let alpha: ServiceKey<u32> = ServiceKey::new("alpha");
    let beta: ServiceKey<u32> = ServiceKey::new("beta");

    // 中间层：声明 alpha，提供一个基于它的 beta
    let middle_calls = Rc::new(Cell::new(0));
    let middle_calls_in = middle_calls.clone();
    let middle = root
        .inject(Inject::of(&["alpha"]), move |ctx| {
            let calls = middle_calls_in.clone();
            Box::pin(async move {
                calls.set(calls.get() + 1);
                let value = *ctx.get(&alpha).expect("alpha 应该就绪");
                ctx.provide(beta, Rc::new(value + 1))?;
                Ok(())
            })
        })
        .expect("装载中间层");

    // 末端依赖方：声明 beta
    let leaf_calls = Rc::new(Cell::new(0));
    let leaf_values = Rc::new(RefCell::new(Vec::new()));
    let leaf_calls_in = leaf_calls.clone();
    let leaf_values_in = leaf_values.clone();
    let leaf = root
        .inject(Inject::of(&["beta"]), move |ctx| {
            let calls = leaf_calls_in.clone();
            let values = leaf_values_in.clone();
            Box::pin(async move {
                calls.set(calls.get() + 1);
                values.borrow_mut().push(ctx.get(&beta).map(|value| *value));
                Ok(())
            })
        })
        .expect("装载末端依赖方");

    // 1) 缺依赖：整条链停在 Pending
    assert_eq!(middle.state(), FiberState::Pending);
    assert_eq!(leaf.state(), FiberState::Pending);
    assert_eq!(middle_calls.get(), 0);
    assert_eq!(leaf_calls.get(), 0);

    // 2) 提供方就绪：中间层自动 apply -> 它提供的 beta 就绪 -> 末端自动 apply
    let provider = root
        .plugin(
            TestPlugin::new("alpha-provider", move |ctx| {
                Box::pin(async move {
                    ctx.provide(alpha, Rc::new(10u32))?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .expect("装载提供方");
    assert!(driver.block_on(provider.await_settled()).is_ok());
    assert_eq!(provider.state(), FiberState::Active);
    assert!(driver.block_on(middle.await_settled()).is_ok());
    assert_eq!(middle.state(), FiberState::Active, "依赖就绪：自动 apply");
    assert!(driver.block_on(leaf.await_settled()).is_ok());
    assert_eq!(leaf.state(), FiberState::Active);
    assert_eq!(middle_calls.get(), 1);
    assert_eq!(leaf_calls.get(), 1);
    assert_eq!(leaf_values.borrow().clone(), vec![Some(11)]);
    assert!(
        events.borrow().iter().any(|name| name == "alpha"),
        "provide 会触发 internal/service：{events:?}",
        events = events.borrow()
    );
    assert!(
        events.borrow().iter().any(|name| name == "beta"),
        "中间层 provide 也触发 internal/service：{events:?}",
        events = events.borrow()
    );

    // 3) 撤下依赖：提供方卸载 -> 中间层 unload（顺带撤掉它的 beta）-> 末端 unload
    driver.block_on(provider.dispose());
    assert_eq!(provider.state(), FiberState::Disposed);
    assert_eq!(
        middle.state(),
        FiberState::Pending,
        "依赖被撤：中间层卸载回到 Pending"
    );
    assert_eq!(
        leaf.state(),
        FiberState::Pending,
        "级联：中间层撤掉 beta，末端也卸载"
    );
    assert!(root.get(&alpha).is_none());
    assert!(root.get(&beta).is_none());

    // 4) 依赖回来（新的一份实现）：整条链重挂
    let provider_again = root
        .plugin(
            TestPlugin::new("alpha-provider", move |ctx| {
                Box::pin(async move {
                    ctx.provide(alpha, Rc::new(20u32))?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .expect("重新装载提供方");
    assert!(driver.block_on(provider_again.await_settled()).is_ok());
    assert!(driver.block_on(middle.await_settled()).is_ok());
    assert!(driver.block_on(leaf.await_settled()).is_ok());
    assert_eq!(middle.state(), FiberState::Active);
    assert_eq!(leaf.state(), FiberState::Active);
    assert_eq!(middle_calls.get(), 2, "替换之后中间层重挂");
    assert_eq!(leaf_calls.get(), 2, "替换之后末端也重挂");
    assert_eq!(
        leaf_values.borrow().clone(),
        vec![Some(11), Some(21)],
        "重挂时读到的是新一份的值"
    );
}

/// internal/service 按作用域过滤：只有作用域标签相同（或 global）的监听者收得到（K2）。
#[test]
fn internal_service_is_filtered_by_scope() {
    let driver = TestDriver::new();
    let root = driver.context();

    // 根作用域上的监听
    let root_events = Rc::new(Cell::new(0));
    let root_events_in = root_events.clone();
    root.on(
        internal::service(),
        Hook::plain(move |_event: &ServiceEvent| {
            root_events_in.set(root_events_in.get() + 1);
            Ok(())
        }),
    )
    .expect("根上下文上的监听");

    // global 监听：绕过作用域过滤，两个作用域的事件都收得到
    let global_events = Rc::new(Cell::new(0));
    let global_events_in = global_events.clone();
    root.on_with(
        internal::service(),
        Hook::plain(move |_event: &ServiceEvent| {
            global_events_in.set(global_events_in.get() + 1);
            Ok(())
        }),
        HookOptions::new().global(),
    )
    .expect("global 监听");

    // 隔离作用域里的监听：要挂在「作用域标签是隔离那一层」的 fiber 上（hook 的归属只有 fiber uid
    // 可查，见 §6.6），所以这里装一个隔离上下文里的插件 fiber（它没有依赖，直接就绪）。
    let isolated = root.isolate("svc".into(), None);
    let scoped_events = Rc::new(Cell::new(0));
    let scoped_events_in = scoped_events.clone();
    let isolated_fiber = isolated
        .inject(Inject::none(), move |ctx| {
            let events = scoped_events_in.clone();
            Box::pin(async move {
                ctx.on(
                    internal::service(),
                    Hook::plain(move |_event: &ServiceEvent| {
                        events.set(events.get() + 1);
                        Ok(())
                    }),
                )?;
                Ok(())
            })
        })
        .expect("装载隔离作用域里的 fiber");
    assert!(driver.block_on(isolated_fiber.await_settled()).is_ok());

    let key: ServiceKey<u32> = ServiceKey::new("svc");
    let disposer = root
        .provide(key, Rc::new(1u32))
        .expect("根作用域的 provide");
    assert_eq!(root_events.get(), 1, "根作用域的监听收到一次");
    assert_eq!(
        scoped_events.get(),
        0,
        "隔离作用域的监听收不到别的作用域的服务事件"
    );
    assert_eq!(global_events.get(), 1, "global 监听绕过作用域过滤");

    // 隔离作用域里提供同一名字：这次轮到隔离作用域那份监听收到
    let inner = isolated
        .provide(key, Rc::new(2u32))
        .expect("隔离作用域的 provide");
    assert_eq!(scoped_events.get(), 1, "隔离作用域的监听收到自己那份");
    assert_eq!(root_events.get(), 1, "根作用域的监听收不到别的作用域");
    assert_eq!(global_events.get(), 2, "global 监听两份都收");

    driver.block_on(inner.dispose());
    driver.block_on(disposer.dispose());
}

/// 可用性谓词（K3 的 impl.check，provide_with_check）：为 false 时依赖方不算就绪。
#[test]
fn availability_check_keeps_dependents_pending_until_it_passes() {
    let driver = TestDriver::new();
    let root = driver.context();
    let key: ServiceKey<u32> = ServiceKey::new("ready");

    let ready = Rc::new(Cell::new(false));
    let ready_in = ready.clone();
    let provider = root
        .plugin(
            TestPlugin::new("ready-provider", move |ctx| {
                let ready = ready_in.clone();
                Box::pin(async move {
                    ctx.provide_with_check(key, Rc::new(7u32), move |_| ready.get())?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .expect("装载提供方");
    assert!(driver.block_on(provider.await_settled()).is_ok());
    assert_eq!(provider.state(), FiberState::Active);

    let dependent = root
        .inject(Inject::of(&["ready"]), |_ctx| {
            Box::pin(async move { Ok(()) })
        })
        .expect("装载依赖方");
    assert_eq!(
        dependent.state(),
        FiberState::Pending,
        "提供方 Active 但谓词为 false：依赖方不算就绪"
    );

    // 谓词通过 + 提供方状态翻一轮（restart 会把状态翻出 Active 再翻回来）-> 依赖方自动激活
    ready.set(true);
    assert!(driver.block_on(provider.restart()).is_ok());
    assert!(driver.block_on(dependent.await_settled()).is_ok());
    assert_eq!(dependent.state(), FiberState::Active);

    driver.block_on(provider.dispose());
    assert_eq!(dependent.state(), FiberState::Pending);
}
