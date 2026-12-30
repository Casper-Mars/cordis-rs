//! P1-04 / T4 的 AC2 契约用例：真 `ToolsService` → 工具 schema 注入 + `knownNames` + `toolOrder`。
//!
//! 用例名：`p1_04_ac2_tool_schema`（方案 §9.1 / §9.2 的 AC2 列）。
//!
//! 判据（AC2）：
//! 1. 真 `ToolsService` 上注册 3 个工具 ⇒ `assembly.tools` 的名字集合与 `project_tool_schema` **逐字段相等**；
//! 2. `toolOrder` 排序生效；
//! 3. `knownNames` 含被 `restrict` 掉的名字 ⇒ 列进 `toolOrder` **不报错**、该工具**不出现**；
//! 4. 拼错 ⇒ `ToolOrderUnknown` 且消息含 `known tools:` 清单；
//! 5. provider 返回 `<unlisted-tools>` 的 tool ⇒ 被拒（`ReservedToolName`）；
//! 6. `StepDeclarations` 扩展给了就按声明的条目收（`knownNames` 仍是声明名 ∪ `tool_names(scope).known`）。

mod support;

use std::rc::Rc;

use dsh_core::system_prompt::context::AssembleContext;
use dsh_core::system_prompt::fault::{reserved_tool_name_message, PromptFault};
use dsh_core::system_prompt::tool_order::TOOL_ORDER_REST;
use dsh_core::system_prompt::values::ToolProviderResult;
use dsh_core::tools::definition::project_tool_schema;
use dsh_core::tools::execution::ToolRestriction;
use dsh_core::values::ToolSchema;
use serde_json::json;
use support::prompt::{mint_scope, prompt_harness_with_tools, tool_schema, PromptToolsHarness};
use support::runtime::block_on;
use support::tools::{step_declarations, success_tool};

/// 一次装配的工具名序列（顺序敏感）。
fn assembly_tool_names(harness: &PromptToolsHarness, context: &AssembleContext) -> Vec<String> {
    harness
        .prompt
        .assemble(context)
        .expect("assemble")
        .tools
        .iter()
        .map(|schema| schema.name.clone())
        .collect()
}

/// 名字集合（排序后逐项比）。
fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

