//! M5 / K2-B1：服务键按字面比较、不做归一（契约 §1 第 7 条；D20；`docs/parity.md` §9「M5 · 服务名口径」）。
//!
//! 用例名 `k2_b1_service_names_are_compared_literally` 由编号门按前缀 `k2_b1_` 认领。
//! 钉住四件事（编号与正文的 1)–4) 一致）：
//! 1. 依赖解析按字面：用 a.b 声明的依赖不会由只提供 a:b 的提供方满足；
//! 2. a.b 与 a:b 是两把不同的键，可以并存、各读各的（无归一入口）；
//! 3. isolate / intercept 的表键按字面：只改 a.b 的作用域不覆盖 a:b；
//! 4. `Inject` 的 per-service 配置表同样按字面。

mod support;

use std::any::Any;
use std::rc::Rc;

use cordis_core::{FiberState, Inject, InterceptValue, ServiceKey};
use serde_json::Value;
use support::{TestDriver, TestPlugin};

/// 一个 intercept 层（内核只存值，不认形状）。
fn layer(n: u32) -> InterceptValue {
    Rc::new(n) as Rc<dyn Any>
}

#[test]
fn k2_b1_service_names_are_compared_literally() {
    let driver = TestDriver::new();
    let root = driver.context();
    let dotted: ServiceKey<u32> = ServiceKey::new("a.b");
    let colon: ServiceKey<u32> = ServiceKey::new("a:b");

    // 1) 依赖解析按字面：只提供 a:b，用 a.b 声明依赖的 fiber 停在 Pending。
    let colon_provider = root
        .plugin(
            TestPlugin::new("colon-provider", move |ctx| {
                Box::pin(async move {
                    ctx.provide(colon, Rc::new(2u32))?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .expect("装载 a:b 的提供方");
    assert!(driver.block_on(colon_provider.await_settled()).is_ok());
    assert_eq!(colon_provider.state(), FiberState::Active);

    let dependent = root
        .plugin(
            TestPlugin::with_inject("dotted-consumer", Inject::of(&["a.b"]), |_ctx| {
                Box::pin(async move { Ok(()) })
            }),
            Value::Null,
        )
        .expect("装载 a.b 的依赖方");
    assert_eq!(
        dependent.state(),
        FiberState::Pending,
        "只提供 a:b 不满足 a.b 的依赖（不做点号到冒号的归一）"
    );

    // 2) 提供 a.b 之后：两把键并存、各读各的；a.b 的依赖方随之就绪。
    let dotted_provider = root
        .plugin(
            TestPlugin::new("dotted-provider", move |ctx| {
                Box::pin(async move {
                    ctx.provide(dotted, Rc::new(1u32))?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .expect("装载 a.b 的提供方");
    assert!(driver.block_on(dotted_provider.await_settled()).is_ok());
    assert!(driver.block_on(dependent.await_settled()).is_ok());
    assert_eq!(dependent.state(), FiberState::Active);

    assert_eq!(root.get(&dotted).map(|value| *value), Some(1));
    assert_eq!(root.get(&colon).map(|value| *value), Some(2));

    let dynamic = |name: &str| {
        root.service(name)
            .and_then(|value| value.downcast::<u32>().ok())
            .map(|value| *value)
    };
    assert_eq!(dynamic("a.b"), Some(1), "动态查询按原样字符串作键");
    assert_eq!(dynamic("a:b"), Some(2));
    assert_eq!(dynamic("A.B"), None, "不改大小写");
    assert_eq!(dynamic("a-b"), None, "不做分隔符归一");

    // 3) isolate / intercept 的表键按字面：只改 a.b，a:b 照旧按根作用域解析。
    let isolated = root.isolate("a.b".into(), None);
    assert!(isolated.scope_label("a.b").is_some(), "a.b 有独立标签");
    assert_eq!(isolated.scope_label("a:b"), None, "a.b 的覆盖不落到 a:b 上");
    assert_eq!(
        isolated.get(&colon).map(|value| *value),
        Some(2),
        "a:b 仍按根作用域解析"
    );
    assert_eq!(
        isolated.get(&dotted),
        None,
        "a.b 换了标签：看不见根标签上的那一份"
    );

    let layered = root.intercept("a.b".into(), layer(7));
    let layers: Vec<u32> = layered
        .intercept_layers("a.b", None)
        .iter()
        .map(|item| *item.downcast_ref::<u32>().expect("u32 层"))
        .collect();
    assert_eq!(layers, vec![7]);
    assert!(
        layered.intercept_layers("a:b", None).is_empty(),
        "a.b 的 intercept 层不掺到 a:b 上"
    );

    // 4) Inject 的 per-service 配置表也按字面。
    let inject = Inject::of(&["a.b"]).with_intercept("a.b", layer(1));
    assert!(inject.has_intercept("a.b"));
    assert!(inject.intercept("a:b").is_none());
    assert!(!inject.contains("a:b"));
}
