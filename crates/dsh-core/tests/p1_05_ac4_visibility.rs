//! P1-05 / T2 · AC4 的注册表侧用例（方案 §2 的 P1-05-AC4 行 / §9.1；p1_05_ac4_visibility_by_context）。
//!
//! 判据（方案 §2 / T2 卡的可判定条目）：
//!
//! 1. 同一个注册表在 `None` / `Some(a)` / `Some(b)` 三个视图的名字集合**逐项**等于写死的期望表
//!    （外加 `Some(p)` 父作用域视图）；
//! 2. 近层同名遮蔽远层（三处同名，各看各的那一份定义）；
//! 3. `allow` 与 `deny` 求交、本层注册豁免；
//! 4. `include` 之后源的新增在下次查询可见。
//!
//! 作用域内监听只收本作用域的调用（`P105-B11`）归 T3 的钩子链（hooks 还没落），不在本文件。

mod support;

use std::rc::Rc;

use dsh_core::scope::{create_scope, scope_of, CreateScopeOptions, ScopeKey};
use dsh_core::tools::{
    NativeToolRegistry, ToolDefinition, ToolRegistry, ToolRestriction, ToolsService,
};
use support::runtime::block_on;
use support::tools::{success_tool, tools_harness};

/// 名字集合（排序后逐项比；期望表是写死的）。
fn sorted_names(list: Vec<Rc<ToolDefinition>>) -> Vec<String> {
    let mut names: Vec<String> = list.iter().map(|tool| tool.name.clone()).collect();
    names.sort();
    names
}

/// 某视图的名字集合（排序）。
fn view(service: &ToolsService, scope: Option<&ScopeKey>) -> Vec<String> {
    sorted_names(service.get_all(scope).expect("get_all"))
}

