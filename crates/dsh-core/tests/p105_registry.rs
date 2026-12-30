//! P1-05 / T2 的注册表与可见性账本用例（方案 §9.1 / 附录 A：P105-B7 / B8 / B9 / B10 / B18 / B31 / B33）。
//!
//! 七个用例名逐字是账本的用例列（T6 登记账本时按名比对）：
//! `p105_b7_registry_register_include` / `p105_b8_composition_shadowing` / `p105_b9_restrictions` /
//! `p105_b10_native_root_allow_list` / `p105_b18_change_notification` /
//! `p105_b31_native_registry_entries` / `p105_b33_root_unload_unavailable`。
//!
//! 两层断言分开（方案 §6.3「两层失败的关系」）：注册表用例断言 [`CompositionFault`] 变体（B7 / B8），
//! 服务用例断言 [`ToolFault`]（`ToolFault::Composition(…)` / `ToolFault::RegistryUnavailable`）。

mod support;

use std::rc::Rc;

use cordis_core::LogLevel;
use dsh_core::scope::{create_scope, scope_of, CreateScopeOptions, ScopeKey};
use dsh_core::tool_registry_native::{NativeRegistryConfig, NativeToolRegistryPlugin};
use dsh_core::tools::result::REGISTRY_UNAVAILABLE_ERROR_NAME;
use dsh_core::tools::{
    CompositionFault, NativeToolRegistry, ToolDefinition, ToolErrorCode, ToolFault, ToolRegistry,
    ToolRestriction, ToolsService, RUN_CODE_NAME,
};
use serde_json::Value as JsonValue;
use support::runtime::block_on;
use support::tools::{
    native_config, rc_tool, success_tool, tools_base, tools_harness, tools_harness_with_allow,
    CountingChangeListener, PanickingChangeListener, ToolsHarness,
};

/// 名字序列（顺序敏感）。
fn names(list: Vec<Rc<ToolDefinition>>) -> Vec<String> {
    list.iter().map(|tool| tool.name.clone()).collect()
}

/// 名字集合（排序后逐项比；用于「名字集合逐项等于写死的期望表」）。
fn sorted_names(list: Vec<Rc<ToolDefinition>>) -> Vec<String> {
    let mut names = names(list);
    names.sort();
    names
}

/// 服务面上某作用域看得见的名字（排序）。
fn scope_names(service: &ToolsService, key: &ScopeKey) -> Vec<String> {
    sorted_names(service.get_all(Some(key)).expect("get_all"))
}

// ---- P105-B7：注册表四操作 + 精确 disposer；同处重名拒；替换契约 5 条 ----

