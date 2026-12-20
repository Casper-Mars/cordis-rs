//! API-20 的行为基线：`ContextKey<T>` 注解、`ScopeCell` 覆盖板、`Context::mint_label()`。
//!
//! 判据来源：`docs/tech/m2-config-loader-design-v1.0.md` §5.3 / §6.3 / §7.4 D-M2-14、D-M2-15；
//! parity K1、K2、K12、L4。既有 S-SCOPE 组（`tests/scope.rs`）原样通过是 K1 不回退的判据。

mod support;

use std::any::Any;
use std::collections::HashMap;
use std::rc::Rc;

use cordis_core::{
    Context, ContextKey, FiberState, Inject, InterceptValue, Label, ScopeCell, ServiceKey,
    ServiceName,
};
use support::TestDriver;

fn value(n: u32) -> InterceptValue {
    Rc::new(n) as Rc<dyn Any>
}

fn as_u32(value: &InterceptValue) -> u32 {
    *value.downcast_ref::<u32>().expect("intercept 层是 u32")
}

fn name(text: &str) -> ServiceName {
    Rc::from(text)
}

/// API-20：`annotate` 只造带注解的新节点（不改原节点），`annotation` 沿父链向上找、最近的一层赢。
#[test]
fn annotation_attaches_a_new_child_and_walks_the_parent_chain() {
    let root = Context::root();
    let count: ContextKey<u32> = ContextKey::new();
    let annotated = root.annotate(count, Rc::new(7));

    assert_ne!(annotated.id(), root.id(), "annotate 造新节点");
    assert!(root.annotation(count).is_none(), "annotate 不改原节点");
    assert_eq!(annotated.annotation(count).map(|v| *v), Some(7));

    let child = annotated.extend();
    assert_eq!(
        child.annotation(count).map(|v| *v),
        Some(7),
        "沿父链找到祖先上的注解"
    );

    let shadowed = child.annotate(count, Rc::new(9));
    assert_eq!(
        shadowed.annotation(count).map(|v| *v),
        Some(9),
        "最近的一层赢"
    );
    assert_eq!(
        child.annotation(count).map(|v| *v),
        Some(7),
        "改写只落在新节点上"
    );
    assert_eq!(annotated.annotation(count).map(|v| *v), Some(7));
}

/// API-20：`ContextKey<T>` 的类型就是键，不同类型互不串（D-M2-14）。
#[test]
fn annotation_keys_are_distinct_by_type() {
    let root = Context::root();
    let count: ContextKey<u32> = ContextKey::new();
    let label: ContextKey<String> = ContextKey::new();
    let annotated = root
        .annotate(count, Rc::new(3))
        .annotate(label, Rc::new("svc".to_string()));

    assert_eq!(annotated.annotation(count).map(|v| *v), Some(3));
    assert_eq!(
        annotated.annotation(label).map(|v| v.as_str().to_string()),
        Some("svc".to_string())
    );
    assert!(root.annotation(count).is_none());
    assert!(root.annotation(label).is_none());

    // 键的身份就是类型：同类型另造一个键查到的是同一份注解
    let same_type: ContextKey<u32> = ContextKey::new();
    assert_eq!(annotated.annotation(same_type).map(|v| *v), Some(3));
}

/// API-20 / D-M2-15：`replace_isolate` 是整表替换（不逐项累加），板子只影响挂在它下面的节点。
#[test]
fn scope_cell_replace_isolate_is_a_full_table_swap() {
    let root = Context::root();
    let cell = ScopeCell::new();
    let child = root.extend();
    let entry = child.with_scope_cell(cell.clone());
    assert_eq!(
        entry.id(),
        child.id(),
        "with_scope_cell 挂在同一节点上（id 不变）"
    );

    let alpha = root.mint_label();
    let beta = root.mint_label();
    cell.replace_isolate(HashMap::from([
        (name("alpha"), alpha),
        (name("beta"), beta),
    ]));
    assert_eq!(entry.scope_label("alpha"), Some(alpha));
    assert_eq!(entry.scope_label("beta"), Some(beta));

    let gamma = root.mint_label();
    cell.replace_isolate(HashMap::from([(name("gamma"), gamma)]));
    assert_eq!(entry.scope_label("alpha"), None, "旧表整个丢掉（整表替换）");
    assert_eq!(entry.scope_label("beta"), None, "旧表整个丢掉（整表替换）");
    assert_eq!(entry.scope_label("gamma"), Some(gamma));
    assert_eq!(
        root.scope_label("gamma"),
        None,
        "板子只挂在 entry 那个节点上"
    );
}

