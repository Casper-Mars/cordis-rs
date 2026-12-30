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

use cordis_core::Context;
use dsh_core::error::ErrorCode;
use dsh_core::scope::scope_of;
use dsh_core::system_prompt::admission::section_retired_notice;
use dsh_core::system_prompt::context::AssembleContext;
use dsh_core::system_prompt::fault::PromptFault;
use dsh_core::system_prompt::render::render_prompt;
use dsh_core::system_prompt::service::{SystemPrompt, SystemPromptConfig};
use dsh_core::system_prompt::values::{
    AssembledContext, PromptContext, PromptSection, RenderedSection, SectionText,
    ToolProviderResult,
};
use dsh_core::values::{ContentBlock, Message};
use support::prompt::{
    counting_section, mint_scope, prompt_harness, tool_schema, FnAssembleListener,
};
use support::runtime::{block_on, setup_store_in};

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
    // 两个名字刻意让「provider 合并序」（全局 zulu 在前）与「码元名序」（alpha 在前）相反：
    // 无配置顺序时排出来的是名字序，不是合并序。
    harness
        .prompt
        .tools(
            &harness.root,
            Rc::new(|_context: &AssembleContext| ToolProviderResult {
                schemas: vec![tool_schema("zulu_global", "global tool")],
                known_names: None,
            }),
        )
        .expect("register global tools provider");
    harness
        .prompt
        .tools(
            scope_a.ctx(),
            Rc::new(|_context: &AssembleContext| ToolProviderResult {
                schemas: vec![tool_schema("alpha_scoped", "scoped tool")],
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
        vec!["alpha_scoped", "zulu_global"],
        "无配置顺序 ⇒ 码元名序（不是 provider 合并序 zulu_global → alpha_scoped）"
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
        vec!["zulu_global"]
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
        second
            .tools
            .iter()
            .find(|schema| schema.name == "zulu_global")
            .expect("the global tool is still in the assembly")
            .description
            .as_deref(),
        Some("global tool"),
        "改响应的 tools 深结构不影响下一次装配"
    );
    assert_eq!(second.tools.len(), 2, "tools 快照：全局 + 作用域各一条");
}

// ---- 保留表 / 退役链（`assemble` 第 1–3 步；账本 P104-B17 的判法点名这三步）----

/// 一条消息的文本块文本（按块序）。
fn contents(message: &Message) -> Vec<String> {
    message
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::Text(text) => text.text.clone(),
            other => panic!("unexpected block: {other:?}"),
        })
        .collect()
}