/// P105-B7：注册 → 看得见；dispose → 看不见（且只看不见那一个）；同作用域重名 ⇒ `Duplicate`
/// （注册表面直接回它；服务面经 `From` 变成 `ToolFault::Composition(Duplicate)`）；重复 dispose
/// 不报错；替换契约 5 条（§6.2）逐条有断言。
#[test]
fn p105_b7_registry_register_include() {
    // ---- 注册表面：NativeToolRegistry 的四个操作与精确 disposer ----
    let registry = NativeToolRegistry::new("b7 root");
    let a = Rc::new(success_tool("a"));
    let b = Rc::new(success_tool("b"));
    let registered_a = registry.register(a.clone()).expect("register a");
    let found = registry.get("a", None).expect("get a").expect("a visible");
    assert!(
        Rc::ptr_eq(&found, &a),
        "get returns the registered definition"
    );
    assert!(
        registry
            .get("missing", None)
            .expect("get missing")
            .is_none(),
        "not visible is Ok(None), not an error"
    );
    assert_eq!(names(registry.get_all(None).expect("get_all")), vec!["a"]);

    let _registered_b = registry.register(b.clone()).expect("register b");
    assert_eq!(
        names(registry.get_all(None).expect("get_all")),
        vec!["a", "b"]
    );

    // 精确 disposer：摘掉 a 只让 a 看不见。
    block_on(registered_a.dispose());
    assert!(registry
        .get("a", None)
        .expect("get a after dispose")
        .is_none());
    assert!(registry
        .get("b", None)
        .expect("get b after dispose")
        .is_some());
    assert_eq!(names(registry.get_all(None).expect("get_all")), vec!["b"]);

    // 替换契约 4：disposer 幂等（重复 dispose 不报错、不重复摘）。
    block_on(registered_a.dispose());
    assert_eq!(names(registry.get_all(None).expect("get_all")), vec!["b"]);
    assert!(registry.get("b", None).expect("get b").is_some());

    // 同处重名 ⇒ CompositionFault::Duplicate（替换契约 2：不 panic，回 Err）。
    let duplicate = registry
        .register(Rc::new(success_tool("b")))
        .expect_err("duplicate name is rejected");
    assert_eq!(
        duplicate,
        CompositionFault::Duplicate {
            name: "b".to_string()
        }
    );

    // 替换契约 1：空注册表上不可见 = Ok(None) / Ok(vec![])。
    let empty = NativeToolRegistry::new("b7 empty");
    assert!(empty.get("nope", None).expect("empty get").is_none());
    assert!(empty.get_all(None).expect("empty get_all").is_empty());

    // 替换契约 3：get_all 顺序 = 注册序，包含来的条目接在被包含处；同一个定义不重复。
    let ordered = NativeToolRegistry::new("b7 order");
    let _ra = ordered.register(Rc::new(success_tool("ra"))).expect("ra");
    let source = Rc::new(NativeToolRegistry::new("b7 source"));
    let _sa = source.register(Rc::new(success_tool("sa"))).expect("sa");
    let _included = ordered.include(source.clone()).expect("include source");
    let _rb = ordered.register(Rc::new(success_tool("rb"))).expect("rb");
    assert_eq!(
        names(ordered.get_all(None).expect("get_all order")),
        vec!["ra", "sa", "rb"],
        "included entries sit at the point of inclusion"
    );
    let _included_again = ordered
        .include(source.clone())
        .expect("include source again");
    assert_eq!(
        names(ordered.get_all(None).expect("get_all dedup")),
        vec!["ra", "sa", "rb"],
        "the same definition reached twice stays one entry"
    );

    // 替换契约 5：include 读的是源的活视图（源后来新增 / 删除 ⇒ 下一次查询可见）。
    let late = Rc::new(success_tool("late"));
    let late_disposer = source.register(late.clone()).expect("source register late");
    assert!(
        ordered.get("late", None).expect("live get").is_some(),
        "a later addition in the source is visible at the next query"
    );
    block_on(late_disposer.dispose());
    assert!(
        ordered
            .get("late", None)
            .expect("live get after removal")
            .is_none(),
        "a later removal in the source is visible at the next query"
    );

    // 替换契约 2 / 5 的成环：自包含 ⇒ Cycle（不 panic）。
    let looping = Rc::new(NativeToolRegistry::new("b7 loop"));
    let looping_trait: Rc<dyn ToolRegistry> = looping.clone();
    let cycle = looping
        .include(looping_trait)
        .expect_err("self include cycles");
    assert_eq!(cycle, CompositionFault::Cycle);

    // ---- 服务面：重名经 From 变成 ToolFault::Composition(Duplicate) ----
    let h = tools_harness();
    let root_ctx = h.root.clone();
    let service = h.tools.clone();
    let svc_tool = Rc::new(success_tool("svc"));
    let svc_disposer = service
        .register(&root_ctx, svc_tool.clone())
        .expect("service register");
    assert!(service.get("svc", None).expect("service get").is_some());
    let service_duplicate = service
        .register(&root_ctx, Rc::new(success_tool("svc")))
        .expect_err("service duplicate");
    assert_eq!(
        service_duplicate,
        ToolFault::Composition(CompositionFault::Duplicate {
            name: "svc".to_string()
        }),
        "the service wraps the composition fault with From"
    );
    block_on(svc_disposer.dispose());
    assert!(service
        .get("svc", None)
        .expect("service get after dispose")
        .is_none());
    assert!(service.get_all(None).expect("service get_all").is_empty());
}

// ---- P105-B8：组合：近者遮蔽远者、包含实时读源、成环 / 歧义 ⇒ INVALID_TOOL_COMPOSITION ----

