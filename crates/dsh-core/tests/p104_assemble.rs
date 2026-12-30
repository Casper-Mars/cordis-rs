//! P1-04 / T3 的装配管线账本用例（方案 §6.5 / §6.7 / 附录 A P104-B9 / B17）。
//!
//! 用例名逐字是账本的用例列：`p104_b9_refresh_context`、`p104_b17_assemble_collection`。
//!
//! 判据（B9）：已接受的额外 context 保留；`sections` / `tools` / `variables` 不变（逐字段相等）；tools /
//! variable provider 与 waterfall **各只跑一次**；`required` 补回后位置在「第一个 order 更大的」之前；
//! 当前抑制会丢掉可选 context 且**不求值**它的 provider。
//!
//! 判据（B17）：兄弟作用域互不干扰、只求值被选中的 provider；同名遮蔽（段 / 变量）与工具 provider 合并；
//! 装配结果是快照（改响应的深结构不影响下一次）。

mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use dsh_core::scope::scope_of;
use dsh_core::system_prompt::context::AssembleContext;
use dsh_core::system_prompt::values::{
    AssembledContext, PromptContext, SectionText, ToolProviderResult,
};
use support::prompt::{
    counting_section, mint_scope, prompt_harness, tool_schema, FnAssembleListener,
};

/// 一个位置在 `order` 的动态 context（文本每次求值读 `current`）。
fn dynamic_context(
    name: &str,
    order: f64,
    current: Rc<RefCell<String>>,
    required: bool,
) -> PromptContext {
    PromptContext::new(
        name,
        order,
        SectionText::Dynamic(Rc::new(move |_context: &AssembleContext| {
            current.borrow().clone()
        })),
    )
    .interpolate(false)
    .required(required)
}