/// P1-04 的 AC2：真 `ToolsService` → 模型可见 schema 注入 + `knownNames` + `toolOrder`。
#[test]
fn p1_04_ac2_tool_schema() {
    // ---- 1. 注册 3 个工具：assembly.tools 与 project_tool_schema 逐字段相等 ----
    let harness = prompt_harness_with_tools();
    let mut definitions = Vec::new();
    for name in ["bash", "todo_write", "read_file"] {
        let definition = Rc::new(success_tool(name));
        definitions.push(Rc::clone(&definition));
        harness
            .tools
            .register(&harness.prompt.root, definition)
            .expect("register tool");
    }
    let assembly = harness
        .prompt
        .assemble(&AssembleContext::new())
        .expect("assemble");
    assert_eq!(
        sorted(assembly.tools.iter().map(|s| s.name.clone()).collect()),
        vec!["bash", "read_file", "todo_write"],
        "模型可见面 = 注册表里可见的三个工具"
    );
    for definition in &definitions {
        let expected: ToolSchema = project_tool_schema(definition);
        let actual = assembly
            .tools
            .iter()
            .find(|schema| schema.name == definition.name)
            .unwrap_or_else(|| panic!("tool schema for {}", definition.name));
        assert_eq!(
            actual, &expected,
            "schema 逐字段相等（name / description / parameters）: {}",
            definition.name
        );
    }
    assert_eq!(
        assembly.tools.len(),
        3,
        "timeout_ms / output / guidance 不进模型可见投影"
    );

    // ---- 2. toolOrder 排序生效 ----
    harness
        .prompt
        .prompt
        .update_config(&json!({"toolOrder": ["todo_write", TOOL_ORDER_REST]}))
        .expect("update toolOrder");
    assert_eq!(
        assembly_tool_names(&harness, &AssembleContext::new()),
        vec!["todo_write", "bash", "read_file"],
        "toolOrder 生效：列名的在前，rest 处未列名按名字排序"
    );

    // ---- 3. 被 restrict 掉的名字列进 toolOrder 不报错、该工具不出现 ----
    let scope = mint_scope(&harness.prompt.root, None);
    let restriction = harness
        .tools
        .restrict(
            scope.ctx(),
            ToolRestriction {
                allow: None,
                deny: Some(vec!["read_file".to_string()]),
            },
        )
        .expect("restrict read_file in scope");
    let names = harness
        .tools
        .tool_names(Some(scope.key()))
        .expect("tool_names accessor");
    assert!(
        names.known.contains("read_file"),
        "knownNames 含被 restrict 掉的名字（known = restrictable ∪ 本层自己的名字）"
    );
    assert!(
        names.restrictable.contains("read_file"),
        "restrictable 是继承层能给出的名字集合"
    );
    harness
        .prompt
        .prompt
        .update_config(&json!({"toolOrder": ["read_file", TOOL_ORDER_REST]}))
        .expect("update toolOrder");
    let scoped_context = AssembleContext::new().with_scope(scope.key().clone());
    assert_eq!(
        assembly_tool_names(&harness, &scoped_context),
        vec!["bash", "todo_write"],
        "被限制的 read_file 不报错、也不出现在工具集里"
    );
    assert_eq!(
        assembly_tool_names(&harness, &AssembleContext::new()),
        vec!["read_file", "bash", "todo_write"],
        "同一个 toolOrder 在全局装配里照常生效（read_file 可见）"
    );
    block_on(restriction.dispose());

    // ---- 4. 拼错 ⇒ ToolOrderUnknown 且消息含 known tools: 清单 ----
    harness
        .prompt
        .prompt
        .update_config(&json!({"toolOrder": ["bashh", TOOL_ORDER_REST]}))
        .expect("update toolOrder");
    let err = harness
        .prompt
        .assemble(&AssembleContext::new())
        .expect_err("a typo in toolOrder fails the assembly");
    match &err {
        PromptFault::ToolOrderUnknown { names, known } => {
            assert_eq!(names, &vec!["bashh".to_string()]);
            assert_eq!(
                sorted(known.clone()),
                vec!["bash", "read_file", "todo_write"],
                "known 清单来自 tool_names(scope).known"
            );
        }
        other => panic!("unexpected fault: {other:?}"),
    }
    assert!(
        err.to_string()
            .contains("known tools: bash, read_file, todo_write"),
        "message carries the known tools list: {err}"
    );
    assert!(
        err.to_string().contains("unregistered tool \"bashh\""),
        "message names the unknown tool: {err}"
    );

    // ---- 5. provider 返回 <unlisted-tools> 的 tool ⇒ 被拒（ReservedToolName）----
    harness
        .prompt
        .prompt
        .update_config(&json!({"toolOrder": null}))
        .expect("clear toolOrder");
    harness
        .prompt
        .prompt
        .tools(
            &harness.prompt.root,
            Rc::new(|_context: &AssembleContext| ToolProviderResult {
                schemas: vec![tool_schema(TOOL_ORDER_REST, "reserved tool")],
                known_names: None,
            }),
        )
        .expect("reserved provider");
    let err = harness
        .prompt
        .assemble(&AssembleContext::new())
        .expect_err("reserved tool name");
    assert_eq!(
        err,
        PromptFault::ReservedToolName {
            name: TOOL_ORDER_REST.to_string()
        }
    );
    assert_eq!(err.to_string(), reserved_tool_name_message(TOOL_ORDER_REST));

    // ---- 6. StepDeclarations 扩展给了就按声明的条目收（声明名 ∪ known 仍用于 toolOrder）----
    // 把那个保留名 provider 摘掉（只为后面的正向断言）：重新起一份干净的夹具。
    {
        let harness = prompt_harness_with_tools();
        let bash = Rc::new(success_tool("bash"));
        let todo = Rc::new(success_tool("todo_write"));
        harness
            .tools
            .register(&harness.prompt.root, Rc::clone(&bash))
            .expect("register bash");
        harness
            .tools
            .register(&harness.prompt.root, Rc::clone(&todo))
            .expect("register todo_write");
        let step = step_declarations(vec![Rc::clone(&bash)]);
        let context = AssembleContext::new().with_extension(Rc::clone(&step));
        assert_eq!(
            assembly_tool_names(&harness, &context),
            vec!["bash"],
            "步声明钉住：只收声明里的那一条"
        );
        harness
            .prompt
            .prompt
            .update_config(&json!({"toolOrder": ["todo_write", TOOL_ORDER_REST]}))
            .expect("update toolOrder");
        assert_eq!(
            assembly_tool_names(&harness, &context),
            vec!["bash"],
            "todo_write 在 knownNames 里（声明名 ∪ tool_names.known）⇒ 不报错、不出现"
        );
        harness
            .prompt
            .prompt
            .update_config(&json!({"toolOrder": ["ghost", TOOL_ORDER_REST]}))
            .expect("update toolOrder");
        let err = harness
            .prompt
            .assemble(&context)
            .expect_err("unknown tool name still fails with step declarations");
        assert_eq!(
            err.to_string(),
            "toolOrder lists unregistered tool \"ghost\"; known tools: bash, todo_write"
        );
    }
}