/// P105-B8：父层与子层同名 ⇒ 子层赢；包含后源里新增 / 删除的名字在下一次查询里可见；两处给同名 ⇒
/// `Ambiguous`；自包含 ⇒ `Cycle`（两条都是 `CompositionFault`；走到服务面时包成
/// `ToolFault::Composition`）。
#[test]
fn p105_b8_composition_shadowing() {
    let h = tools_harness();
    let root = h.root.clone();
    let service = h.tools.clone();

    // ---- 父层与子层同名 ⇒ 子层赢（近者遮蔽）；无作用域视图看不到作用域层的东西 ----
    let parent_key = ScopeKey::new();
    let parent = create_scope(&root, parent_key.clone(), &CreateScopeOptions::default())
        .expect("parent scope");
    let child_key = ScopeKey::new();
    let child = create_scope(
        &root,
        child_key.clone(),
        &CreateScopeOptions {
            parent: Some(parent_key.clone()),
        },
    )
    .expect("child scope");
    assert_eq!(scope_of(parent.ctx()), Some(parent_key.clone()));
    assert_eq!(scope_of(child.ctx()), Some(child_key.clone()));

    let parent_def = Rc::new(success_tool("shared"));
    let child_def = Rc::new(success_tool("shared"));
    let _parent_reg = service
        .register(parent.ctx(), parent_def.clone())
        .expect("parent register");
    let _child_reg = service
        .register(child.ctx(), child_def.clone())
        .expect("child register");
    let in_parent = service
        .get("shared", Some(&parent_key))
        .expect("get in parent")
        .expect("visible in parent");
    assert!(
        Rc::ptr_eq(&in_parent, &parent_def),
        "the parent scope sees its own definition"
    );
    let in_child = service
        .get("shared", Some(&child_key))
        .expect("get in child")
        .expect("visible in child");
    assert!(
        Rc::ptr_eq(&in_child, &child_def),
        "the nearer layer (child) shadows the farther layer (parent)"
    );
    assert!(
        service.get("shared", None).expect("get unscoped").is_none(),
        "the unscoped view sees no scoped registration"
    );

    // ---- 包含实时读源：源里新增 / 删除的名字在下一次查询里可见 ----
    let source = Rc::new(NativeToolRegistry::new("b8 source"));
    let _source_tool = source
        .register(Rc::new(success_tool("live")))
        .expect("source register");
    let include_disposer = service
        .include(&root, source.clone())
        .expect("include source");
    assert!(service.get("live", None).expect("get live").is_some());
    let late_disposer = source
        .register(Rc::new(success_tool("late")))
        .expect("source register late");
    assert!(
        service.get("late", None).expect("get late").is_some(),
        "a later addition in the source is visible at the next query"
    );
    block_on(late_disposer.dispose());
    assert!(
        service
            .get("late", None)
            .expect("get late after dispose")
            .is_none(),
        "a later removal in the source is visible at the next query"
    );
    block_on(include_disposer.dispose());
    assert!(service
        .get("live", None)
        .expect("get live after include disposed")
        .is_none());

    // ---- 两处给同名 ⇒ Ambiguous（注册表面）----
    let registry = NativeToolRegistry::new("b8 ambiguous");
    let _own = registry
        .register(Rc::new(success_tool("dup")))
        .expect("own dup");
    let other = Rc::new(NativeToolRegistry::new("b8 other"));
    let _other_tool = other
        .register(Rc::new(success_tool("dup")))
        .expect("other dup");
    let ambiguous = registry
        .include(other.clone())
        .expect_err("ambiguous include");
    assert_eq!(
        ambiguous,
        CompositionFault::Ambiguous {
            name: "dup".to_string()
        }
    );
    assert_eq!(
        names(registry.get_all(None).expect("after failed include")),
        vec!["dup"],
        "a failed include is undone"
    );

    // ---- 两处给同名 ⇒ Ambiguous（服务面：本层已注册同名 + 包含给同名的源）----
    let _ = service
        .register(&root, Rc::new(success_tool("svc-dup")))
        .expect("svc dup register");
    let dup_source = Rc::new(NativeToolRegistry::new("b8 dup source"));
    let _ = dup_source
        .register(Rc::new(success_tool("svc-dup")))
        .expect("dup source register");
    let dup_fault = service
        .include(&root, dup_source.clone())
        .expect_err("ambiguous include via service");
    assert_eq!(
        dup_fault,
        ToolFault::Composition(CompositionFault::Ambiguous {
            name: "svc-dup".to_string()
        })
    );

    // ---- 自包含 ⇒ Cycle（注册表面；不 panic）----
    let self_loop = Rc::new(NativeToolRegistry::new("b8 self"));
    let self_loop_trait: Rc<dyn ToolRegistry> = self_loop.clone();
    let self_cycle = self_loop
        .include(self_loop_trait)
        .expect_err("self include cycles");
    assert_eq!(self_cycle, CompositionFault::Cycle);

    // 两个注册表互包含 ⇒ 后一个 include 报 Cycle（成环前没有残留）。
    let first = Rc::new(NativeToolRegistry::new("b8 first"));
    let second = Rc::new(NativeToolRegistry::new("b8 second"));
    let first_trait: Rc<dyn ToolRegistry> = first.clone();
    let second_trait: Rc<dyn ToolRegistry> = second.clone();
    let _ = first.include(second_trait).expect("first includes second");
    let mutual_cycle = second
        .include(first_trait)
        .expect_err("second includes first cycles");
    assert_eq!(mutual_cycle, CompositionFault::Cycle);

    // ---- 走到服务面：包含一个「查询时会读 ctx.tools」的注册表 ⇒ 包含成环 ⇒ ToolFault::Composition(Cycle) ----
    let looping = Rc::new(LoopingRegistry {
        service: service.clone(),
    });
    let service_cycle = service
        .include(&root, looping)
        .expect_err("an inclusion that reads ctx.tools cycles");
    assert_eq!(
        service_cycle,
        ToolFault::Composition(CompositionFault::Cycle),
        "the service wraps the composition fault with From"
    );
}

