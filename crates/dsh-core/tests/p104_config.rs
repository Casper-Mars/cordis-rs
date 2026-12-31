//! P1-04 / T3 的配置与内建段账本用例（方案 §4.4 ⑧ / §6.3 / §6.8 / 附录 A P104-B26 / B27）。
//!
//! 用例名逐字是账本的用例列：`p104_b26_config_volatile`、`p104_b27_builtin_sections`。
//!
//! 判据（B26）：五字段各自生效且装配结果随之变；改 `toolOrder` 合法值 ⇒ 下一次装配顺序变；非法值 ⇒
//! 顺序不变 + `tool_order_warnings` 只涨 1 且再读同一个非法值**不增长**（warn 带原错误）；随后合法值
//! 生效；`null` = 无配置顺序；未注册名 ⇒ 装配期失败直到改回；`update_config` 不重挂载（钩子链计数与
//! 投影注册不变、服务句柄仍是同一个）；初始非法 `toolOrder` ⇒ 插件加载失败（`plugin.invalid`）；
//! 投影注册失败 ⇒ 服务不 `provide`。
//!
//! 判据（B27）：默认装配恰三段（`harness:identity` / `deployment:persona-prefix` /
//! `deployment:persona-suffix`）；identity 文本逐字；关掉 ⇒ 已提交会话收到
//! `The earlier instructions from harness:identity no longer apply.`，再打开 ⇒ replacement + identity；
//! persona 变更 ⇒ `noticeIndex: [0]`、`contentIndex: 1`。

mod support;

use cordis_core::Context;
use dsh_core::session_projection::{
    ProjectionDefinition, SessionProjectionPlugin, SESSION_PROJECTIONS,
};
use dsh_core::system_prompt::admission::SystemPromptSource;
use dsh_core::system_prompt::context::AssembleContext;
use dsh_core::system_prompt::fault::PromptFault;
use dsh_core::system_prompt::render::render_prompt;
use dsh_core::system_prompt::service::{
    SystemPromptConfig, SystemPromptPlugin, HARNESS_IDENTITY_SECTION, HARNESS_IDENTITY_TEXT,
    PERSONA_PREFIX_SECTION, PERSONA_SUFFIX_SECTION, SYSTEM_PROMPT,
};
use dsh_core::system_prompt::tool_order::TOOL_ORDER_REST;
use dsh_core::system_prompt::values::{PromptContext, SectionState, ToolProviderResult};
use dsh_core::values::ContentBlock;
use serde_json::{json, Value};
use support::prompt::{prompt_harness, prompt_harness_with, tool_schema};
use support::runtime::{block_on, setup_store_in};

/// 一次装配的工具名序列。
fn tool_names(harness: &support::prompt::PromptHarness, context: &AssembleContext) -> Vec<String> {
    harness
        .assemble(context)
        .expect("assemble")
        .tools
        .into_iter()
        .map(|schema| schema.name)
        .collect()
}

/// `{alpha, beta, gamma}` 三个工具的 provider（每次装配都贡献同一份）。
fn register_alpha_beta_gamma(harness: &support::prompt::PromptHarness) {
    harness
        .prompt
        .tools(
            &harness.root,
            std::rc::Rc::new(|_context: &AssembleContext| ToolProviderResult {
                schemas: vec![
                    tool_schema("alpha", "alpha tool"),
                    tool_schema("beta", "beta tool"),
                    tool_schema("gamma", "gamma tool"),
                ],
                known_names: None,
            }),
        )
        .expect("register tools provider");
}

/// 一条消息的文本块文本（按块序）。
fn contents(message: &dsh_core::values::Message) -> Vec<String> {
    message
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::Text(text) => text.text.clone(),
            other => panic!("unexpected block: {other:?}"),
        })
        .collect()
}

/// 消息的 `source.sections` 记录（`system-prompt` 来源）。
fn source_sections(message: &dsh_core::values::Message) -> Option<Vec<SectionState>> {
    SystemPromptSource::from_message(message)
        .expect("source must be readable")
        .expect("the source kind is system-prompt")
        .sections
}