/// P104-B9：`refresh_context` 重读已注册 context、保留 waterfall 加的、补回 required、按 order 插回；
/// sections / tools / variables 原样保留（provider 与 waterfall 不重跑）。
#[test]
fn p104_b9_refresh_context() {
    let harness = prompt_harness();

    // ---- 已接受的额外 context 保留；sections / tools / variables 不变；provider 各只跑一次 ----
    let current = Rc::new(RefCell::new("before".to_string()));
    let tools_calls = Rc::new(Cell::new(0usize));
    let variable_calls = Rc::new(Cell::new(0usize));
    let listener_calls = Rc::new(Cell::new(0usize));

    harness
        .prompt
        .context(
            &harness.root,
            dynamic_context("live", 0.0, Rc::clone(&current), false),
        )
        .expect("register live context");
    {
        let fixed_current = Rc::clone(&current);
        let counter = Rc::clone(&variable_calls);
        harness
            .prompt
            .variable(
                &harness.root,
                "fixed",
                Rc::new(move |_context: &AssembleContext| {
                    counter.set(counter.get() + 1);
                    Some(fixed_current.borrow().clone())
                }),
            )
            .expect("register fixed variable");
    }
    {
        let tool_current = Rc::clone(&current);
        let counter = Rc::clone(&tools_calls);
        harness
            .prompt
            .tools(
                &harness.root,
                Rc::new(move |_context: &AssembleContext| {
                    counter.set(counter.get() + 1);
                    ToolProviderResult {
                        schemas: vec![tool_schema("accepted_tool", &tool_current.borrow())],
                        known_names: None,
                    }
                }),
            )
            .expect("register tools provider");
    }
    {
        let counter = Rc::clone(&listener_calls);
        harness
            .prompt
            .on_assemble(
                &harness.root,
                Rc::new(FnAssembleListener::new(
                    move |presentation, _context, next| {
                        counter.set(counter.get() + 1);
                        let mut transformed = next.call(presentation)?;
                        transformed.contexts.push(AssembledContext {
                            name: "expert".to_string(),
                            text: "accepted only".to_string(),
                            interpolate: true,
                        });
                        Ok(transformed)
                    },
                )),
            )
            .expect("register assemble listener");
    }

    let accepted = harness.assemble(&AssembleContext::new()).expect("assemble");
    assert_eq!(accepted.contexts.len(), 2, "live + waterfall 的 expert");
    *current.borrow_mut() = "after".to_string();
    let refreshed = harness
        .prompt
        .refresh_context(&accepted, &AssembleContext::new());

    assert_eq!(
        refreshed.contexts,
        vec![
            AssembledContext {
                name: "live".to_string(),
                text: "after".to_string(),
                interpolate: false,
            },
            AssembledContext {
                name: "expert".to_string(),
                text: "accepted only".to_string(),
                interpolate: true,
            },
        ],
        "已接受的注册 context 重读、waterfall 自己加的保留"
    );
    assert_eq!(
        accepted.contexts[0].text, "before",
        "刷新不改已接受的装配快照"
    );
    assert_eq!(refreshed.sections, accepted.sections, "sections 原样保留");
    assert_eq!(refreshed.tools, accepted.tools, "tools 原样保留");
    assert_eq!(
        refreshed.variables, accepted.variables,
        "variables 原样保留"
    );
    assert_eq!(refreshed.rendered, accepted.rendered, "rendered 原样保留");
    assert!(refreshed.session.is_none() && accepted.session.is_none());
    assert_eq!(
        tools_calls.get(),
        1,
        "tool provider 只跑一次（refresh 不重跑）"
    );
    assert_eq!(variable_calls.get(), 1, "variable provider 只跑一次");
    assert_eq!(listener_calls.get(), 1, "waterfall 不重跑");
    let diagnostics = harness.prompt.diagnostics();
    assert_eq!(diagnostics.assemblies, 1);
    assert_eq!(diagnostics.refreshes, 1, "refresh_context 计数 +1");

    // ---- required 补回后位置在「第一个 order 更大的」之前 ----
    {
        let harness = prompt_harness();
        harness
            .prompt
            .context(
                &harness.root,
                PromptContext::new("required", 0.0, "fresh").required(true),
            )
            .expect("register required");
        harness
            .prompt
            .context(&harness.root, PromptContext::new("later", 10.0, "last"))
            .expect("register later");
        let accepted = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(
            accepted
                .contexts
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["required", "later"]
        );

        // 已接受列表里有 waterfall 加的 expert + later（required 被拿掉）⇒ required 插在 later 之前。
        let mut with_expert = accepted.clone();
        with_expert.contexts = vec![
            AssembledContext {
                name: "expert".to_string(),
                text: "extra".to_string(),
                interpolate: true,
            },
            accepted.contexts[1].clone(),
        ];
        let refreshed = harness
            .prompt
            .refresh_context(&with_expert, &AssembleContext::new());
        assert_eq!(
            refreshed
                .contexts
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["expert", "required", "later"],
            "required 插在第一个 order 更大的（later）之前"
        );

        // 已接受列表空 ⇒ required 补回。
        let mut empty = accepted.clone();
        empty.contexts.clear();
        let refreshed = harness
            .prompt
            .refresh_context(&empty, &AssembleContext::new());
        assert_eq!(
            refreshed
                .contexts
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["required"]
        );
    }

    // ---- 当前抑制：丢掉可选 context 且不求值它的 provider；waterfall 加的也丢 ----
    {
        let harness = prompt_harness();
        harness
            .prompt
            .context(
                &harness.root,
                PromptContext::new(
                    "required",
                    0.0,
                    SectionText::Dynamic(Rc::new(|_context: &AssembleContext| {
                        "current".to_string()
                    })),
                )
                .required(true),
            )
            .expect("register required");
        let suppressed = Rc::new(Cell::new(false));
        let flag = Rc::clone(&suppressed);
        harness
            .prompt
            .context(
                &harness.root,
                PromptContext::new(
                    "optional",
                    10.0,
                    SectionText::Dynamic(Rc::new(move |_context: &AssembleContext| {
                        assert!(
                            !flag.get(),
                            "a suppressed optional provider must not be evaluated"
                        );
                        "optional".to_string()
                    })),
                ),
            )
            .expect("register optional");
        let mut accepted = harness.assemble(&AssembleContext::new()).expect("assemble");
        accepted.contexts.push(AssembledContext {
            name: "expert".to_string(),
            text: "accepted optional".to_string(),
            interpolate: true,
        });
        let restore = harness
            .prompt
            .suppress_runtime_context(&harness.root)
            .expect("suppress runtime context");
        suppressed.set(true);
        let refreshed = harness
            .prompt
            .refresh_context(&accepted, &AssembleContext::new());
        assert_eq!(
            refreshed.contexts,
            vec![AssembledContext {
                name: "required".to_string(),
                text: "current".to_string(),
                interpolate: true,
            }],
            "抑制只留 required；可选与 waterfall 加的都丢"
        );
        drop(restore);
        suppressed.set(false);
    }
}