/// 「查询时会读 `ctx.tools`」的扭曲注册表（测服务面的包含成环：被包含的源读回服务 ⇒ Cycle）。
struct LoopingRegistry {
    service: Rc<ToolsService>,
}

impl ToolRegistry for LoopingRegistry {
    fn register(
        &self,
        _tool: Rc<ToolDefinition>,
    ) -> Result<cordis_core::Disposer, CompositionFault> {
        Err(CompositionFault::NotComposable)
    }

    fn include(
        &self,
        _registry: Rc<dyn ToolRegistry>,
    ) -> Result<cordis_core::Disposer, CompositionFault> {
        Err(CompositionFault::NotComposable)
    }

    fn get(
        &self,
        name: &str,
        scope: Option<&ScopeKey>,
    ) -> Result<Option<Rc<ToolDefinition>>, CompositionFault> {
        self.service.get(name, scope).map_err(fault_to_composition)
    }

    fn get_all(
        &self,
        scope: Option<&ScopeKey>,
    ) -> Result<Vec<Rc<ToolDefinition>>, CompositionFault> {
        self.service.get_all(scope).map_err(fault_to_composition)
    }
}

/// 服务面失败 → 组合失败（测试夹具用：非组合失败按环算）。
fn fault_to_composition(fault: ToolFault) -> CompositionFault {
    match fault {
        ToolFault::Composition(fault) => fault,
        _ => CompositionFault::Cycle,
    }
}

// ---- P105-B9：限制：allow / deny 求交、本层豁免；四类拒绝 ----