/// D-M2-15：查找顺序 = 本节点不可变覆盖 → 本节点 cell → 父节点。
#[test]
fn scope_cell_lookup_order_is_own_overlay_then_cell_then_parent() {
    let root = Context::root();

    // 同一个节点上：不可变 isolate 覆盖赢过它自己的 cell
    let own = root.mint_label();
    let cell_label = root.mint_label();
    let parent_label = root.mint_label();
    let parent = root.isolate("shared".into(), Some(parent_label));
    let node = parent.isolate("svc".into(), Some(own));
    let cell = ScopeCell::new();
    let node = node.with_scope_cell(cell.clone());
    cell.replace_isolate(HashMap::from([
        (name("svc"), cell_label),
        (name("other"), cell_label),
        (name("shared"), cell_label),
    ]));

    assert_eq!(
        node.scope_label("svc"),
        Some(own),
        "本节点不可变覆盖赢过本节点 cell"
    );
    assert_eq!(
        node.scope_label("other"),
        Some(cell_label),
        "本节点没有不可变覆盖时读本节点 cell"
    );
    assert_eq!(
        node.scope_label("shared"),
        Some(cell_label),
        "本节点 cell 赢过父节点"
    );

    // 子节点继承同一条查找顺序（自己不加覆盖）
    let child = node.extend();
    assert_eq!(child.scope_label("svc"), Some(own));
    assert_eq!(child.scope_label("other"), Some(cell_label));
    assert_eq!(child.scope_label("shared"), Some(cell_label));
    assert!(parent.scope_label("other").is_none(), "板子不改父节点");
}

/// K12 / D-M2-15：`replace_intercept` 整表替换，合并顺序是 cell 低于本节点不可变覆盖。
#[test]
fn scope_cell_replace_intercept_is_a_full_swap_and_merges_in_order() {
    let root = Context::root();
    let node = root.intercept("svc".into(), value(2));
    let cell = ScopeCell::new();
    let node = node.with_scope_cell(cell.clone());
    cell.replace_intercept(HashMap::from([
        (name("svc"), value(1)),
        (name("other"), value(9)),
    ]));

    let layers: Vec<u32> = node
        .intercept_layers("svc", None)
        .iter()
        .map(as_u32)
        .collect();
    assert_eq!(
        layers,
        vec![1, 2],
        "本节点 cell 低于本节点不可变覆盖（离根近的在前）"
    );
    let injected: Vec<u32> = node
        .intercept_layers("svc", Some(value(0)))
        .iter()
        .map(as_u32)
        .collect();
    assert_eq!(injected, vec![0, 1, 2], "注入处元数据仍排最前");
    assert_eq!(
        node.intercept_layers("other", None)
            .iter()
            .map(as_u32)
            .collect::<Vec<_>>(),
        vec![9]
    );
    assert_eq!(
        node.extend()
            .intercept_layers("svc", None)
            .iter()
            .map(as_u32)
            .collect::<Vec<_>>(),
        vec![1, 2],
        "子节点沿父链看到同一顺序"
    );

    cell.replace_intercept(HashMap::from([(name("svc"), value(7))]));
    let layers: Vec<u32> = node
        .intercept_layers("svc", None)
        .iter()
        .map(as_u32)
        .collect();
    assert_eq!(layers, vec![7, 2], "整表替换：旧表那一层整个丢掉");
    assert!(
        node.intercept_layers("other", None).is_empty(),
        "整表替换：旧表里的名字不再出现"
    );
    assert!(
        root.intercept_layers("svc", None).is_empty(),
        "板子不改父节点"
    );
}

/// L4：已存在的子 Context 在 cell 换表后立刻看见新作用域（换表前创建、换表后同一子节点解析到新表）。
#[test]
fn existing_child_context_sees_new_scope_after_cell_swap() {
    let root = Context::root();
    let entry = root.extend();
    // 子节点在挂板子之前就存在：板子挂在它的祖先节点上
    let child = entry.extend();
    let cell = ScopeCell::new();
    let entry = entry.with_scope_cell(cell.clone());

    let before = root.mint_label();
    cell.replace_isolate(HashMap::from([(name("svc"), before)]));
    assert_eq!(entry.scope_label("svc"), Some(before));
    assert_eq!(
        child.scope_label("svc"),
        Some(before),
        "挂在祖先上的板子对已存在的子节点可见"
    );

    let after = root.mint_label();
    cell.replace_isolate(HashMap::from([(name("svc"), after)]));
    assert_eq!(
        child.scope_label("svc"),
        Some(after),
        "换表后同一子节点立刻看见新表（不重建子节点）"
    );
    assert_eq!(entry.scope_label("svc"), Some(after));
    assert_ne!(before, after);
}