/// P104-B17：`assemble` 的收集与合并（global → scope 链、同名遮蔽、变量遮蔽、tool providers 合并、
/// 结果快照）；兄弟作用域互不干扰；只求值被选中的 provider。
#[test]
fn p104_b17_assemble_collection() {
    let harness = prompt_harness();
    let scope_a = mint_scope(&harness.root, None);
    let scope_b = mint_scope(&harness.root, None);
    let key_a = scope_of(scope_a.ctx()).expect("scope key a");
    let key_b = scope_of(scope_b.ctx()).expect("scope key b");

    // ---- 同名段：全局 vs 两个兄弟作用域（只求值被选中的 provider）----
    let global_calls = Rc::new(Cell::new(0usize));
    let a_calls = Rc::new(Cell::new(0usize));
    let b_calls = Rc::new(Cell::new(0usize));
    harness
        .prompt
        .section(
            &harness.root,
            counting_section(
                "shared",
                10.0,
                Rc::clone(&global_calls),
                "Global instructions.",
            ),
        )
        .expect("register global shared section");
    harness
        .prompt
        .section(
            scope_a.ctx(),
            counting_section(
                "shared",
                10.0,
                Rc::clone(&a_calls),
                "Scoped A instructions.",
            ),
        )
        .expect("register scoped A section");
    harness
        .prompt
        .section(
            scope_b.ctx(),
            counting_section(
                "shared",
                10.0,
                Rc::clone(&b_calls),
                "Scoped B instructions.",
            ),
        )
        .expect("register scoped B section");

    let assembled_a = harness
        .assemble(&AssembleContext::new().with_scope(key_a.clone()))
        .expect("assemble scope a");
    let shared_a: Vec<_> = assembled_a
        .sections
        .iter()
        .filter(|section| section.name == "shared")
        .collect();
    assert_eq!(shared_a.len(), 1, "同名只留一条（近作用域赢）");
    assert_eq!(shared_a[0].text, "Scoped A instructions.");
    assert_eq!(global_calls.get(), 0, "未选中的全局 provider 零调用");
    assert_eq!(b_calls.get(), 0, "兄弟作用域 provider 零调用");

    let assembled_b = harness
        .assemble(&AssembleContext::new().with_scope(key_b.clone()))
        .expect("assemble scope b");
    let shared_b: Vec<_> = assembled_b
        .sections
        .iter()
        .filter(|section| section.name == "shared")
        .collect();
    assert_eq!(shared_b.len(), 1);
    assert_eq!(shared_b[0].text, "Scoped B instructions.");
    assert_eq!(a_calls.get(), 1, "A 的 provider 只在它自己的装配里跑");
    assert_eq!(global_calls.get(), 0);

    let assembled_global = harness
        .assemble(&AssembleContext::new())
        .expect("assemble global");
    let shared_global: Vec<_> = assembled_global
        .sections
        .iter()
        .filter(|section| section.name == "shared")
        .collect();
    assert_eq!(shared_global.len(), 1);
    assert_eq!(shared_global[0].text, "Global instructions.");
    assert_eq!(global_calls.get(), 1);

    // ---- 变量遮蔽：作用域值赢一份、全局装配仍用全局值（同名键位不动）----
    harness
        .prompt
        .variable(
            &harness.root,
            "mode",
            Rc::new(|_context: &AssembleContext| Some("global".to_string())),
        )
        .expect("register global variable");
    harness
        .prompt
        .variable(
            scope_a.ctx(),
            "mode",
            Rc::new(|_context: &AssembleContext| Some("scoped".to_string())),
        )
        .expect("register scoped variable");
    harness
        .prompt
        .variable(
            &harness.root,
            "first",
            Rc::new(|_context: &AssembleContext| Some("one".to_string())),
        )
        .expect("register first variable");

    let scoped = harness
        .assemble(&AssembleContext::new().with_scope(key_a.clone()))
        .expect("assemble scope a (variables)");
    assert_eq!(
        scoped.variables.get("mode").cloned().flatten().as_deref(),
        Some("scoped")
    );
    assert_eq!(
        scoped.variables.names().collect::<Vec<_>>(),
        vec!["mode", "first"],
        "键位按首次注册序（全局的 mode 在前）"
    );
    let global = harness
        .assemble(&AssembleContext::new())
        .expect("assemble global (variables)");
    assert_eq!(
        global.variables.get("mode").cloned().flatten().as_deref(),
        Some("global"),
        "全局装配仍用全局值"
    );

    // ---- tool providers 合并：全局 + 作用域都贡献 ----
    harness
        .prompt
        .tools(
            &harness.root,
            Rc::new(|_context: &AssembleContext| ToolProviderResult {
                schemas: vec![tool_schema("global_tool", "global tool")],
                known_names: None,
            }),
        )
        .expect("register global tools provider");
    harness
        .prompt
        .tools(
            scope_a.ctx(),
            Rc::new(|_context: &AssembleContext| ToolProviderResult {
                schemas: vec![tool_schema("scoped_tool", "scoped tool")],
                known_names: None,
            }),
        )
        .expect("register scoped tools provider");
    let scoped_tools = harness
        .assemble(&AssembleContext::new().with_scope(key_a.clone()))
        .expect("assemble scope a (tools)");
    assert_eq!(
        scoped_tools
            .tools
            .iter()
            .map(|schema| schema.name.as_str())
            .collect::<Vec<_>>(),
        vec!["global_tool", "scoped_tool"],
        "全局在前、作用域在后（无配置顺序 ⇒ 码元名序）"
    );
    let global_tools = harness
        .assemble(&AssembleContext::new())
        .expect("assemble global (tools)");
    assert_eq!(
        global_tools
            .tools
            .iter()
            .map(|schema| schema.name.as_str())
            .collect::<Vec<_>>(),
        vec!["global_tool"]
    );

    // ---- 装配结果是快照：改响应的深结构不影响下一次 ----
    let mut first = harness
        .assemble(&AssembleContext::new().with_scope(key_a.clone()))
        .expect("assemble scope a (snapshot)");
    for section in &mut first.sections {
        section.name = "mutated".to_string();
        section.text = "mutated".to_string();
    }
    first.contexts.push(AssembledContext {
        name: "mutated".to_string(),
        text: "mutated".to_string(),
        interpolate: true,
    });
    first.tools[0].description = Some("mutated".to_string());
    let second = harness
        .assemble(&AssembleContext::new().with_scope(key_a.clone()))
        .expect("assemble scope a again");
    assert_eq!(
        second
            .sections
            .iter()
            .filter(|section| section.name == "shared")
            .map(|section| section.text.as_str())
            .collect::<Vec<_>>(),
        vec!["Scoped A instructions."],
        "改响应的段不影响下一次装配"
    );
    assert!(
        second.contexts.is_empty(),
        "改响应的 contexts 不影响下一次装配"
    );
    assert_eq!(
        second.tools[0].description.as_deref(),
        Some("global tool"),
        "改响应的 tools 深结构不影响下一次装配"
    );
    assert_eq!(second.tools.len(), 2, "tools 快照：全局 + 作用域各一条");
}