/// P105-B9：`restrict` 四类拒绝各一条（无作用域 / 空过滤器 / 点名 `run_code` / 点名未知的继承名）；
/// `allow` 与 `deny` 同时给 ⇒ 求交；本层的注册不受自己限制；`allow: ["a"]` 让 `b` 不可见；
/// `allow: None`（全给）与 `allow: Some([])`（一个不给）可区分。
#[test]
fn p105_b9_restrictions() {
    let h = tools_harness();
    let root = h.root.clone();
    let service = h.tools.clone();

    for name in ["a", "b", "c"] {
        let _ = service
            .register(&root, Rc::new(success_tool(name)))
            .expect("global register");
    }
    let key = ScopeKey::new();
    let scope = create_scope(&root, key.clone(), &CreateScopeOptions::default()).expect("scope");

    // 拒绝一：无作用域的 restrict ⇒ Unscoped。
    let unscoped = service
        .restrict(
            &root,
            ToolRestriction {
                allow: Some(vec!["a".to_string()]),
                deny: None,
            },
        )
        .expect_err("unscoped restrict");
    assert_eq!(unscoped, ToolFault::Composition(CompositionFault::Unscoped));

    // 拒绝二：空过滤器 ⇒ EmptyFilter。
    let empty = service
        .restrict(
            scope.ctx(),
            ToolRestriction {
                allow: None,
                deny: None,
            },
        )
        .expect_err("empty filter");
    assert_eq!(empty, ToolFault::Composition(CompositionFault::EmptyFilter));

    // 拒绝三：点名 run_code ⇒ ReservedName（与 tool_registry_ptc 共用 RUN_CODE_NAME）。
    assert_eq!(RUN_CODE_NAME, "run_code");
    let reserved = service
        .restrict(
            scope.ctx(),
            ToolRestriction {
                allow: Some(vec![RUN_CODE_NAME.to_string()]),
                deny: None,
            },
        )
        .expect_err("reserved allow name");
    assert_eq!(
        reserved,
        ToolFault::Composition(CompositionFault::ReservedName {
            name: "run_code".to_string()
        })
    );
    let reserved_deny = service
        .restrict(
            scope.ctx(),
            ToolRestriction {
                allow: None,
                deny: Some(vec![RUN_CODE_NAME.to_string()]),
            },
        )
        .expect_err("reserved deny name");
    assert_eq!(
        reserved_deny,
        ToolFault::Composition(CompositionFault::ReservedName {
            name: "run_code".to_string()
        })
    );

    // 拒绝四：allow 点名未知的继承名 ⇒ UnknownAllowName。
    let unknown = service
        .restrict(
            scope.ctx(),
            ToolRestriction {
                allow: Some(vec!["a".to_string(), "ghost".to_string()]),
                deny: None,
            },
        )
        .expect_err("unknown allow name");
    assert_eq!(
        unknown,
        ToolFault::Composition(CompositionFault::UnknownAllowName {
            name: "ghost".to_string()
        })
    );
    assert!(
        unknown.to_string().contains("not an inherited tool"),
        "the message names the offending inherited name: {unknown}"
    );

    // ---- allow / deny 求交 ----
    let allow_ab = service
        .restrict(
            scope.ctx(),
            ToolRestriction {
                allow: Some(vec!["a".to_string(), "b".to_string()]),
                deny: None,
            },
        )
        .expect("allow a,b");
    assert_eq!(scope_names(&service, &key), vec!["a", "b"]);
    let deny_b = service
        .restrict(
            scope.ctx(),
            ToolRestriction {
                allow: None,
                deny: Some(vec!["b".to_string()]),
            },
        )
        .expect("deny b");
    assert_eq!(
        scope_names(&service, &key),
        vec!["a"],
        "allow and deny intersect"
    );

    // ---- 本层的注册豁免自己的限制 ----
    let own = Rc::new(success_tool("own"));
    let own_reg = service
        .register(scope.ctx(), own.clone())
        .expect("register own in scope");
    assert!(
        service.get("own", Some(&key)).expect("get own").is_some(),
        "own registrations are exempt from the scope's restrictions"
    );
    assert_eq!(scope_names(&service, &key), vec!["a", "own"]);

    // 取掉限制 ⇒ 可见性恢复。
    block_on(deny_b.dispose());
    assert_eq!(scope_names(&service, &key), vec!["a", "b", "own"]);
    block_on(allow_ab.dispose());
    assert_eq!(scope_names(&service, &key), vec!["a", "b", "c", "own"]);

    // ---- allow: None（全给）与 allow: Some([])（一个不给）可区分 ----
    let allow_none = service
        .restrict(
            scope.ctx(),
            ToolRestriction {
                allow: None,
                deny: Some(Vec::new()),
            },
        )
        .expect("allow none (deny given empty list)");
    assert_eq!(
        scope_names(&service, &key),
        vec!["a", "b", "c", "own"],
        "allow: None gives every inherited tool"
    );
    block_on(allow_none.dispose());
    let allow_empty = service
        .restrict(
            scope.ctx(),
            ToolRestriction {
                allow: Some(Vec::new()),
                deny: None,
            },
        )
        .expect("allow empty list");
    assert_eq!(
        scope_names(&service, &key),
        vec!["own"],
        "allow: Some([]) gives none of the inherited tools"
    );
    block_on(allow_empty.dispose());

    // ---- allow: ["a"] 让 b 不可见（单名查询同样判）----
    let only_a = service
        .restrict(
            scope.ctx(),
            ToolRestriction {
                allow: Some(vec!["a".to_string()]),
                deny: None,
            },
        )
        .expect("allow a");
    assert!(service.get("a", Some(&key)).expect("get a").is_some());
    assert!(
        service.get("b", Some(&key)).expect("get b").is_none(),
        "allow a hides b"
    );
    block_on(only_a.dispose());
    block_on(own_reg.dispose());
    assert!(service.get("own", Some(&key)).expect("get own").is_none());
}

// ---- P105-B10：原生根：allow 名单（省略 = 全给 / 空列表 = 一个不给）----

