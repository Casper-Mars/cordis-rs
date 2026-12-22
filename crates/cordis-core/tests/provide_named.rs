//! M4 的加性内核入口 `Context::provide_named`（D-M4-22 / 方案 §1.3.1）。
//!
//! 判据：按**运行期名字**提供服务，且与 `Context::provide`（静态名字）走**同一条路**——
//! 同一个 `service::provide`、同样按隔离标签落表、同样冲突检查、同样随 fiber 卸载退役。
//! 所以「同名再 provide 报 `lifecycle.service_conflict`」「fiber 卸载 / dispose 后 `service` 为 `None`」
//! 「两条入口互斥、不并存两套登记」都成立；查侧（`service` / `get`）一个字不动。

mod support;

use std::any::Any;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, ErrorCode, ServiceKey};
use serde_json::Value;
use support::{TestDriver, TestPlugin};

// ---------- 签名（编译期） ----------

/// 入口就是这一个签名：运行期名字 + 类型擦除的值，**不带** check 谓词。
#[allow(clippy::type_complexity)]
fn assert_provide_named_shape() {
    let _: fn(&Context, &str, Rc<dyn Any>) -> Result<Disposer, CordisError> =
        Context::provide_named;
}

/// 第一次判定：`provide_named("x", Rc::new(7u32))` 之后 `service("x")` 取回 7；名字是运行期拼的，
/// 不要求 `&'static str`（静态键那条路装不下这种名字）。
#[test]
fn provide_named_registers_a_service_under_a_runtime_name() {
    assert_provide_named_shape();
    let driver = TestDriver::new();
    let root = driver.context();
    let name = format!("dyn/service/{}", 7);

    let disposer = root
        .provide_named(&name, Rc::new(7u32))
        .expect("按运行期名字 provide");

    let value = root.service(&name).expect("动态查询读得到");
    assert_eq!(value.downcast_ref::<u32>(), Some(&7), "取回的就是那个值");
    assert!(
        root.get(&ServiceKey::<u32>::new("unrelated")).is_none(),
        "别的名字不受影响"
    );

    driver.block_on(disposer.dispose());
    assert!(root.service(&name).is_none(), "disposer 跑完之后表里没有它");
}

/// 与静态键那条路是**同一份登记**：`provide_named` 提供的值，用同名的 `ServiceKey` 也读得回；
/// 同名再 provide 报 `lifecycle.service_conflict`，且表不变、不留半条 effect。
#[test]
fn the_same_name_is_one_registration_and_a_second_provide_conflicts() {
    let driver = TestDriver::new();
    let root = driver.context();

    let first = root
        .provide_named("shared", Rc::new(7u32))
        .expect("第一次 provide");
    assert_eq!(
        root.get(&ServiceKey::<u32>::new("shared"))
            .map(|value| *value),
        Some(7),
        "静态键的查询读的是同一份登记"
    );

    let conflict = root
        .provide_named("shared", Rc::new(8u32))
        .expect_err("同名重复 provide 必须报错");
    assert_eq!(conflict.code, ErrorCode::LifecycleServiceConflict);
    assert_eq!(
        root.service("shared")
            .and_then(|value| value.downcast_ref::<u32>().copied()),
        Some(7),
        "冲突路径不改表：读到的还是第一份"
    );
    assert_eq!(
        root.fiber().effects().len(),
        1,
        "失败的 provide 回滚干净，不留半条 effect"
    );

    driver.block_on(first.dispose());
    assert!(root.service("shared").is_none(), "退役之后读不到");
}

