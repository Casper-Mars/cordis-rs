//! P1-04 / T4 的工具序与工具桥账本用例（方案 §4.4 ②③ / §6.6；附录 A P104-B10 / B11 / B12 / B29）。
//!
//! 四个用例名逐字是账本的用例列：`p104_b10_tool_provider_collection` / `p104_b11_tool_order_validation` /
//! `p104_b12_order_tools` / `p104_b29_guidance_sections`。
//!
//! 判据（B10）：多 provider 合并；`known_names` 缺省 = `schemas` 名字；provider 返回
//! `<unlisted-tools>` 的 tool ⇒ `ReservedToolName`（消息逐字）；装配期 provider 列表做快照。
//! 判据（B11）：`null` 与缺省 ⇒ `None`；空数组 ⇒ 缺 rest；重复名 ⇒ 重复文案；非法初始值 ⇒ 插件加载失败。
//! 判据（B12）：单个 / 多个未知名各一条整串；`known` 有、`schemas` 无 ⇒ 不报错且不出现；无配置字典序；
//! rest 处未列名按字典序；同名工具保持收集序。
//! 判据（B29）：段名缺省 `tool:<name>` / 显式 `guidance.section`；`order` 查段名表（未知 ⇒
//! `UnknownSectionOrder`）；`interpolate: false`；同名两个工具 ⇒ 按 `get_all` 顺序取最后一个的文本；
//! 一个都不可见 ⇒ 不写；显式同名 `section()` 存在 ⇒ 显式赢；工具 dispose 后已提交的段收到 retirement。

mod support;

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use cordis_core::Context;
use dsh_core::session_projection::SessionProjectionPlugin;
use dsh_core::system_prompt::context::AssembleContext;
use dsh_core::system_prompt::fault::{
    reserved_tool_name_message, tool_order_duplicate_message, tool_order_missing_rest_message,
    tool_order_unknown_message, unknown_section_order_message, PromptFault,
};
use dsh_core::system_prompt::order::PromptSectionOrder;
use dsh_core::system_prompt::render::render_prompt;
use dsh_core::system_prompt::service::{SystemPromptPlugin, HARNESS_IDENTITY_TEXT, SYSTEM_PROMPT};
use dsh_core::system_prompt::tool_order::{order_tools, validate_tool_order, TOOL_ORDER_REST};
use dsh_core::system_prompt::values::ToolProviderResult;
use dsh_core::values::{ContentBlock, Message, ToolSchema};
use serde_json::{json, Value};
use support::prompt::{
    guided_tool, mint_scope, prompt_harness, prompt_harness_with_tools, section, tool_guidance,
    tool_schema,
};
use support::runtime::{block_on, setup_store_in};

/// 工具名序列（顺序敏感）。
fn schema_names(schemas: &[ToolSchema]) -> Vec<String> {
    schemas.iter().map(|schema| schema.name.clone()).collect()
}

/// 能力名集合（`ToolRestriction` 的输入夹具）。
fn known(names: &[&str]) -> HashSet<String> {
    names.iter().map(|name| name.to_string()).collect()
}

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