/// P104-B17（`assemble` 第 1–3 步的**保留表 / 退役链**服务面覆盖）：
/// 提交过的段被 dispose ⇒ `rendered` 出现 `RenderedSection::Retired { notice }` 且通知逐字（默认文案 /
/// 注册时的自定义 `retirement` 优先），该名字随后从保留表消失（再装配不再退役）；
/// 只进过保留表、**从未提交过**的名字 ⇒ 不合成 retire、不写任何通知；
/// 保留表的三处清理：`forget_session`、`SESSIONS` 里已没有的会话（被删后不再退役）、插件卸载整表清空。
#[test]
fn p104_b17_assemble_retirement() {
    // ---- ① 提交过一段后 dispose ⇒ Retired{notice} 逐字；名字从保留表消失（再装配不再退役）----
    {
        let harness = prompt_harness();
        let (session, _entered) = harness.open_session("retire-default");
        let dispose = harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("retire:me", 30.0, "Custom instructions."),
            )
            .expect("register retire:me");
        let assemble = || {
            harness
                .assemble(&AssembleContext::new().with_session(session.clone()))
                .expect("assemble with session")
        };

        // 先提交（名字进已提交状态，也进保留表）。
        let first = assemble();
        let updates = harness.commit(&first);
        assert_eq!(updates.len(), 1, "首次提交一条");
        assert!(
            contents(&updates[0].message).contains(&"Custom instructions.".to_string()),
            "段文本进了日志"
        );
        assert_eq!(harness.prompt.diagnostics().session_tables, 1);

        // dispose ⇒ 下一次装配合成退役段。
        block_on(dispose.dispose());
        let retired = assemble();
        let retired_section = retired
            .rendered
            .iter()
            .find(|section| section.name() == "retire:me")
            .expect("the disposed name is still rendered as retired");
        assert_eq!(
            retired_section,
            &RenderedSection::Retired {
                name: "retire:me".to_string(),
                order: 30.0,
                notice: section_retired_notice("retire:me"),
                complete: false,
            },
            "退役通知逐字（默认文案 The earlier instructions from <name> no longer apply.）"
        );
        assert_eq!(
            section_retired_notice("retire:me"),
            "The earlier instructions from retire:me no longer apply."
        );
        let assembled = retired
            .sections
            .iter()
            .find(|section| section.name == "retire:me")
            .expect("the retired name keeps an assembled section");
        assert!(assembled.retire, "装配面标记 retire = true");
        assert!(!assembled.interpolate, "退役段不插值");
        assert_eq!(assembled.text, section_retired_notice("retire:me"));
        // render_prompt 过滤 retire 的段：退役通知与旧指令都不出现在提示词里。
        let rendered_prompt = render_prompt(&retired).expect("render");
        assert!(!rendered_prompt.contains("retire:me"), "{rendered_prompt}");
        assert!(!rendered_prompt.contains("Custom instructions."));

        // 名字已从保留表删掉：再装配不再合成退役段（已提交状态里名字仍在，但保留表没它了）。
        let again = assemble();
        assert!(
            again
                .rendered
                .iter()
                .all(|section| section.name() != "retire:me"),
            "retirement is synthesized once: the name left the retained table"
        );
        assert!(again
            .sections
            .iter()
            .all(|section| section.name != "retire:me"));
    }

    // ---- ③ 注册时给自定义 retirement ⇒ 优先于默认文案 ----
    {
        let harness = prompt_harness();
        let (session, _entered) = harness.open_session("retire-custom");
        let dispose = harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("retire:custom", 30.0, "Custom instructions.")
                    .retirement("Custom retirement notice."),
            )
            .expect("register retire:custom");
        let assemble = || {
            harness
                .assemble(&AssembleContext::new().with_session(session.clone()))
                .expect("assemble with session")
        };
        harness.commit(&assemble());
        block_on(dispose.dispose());
        let retired = assemble();
        let retired_section = retired
            .rendered
            .iter()
            .find(|section| section.name() == "retire:custom")
            .expect("the disposed name is still rendered as retired");
        assert_eq!(
            retired_section,
            &RenderedSection::Retired {
                name: "retire:custom".to_string(),
                order: 30.0,
                notice: "Custom retirement notice.".to_string(),
                complete: false,
            },
            "自定义 retirement 优先于默认文案"
        );
        assert_ne!(
            "Custom retirement notice.",
            section_retired_notice("retire:custom")
        );
    }

    // ---- ② 只在保留表里、从未提交过的名字 ⇒ 不合成 retire、不写通知、只删表条目 ----
    {
        let harness = prompt_harness();
        let (session, _entered) = harness.open_session("retire-uncommitted");
        let dispose = harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("never:committed", 40.0, "Never admitted."),
            )
            .expect("register never:committed");
        let assemble = || {
            harness
                .assemble(&AssembleContext::new().with_session(session.clone()))
                .expect("assemble with session")
        };
        // 装配过一次（进保留表），但**不提交**。
        let first = assemble();
        assert!(first
            .rendered
            .iter()
            .any(|section| section.name() == "never:committed"));
        block_on(dispose.dispose());
        let after = assemble();
        assert!(
            after
                .rendered
                .iter()
                .all(|section| section.name() != "never:committed"),
            "a never-committed name must not synthesize a retirement"
        );
        assert!(after
            .sections
            .iter()
            .all(|section| section.name != "never:committed"));
        let rendered_prompt = render_prompt(&after).expect("render");
        assert!(!rendered_prompt.contains("Never admitted."));
        assert!(!rendered_prompt.contains("never:committed"));
        // 再装配一次仍然没有退役（表条目在那一次已删掉）。
        let again = assemble();
        assert!(again
            .rendered
            .iter()
            .all(|section| section.name() != "never:committed"));
    }

    // ---- ④a forget_session ⇒ 保留表清掉这个会话 ----
    {
        let harness = prompt_harness();
        let (session, _entered) = harness.open_session("forget-session");
        let _ = harness
            .assemble(&AssembleContext::new().with_session(session.clone()))
            .expect("assemble with session");
        assert_eq!(harness.prompt.diagnostics().session_tables, 1);
        harness.prompt.forget_session(session.id());
        assert_eq!(
            harness.prompt.diagnostics().session_tables,
            0,
            "forget_session clears that session's retained table"
        );
    }

    // ---- ④b 会话被删（SESSIONS 里查不到）⇒ 装配先清掉它的保留表，且不再退役 ----
    {
        let harness = prompt_harness();
        let (session, entered) = harness.open_session("retire-after-detach");
        let dispose = harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("retire:me", 30.0, "Custom instructions."),
            )
            .expect("register retire:me");
        let assemble = || {
            harness
                .assemble(&AssembleContext::new().with_session(session.clone()))
                .expect("assemble with session")
        };
        harness.commit(&assemble());
        block_on(dispose.dispose());
        // 会话从 `ctx.sessions` 摘掉（已 detach / 删除）。
        entered.detach();
        assert!(
            harness.store.sessions.get(session.id()).is_none(),
            "the detached session is gone from ctx.sessions"
        );
        let after = assemble();
        assert!(
            after
                .rendered
                .iter()
                .all(|section| section.name() != "retire:me"),
            "a session missing from ctx.sessions must not get retirements"
        );
    }

    // ---- ④c 插件卸载 ⇒ 保留表整表清空 ----
    {
        let harness = prompt_harness();
        let (session, _entered) = harness.open_session("unload-clears");
        let _ = harness
            .assemble(&AssembleContext::new().with_session(session.clone()))
            .expect("assemble with session");
        assert_eq!(harness.prompt.diagnostics().session_tables, 1);
        block_on(harness.prompt_fiber.dispose());
        assert_eq!(
            harness.prompt.diagnostics().session_tables,
            0,
            "unloading the system-prompt plugin clears the retained table"
        );
    }
}