/// L4：已存在的 fiber 在 cell 换表后立刻看见新作用域——同一 fiber 身份、不重挂、不改 fiber uid。
#[test]
fn existing_fiber_sees_new_scope_and_service_after_cell_swap() {
    let driver = TestDriver::new();
    let root = driver.context();
    let cell = ScopeCell::new();
    let entry = root.extend().with_scope_cell(cell.clone());
    let key: ServiceKey<u32> = ServiceKey::new("svc");

    let old = root.mint_label();
    cell.replace_isolate(HashMap::from([(name("svc"), old)]));
    let old_disposer = entry
        .provide(key, Rc::new(1u32))
        .expect("旧 scope 上 provide");

    let fiber = entry
        .inject(Inject::none(), |_ctx| Box::pin(async move { Ok(()) }))
        .expect("装载 fiber");
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    let fiber_ctx = fiber.ctx();
    let fiber_uid = fiber.uid();
    assert_eq!(fiber_ctx.scope_label("svc"), Some(old));
    assert_eq!(
        fiber_ctx.get(&key).map(|value| *value),
        Some(1),
        "换表前解析到旧作用域的实现"
    );

    let new = root.mint_label();
    cell.replace_isolate(HashMap::from([(name("svc"), new)]));
    assert_eq!(
        fiber_ctx.scope_label("svc"),
        Some(new),
        "已有的 fiber ctx 立刻看见新表"
    );
    assert!(
        fiber_ctx.get(&key).is_none(),
        "新作用域上还没有提供方（隔离不回退）"
    );

    let new_disposer = entry
        .provide(key, Rc::new(2u32))
        .expect("新 scope 上 provide");
    assert_eq!(fiber_ctx.scope_label("svc"), Some(new));
    assert_eq!(
        fiber_ctx.get(&key).map(|value| *value),
        Some(2),
        "同一 fiber 读到新作用域的实现"
    );
    assert_eq!(fiber.state(), FiberState::Active, "cell 换表不重挂 fiber");
    assert_eq!(fiber.uid(), fiber_uid, "fiber 身份不变");

    driver.block_on(new_disposer.dispose());
    driver.block_on(old_disposer.dispose());
}

/// D-M2-15：`replace_parent` 后父链查找走新父节点；不设置 / 清掉时走原父节点。
#[test]
fn replace_parent_routes_lookups_through_the_new_parent() {
    let root = Context::root();
    let count: ContextKey<u32> = ContextKey::new();
    let original_label = root.mint_label();
    let new_label = root.mint_label();
    let original = root
        .isolate("svc".into(), Some(original_label))
        .annotate(count, Rc::new(1));
    let other_parent = root
        .isolate("svc".into(), Some(new_label))
        .annotate(count, Rc::new(2));

    let cell = ScopeCell::new();
    let entry = original.extend().with_scope_cell(cell.clone());
    // 换父之前就存在的子节点，换父之后也跟着走新父节点
    let early_child = entry.extend();
    assert_eq!(early_child.scope_label("svc"), Some(original_label));
    assert_eq!(early_child.annotation(count).map(|v| *v), Some(1));
    assert_eq!(entry.scope_label("svc"), Some(original_label));
    assert_eq!(entry.annotation(count).map(|v| *v), Some(1));
    assert_eq!(entry.parent().map(|ctx| ctx.id()), Some(original.id()));

    cell.replace_parent(Some(other_parent.clone()));
    assert_eq!(
        early_child.scope_label("svc"),
        Some(new_label),
        "已存在的子节点也走新父节点"
    );
    assert_eq!(early_child.annotation(count).map(|v| *v), Some(2));
    assert_eq!(
        entry.scope_label("svc"),
        Some(new_label),
        "标签解析走新父节点"
    );
    assert_eq!(
        entry.annotation(count).map(|v| *v),
        Some(2),
        "注解查找也走新父节点"
    );
    assert_eq!(entry.parent().map(|ctx| ctx.id()), Some(other_parent.id()));
    let child = entry.extend();
    assert_eq!(
        child.scope_label("svc"),
        Some(new_label),
        "子节点跟着走新父节点"
    );
    assert_eq!(child.annotation(count).map(|v| *v), Some(2));

    cell.replace_parent(None);
    assert_eq!(
        entry.scope_label("svc"),
        Some(original_label),
        "清掉覆盖恢复原父节点"
    );
    assert_eq!(entry.annotation(count).map(|v| *v), Some(1));
    assert_eq!(entry.parent().map(|ctx| ctx.id()), Some(original.id()));
}