/// P104-B10：tool provider 收集 + `knownNames` 缺省 + 保留名拒绝 + 装配期快照。
#[test]
fn p104_b10_tool_provider_collection() {
    // ---- 多 provider 合并；known_names 缺省 = schemas 名字 ----
    {
        let harness = prompt_harness();
        harness
            .prompt
            .tools(
                &harness.root,
                Rc::new(|_context: &AssembleContext| ToolProviderResult {
                    schemas: vec![
                        tool_schema("alpha", "alpha tool"),
                        tool_schema("beta", "beta tool"),
                    ],
                    known_names: None,
                }),
            )
            .expect("provider one");
        harness
            .prompt
            .tools(
                &harness.root,
                Rc::new(|_context: &AssembleContext| ToolProviderResult {
                    schemas: vec![tool_schema("gamma", "gamma tool")],
                    known_names: None,
                }),
            )
            .expect("provider two");
        harness
            .prompt
            .tools(
                &harness.root,
                Rc::new(|_context: &AssembleContext| ToolProviderResult {
                    schemas: Vec::new(),
                    known_names: Some(vec!["delta".to_string()]),
                }),
            )
            .expect("provider three");

        let assembly = harness
            .prompt
            .assemble(&AssembleContext::new())
            .expect("assemble");
        assert_eq!(
            schema_names(&assembly.tools),
            vec!["alpha", "beta", "gamma"],
            "多 provider 合并 + 无配置字典序"
        );

        // known_names 缺省（provider 一 / 二）：列 schemas 里的名字不报错。
        harness
            .prompt
            .update_config(&json!({"toolOrder": ["alpha", TOOL_ORDER_REST]}))
            .expect("update toolOrder");
        let ordered = harness
            .prompt
            .assemble(&AssembleContext::new())
            .expect("assemble");
        assert_eq!(schema_names(&ordered.tools), vec!["alpha", "beta", "gamma"]);

        // 显式 known_names 给了但 schemas 里没有（delta）⇒ 不报错且不出现。
        harness
            .prompt
            .update_config(&json!({"toolOrder": ["delta", "gamma", TOOL_ORDER_REST]}))
            .expect("update toolOrder");
        let ordered = harness
            .prompt
            .assemble(&AssembleContext::new())
            .expect("assemble");
        assert_eq!(schema_names(&ordered.tools), vec!["gamma", "alpha", "beta"]);

        // 拼错 ⇒ ToolOrderUnknown，消息带 known tools 清单（三个 provider 的 known 并集）。
        harness
            .prompt
            .update_config(&json!({"toolOrder": ["ghost", TOOL_ORDER_REST]}))
            .expect("update toolOrder");
        let err = harness
            .assemble(&AssembleContext::new())
            .expect_err("unknown tool name");
        match &err {
            PromptFault::ToolOrderUnknown { names, known } => {
                assert_eq!(names, &vec!["ghost".to_string()]);
                let mut sorted = known.clone();
                sorted.sort();
                assert_eq!(sorted, vec!["alpha", "beta", "delta", "gamma"]);
            }
            other => panic!("unexpected fault: {other:?}"),
        }
    }

    // ---- provider 返回 <unlisted-tools> 的 tool ⇒ ReservedToolName（消息逐字）----
    {
        let harness = prompt_harness();
        harness
            .prompt
            .tools(
                &harness.root,
                Rc::new(|_context: &AssembleContext| ToolProviderResult {
                    schemas: vec![tool_schema(TOOL_ORDER_REST, "reserved tool")],
                    known_names: None,
                }),
            )
            .expect("reserved provider");
        let err = harness
            .assemble(&AssembleContext::new())
            .expect_err("reserved tool name");
        assert_eq!(
            err,
            PromptFault::ReservedToolName {
                name: TOOL_ORDER_REST.to_string()
            }
        );
        assert_eq!(err.to_string(), reserved_tool_name_message(TOOL_ORDER_REST));
        assert_eq!(
            err.to_string(),
            "tool provider returned reserved tool name \"<unlisted-tools>\" (reserved for toolOrder's rest entry)"
        );
    }

    // ---- 装配期 provider 列表做快照：provider 在装配中注册的 provider 本次不参与 ----
    {
        let harness = prompt_harness();
        let prompt = Rc::clone(&harness.prompt);
        let root = harness.root.clone();
        let fired = Rc::new(Cell::new(false));
        let fired_inner = Rc::clone(&fired);
        harness
            .prompt
            .tools(
                &harness.root,
                Rc::new(move |_context: &AssembleContext| {
                    if !fired_inner.replace(true) {
                        let _ = prompt.tools(
                            &root,
                            Rc::new(|_context: &AssembleContext| ToolProviderResult {
                                schemas: vec![tool_schema("late", "late tool")],
                                known_names: None,
                            }),
                        );
                    }
                    ToolProviderResult {
                        schemas: vec![tool_schema("early", "early tool")],
                        known_names: None,
                    }
                }),
            )
            .expect("snapshot provider");

        let first = harness
            .prompt
            .assemble(&AssembleContext::new())
            .expect("assemble");
        assert_eq!(
            schema_names(&first.tools),
            vec!["early"],
            "装配前快照：装配中注册的 provider 本次不参与"
        );
        assert!(fired.get());
        let second = harness
            .prompt
            .assemble(&AssembleContext::new())
            .expect("assemble");
        assert_eq!(
            schema_names(&second.tools),
            vec!["early", "late"],
            "下一次装配才看到新 provider"
        );
    }
}