/// 两条入口互斥（不并存两套登记），两个方向都试：先 named 再 ServiceKey、先 ServiceKey 再 named。
/// 第一份退役之后，另一条入口才提供得上（同一个名字同一张表）。
#[test]
fn provide_named_and_service_key_are_the_same_path_in_both_directions() {
    let driver = TestDriver::new();

    // 方向一：provide_named 先落表，ServiceKey::new 同名再 provide → 冲突
    let root = driver.context();
    let first = root
        .provide_named("both-ways", Rc::new(1u32))
        .expect("provide_named");
    let key: ServiceKey<u32> = ServiceKey::new("both-ways");
    let conflict = root
        .provide(key, Rc::new(2u32))
        .expect_err("同名走静态键也必须冲突");
    assert_eq!(conflict.code, ErrorCode::LifecycleServiceConflict);
    driver.block_on(first.dispose());
    assert!(root.service("both-ways").is_none());
    let via_key = root
        .provide(key, Rc::new(3u32))
        .expect("退役后静态键可提供");
    assert_eq!(
        root.service("both-ways")
            .and_then(|value| value.downcast_ref::<u32>().copied()),
        Some(3)
    );
    driver.block_on(via_key.dispose());

    // 方向二：ServiceKey 先落表，provide_named 同名再 provide → 冲突
    let other = driver.context();
    let key2: ServiceKey<u32> = ServiceKey::new("other-way");
    let first2 = other.provide(key2, Rc::new(4u32)).expect("provide");
    let conflict2 = other
        .provide_named("other-way", Rc::new(5u32))
        .expect_err("同名走运行期名字也必须冲突");
    assert_eq!(conflict2.code, ErrorCode::LifecycleServiceConflict);
    driver.block_on(first2.dispose());
    assert!(other.service("other-way").is_none());
}

/// 提供方 fiber 卸载 / dispose 之后，`service` 读不到它（与 `provide` 同一条退役路径）。
#[test]
fn the_named_service_disappears_when_the_provider_fiber_disposes() {
    let driver = TestDriver::new();
    let root = driver.context();

    let provider = root
        .plugin(
            TestPlugin::new("named-provider", |ctx| {
                Box::pin(async move {
                    let name = String::from("dyn/from-plugin");
                    ctx.provide_named(&name, Rc::new(11u32))?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .expect("装载提供方");
    driver
        .block_on(provider.await_settled())
        .expect("提供方收敛到 Active");
    assert_eq!(
        root.service("dyn/from-plugin")
            .and_then(|value| value.downcast_ref::<u32>().copied()),
        Some(11),
        "提供方 Active 之后读得到"
    );

    driver.block_on(provider.dispose());
    assert!(
        root.service("dyn/from-plugin").is_none(),
        "提供方 dispose 之后读不到（名字不驻留，不留登记）"
    );
}

/// 走的是同一条标签解析：在 `isolate` 出来的作用域里 `provide_named`，登记落在那个隔离标签上——
/// 作用域内读得到、根上读不到（隔离边界不回退）。
#[test]
fn provide_named_registers_on_the_scopes_isolation_label() {
    let driver = TestDriver::new();
    let root = driver.context();
    let name = "dyn/isolated";
    let scoped = root.isolate(name.into(), None);

    let disposer = scoped
        .provide_named(name, Rc::new(13u32))
        .expect("隔离作用域里 provide_named");
    assert_eq!(
        scoped
            .service(name)
            .and_then(|value| value.downcast_ref::<u32>().copied()),
        Some(13),
        "同一个隔离标签上读得到"
    );
    assert!(
        root.service(name).is_none(),
        "根作用域是另一个标签，读不到（K2 的隔离不回退）"
    );
    driver.block_on(disposer.dispose());
    assert!(scoped.service(name).is_none(), "退役之后作用域里也读不到");
}

/// 注册门：已 dispose 的 fiber 上 `provide_named` 上抛 `lifecycle.inactive_effect`，且不留半条登记。
#[test]
fn provide_named_on_a_disposed_fiber_is_rejected_by_the_registration_gate() {
    let driver = TestDriver::new();
    let root = driver.context();
    let provider = root
        .plugin(
            TestPlugin::new("named-noop", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .expect("装载");
    driver.block_on(provider.dispose());

    let error = provider
        .ctx()
        .provide_named("dyn/ghost", Rc::new(1u32))
        .expect_err("已 dispose 的 fiber 上 provide_named 要被注册门拒绝");
    assert_eq!(error.code, ErrorCode::LifecycleInactiveEffect);
    assert!(root.service("dyn/ghost").is_none(), "表里也没有条目");
}