/// P105-B10：`allow: None` ⇒ 全给；`Some([])` ⇒ `get_all` 空、`get` 全 `None`；`Some(["a"])` ⇒
/// 只 `a`；名单只影响可见性（`register` 照进内层根）；配置不合法（名字空串 / 非数组）⇒ 插件加载失败
/// 且消息点名配置键 `allow`。
#[test]
fn p105_b10_native_root_allow_list() {
    let all_names = |h: &ToolsHarness| sorted_names(h.tools.get_all(None).expect("get_all"));

    // allow 省略（None）⇒ 全给。
    let all = tools_harness_with_allow(None);
    let _ = all
        .tools
        .register(&all.root, Rc::new(success_tool("a")))
        .expect("register a");
    let _ = all
        .tools
        .register(&all.root, Rc::new(success_tool("b")))
        .expect("register b");
    assert_eq!(all_names(&all), vec!["a", "b"]);
    assert!(all.tools.get("a", None).expect("get a").is_some());
    assert!(all.tools.get("b", None).expect("get b").is_some());

    // Some([]) ⇒ 一个不给（get_all 空、get 全 None）；register 照进内层根（不报错）。
    let none = tools_harness_with_allow(Some(vec![]));
    let _ = none
        .tools
        .register(&none.root, Rc::new(success_tool("a")))
        .expect("register under an empty allow list still enters the inner root");
    assert!(
        none.tools.get_all(None).expect("get_all").is_empty(),
        "allow: Some([]) offers none"
    );
    assert!(
        none.tools.get("a", None).expect("get a").is_none(),
        "allow: Some([]) hides a"
    );

    // Some(["a"]) ⇒ 只 a；名单只影响可见性（b 进了内层根：重复注册 b 会从内层根报 Duplicate）。
    let only_a = tools_harness_with_allow(Some(vec!["a"]));
    let _ = only_a
        .tools
        .register(&only_a.root, Rc::new(success_tool("a")))
        .expect("register a");
    let b_disposer = only_a
        .tools
        .register(&only_a.root, Rc::new(success_tool("b")))
        .expect("register b still enters the inner root");
    assert_eq!(
        all_names(&only_a),
        vec!["a"],
        "the allow list limits the root's entries"
    );
    assert!(only_a.tools.get("a", None).expect("get a").is_some());
    assert!(
        only_a.tools.get("b", None).expect("get b").is_none(),
        "the allow list hides b"
    );
    let duplicate_b = only_a
        .tools
        .register(&only_a.root, Rc::new(success_tool("b")))
        .expect_err("b is already registered in the inner root although the allow list hides it");
    assert_eq!(
        duplicate_b,
        ToolFault::Composition(CompositionFault::Duplicate {
            name: "b".to_string()
        }),
        "the allow list only affects visibility, not contributions"
    );
    block_on(b_disposer.dispose());

    // 配置语义：省略与空列表是两种语义（Some([]) ≠ None）。
    let omitted = NativeRegistryConfig::from_value(&JsonValue::Null).expect("null config");
    assert_eq!(omitted.allow, None);
    let empty =
        NativeRegistryConfig::from_value(&serde_json::json!({ "allow": [] })).expect("empty allow");
    assert_eq!(empty.allow, Some(Vec::new()));
    assert_ne!(omitted.allow, empty.allow);
    let listed = NativeRegistryConfig::from_value(&native_config(Some(vec!["a", "b"])))
        .expect("listed allow");
    assert_eq!(listed.allow, Some(vec!["a".to_string(), "b".to_string()]));

    // 配置不合法 ⇒ 插件加载失败（CordisError，消息点名配置键 allow）。
    let base = tools_base();
    let bad_name = base
        .root
        .plugin(
            NativeToolRegistryPlugin,
            serde_json::json!({ "allow": ["ok", ""] }),
        )
        .expect("spawn native plugin with an empty name");
    let err = block_on(bad_name.await_settled()).expect_err("empty string name is rejected");
    assert!(
        err.to_string().contains("allow"),
        "the message names the config key: {err}"
    );
    let bad_type = base
        .root
        .plugin(
            NativeToolRegistryPlugin,
            serde_json::json!({ "allow": "a" }),
        )
        .expect("spawn native plugin with a non-array allow");
    let err = block_on(bad_type.await_settled()).expect_err("non-array allow is rejected");
    assert!(
        err.to_string().contains("allow"),
        "the message names the config key: {err}"
    );
}

// ---- P105-B18：tools/change：注册 / 包含 / 限制 / 选根 都通知 ----