/// P104-B11：`toolOrder` 形状校验——重复名 / 缺 rest / `null` 视作未配置 / 非法初始值 ⇒ 插件加载失败。
#[test]
fn p104_b11_tool_order_validation() {
    assert_eq!(
        validate_tool_order(None),
        Ok::<Option<Vec<String>>, PromptFault>(None),
        "null 与缺省都是无配置顺序"
    );
    let valid = vec!["bash".to_string(), TOOL_ORDER_REST.to_string()];
    assert_eq!(
        validate_tool_order(Some(&valid)),
        Ok(Some(valid.clone())),
        "合法形状原样回传（不去重、不排序）"
    );

    let missing = validate_tool_order(Some(&[])).expect_err("empty order lacks the rest entry");
    assert_eq!(
        missing,
        PromptFault::ToolOrderMissingRest {
            rest: TOOL_ORDER_REST.to_string()
        }
    );
    assert_eq!(
        missing.to_string(),
        tool_order_missing_rest_message(TOOL_ORDER_REST)
    );
    assert_eq!(
        missing.to_string(),
        "toolOrder must contain the \"<unlisted-tools>\" rest entry (where unlisted tools are inserted)"
    );

    let duplicate = validate_tool_order(Some(&[
        "bash".to_string(),
        "bash".to_string(),
        TOOL_ORDER_REST.to_string(),
    ]))
    .expect_err("duplicate name");
    assert_eq!(
        duplicate,
        PromptFault::ToolOrderDuplicate {
            name: "bash".to_string()
        }
    );
    assert_eq!(duplicate.to_string(), tool_order_duplicate_message("bash"));
    assert_eq!(
        duplicate.to_string(),
        "toolOrder lists \"bash\" more than once"
    );

    // 非法初始值 ⇒ 插件加载失败（plugin.invalid，消息带 PromptFault 文案），服务不 provide。
    {
        let store = setup_store_in(&Context::root());
        let root = store.root.clone();
        let projection_fiber = root
            .plugin(SessionProjectionPlugin, Value::Null)
            .expect("load session-projection plugin");
        block_on(projection_fiber.await_settled()).expect("session-projection plugin active");
        let fiber = root
            .plugin(
                SystemPromptPlugin,
                json!({"toolOrder": ["bash", "bash", TOOL_ORDER_REST]}),
            )
            .expect("the fiber spawns");
        let err = block_on(fiber.await_settled()).expect_err("invalid initial toolOrder fails");
        assert_eq!(err.code, cordis_core::ErrorCode::PluginInvalid);
        assert!(
            err.message.contains("system-prompt: invalid config")
                && err.message.contains("more than once"),
            "message carries the PromptFault text: {}",
            err.message
        );
        assert!(
            root.get(&SYSTEM_PROMPT).is_none(),
            "a failed plugin provides no systemPrompt service"
        );
    }
}

