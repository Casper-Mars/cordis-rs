//! M2：`Inject` 的 per-service intercept 配置与「可用性谓词看得到依赖方声明」（设计 §7.1.2 的
//! loader 拦截；S-LD-08 的内核面）。
//!
//! 这组用例钉三件事：
//! 1. `Inject` 的 intercept 面是**加性**的：`with_intercept` / `set_intercept` / `intercept` 记下
//!    「服务名 → 配置」并把服务名一并加进依赖表；`names` / `push` / `of` / `with` 的旧面不变；
//! 2. `Context::provide_with_intercept_check` 的谓词拿得到**依赖方声明的该服务配置**与**依赖方的
//!    上下文**：返回 false 的依赖方停在 `Pending`、返回 true 的依赖方照常激活（对齐 dsh 的
//!    `[Service.check]` 以依赖方为 this 调）；
//! 3. `Fiber::add_inject_intercept`（`internal/plugin` 接缝）能把配置记到已经建好的 fiber 上，
//!    下一次 epoch 重算时谓词就读得到。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use cordis_core::{CheckContext, FiberState, Inject, ServiceKey};
use serde_json::Value;
use support::{TestDriver, TestPlugin};

/// 测试用的拦截配置（模拟 loader 的 `{ loader: { await: true } }`：服务自己解释这份值）。
#[derive(Debug)]
struct GateFlag(bool);

/// 每次 check 被问到时的记录：`(配置是否放行, 依赖方当时的状态)`。
type CheckLog = Rc<RefCell<Vec<(Option<bool>, FiberState)>>>;

#[test]
fn inject_keeps_per_service_intercept_metadata() {
    let mut inject =
        Inject::of(&["alpha", "beta"]).with_intercept("loader", Rc::new(GateFlag(true)));
    assert!(
        inject.contains("loader"),
        "声明 intercept 的同时也声明了依赖"
    );
    assert_eq!(
        inject.names().collect::<Vec<_>>(),
        vec!["alpha", "beta", "loader"],
        "名字按声明序追加"
    );
    assert!(
        inject
            .intercept("loader")
            .and_then(|value| value.downcast_ref::<GateFlag>().map(|gate| gate.0))
            .unwrap_or(false),
        "配置原样留存"
    );
    assert!(
        inject.intercept("alpha").is_none(),
        "没声明的依赖读不到配置"
    );
    assert!(inject.has_intercept("loader"));
    assert!(!inject.has_intercept("alpha"));

    // set_intercept：已有配置覆盖、不会重复加名字
    inject.set_intercept("loader", Rc::new(GateFlag(false)));
    assert_eq!(
        inject.names().collect::<Vec<_>>(),
        vec!["alpha", "beta", "loader"]
    );
    assert!(
        inject
            .intercept("loader")
            .and_then(|value| value.downcast_ref::<GateFlag>().map(|gate| gate.0))
            == Some(false),
        "后写的配置覆盖先写的"
    );

    // 加性：M1 的旧面不变
    let legacy = Inject::of(&["a", "a"]).with("b");
    assert_eq!(legacy.names().collect::<Vec<_>>(), vec!["a", "b"]);
    assert!(legacy.intercept("a").is_none());
    assert!(Inject::none().is_empty());
    assert!(Inject::of(&["only"]).contains("only"));
    assert_eq!(inject, inject.clone());
    assert_ne!(inject, Inject::none());
}