/// P1-05-AC4（注册表侧）：同一注册表在 `None` / `Some(a)` / `Some(b)`（+ 父作用域 `Some(p)`）
/// 四个视图的名字集合逐项等于写死的期望表；近层同名遮蔽远层；`allow` / `deny` 求交、本层注册豁免；
/// `include` 之后源的新增下次查询可见。
#[test]
fn p1_05_ac4_visibility_by_context() {
    let h = tools_harness();
    let root = h.root.clone();
    let service = h.tools.clone();

    // ---- 贡献 ----
    // 全局：g1、shared（全局定义）。
    let shared_global = Rc::new(success_tool("shared"));
    let _g1_reg = service
        .register(&root, Rc::new(success_tool("g1")))
        .expect("global g1");
    let _shared_global_reg = service
        .register(&root, shared_global.clone())
        .expect("global shared");

    // 作用域 p（根作用域）与两个子作用域 a / b（父链：a → p、b → p）。
    let p_key = ScopeKey::new();
    let p_scope =
        create_scope(&root, p_key.clone(), &CreateScopeOptions::default()).expect("p scope");
    let a_key = ScopeKey::new();
    let a_scope = create_scope(
        &root,
        a_key.clone(),
        &CreateScopeOptions {
            parent: Some(p_key.clone()),
        },
    )
    .expect("a scope");
    let b_key = ScopeKey::new();
    let b_scope = create_scope(
        &root,
        b_key.clone(),
        &CreateScopeOptions {
            parent: Some(p_key.clone()),
        },
    )
    .expect("b scope");
    assert_eq!(scope_of(p_scope.ctx()), Some(p_key.clone()));
    assert_eq!(scope_of(a_scope.ctx()), Some(a_key.clone()));
    assert_eq!(scope_of(b_scope.ctx()), Some(b_key.clone()));

    // p：注册 p_tool 与 shared（p 的定义遮蔽全局的 shared）。
    let p_shared = Rc::new(success_tool("shared"));
    let _p_tool_reg = service
        .register(p_scope.ctx(), Rc::new(success_tool("p_tool")))
        .expect("p p_tool");
    let _p_shared_reg = service
        .register(p_scope.ctx(), p_shared.clone())
        .expect("p shared");

    // a：注册 a_tool 与 shared（a 的定义遮蔽 p 的 shared），并 deny 掉继承来的 g1。
    let a_shared = Rc::new(success_tool("shared"));
    let _a_tool_reg = service
        .register(a_scope.ctx(), Rc::new(success_tool("a_tool")))
        .expect("a a_tool");
    let _a_shared_reg = service
        .register(a_scope.ctx(), a_shared.clone())
        .expect("a shared");
    let a_deny_g1 = service
        .restrict(
            a_scope.ctx(),
            ToolRestriction {
                allow: None,
                deny: Some(vec!["g1".to_string()]),
            },
        )
        .expect("a denies g1");

    // b：allow 只留继承来的 g1 / p_tool（求交：shared 被挡在 b 之外），再注册本层的 b_tool
    // （本层注册豁免自己的限制 —— b_tool 仍在）。
    let b_allow = service
        .restrict(
            b_scope.ctx(),
            ToolRestriction {
                allow: Some(vec!["g1".to_string(), "p_tool".to_string()]),
                deny: None,
            },
        )
        .expect("b allows g1 and p_tool");
    let _b_tool_reg = service
        .register(b_scope.ctx(), Rc::new(success_tool("b_tool")))
        .expect("b b_tool");

    // ---- 三视图（+ 父作用域）的名字集合逐项等于写死的期望表 ----
    assert_eq!(
        view(&service, None),
        vec!["g1", "shared"],
        "the unscoped view sees only the global layer"
    );
    assert_eq!(
        view(&service, Some(&p_key)),
        vec!["g1", "p_tool", "shared"],
        "the parent scope sees the global layer plus its own"
    );
    assert_eq!(
        view(&service, Some(&a_key)),
        vec!["a_tool", "p_tool", "shared"],
        "scope a: g1 denied, a's own tool exempt, shared from a"
    );
    assert_eq!(
        view(&service, Some(&b_key)),
        vec!["b_tool", "g1", "p_tool"],
        "scope b: only g1 and p_tool inherited, b's own tool exempt"
    );

    // ---- 近层同名遮蔽远层：shared 在四处各是各的那一份定义 ----
    let in_global = service
        .get("shared", None)
        .expect("get shared unscoped")
        .expect("shared visible unscoped");
    assert!(
        Rc::ptr_eq(&in_global, &shared_global),
        "the unscoped view resolves the global definition"
    );
    let in_p = service
        .get("shared", Some(&p_key))
        .expect("get shared in p")
        .expect("shared visible in p");
    assert!(
        Rc::ptr_eq(&in_p, &p_shared),
        "the parent scope resolves its own definition (shadowing the global one)"
    );
    let in_a = service
        .get("shared", Some(&a_key))
        .expect("get shared in a")
        .expect("shared visible in a");
    assert!(
        Rc::ptr_eq(&in_a, &a_shared),
        "the nearest layer (a) shadows the farther layer (p)"
    );
    assert!(
        service
            .get("shared", Some(&b_key))
            .expect("get shared in b")
            .is_none(),
        "scope b's allow list does not name shared"
    );

    // ---- allow / deny 求交、本层注册豁免 ----
    assert!(
        service
            .get("g1", Some(&a_key))
            .expect("get g1 in a")
            .is_none(),
        "a's deny hides the inherited g1"
    );
    assert!(
        service
            .get("a_tool", Some(&a_key))
            .expect("get a_tool in a")
            .is_some(),
        "a's own registration is exempt from its own restriction"
    );
    assert!(
        service
            .get("b_tool", Some(&b_key))
            .expect("get b_tool in b")
            .is_some(),
        "b's own registration is exempt from its own restriction though allow does not name it"
    );
    assert!(
        service
            .get("p_tool", Some(&b_key))
            .expect("get p_tool in b")
            .is_some(),
        "p_tool is inherited through p and allowed in b"
    );

    // 限制摘掉后可见性恢复（证明限制是生效的那一条，不是永久缺项）。
    block_on(a_deny_g1.dispose());
    block_on(b_allow.dispose());
    assert_eq!(
        view(&service, Some(&a_key)),
        vec!["a_tool", "g1", "p_tool", "shared"],
        "lifting a's deny restores g1"
    );
    assert_eq!(
        view(&service, Some(&b_key)),
        vec!["b_tool", "g1", "p_tool", "shared"],
        "lifting b's allow restores shared"
    );

    // ---- include 之后源的新增下次查询可见 ----
    let source = Rc::new(NativeToolRegistry::new("ac4 source"));
    let _dyn_tool = source
        .register(Rc::new(success_tool("dyn_tool")))
        .expect("dyn_tool");
    let include = service
        .include(&root, source.clone())
        .expect("include the dynamic source");
    assert_eq!(
        view(&service, None),
        vec!["dyn_tool", "g1", "shared"],
        "the included entry is visible at the next query"
    );
    let _late_tool = source
        .register(Rc::new(success_tool("late_tool")))
        .expect("late_tool");
    assert_eq!(
        view(&service, None),
        vec!["dyn_tool", "g1", "late_tool", "shared"],
        "a later addition in the source is visible at the next query"
    );
    assert_eq!(
        view(&service, Some(&a_key)),
        vec!["a_tool", "dyn_tool", "g1", "late_tool", "p_tool", "shared"],
        "scope a inherits the included entries (its restriction still applies)"
    );

    // include 摘掉 ⇒ 包含来的条目不再可见。
    block_on(include.dispose());
    assert_eq!(
        view(&service, None),
        vec!["g1", "shared"],
        "disposing the inclusion removes the included entries at the next query"
    );
}