/// P104-B12：`order_tools`——未知名报错、已知但被限制正常缺位、无配置字典序、rest 插入、同名稳定。
#[test]
fn p104_b12_order_tools() {
    let bash = tool_schema("bash", "bash tool");
    let rest = TOOL_ORDER_REST.to_string();

    // 单个未知名 ⇒ known 空 ⇒ (none)
    let order = vec!["ghost".to_string(), rest.clone()];
    let err = order_tools(vec![bash.clone()], Some(&order), &known(&[])).expect_err("unknown");
    assert_eq!(
        err,
        PromptFault::ToolOrderUnknown {
            names: vec!["ghost".to_string()],
            known: Vec::new(),
        }
    );
    assert_eq!(
        err.to_string(),
        tool_order_unknown_message(&["ghost".to_string()], &[])
    );
    assert_eq!(
        err.to_string(),
        "toolOrder lists unregistered tool \"ghost\"; known tools: (none)"
    );

    // 多个未知名 ⇒ 列全部未知名 + 排序后的 known
    let order = vec!["ghost".to_string(), "wraith".to_string(), rest.clone()];
    let err = order_tools(
        vec![
            tool_schema("bash", "bash tool"),
            tool_schema("todo_write", "todo tool"),
        ],
        Some(&order),
        &known(&["todo_write", "bash"]),
    )
    .expect_err("unknown tools");
    assert_eq!(
        err.to_string(),
        "toolOrder lists unregistered tools \"ghost\", \"wraith\"; known tools: bash, todo_write"
    );

    // known 有、schemas 无（被 restrict 掉 / 没声明）⇒ 不报错且不出现
    let order = vec!["hidden".to_string(), rest.clone()];
    let ordered = order_tools(
        vec![bash.clone()],
        Some(&order),
        &known(&["bash", "hidden"]),
    )
    .expect("known but not declared is fine");
    assert_eq!(schema_names(&ordered), vec!["bash"]);

    // 无配置 ⇒ 按名字稳定排序（字典序）
    let ordered = order_tools(
        vec![
            tool_schema("gamma", "g"),
            tool_schema("alpha", "a"),
            tool_schema("beta", "b"),
        ],
        None,
        &known(&[]),
    )
    .expect("no configured order");
    assert_eq!(schema_names(&ordered), vec!["alpha", "beta", "gamma"]);

    // rest 处插入未列名的（按名字排序）
    let order = vec!["gamma".to_string(), rest.clone()];
    let ordered = order_tools(
        vec![
            tool_schema("gamma", "g"),
            tool_schema("beta", "b"),
            tool_schema("alpha", "a"),
        ],
        Some(&order),
        &known(&["alpha", "beta", "gamma"]),
    )
    .expect("configured order");
    assert_eq!(schema_names(&ordered), vec!["gamma", "alpha", "beta"]);

    // 同名工具保持收集顺序（无配置 / 有配置都一样）
    let first = tool_schema("dup", "first");
    let second = tool_schema("dup", "second");
    let other = tool_schema("other", "o");
    let ordered = order_tools(
        vec![first.clone(), other.clone(), second.clone()],
        None,
        &known(&["dup", "other"]),
    )
    .expect("stable sort");
    assert_eq!(
        ordered
            .iter()
            .filter(|schema| schema.name == "dup")
            .map(|schema| schema.description.clone().unwrap_or_default())
            .collect::<Vec<_>>(),
        vec!["first", "second"],
        "无配置也保持收集顺序"
    );
    let order = vec!["dup".to_string(), "other".to_string(), rest];
    let ordered = order_tools(
        vec![second, other, first],
        Some(&order),
        &known(&["dup", "other"]),
    )
    .expect("configured duplicate names");
    assert_eq!(
        ordered
            .iter()
            .map(|schema| schema.name.as_str())
            .collect::<Vec<_>>(),
        vec!["dup", "dup", "other"]
    );
    assert_eq!(ordered[0].description.as_deref(), Some("second"));
    assert_eq!(ordered[1].description.as_deref(), Some("first"));

    // provider 返回保留名 ⇒ ReservedToolName（有没有配置序都查）
    let err = order_tools(vec![tool_schema(TOOL_ORDER_REST, "bad")], None, &known(&[]))
        .expect_err("reserved tool name");
    assert_eq!(
        err,
        PromptFault::ReservedToolName {
            name: TOOL_ORDER_REST.to_string()
        }
    );
}