/// P104-B17（方案 §6.10 未记的失败路径）：服务**不经插件**构造（没挂 `systemSections` 投影句柄）时，
/// 无会话装配照常；带会话装配回 `PromptFault::Session(DshError{ session.data_unavailable })` 且不计入
/// `assemblies`。
#[test]
fn p104_b17_assemble_requires_projection_for_session() {
    let store = setup_store_in(&Context::root());
    let root = store.root.clone();
    let prompt = SystemPrompt::new_with_config(&root, SystemPromptConfig::default())
        .expect("construct the service directly (no plugin, no projection handle)");

    // 无会话装配不受影响：只有三个内建段、rendered 空、session None。
    let assembly = prompt
        .assemble(&AssembleContext::new())
        .expect("assemble without a session");
    assert_eq!(
        assembly
            .sections
            .iter()
            .map(|section| section.name.as_str())
            .collect::<Vec<_>>(),
        vec![
            "harness:identity",
            "deployment:persona-prefix",
            "deployment:persona-suffix"
        ]
    );
    assert!(assembly.session.is_none() && assembly.rendered.is_empty());

    // 带会话装配 ⇒ 没挂投影句柄 ⇒ PromptFault::Session(session.data_unavailable)。
    let (session, _entered) = store.open_session("no-projection");
    let err = prompt
        .assemble(&AssembleContext::new().with_session(session))
        .expect_err("assembling with a session needs the systemSections projection handle");
    match &err {
        PromptFault::Session(inner) => {
            assert_eq!(inner.code(), ErrorCode::DataUnavailable);
            assert!(inner.message().contains("systemSections"), "{inner}");
        }
        other => panic!("expected PromptFault::Session, got {other:?}"),
    }
    assert_eq!(
        prompt.diagnostics().assemblies,
        1,
        "只有前面那次无会话装配计数；失败的那次不计入 assemblies"
    );
    assert_eq!(prompt.diagnostics().session_tables, 0);
}