#[test]
fn a_check_sees_the_dependents_intercept_declaration_and_context() {
    let driver = TestDriver::new();
    let root = driver.context();
    let key: ServiceKey<u32> = ServiceKey::new("gated");

    // check：依赖方声明了 false 就不入就绪；没声明 / true 就就绪。记录每次被问到的 (配置, 依赖方状态)。
    let seen: CheckLog = Rc::new(RefCell::new(Vec::new()));
    let seen_in = seen.clone();
    let provider = root
        .plugin(
            TestPlugin::new("gated-provider", move |ctx| {
                let seen = seen_in.clone();
                Box::pin(async move {
                    ctx.provide_with_intercept_check(
                        key,
                        Rc::new(7u32),
                        move |_value: &u32, check: CheckContext<'_>| {
                            let allow = check
                                .intercept()
                                .and_then(|value| value.downcast_ref::<GateFlag>())
                                .map(|gate| gate.0)
                                .unwrap_or(true);
                            seen.borrow_mut()
                                .push((Some(allow), check.ctx().fiber().state()));
                            allow
                        },
                    )?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .expect("装载提供方");
    assert!(driver.block_on(provider.await_settled()).is_ok());
    assert_eq!(provider.state(), FiberState::Active);

    // 声明 false 的依赖方：停在 Pending
    let blocked = root
        .inject(
            Inject::of(&["gated"]).with_intercept("gated", Rc::new(GateFlag(false))),
            |_ctx| Box::pin(async { Ok(()) }),
        )
        .expect("装载被挡的依赖方");
    assert_eq!(
        blocked.state(),
        FiberState::Pending,
        "谓词读到依赖方声明的 false：不入就绪"
    );

    // 没声明的依赖方：照常激活
    let open = root
        .inject(Inject::of(&["gated"]), |_ctx| Box::pin(async { Ok(()) }))
        .expect("装载无配置的依赖方");
    assert!(driver.block_on(open.await_settled()).is_ok());
    assert_eq!(open.state(), FiberState::Active);

    // 声明 true 的依赖方：照常激活
    let allowed = root
        .inject(
            Inject::of(&["gated"]).with_intercept("gated", Rc::new(GateFlag(true))),
            |_ctx| Box::pin(async { Ok(()) }),
        )
        .expect("装载放行的依赖方");
    assert!(driver.block_on(allowed.await_settled()).is_ok());
    assert_eq!(allowed.state(), FiberState::Active);

    let seen = seen.borrow();
    assert!(
        seen.iter()
            .any(|(allow, state)| *allow == Some(false) && *state == FiberState::Pending),
        "check 拿到的是依赖方自己的上下文（当时它还停在 Pending）：{seen:?}"
    );
    assert!(
        seen.iter()
            .any(|(allow, state)| *allow == Some(true) && *state == FiberState::Pending),
        "放行的依赖方在当时也还没激活：{seen:?}"
    );
}

#[test]
fn add_inject_intercept_records_metadata_on_an_existing_fiber() {
    let driver = TestDriver::new();
    let root = driver.context();
    let key: ServiceKey<u32> = ServiceKey::new("seam-gated");

    // 依赖方先装载：服务还没提供 → Pending
    let dependent = root
        .inject(Inject::of(&["seam-gated"]), |_ctx| {
            Box::pin(async move { Ok(()) })
        })
        .expect("装载依赖方");
    assert_eq!(dependent.state(), FiberState::Pending, "服务还没提供");

    // internal/plugin 接缝：把 intercept 配置记到已经建好的 fiber 上（同时补进依赖表）
    dependent.add_inject_intercept("seam-gated", Rc::new(GateFlag(false)));
    let recorded = dependent.inject();
    assert!(recorded.contains("seam-gated"));
    assert!(recorded.has_intercept("seam-gated"));
    assert!(recorded.intercept("seam-gated").is_some());

    // 服务提供出来：refresh 时谓词读到 false → 仍然 Pending
    let _disposer = root
        .provide_with_intercept_check(
            key,
            Rc::new(7u32),
            |_value: &u32, check: CheckContext<'_>| {
                check
                    .intercept()
                    .and_then(|value| value.downcast_ref::<GateFlag>())
                    .map(|gate| gate.0)
                    .unwrap_or(true)
            },
        )
        .expect("provide");
    assert_eq!(
        dependent.state(),
        FiberState::Pending,
        "谓词读到接缝记下的 false → 不入就绪"
    );
    assert_eq!(
        root.get(&key).map(|value| *value),
        Some(7),
        "谓词只管就绪判定，不拦 get"
    );

    // 对照：没有 intercept 的依赖方在同样的提供方下能激活（证明上面的 Pending 不是服务本身造成的）
    let control = root
        .inject(Inject::of(&["seam-gated"]), |_ctx| {
            Box::pin(async move { Ok(()) })
        })
        .expect("装载对照依赖方");
    assert!(driver.block_on(control.await_settled()).is_ok());
    assert_eq!(control.state(), FiberState::Active);
}