/// P105-B18：四种变化各触发一次；disposer 摘掉一个 ⇒ 不再触发；监听抛错 ⇒ 贡献**仍在**
/// （`get_all` 还看得见）+ warn；监听卸载后 `diagnostics().hooks` 归零（I10）。
#[test]
fn p105_b18_change_notification() {
    let base = tools_harness();
    let root = base.root.clone();
    let service = base.tools.clone();
    let counter = Rc::new(CountingChangeListener::new());
    let listener_disposer = service
        .on_change(&root, counter.clone())
        .expect("on_change");

    // 注册：一次；退役：再一次。
    let reg = service
        .register(&root, Rc::new(success_tool("a")))
        .expect("register");
    assert_eq!(counter.count(), 1, "register emits tools/change once");
    block_on(reg.dispose());
    assert_eq!(
        counter.count(),
        2,
        "disposing a registration emits tools/change once"
    );

    // 包含：一次；退役：再一次。
    let source = Rc::new(NativeToolRegistry::new("b18 source"));
    let inc = service.include(&root, source.clone()).expect("include");
    assert_eq!(counter.count(), 3, "include emits tools/change once");
    block_on(inc.dispose());
    assert_eq!(
        counter.count(),
        4,
        "disposing an inclusion emits tools/change once"
    );

    // 限制：一次；退役：再一次。
    let _ = service
        .register(&root, Rc::new(success_tool("g")))
        .expect("register g");
    assert_eq!(
        counter.count(),
        5,
        "the g registration emits tools/change once"
    );
    let key = ScopeKey::new();
    let scope = create_scope(&root, key.clone(), &CreateScopeOptions::default()).expect("scope");
    let restriction = service
        .restrict(
            scope.ctx(),
            ToolRestriction {
                allow: Some(vec!["g".to_string()]),
                deny: None,
            },
        )
        .expect("restrict");
    assert_eq!(counter.count(), 6, "restrict emits tools/change once");
    block_on(restriction.dispose());
    assert_eq!(
        counter.count(),
        7,
        "disposing a restriction emits tools/change once"
    );

    // 选根：一次；卸载：再一次（选在作用域上；无作用域那张还空着）。
    let scope_root = service
        .set_root(scope.ctx(), Rc::new(NativeToolRegistry::new("b18 root")))
        .expect("set_root");
    assert_eq!(counter.count(), 8, "set_root emits tools/change once");
    block_on(scope_root.dispose());
    assert_eq!(
        counter.count(),
        9,
        "unloading the root emits tools/change once"
    );

    // 守卫不发（上游 guards 层无变更通知）。
    let guard = Rc::new(|_exec: &dsh_core::tools::ToolExecution| {
        Some(dsh_core::tools::ToolGuardDenial {
            reason: "no".to_string(),
            info: None,
        })
    });
    let guard_disposer = service.guard(&root, guard).expect("guard");
    assert_eq!(counter.count(), 9, "guard does not emit tools/change");
    block_on(guard_disposer.dispose());

    // disposer 摘掉监听 ⇒ 不再触发；卸载后 hooks 归零（I10）。
    block_on(listener_disposer.dispose());
    let _ = service
        .register(&root, Rc::new(success_tool("after")))
        .expect("register after the listener was removed");
    assert_eq!(
        counter.count(),
        9,
        "a disposed listener is not notified anymore"
    );
    assert_eq!(
        service.diagnostics().hooks,
        [0, 0, 0, 0, 0],
        "I10: unloaded listeners are gone from diagnostics"
    );

    // 监听抛错 ⇒ 只记一条 warn、贡献仍在（不回滚，D-P1-05-13）。
    let panic_listener = service
        .on_change(&root, Rc::new(PanickingChangeListener))
        .expect("on_change panicking");
    let kept = Rc::new(success_tool("kept"));
    let _ = service
        .register(&root, kept.clone())
        .expect("register with a panicking listener");
    assert!(
        service.get("kept", None).expect("get kept").is_some(),
        "D-P1-05-13: the contribution stays registered"
    );
    let history = root.logger_service().history(usize::MAX);
    let warn = history
        .iter()
        .find(|message| {
            message.level == LogLevel::Warn
                && message.name.as_ref() == "tools"
                && message.content.contains("tools/change listener failed")
        })
        .expect("a warn records the listener failure");
    assert!(
        warn.content.contains("the contribution stays registered"),
        "the warn says the contribution stays: {}",
        warn.content
    );
    assert_eq!(
        service.diagnostics().hooks[4],
        1,
        "the panicking listener is still registered"
    );
    block_on(panic_listener.dispose());
    assert_eq!(service.diagnostics().hooks, [0, 0, 0, 0, 0]);
}

// ---- P105-B31：原生注册表的条目 = 模型可调用的工具；getAll 列作用域可见的全部 ----

/// P105-B31：注册 2 个 ⇒ `get_all(None)` 2 条（注册序）；包含另一个注册表的 1 个 ⇒ 3 条；只有
/// `get_all` 里的名字能被 `get` 到（注册表与服务面各一条）。
#[test]
fn p105_b31_native_registry_entries() {
    let registry = NativeToolRegistry::new("b31");
    let _a = registry.register(Rc::new(success_tool("a"))).expect("a");
    let _b = registry.register(Rc::new(success_tool("b"))).expect("b");
    assert_eq!(
        names(registry.get_all(None).expect("get_all")),
        vec!["a", "b"]
    );
    let other = Rc::new(NativeToolRegistry::new("b31 other"));
    let _c = other.register(Rc::new(success_tool("c"))).expect("c");
    let _included = registry.include(other).expect("include");
    assert_eq!(
        names(registry.get_all(None).expect("get_all")),
        vec!["a", "b", "c"]
    );
    for name in ["a", "b", "c"] {
        assert!(
            registry.get(name, None).expect("get").is_some(),
            "{name} is listed and gettable"
        );
    }
    assert!(registry
        .get("missing", None)
        .expect("get missing")
        .is_none());

    // 服务面：模型可调用的条目就是原生根列出的那些（2 + 包含 1 = 3）。
    let h = tools_harness();
    let _x = h.tools.register(&h.root, rc_tool("x")).expect("x");
    let _y = h.tools.register(&h.root, rc_tool("y")).expect("y");
    let extra = Rc::new(NativeToolRegistry::new("b31 extra"));
    let _z = extra.register(rc_tool("z")).expect("z");
    let _included = h.tools.include(&h.root, extra).expect("include extra");
    assert_eq!(
        sorted_names(h.tools.get_all(None).expect("service get_all")),
        vec!["x", "y", "z"]
    );
    for name in ["x", "y", "z"] {
        assert!(
            h.tools.get(name, None).expect("service get").is_some(),
            "{name} is listed by get_all and gettable"
        );
    }
    assert!(h
        .tools
        .get("missing", None)
        .expect("service get missing")
        .is_none());
}