/// 配置里的 `system-prompt` warn 记录（`toolOrder update ignored`）。
fn tool_order_warns(root: &Context) -> Vec<String> {
    root.logger_service()
        .history(usize::MAX)
        .into_iter()
        .filter(|message| {
            message.level == cordis_core::LogLevel::Warn
                && message.name.as_ref() == "system-prompt"
                && message.content.contains("toolOrder update ignored")
        })
        .map(|message| message.content)
        .collect()
}

/// P104-B26：配置五字段每次装配读当前值；更新不重挂载；`toolOrder` 非法更新只 warn 一次并沿用上次
/// 有效值；初始非法 ⇒ 插件加载失败；投影注册失败 ⇒ 服务不 provide。
#[test]
fn p104_b26_config_volatile() {
    // ---- 改 toolOrder 合法值 ⇒ 下一次装配顺序变；不重挂载 ----
    {
        let harness = prompt_harness();
        register_alpha_beta_gamma(&harness);
        assert_eq!(
            tool_names(&harness, &AssembleContext::new()),
            vec!["alpha", "beta", "gamma"]
        );
        let service_before = harness
            .root
            .get(&SYSTEM_PROMPT)
            .expect("systemPrompt service");
        let diagnostics_before = harness.prompt.diagnostics();
        let projections = harness
            .root
            .get(&SESSION_PROJECTIONS)
            .expect("sessionProjections");
        let active_before = projections.diagnostics().active;
        assert_eq!(active_before, 1, "systemSections 已注册");

        harness
            .prompt
            .update_config(&json!({"toolOrder": ["gamma", TOOL_ORDER_REST]}))
            .expect("update toolOrder");
        assert_eq!(
            tool_names(&harness, &AssembleContext::new()),
            vec!["gamma", "alpha", "beta"],
            "合法更新下一次装配生效"
        );
        assert_eq!(
            harness.prompt.config().tool_order,
            Some(vec!["gamma".to_string(), TOOL_ORDER_REST.to_string()])
        );
        let service_after = harness
            .root
            .get(&SYSTEM_PROMPT)
            .expect("systemPrompt service");
        assert!(
            std::rc::Rc::ptr_eq(&service_before, &service_after),
            "update_config 不重挂载（同一个服务实例）"
        );
        let diagnostics_after = harness.prompt.diagnostics();
        assert_eq!(
            diagnostics_after.assemble_listeners, diagnostics_before.assemble_listeners,
            "钩子链计数不变"
        );
        assert_eq!(
            diagnostics_after.change_listeners, diagnostics_before.change_listeners,
            "钩子链计数不变"
        );
        assert_eq!(
            projections.diagnostics().active,
            active_before,
            "投影注册不变"
        );
        assert_eq!(diagnostics_after.config_updates, 1);
    }

    // ---- 非法更新：顺序不变 + 只 warn 一次（同一非法值不增长）；随后合法值生效 ----
    {
        let harness = prompt_harness_with(json!({"toolOrder": ["beta", TOOL_ORDER_REST]}));
        register_alpha_beta_gamma(&harness);
        assert_eq!(
            tool_names(&harness, &AssembleContext::new()),
            vec!["beta", "alpha", "gamma"]
        );
        let warns_before = tool_order_warns(&harness.root).len();

        // 重复名：update_config 仍回 Ok；装配两次都用上次有效顺序；只 warn 一次。
        harness
            .prompt
            .update_config(&json!({"toolOrder": ["gamma", "gamma", TOOL_ORDER_REST]}))
            .expect("an invalid shape is not an update error");
        assert_eq!(
            tool_names(&harness, &AssembleContext::new()),
            vec!["beta", "alpha", "gamma"]
        );
        assert_eq!(
            tool_names(&harness, &AssembleContext::new()),
            vec!["beta", "alpha", "gamma"],
            "再读同一个非法值不增长"
        );
        assert_eq!(harness.prompt.diagnostics().tool_order_warnings, 1);
        let warns = tool_order_warns(&harness.root);
        assert_eq!(warns.len(), warns_before + 1, "只告警一次");
        assert!(
            warns.last().expect("warn").contains("more than once"),
            "warn 带原错误：{:?}",
            warns.last()
        );

        // 另一个非法值（缺 rest）⇒ 再 warn 一次、仍沿用上次有效顺序。
        harness
            .prompt
            .update_config(&json!({"toolOrder": ["gamma"]}))
            .expect("missing rest is not an update error");
        assert_eq!(
            tool_names(&harness, &AssembleContext::new()),
            vec!["beta", "alpha", "gamma"]
        );
        assert_eq!(
            tool_names(&harness, &AssembleContext::new()),
            vec!["beta", "alpha", "gamma"]
        );
        assert_eq!(harness.prompt.diagnostics().tool_order_warnings, 2);
        let warns = tool_order_warns(&harness.root);
        assert_eq!(warns.len(), warns_before + 2);
        assert!(
            warns.last().expect("warn").contains("rest entry"),
            "warn 带原错误：{:?}",
            warns.last()
        );

        // 随后合法值生效。
        harness
            .prompt
            .update_config(&json!({"toolOrder": ["gamma", TOOL_ORDER_REST]}))
            .expect("update valid toolOrder");
        assert_eq!(
            tool_names(&harness, &AssembleContext::new()),
            vec!["gamma", "alpha", "beta"]
        );

        // null = 无配置顺序（字典序）。
        harness
            .prompt
            .update_config(&json!({"toolOrder": null}))
            .expect("null order");
        assert_eq!(
            tool_names(&harness, &AssembleContext::new()),
            vec!["alpha", "beta", "gamma"]
        );

        // 未注册名 ⇒ 装配期失败直到改回。
        harness
            .prompt
            .update_config(&json!({"toolOrder": ["missing", TOOL_ORDER_REST]}))
            .expect("a syntactically valid order");
        let err = harness
            .assemble(&AssembleContext::new())
            .expect_err("an unregistered name fails assembly");
        assert!(
            matches!(err, PromptFault::ToolOrderUnknown { .. }),
            "expected ToolOrderUnknown, got {err:?}"
        );
        assert!(
            err.to_string()
                .contains("toolOrder lists unregistered tool \"missing\""),
            "{err}"
        );
        harness
            .prompt
            .update_config(&json!({"toolOrder": ["beta", TOOL_ORDER_REST]}))
            .expect("correct the order");
        assert_eq!(
            tool_names(&harness, &AssembleContext::new()),
            vec!["beta", "alpha", "gamma"]
        );
    }

    // ---- 五字段各自生效 ----
    {
        let harness = prompt_harness();
        // includeHarnessIdentity
        let assembled = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(
            render_prompt(&assembled).expect("render"),
            HARNESS_IDENTITY_TEXT
        );
        harness
            .prompt
            .update_config(&json!({"includeHarnessIdentity": false}))
            .expect("disable identity");
        let assembled = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(render_prompt(&assembled).expect("render"), "");
        assert_eq!(
            assembled
                .sections
                .iter()
                .find(|section| section.name == HARNESS_IDENTITY_SECTION)
                .expect("identity section")
                .text,
            ""
        );
        harness
            .prompt
            .update_config(&json!({"includeHarnessIdentity": true}))
            .expect("enable identity");
        let assembled = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(
            render_prompt(&assembled).expect("render"),
            HARNESS_IDENTITY_TEXT
        );

        // personaPrefix / personaSuffix
        harness
            .prompt
            .update_config(&json!({"personaPrefix": "First persona."}))
            .expect("set prefix");
        let assembled = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(
            render_prompt(&assembled).expect("render"),
            format!("{HARNESS_IDENTITY_TEXT}\n\nFirst persona.")
        );
        harness
            .prompt
            .update_config(
                &json!({"personaPrefix": "Second persona.", "personaSuffix": "Closing line."}),
            )
            .expect("set both personas");
        let assembled = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(
            render_prompt(&assembled).expect("render"),
            format!("{HARNESS_IDENTITY_TEXT}\n\nSecond persona.\n\nClosing line.")
        );
        let config = harness.prompt.config();
        assert_eq!(config.persona_prefix, "Second persona.");
        assert_eq!(config.persona_suffix, "Closing line.");
        assert!(config.include_runtime_context);

        // includeRuntimeContext（装配与 refresh_context 都读当前值）
        harness
            .prompt
            .context(
                &harness.root,
                PromptContext::new("optional", 1.0, "optional fact"),
            )
            .expect("register optional");
        harness
            .prompt
            .context(
                &harness.root,
                PromptContext::new("required", 2.0, "required fact").required(true),
            )
            .expect("register required");
        let accepted = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(
            accepted
                .contexts
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["optional", "required"]
        );
        harness
            .prompt
            .update_config(&json!({"includeRuntimeContext": false}))
            .expect("suppress runtime context");
        let assembled = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(
            assembled
                .contexts
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["required"],
            "可选 context 被抑制、required 保留"
        );
        let refreshed = harness
            .prompt
            .refresh_context(&accepted, &AssembleContext::new());
        assert_eq!(
            refreshed
                .contexts
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["required"],
            "refresh_context 也读当前值"
        );
        harness
            .prompt
            .update_config(&json!({"includeRuntimeContext": true}))
            .expect("restore runtime context");
        let assembled = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(
            assembled
                .contexts
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["optional", "required"]
        );
    }

    // ---- from_value：只判字段类型；类型错 ⇒ plugin.invalid ----
    assert_eq!(
        SystemPromptConfig::from_value(&Value::Null).expect("null is all defaults"),
        SystemPromptConfig::default()
    );
    assert_eq!(
        SystemPromptConfig::from_value(&json!({})).expect("empty object"),
        SystemPromptConfig::default()
    );
    for (value, needle) in [
        (
            json!({"includeHarnessIdentity": "yes"}),
            "includeHarnessIdentity",
        ),
        (json!({"includeRuntimeContext": 1}), "includeRuntimeContext"),
        (json!({"personaPrefix": 7}), "personaPrefix"),
        (json!({"personaSuffix": false}), "personaSuffix"),
        (json!({"toolOrder": "gamma"}), "toolOrder"),
        (json!({"toolOrder": ["gamma", 3]}), "toolOrder"),
    ] {
        let err = SystemPromptConfig::from_value(&value).expect_err("a wrong field type");
        assert_eq!(err.code, cordis_core::ErrorCode::PluginInvalid);
        assert!(
            err.message.contains("system-prompt: invalid config") && err.message.contains(needle),
            "the message names the field: {}",
            err.message
        );
    }
    {
        let harness = prompt_harness();
        let before = harness.prompt.config();
        let err = harness
            .prompt
            .update_config(&json!({"includeHarnessIdentity": "yes"}))
            .expect_err("a wrong field type is an update error");
        assert_eq!(err.code, cordis_core::ErrorCode::PluginInvalid);
        assert_eq!(
            harness.prompt.config(),
            before,
            "a failed update keeps the config"
        );
        assert_eq!(harness.prompt.diagnostics().config_updates, 0);
    }

    // ---- 初始非法 toolOrder ⇒ 插件加载失败（plugin.invalid），服务不 provide ----
    {
        let store = setup_store_in(&Context::root());
        let root = store.root.clone();
        let projection_fiber = root
            .plugin(SessionProjectionPlugin, Value::Null)
            .expect("load session-projection plugin");
        block_on(projection_fiber.await_settled()).expect("session-projection active");
        let fiber = root
            .plugin(SystemPromptPlugin, json!({"toolOrder": ["beta"]}))
            .expect("the fiber spawns; the failure shows up in its settle result");
        let err = block_on(fiber.await_settled())
            .expect_err("an initially invalid toolOrder fails the plugin load");
        assert_eq!(err.code, cordis_core::ErrorCode::PluginInvalid);
        assert!(
            err.message.contains("system-prompt: invalid config")
                && err.message.contains("rest entry"),
            "the message carries the PromptFault text: {}",
            err.message
        );
        assert!(
            root.get(&SYSTEM_PROMPT).is_none(),
            "a failed plugin provides no systemPrompt service"
        );

        // 字段类型错（from_value 那一层）同样让插件加载失败。
        let fiber = root
            .plugin(SystemPromptPlugin, json!({"personaPrefix": 1}))
            .expect("the fiber spawns");
        let err = block_on(fiber.await_settled()).expect_err("a wrong field type fails the load");
        assert_eq!(err.code, cordis_core::ErrorCode::PluginInvalid);
        assert!(err.message.contains("personaPrefix"), "{}", err.message);
        assert!(root.get(&SYSTEM_PROMPT).is_none());

        // 投影注册失败（键已被占）⇒ 服务不 provide。
        let registry = root.get(&SESSION_PROJECTIONS).expect("sessionProjections");
        let occupied: ProjectionDefinition<u64> = ProjectionDefinition::new(
            "systemSections",
            |_header: &dsh_core::session::SessionHeader,
             _inherited: dsh_core::session::SessionLogOffset| 0u64,
            |state: &u64, _event: &dsh_core::session::SessionEvent| Ok(*state),
        );
        let handle = registry
            .register(&root, occupied)
            .expect("occupy the systemSections key");
        let fiber = root
            .plugin(SystemPromptPlugin, json!({}))
            .expect("the fiber spawns");
        let err = block_on(fiber.await_settled())
            .expect_err("a duplicate projection key fails the plugin load");
        assert_eq!(err.code, cordis_core::ErrorCode::PluginInvalid);
        assert!(
            err.message.contains("systemSections"),
            "the message names the projection key: {}",
            err.message
        );
        assert!(
            root.get(&SYSTEM_PROMPT).is_none(),
            "the service is provided only after the projection registers"
        );
        handle.dispose();
    }
}

