//! S-SCOPE-01–05：Context 作用域树（K1、K2、K12）。
//! 判据来源：docs/tech/m1-kernel-design-v1.1.md §10.1 的 S-SCOPE 组，按顺序编号。

mod support;

use std::any::Any;
use std::rc::Rc;

use cordis_core::{Context, InterceptValue};

fn value(n: u32) -> InterceptValue {
    Rc::new(n) as Rc<dyn Any>
}

fn as_u32(value: &InterceptValue) -> u32 {
    *value.downcast_ref::<u32>().expect("intercept 层是 u32")
}

/// S-SCOPE-01 · K1：`extend()` 只造子节点，父上下文永不被改写。
#[test]
fn s_scope_01_extend_does_not_mutate_parent() {
    let root = Context::root();
    assert!(root.parent().is_none(), "根没有父上下文");

    let child = root.extend();
    assert_ne!(child.id(), root.id(), "子节点有自己的序号");
    assert_eq!(child.parent().map(|ctx| ctx.id()), Some(root.id()));
    assert_eq!(
        child.fiber().uid(),
        root.fiber().uid(),
        "extend 不改归属 fiber"
    );

    // 子上的作用域与 intercept 只落在新节点上
    let scoped = child.isolate("metrics".into(), None);
    assert!(scoped.scope_label("metrics").is_some());
    assert!(child.scope_label("metrics").is_none(), "不改父节点");
    assert!(root.scope_label("metrics").is_none(), "不改祖先");

    let layered = child.intercept("metrics".into(), value(7));
    assert_eq!(layered.intercept_layers("metrics", None).len(), 1);
    assert!(
        child.intercept_layers("metrics", None).is_empty(),
        "不改父节点"
    );
    assert!(
        root.intercept_layers("metrics", None).is_empty(),
        "不改祖先"
    );
}

/// S-SCOPE-02 · K2：`isolate(name, label)` 只改一个名字的标签。
#[test]
fn s_scope_02_isolate_overrides_only_one_name() {
    let root = Context::root();
    let isolated = root.isolate("alpha".into(), None);
    let label = isolated.scope_label("alpha").expect("alpha 有覆盖");

    assert_eq!(isolated.scope_label("beta"), None, "别的名字不受影响");
    assert!(root.scope_label("alpha").is_none(), "父节点不新增覆盖");

    // 再隔离另一个名字，前一个覆盖保持不变
    let two = isolated.isolate("beta".into(), None);
    assert_eq!(two.scope_label("alpha"), Some(label));
    assert!(two.scope_label("beta").is_some());
    assert_ne!(two.scope_label("beta"), Some(label), "两个名字两个标签");

    // label 不给就新分配
    let fresh = root.isolate("alpha".into(), None);
    assert_ne!(fresh.scope_label("alpha"), Some(label));
}

/// S-SCOPE-03 · K2：同 label 即同作用域（合并），不给 label 就新分配。
#[test]
fn s_scope_03_same_label_merges_scope() {
    let root = Context::root();
    let first = root.isolate("svc".into(), None);
    let label = first.scope_label("svc").expect("svc 有覆盖");

    let merged = root.isolate("svc".into(), Some(label));
    assert_eq!(
        merged.scope_label("svc"),
        Some(label),
        "同 label 合并成同一作用域"
    );

    // 合并后的作用域沿子上下文继承
    let deeper = merged.extend().isolate("other".into(), None);
    assert_eq!(deeper.scope_label("svc"), Some(label));

    let fresh = root.isolate("svc".into(), None);
    assert_ne!(
        fresh.scope_label("svc"),
        Some(label),
        "不给 label 就是新作用域"
    );
}

/// S-SCOPE-04 · K12：intercept 合并顺序——注入处元数据最低，随后祖先层（离根近的在前）。
#[test]
fn s_scope_04_intercept_merge_order_puts_injection_lowest() {
    let root = Context::root();
    let near = root.intercept("svc".into(), value(1));
    let deep = near.intercept("svc".into(), value(2));

    let layers = deep.intercept_layers("svc", None);
    let order: Vec<u32> = layers.iter().map(as_u32).collect();
    assert_eq!(order, vec![1, 2], "祖先层：离根近的在前");

    let with_injected = deep.intercept_layers("svc", Some(value(0)));
    let order: Vec<u32> = with_injected.iter().map(as_u32).collect();
    assert_eq!(order, vec![0, 1, 2], "注入处元数据排最前（最低优先级）");

    // 别的名字不掺进来；父节点只有自己那一层
    assert!(deep.intercept_layers("other", None).is_empty());
    let near_order: Vec<u32> = near
        .intercept_layers("svc", None)
        .iter()
        .map(as_u32)
        .collect();
    assert_eq!(near_order, vec![1], "intercept 不改父节点");
}

/// S-SCOPE-05 · K1、K2：祖先链上的隔离边界——边界内换新标签，不回落到祖先的视图。
#[test]
fn s_scope_05_isolation_boundary_does_not_fall_back() {
    let root = Context::root();
    let parent = root.isolate("svc".into(), None);
    let parent_label = parent.scope_label("svc").expect("svc 有覆盖");

    // 祖先链上的后继节点继承同一个标签
    let child = parent.extend();
    assert_eq!(child.scope_label("svc"), Some(parent_label));

    // 隔离边界：新标签，且不回落到祖先那一层
    let boundary = child.isolate("svc".into(), None);
    let boundary_label = boundary.scope_label("svc").expect("边界也有覆盖");
    assert_ne!(boundary_label, parent_label, "边界外换新标签");
    assert_eq!(
        boundary.scope_label("svc"),
        Some(boundary_label),
        "边界上读到的是新标签，不是祖先的"
    );
    // 祖先不受影响，未声明的名字也不继承
    assert_eq!(parent.scope_label("svc"), Some(parent_label));
    assert_eq!(boundary.scope_label("unknown"), None);
}
