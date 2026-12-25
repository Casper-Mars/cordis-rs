//! scope 模块：作用域键与父链、`scope_of` / `create_scope`、路由准入谓词（§6.5 真值表）。
//! （完整的作用域准入账本用例 P101-B25 归 T2 的 session-store 用例。）

use cordis_core::Context;
use dsh_core::scope::{
    bind_scope_parent, create_scope, scope_admits, scope_chain_of, scope_of, scope_parent_of,
    CreateScopeOptions, ScopeError, ScopeKey,
};

#[test]
fn scope_parent_chain_and_admission_truth_table() {
    let root = ScopeKey::new();
    let child = ScopeKey::new();
    let grandchild = ScopeKey::new();
    let sibling = ScopeKey::new();
    bind_scope_parent(&child, &root).unwrap();
    bind_scope_parent(&grandchild, &child).unwrap();
    bind_scope_parent(&sibling, &root).unwrap();

    assert_eq!(scope_parent_of(&child), Some(root.clone()));
    assert_eq!(scope_parent_of(&root), None);
    assert_eq!(
        scope_chain_of(Some(&grandchild)),
        vec![grandchild.clone(), child.clone(), root.clone()]
    );
    assert!(scope_chain_of(None).is_empty());

    // §6.5 真值表逐行：
    // 无标记的监听全收
    assert!(scope_admits(None, None));
    assert!(scope_admits(None, Some(&grandchild)));
    assert!(scope_admits(None, Some(&root)));
    // 键 K 的监听收同键
    assert!(scope_admits(Some(&root), Some(&root)));
    assert!(scope_admits(Some(&child), Some(&child)));
    // 祖先收后代（事件沿链向上走）
    assert!(scope_admits(Some(&root), Some(&grandchild)));
    assert!(scope_admits(Some(&child), Some(&grandchild)));
    // 后代不收祖先（不向下播）
    assert!(!scope_admits(Some(&grandchild), Some(&child)));
    assert!(!scope_admits(Some(&grandchild), Some(&root)));
    // 不同支不收
    assert!(!scope_admits(Some(&child), Some(&sibling)));
    assert!(!scope_admits(Some(&sibling), Some(&child)));
    // 未打标的会话只有无标记的监听收
    assert!(!scope_admits(Some(&root), None));
    assert!(!scope_admits(Some(&grandchild), None));
}

#[test]
fn scope_create_scope_annotates_context() {
    let ctx = Context::root();
    assert!(scope_of(&ctx).is_none(), "未打标的上下文没有作用域");

    let key = ScopeKey::new();
    let parent_key = ScopeKey::new();
    let scope = create_scope(
        &ctx,
        key.clone(),
        &CreateScopeOptions {
            parent: Some(parent_key.clone()),
        },
    )
    .unwrap();
    assert_eq!(scope_of(scope.ctx()), Some(key.clone()));
    assert_eq!(scope_parent_of(&key), Some(parent_key));
    assert!(scope.binding().is_some(), "带父的作用域有绑定句柄");
    // 子上下文继承作用域注解；原上下文没被打标
    let child_ctx = scope.ctx().extend();
    assert_eq!(scope_of(&child_ctx), Some(key));
    assert!(scope_of(&ctx).is_none());

    // 无父的作用域：父链为空、没有绑定句柄
    let independent_key = ScopeKey::new();
    let independent = create_scope(
        &ctx,
        independent_key.clone(),
        &CreateScopeOptions::default(),
    )
    .unwrap();
    assert_eq!(scope_of(independent.ctx()), Some(independent_key.clone()));
    assert_eq!(scope_parent_of(&independent_key), None);
    assert!(independent.binding().is_none());

    // 键按身份比较：克隆相等、新键不等
    let clone = independent_key.clone();
    assert_eq!(clone, independent_key);
    assert_ne!(ScopeKey::new(), independent_key);
}

#[test]
fn scope_bind_rejects_second_bind_and_cycles() {
    let a = ScopeKey::new();
    let b = ScopeKey::new();
    let c = ScopeKey::new();
    let binding = bind_scope_parent(&a, &b).unwrap();

    // 已有父再绑 → AlreadyBound（重绑只能走原绑定句柄）
    let err = bind_scope_parent(&a, &c).unwrap_err();
    assert!(matches!(err, ScopeError::AlreadyBound { .. }), "{err}");
    assert!(err.to_string().contains("already bound"));

    // 成环：b 挂到 a 下（a 已挂在 b 下）→ Cycle
    let err = bind_scope_parent(&b, &a).unwrap_err();
    assert!(matches!(err, ScopeError::Cycle { .. }), "{err}");

    // 自我成环
    let err = bind_scope_parent(&c, &c).unwrap_err();
    assert!(matches!(err, ScopeError::Cycle { .. }), "{err}");

    // 成环失败不改父链
    assert_eq!(scope_parent_of(&b), None);
    assert_eq!(scope_parent_of(&c), None);
    assert_eq!(scope_parent_of(&a), Some(b.clone()));

    // rebind 走同一套成环检查：挂到 c 下可以，再挂回 b 也可以
    binding.rebind(&c).unwrap();
    assert_eq!(scope_parent_of(&a), Some(c.clone()));
    binding.rebind(&b).unwrap();
    assert_eq!(scope_parent_of(&a), Some(b));

    // 把 c 挂到自己后代下会成环
    let d = ScopeKey::new();
    bind_scope_parent(&d, &c).unwrap();
    let err = bind_scope_parent(&c, &d).unwrap_err();
    assert!(matches!(err, ScopeError::Cycle { .. }), "{err}");
}