// ---- P105-B33：根卸载后仍不可用（不落到别的根）----

/// P105-B33：没装根 ⇒ `ToolFault::RegistryUnavailable`；装了根再卸载 ⇒ `get_all` 回
/// `RegistryUnavailable`（不是空列表）；同一作用域再设根 ⇒
/// `ToolFault::Composition(CompositionFault::NotComposable)`；卸载后可再设一个（新根生效）。
#[test]
fn p105_b33_root_unload_unavailable() {
    // 码与 name 复用 T1 的常量（不另立）：TOOL_REGISTRY_UNAVAILABLE / ToolRegistryUnavailableError。
    assert_eq!(
        ToolErrorCode::ToolRegistryUnavailable.as_str(),
        "TOOL_REGISTRY_UNAVAILABLE"
    );
    assert_eq!(
        REGISTRY_UNAVAILABLE_ERROR_NAME,
        "ToolRegistryUnavailableError"
    );

    // 只装 tools、没装根 ⇒ RegistryUnavailable（不是空列表）。
    let base = tools_base();
    let root = base.root.clone();
    let service = base.tools.clone();
    assert_eq!(
        service.get_all(None).expect_err("no root yet"),
        ToolFault::RegistryUnavailable
    );
    assert_eq!(
        service.get("x", None).expect_err("no root yet"),
        ToolFault::RegistryUnavailable
    );
    assert_eq!(service.diagnostics().roots, 0);

    // 装根（无作用域）。
    let native_fiber = load_native(&base);
    let _registered = service
        .register(&root, Rc::new(success_tool("a")))
        .expect("register a");
    assert_eq!(service.get_all(None).expect("root loaded").len(), 1);
    assert_eq!(service.diagnostics().roots, 1);

    // 同一作用域再设根 ⇒ ToolFault::Composition(CompositionFault::NotComposable)。
    let again = service
        .set_root(&root, Rc::new(NativeToolRegistry::new("b33 second")))
        .expect_err("a second root in the same scope is refused");
    assert_eq!(
        again,
        ToolFault::Composition(CompositionFault::NotComposable)
    );

    // 卸载根（插件 fiber 卸载）⇒ 槽还在（roots 1），但 get / get_all 回 RegistryUnavailable。
    block_on(native_fiber.dispose());
    assert_eq!(
        service.get_all(None).expect_err("root unloaded"),
        ToolFault::RegistryUnavailable
    );
    assert_eq!(
        service.get("a", None).expect_err("root unloaded"),
        ToolFault::RegistryUnavailable
    );
    assert_eq!(
        service.diagnostics().roots,
        1,
        "an unloaded root stays recorded (calls must not fall through to another root)"
    );

    // 卸载后可再设一个（新根生效，看到活着的注册）。
    let fresh_root = service
        .set_root(&root, Rc::new(NativeToolRegistry::new("b33 fresh")))
        .expect("set a new root after the unload");
    assert_eq!(
        service.get_all(None).expect("new root").len(),
        1,
        "the new root sees the live registrations"
    );
    assert!(service.get("a", None).expect("new root get a").is_some());

    // 把新根也摘掉 ⇒ 再次 RegistryUnavailable（槽仍留一张）。
    block_on(fresh_root.dispose());
    assert_eq!(
        service.get_all(None).expect_err("second root unloaded"),
        ToolFault::RegistryUnavailable
    );
    assert_eq!(service.diagnostics().roots, 1);
}

/// 在 `tools_base` 骨架上装一个原生根插件（缺省 `allow`）。
fn load_native(base: &support::tools::ToolsBase) -> cordis_core::Fiber {
    let fiber = base
        .root
        .plugin(NativeToolRegistryPlugin, JsonValue::Null)
        .expect("load native-tool-registry plugin");
    block_on(fiber.await_settled()).expect("native tool registry plugin active");
    fiber
}