/// P104-B29：工具 `guidance` 的段落派生（段名 / order 查表 / 不插值 / 同名取最后一个 / 不可见不写 /
/// 显式赢 / 工具 dispose 后已提交的段收到 retirement）。
#[test]
fn p104_b29_guidance_sections() {
    // ---- 段名缺省（tool:<name>）与显式（guidance.section）各一条；order 查表；interpolate: false ----
    {
        let harness = prompt_harness_with_tools();
        harness
            .tools
            .register(
                &harness.prompt.root,
                Rc::new(guided_tool(
                    "bash",
                    tool_guidance(None, "TOOL_BASH", "Use {{model}} wisely.", None),
                )),
            )
            .expect("register bash");
        harness
            .tools
            .register(
                &harness.prompt.root,
                Rc::new(guided_tool(
                    "read",
                    tool_guidance(Some("tool:files"), "TOOL_READ", "Read files.", None),
                )),
            )
            .expect("register read");
        // 注册 model 变量：`{{model}}` 仍在（interpolate: false）。
        harness
            .prompt
            .prompt
            .variable(
                &harness.prompt.root,
                "model",
                Rc::new(|_context: &AssembleContext| Some("deepseek".to_string())),
            )
            .expect("register model variable");

        let assembly = harness
            .prompt
            .assemble(&AssembleContext::new())
            .expect("assemble");
        let bash = assembly
            .sections
            .iter()
            .find(|section| section.name == "tool:bash")
            .expect("default section name is tool:<name>");
        assert_eq!(bash.order, PromptSectionOrder::ToolBash.order());
        assert_eq!(bash.text, "Use {{model}} wisely.");
        assert!(!bash.interpolate, "guidance 段不插值");
        assert!(!bash.complete);
        assert!(bash.replacement.is_none());

        let files = assembly
            .sections
            .iter()
            .find(|section| section.name == "tool:files")
            .expect("explicit guidance.section is used");
        assert_eq!(files.order, PromptSectionOrder::ToolRead.order());
        assert_eq!(files.text, "Read files.");
        assert!(!files.interpolate);

        assert_eq!(
            assembly
                .sections
                .iter()
                .map(|section| section.name.as_str())
                .collect::<Vec<_>>(),
            vec![
                "harness:identity",
                "deployment:persona-prefix",
                "tool:bash",
                "tool:files",
                "deployment:persona-suffix",
            ],
            "派生段按 order 表参与排序（TOOL_BASH 1000 < TOOL_READ 1100）"
        );
        assert!(
            render_prompt(&assembly)
                .expect("render")
                .contains("Use {{model}} wisely."),
            "interpolate: false ⇒ {{…}} 原样保留（变量已注册也不替换）"
        );
    }

    // ---- 未知 order 名 ⇒ UnknownSectionOrder ----
    {
        let harness = prompt_harness_with_tools();
        harness
            .tools
            .register(
                &harness.prompt.root,
                Rc::new(guided_tool(
                    "bad",
                    tool_guidance(None, "NOPE", "Bad order.", None),
                )),
            )
            .expect("register bad");
        let err = harness
            .prompt
            .assemble(&AssembleContext::new())
            .expect_err("unknown section order");
        assert_eq!(
            err,
            PromptFault::UnknownSectionOrder {
                tool: "bad".to_string(),
                name: "NOPE".to_string(),
            }
        );
        assert_eq!(
            err.to_string(),
            unknown_section_order_message("bad", "NOPE")
        );
        assert_eq!(
            err.to_string(),
            "guidance for tool \"bad\" names unknown prompt section order \"NOPE\""
        );
    }

    // ---- 两个工具共享段名 ⇒ 按 get_all 顺序取最后一个的文本与 order ----
    {
        let harness = prompt_harness_with_tools();
        harness
            .tools
            .register(
                &harness.prompt.root,
                Rc::new(guided_tool(
                    "first",
                    tool_guidance(Some("tool:shared"), "TOOL_BASH", "First text.", None),
                )),
            )
            .expect("register first");
        harness
            .tools
            .register(
                &harness.prompt.root,
                Rc::new(guided_tool(
                    "second",
                    tool_guidance(Some("tool:shared"), "TOOL_READ", "Second text.", None),
                )),
            )
            .expect("register second");
        assert_eq!(
            harness
                .tools
                .get_all(None)
                .expect("get_all")
                .iter()
                .map(|definition| definition.name.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "second"],
            "get_all 顺序 = 注册序（本处注册在前）"
        );
        let assembly = harness
            .prompt
            .assemble(&AssembleContext::new())
            .expect("assemble");
        let shared: Vec<_> = assembly
            .sections
            .iter()
            .filter(|section| section.name == "tool:shared")
            .collect();
        assert_eq!(shared.len(), 1, "共享段名只派生一条段");
        assert_eq!(shared[0].text, "Second text.", "取 get_all 顺序的最后一个");
        assert_eq!(
            shared[0].order,
            PromptSectionOrder::ToolRead.order(),
            "最后一个的整体说了算（order 也取它的）"
        );
    }

    // ---- 一个都不可见 ⇒ 不写 ----
    {
        let harness = prompt_harness_with_tools();
        let scope = mint_scope(&harness.prompt.root, None);
        harness
            .tools
            .register(
                scope.ctx(),
                Rc::new(guided_tool(
                    "scoped",
                    tool_guidance(None, "TOOL_BASH", "Scoped text.", None),
                )),
            )
            .expect("register scoped tool");
        let global = harness
            .prompt
            .assemble(&AssembleContext::new())
            .expect("assemble");
        assert!(
            global
                .sections
                .iter()
                .all(|section| section.name != "tool:scoped"),
            "该作用域的装配看不到这个工具 ⇒ 不派生段"
        );
        let scoped = harness
            .prompt
            .assemble(&AssembleContext::new().with_scope(scope.key().clone()))
            .expect("assemble scoped");
        assert!(
            scoped
                .sections
                .iter()
                .any(|section| section.name == "tool:scoped" && section.text == "Scoped text."),
            "看得见的装配里派生段在"
        );
    }

    // ---- 显式同名 section() 存在 ⇒ 显式赢，派生段不生效 ----
    {
        let harness = prompt_harness_with_tools();
        harness
            .tools
            .register(
                &harness.prompt.root,
                Rc::new(guided_tool(
                    "bash",
                    tool_guidance(None, "TOOL_BASH", "Derived text.", None),
                )),
            )
            .expect("register bash");
        harness
            .prompt
            .prompt
            .section(
                &harness.prompt.root,
                section("tool:bash", 999.0, "Explicit text."),
            )
            .expect("explicit section");
        let assembly = harness
            .prompt
            .assemble(&AssembleContext::new())
            .expect("assemble");
        let matches: Vec<_> = assembly
            .sections
            .iter()
            .filter(|section| section.name == "tool:bash")
            .collect();
        assert_eq!(matches.len(), 1, "显式赢 ⇒ 不产生同名重复段");
        assert_eq!(matches[0].text, "Explicit text.");
        assert_eq!(matches[0].order, 999.0, "显式段的 order 留着");
    }

    // ---- 工具 dispose 后已提交的段收到 retirement（用 guidance.retirement 的文案）----
    {
        let harness = prompt_harness_with_tools();
        let disposer = harness
            .tools
            .register(
                &harness.prompt.root,
                Rc::new(guided_tool(
                    "bash",
                    tool_guidance(
                        None,
                        "TOOL_BASH",
                        "Use bash.",
                        Some("The bash guidance is gone."),
                    ),
                )),
            )
            .expect("register bash");
        let (session, _entered) = harness.prompt.open_session("guidance-retire");
        let assemble = || {
            harness
                .prompt
                .assemble(&AssembleContext::new().with_session(session.clone()))
                .expect("assemble with session")
        };

        let updates = harness.prompt.commit(&assemble());
        assert_eq!(updates.len(), 1);
        assert_eq!(
            contents(&updates[0].message),
            vec![HARNESS_IDENTITY_TEXT.to_string(), "Use bash.".to_string()],
            "首次提交：identity + 派生段（空的 persona 段不写）"
        );

        block_on(disposer.dispose());
        let updates = harness.prompt.commit(&assemble());
        assert_eq!(updates.len(), 1, "退出贡献 ⇒ 写一条退役");
        assert_eq!(
            contents(&updates[0].message),
            vec!["The bash guidance is gone.".to_string()],
            "退役通知取最后一次观察到的有效派生定义的 retirement"
        );

        // 再装配一次：没有新变化 ⇒ 不再写。
        let updates = harness.prompt.commit(&assemble());
        assert!(updates.is_empty(), "no change => no writes");
    }
}