/// D-M2-15：`replace_parent` 的解析链由板子强持——传临时父 Context 也能继续解析（只 `parent()` 拿不到句柄）。
#[test]
fn replace_parent_keeps_the_resolution_chain_without_the_parent_handle() {
    let root = Context::root();
    let count: ContextKey<u32> = ContextKey::new();
    let label = root.mint_label();
    let cell = ScopeCell::new();
    let entry = root.extend().with_scope_cell(cell.clone());

    cell.replace_parent(Some(
        root.isolate("svc".into(), Some(label))
            .annotate(count, Rc::new(5)),
    ));
    assert_eq!(
        entry.scope_label("svc"),
        Some(label),
        "父解析链（覆盖表）由板子强持"
    );
    assert_eq!(
        entry.annotation(count).map(|v| *v),
        Some(5),
        "父解析链（注解）由板子强持"
    );
    assert!(
        entry.parent().is_none(),
        "父 Context 句柄没留：parent() 给不出它"
    );
}

/// API-20：`Context::mint_label()` 每次给出不同的 Label；既有的 `isolate(name, None)` 仍新分配。
#[test]
fn mint_label_produces_distinct_labels_and_isolate_still_allocates() {
    let root = Context::root();
    let first = root.mint_label();
    let second = root.mint_label();
    assert_ne!(first, second, "每次 mint 都不同");
    assert_ne!(first.id(), second.id());

    let child = root.extend();
    let third = child.mint_label();
    assert_ne!(third, first, "计数器在根上（子节点也拿新号）");
    assert_ne!(third, second);

    let isolated = root.isolate("svc".into(), None);
    let label: Label = isolated.scope_label("svc").expect("isolate 新分配 label");
    assert_ne!(label, first);
    assert_ne!(label, second);
    assert_ne!(label, third);

    let fresh = root.isolate("svc".into(), None);
    assert_ne!(fresh.scope_label("svc"), Some(label));
}

/// API-20：签名钉住（编译期；形态见 `docs/embedding-contract.md` 的 API-20）。
#[test]
fn api_20_signatures_are_pinned() {
    fn annotate(ctx: &Context, key: ContextKey<u32>, value: Rc<u32>) -> Context {
        ctx.annotate(key, value)
    }
    fn annotation(ctx: &Context, key: ContextKey<u32>) -> Option<Rc<u32>> {
        ctx.annotation(key)
    }
    fn with_scope_cell(ctx: &Context, cell: ScopeCell) -> Context {
        ctx.with_scope_cell(cell)
    }
    fn mint_label(ctx: &Context) -> Label {
        ctx.mint_label()
    }
    fn replace_isolate(cell: &ScopeCell, table: HashMap<ServiceName, Label>) {
        cell.replace_isolate(table);
    }
    fn replace_intercept(cell: &ScopeCell, table: HashMap<ServiceName, InterceptValue>) {
        cell.replace_intercept(table);
    }
    fn replace_parent(cell: &ScopeCell, parent: Option<Context>) {
        cell.replace_parent(parent);
    }
    let _ = (
        annotate as fn(&Context, ContextKey<u32>, Rc<u32>) -> Context,
        annotation as fn(&Context, ContextKey<u32>) -> Option<Rc<u32>>,
        with_scope_cell as fn(&Context, ScopeCell) -> Context,
        mint_label as fn(&Context) -> Label,
        replace_isolate as fn(&ScopeCell, HashMap<ServiceName, Label>),
        replace_intercept as fn(&ScopeCell, HashMap<ServiceName, InterceptValue>),
        replace_parent as fn(&ScopeCell, Option<Context>),
    );
    let cell = ScopeCell::new();
    let _ = cell.clone();
    let key: ContextKey<u32> = ContextKey::new();
    let _ = key;
}