/// P104-B27：三个内建段名与 identity 文本；`includeHarnessIdentity` 关掉的退役 / 重开的替换；persona
/// 变更的下标形状。
#[test]
fn p104_b27_builtin_sections() {
    let identity = "You are an AI agent powered by DeepSeek Harness.";
    assert_eq!(HARNESS_IDENTITY_TEXT, identity);
    assert_eq!(HARNESS_IDENTITY_SECTION, "harness:identity");
    assert_eq!(PERSONA_PREFIX_SECTION, "deployment:persona-prefix");
    assert_eq!(PERSONA_SUFFIX_SECTION, "deployment:persona-suffix");

    // ---- 默认装配恰三段；identity 文本逐字；无 persona 时 render_prompt 只有 identity ----
    {
        let harness = prompt_harness();
        let assembly = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(
            assembly
                .sections
                .iter()
                .map(|section| section.name.as_str())
                .collect::<Vec<_>>(),
            vec![
                HARNESS_IDENTITY_SECTION,
                PERSONA_PREFIX_SECTION,
                PERSONA_SUFFIX_SECTION
            ]
        );
        assert_eq!(
            assembly
                .sections
                .iter()
                .map(|section| section.text.as_str())
                .collect::<Vec<_>>(),
            vec![identity, "", ""]
        );
        assert_eq!(render_prompt(&assembly).expect("render"), identity);
    }

    // ---- persona 前缀配好：identity 在前，persona 在后 ----
    {
        let harness = prompt_harness_with(json!({"personaPrefix": "You are DeepSeek Harness."}));
        let assembly = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(
            assembly
                .sections
                .iter()
                .map(|section| section.name.as_str())
                .collect::<Vec<_>>(),
            vec![
                HARNESS_IDENTITY_SECTION,
                PERSONA_PREFIX_SECTION,
                PERSONA_SUFFIX_SECTION
            ]
        );
        assert_eq!(
            render_prompt(&assembly).expect("render"),
            format!("{identity}\n\nYou are DeepSeek Harness.")
        );
    }

    // ---- 关掉 identity：该段仍存在但文本为空；render_prompt 只剩 persona ----
    {
        let harness = prompt_harness_with(json!({
            "includeHarnessIdentity": false,
            "personaPrefix": "You are a helpful software engineer assistant.",
        }));
        let assembly = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(
            assembly
                .sections
                .iter()
                .map(|section| (section.name.as_str(), section.text.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (HARNESS_IDENTITY_SECTION, ""),
                (
                    PERSONA_PREFIX_SECTION,
                    "You are a helpful software engineer assistant."
                ),
                (PERSONA_SUFFIX_SECTION, ""),
            ]
        );
        assert_eq!(
            render_prompt(&assembly).expect("render"),
            "You are a helpful software engineer assistant."
        );
    }

    // ---- identity 开关：已提交会话收到退役通知；重开 ⇒ replacement + identity ----
    {
        let harness = prompt_harness();
        let (session, _entered) = harness.open_session("identity");
        let assemble = || {
            harness
                .assemble(&AssembleContext::new().with_session(session.clone()))
                .expect("assemble with session")
        };

        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1);
        assert_eq!(contents(&updates[0].message), vec![identity.to_string()]);
        assert_eq!(
            source_sections(&updates[0].message),
            Some(vec![SectionState::Active {
                name: HARNESS_IDENTITY_SECTION.to_string(),
                order: -1000.0,
                content_index: 0,
                notice_index: Vec::new(),
            }])
        );

        // 关掉：已提交的会话收到「不再适用」，空文本仍指向它自己的块。
        harness
            .prompt
            .update_config(&json!({"includeHarnessIdentity": false}))
            .expect("disable identity");
        let assembly = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(render_prompt(&assembly).expect("render"), "");
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1);
        assert_eq!(
            contents(&updates[0].message),
            vec![
                "The earlier instructions from harness:identity no longer apply.".to_string(),
                String::new(),
            ]
        );
        let sections = source_sections(&updates[0].message).expect("sections");
        assert_eq!(
            sections,
            vec![SectionState::Active {
                name: HARNESS_IDENTITY_SECTION.to_string(),
                order: -1000.0,
                content_index: 1,
                notice_index: vec![0],
            }],
            "noticeIndex 在前、contentIndex 在后（空文本也有 contentIndex）"
        );

        // 再装配一次：状态没变、表面非空 ⇒ 不再写。
        let updates = harness.commit(&assemble());
        assert!(updates.is_empty(), "no change ⇒ no writes");

        // 再打开：replacement 通知在前、identity 文本在后。
        harness
            .prompt
            .update_config(&json!({"includeHarnessIdentity": true}))
            .expect("enable identity");
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1);
        assert_eq!(
            contents(&updates[0].message),
            vec![
                "The following replaces the earlier instructions from harness:identity."
                    .to_string(),
                identity.to_string(),
            ]
        );
        assert_eq!(
            source_sections(&updates[0].message),
            Some(vec![SectionState::Active {
                name: HARNESS_IDENTITY_SECTION.to_string(),
                order: -1000.0,
                content_index: 1,
                notice_index: vec![0],
            }])
        );
    }

    // ---- persona 变更：replacement + 新文本（noticeIndex: [0]、contentIndex: 1）；同值不发写 ----
    {
        let harness = prompt_harness_with(json!({
            "includeHarnessIdentity": false,
            "personaPrefix": "First persona.",
        }));
        let (session, _entered) = harness.open_session("persona");
        let assemble = || {
            harness
                .assemble(&AssembleContext::new().with_session(session.clone()))
                .expect("assemble with session")
        };

        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1);
        assert_eq!(
            contents(&updates[0].message),
            vec!["First persona.".to_string()]
        );
        assert_eq!(
            source_sections(&updates[0].message),
            Some(vec![SectionState::Active {
                name: PERSONA_PREFIX_SECTION.to_string(),
                order: 0.0,
                content_index: 0,
                notice_index: Vec::new(),
            }])
        );

        harness
            .prompt
            .update_config(&json!({"personaPrefix": "Second persona."}))
            .expect("update persona prefix");
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1);
        assert_eq!(
            contents(&updates[0].message),
            vec![
                "The following replaces the earlier instructions from deployment:persona-prefix."
                    .to_string(),
                "Second persona.".to_string(),
            ]
        );
        assert_eq!(
            source_sections(&updates[0].message),
            Some(vec![SectionState::Active {
                name: PERSONA_PREFIX_SECTION.to_string(),
                order: 0.0,
                content_index: 1,
                notice_index: vec![0],
            }]),
            "persona 变更 ⇒ noticeIndex: [0]、contentIndex: 1"
        );

        // 同值再更新：不发写。
        harness
            .prompt
            .update_config(&json!({"personaPrefix": "Second persona."}))
            .expect("update the same persona prefix");
        let updates = harness.commit(&assemble());
        assert!(updates.is_empty(), "an equal value produces no write");
    }
}
