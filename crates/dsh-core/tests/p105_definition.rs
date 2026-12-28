//! P1-05 / T1 的定义面账本用例（方案 §9.1 / 附录 A：P105-B1–B5、B29）。
//!
//! 六个用例名逐字是账本的用例列（T6 登记账本时按名比对）：`p105_b1_tool_definition_shape` /
//! `p105_b2_output_contract` / `p105_b3_project_tool_schema` / `p105_b4_json_schema_keyword_set` /
//! `p105_b5_validate_value` / `p105_b29_argument_snapshot`。
//!
//! 全部用例**不装任何插件**（纯构造：不查服务、不注册、不起 `Context`）。管线接线的那半 `B29`
//! （非无损 JSON 参数 ⇒ `FinalResult` 且 `pre-execute` 未被调）由 T3 的管线用例断言；这里钉死纯层的
//! 门（`validate_arguments`）与规范失败文案。

mod support;

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use dsh_core::cancel::CancelToken;
use dsh_core::error::ErrorCode;
use dsh_core::tools::result::{
    non_object_parameters_message, EMPTY_TOOL_NAME_MESSAGE, TOOL_NOT_FOUND_ERROR_NAME,
};
use dsh_core::tools::{
    aborted_result, assert_supported_schema, create_success_result, define_tool, is_lossless_json,
    project_tool_schema, shape_arguments, try_define_tool, validate_arguments, validate_value,
    ExecutionToken, ToolCallContext, ToolDefinition, ToolErrorCode, ToolErrorInfo, ToolExecution,
    ToolFailure, ToolFault, ToolGuidance, ToolOutcome, ToolOutputDefinition, ToolRunContext,
    ToolSuccess,
};
use dsh_core::values::{ContentBlock, ToolCallId};
use serde_json::{json, Value};
use support::runtime::block_on;
use support::tools::{
    echo_output, echo_output_schema, echo_parameters, step_declarations, success_tool, text_block,
    SuccessBody,
};

/// 从源码里抽出 `use` 语句（含多行形式，按 `;` 收尾；注释行不算）。
fn use_statements(source: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current: Option<String> = None;
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        if current.is_none() {
            if trimmed.starts_with("use ") || trimmed.starts_with("pub use ") {
                current = Some(String::new());
            } else {
                continue;
            }
        }
        if let Some(buffer) = current.as_mut() {
            buffer.push_str(trimmed);
            buffer.push(' ');
            if trimmed.ends_with(';') {
                statements.push(current.take().unwrap_or_default());
            }
        }
    }
    if let Some(tail) = current {
        statements.push(tail);
    }
    statements
}

/// 值层四文件（方案 §4.2 规则 ①）的**正文（含注释）**里不得出现的会话运行时模块名。
const FORBIDDEN_VALUE_BODY: &str = "session_store";

/// 值层四文件（方案 §4.2 规则 ①）不得 import 的模块路径片段：服务 / 管线 / 钩子。
const FORBIDDEN_VALUE_IMPORTS: [&str; 6] = [
    "::service",
    "::pipeline",
    "::hooks",
    "service::",
    "pipeline::",
    "hooks::",
];

/// `tools/mod.rs` 里唯一的会话转手（D-P1-05-09 的妥协面；值层文件正文一个 `session_store` 都不出现）。
const SESSION_RELAY_IMPORT: &str = "use crate::session_store::Session;";

// ---- P105-B1：工具定义 = schema + 输出声明 + 执行体 + 可选 timeoutMs / guidance ----

/// P105-B1：`ToolDefinition` 的字段集与语义；`define_tool` 链式构造（纯，不装任何插件、不查服务）；
/// `timeout_ms` 缺省 `None`；构造期失败面（名字空 / 参数不是对象）；值层四文件源码断言；
/// `error.rs` 的 37 条码表仍成立（工具侧是第三个错误族）。
#[test]
fn p105_b1_tool_definition_shape() {
    let parameters = echo_parameters();
    let definition = define_tool(
        "echo",
        "Echo tool",
        parameters.clone(),
        echo_output(),
        Rc::new(SuccessBody),
    );

    // 7 个字段逐项。
    assert_eq!(definition.name, "echo");
    assert_eq!(definition.description.as_deref(), Some("Echo tool"));
    assert_eq!(definition.parameters, parameters);
    assert_eq!(definition.output.schema, echo_output_schema());
    assert_eq!(definition.timeout_ms, None, "timeout_ms defaults to None");
    assert_eq!(definition.guidance, None, "guidance defaults to None");

    // 执行体接在定义上（纯构造出来的定义直接能跑：不装插件、不需要 Context）。
    let cancel = CancelToken::new();
    let call = ToolCallContext::new(
        ToolCallId::new("call-1").expect("call id"),
        "echo",
        json!({"text": "hi"}),
        cancel,
    );
    let execution = ToolExecution::from_call(
        call,
        ExecutionToken::next(),
        Some(Rc::new(definition.clone())),
    );
    let run = ToolRunContext::new(execution);
    let value = block_on(definition.execute.call(Rc::new(json!({"text": "hi"})), run))
        .expect("success fixture returns a value");
    assert_eq!(value, json!({"echo": "hi"}));

    // 链式构造：.timeout_ms(ms).guidance(g) 返回定义本身。
    let guidance = ToolGuidance {
        section: Some("tool:echo".to_string()),
        order: "tools".to_string(),
        text: "Use echo to repeat text.".to_string(),
        retirement: None,
    };
    let chained = definition
        .clone()
        .timeout_ms(250)
        .guidance(guidance.clone());
    assert_eq!(chained.timeout_ms, Some(250));
    assert_eq!(chained.guidance, Some(guidance));
    assert_eq!(chained.name, definition.name, "chain keeps the definition");

    // 空描述按「给了但空」原样（上游不校验非空）。
    let empty_description = define_tool(
        "empty-desc",
        "",
        echo_parameters(),
        echo_output(),
        Rc::new(SuccessBody),
    );
    assert_eq!(empty_description.description.as_deref(), Some(""));

    // 构造期失败面：名字空 / parameters 不是对象 ⇒ InvalidDefinition。
    let empty_name = try_define_tool(
        "",
        "d",
        echo_parameters(),
        echo_output(),
        Rc::new(SuccessBody),
    )
    .expect_err("an empty tool name must be rejected");
    assert!(
        matches!(empty_name, ToolFault::InvalidDefinition { .. }),
        "empty name => InvalidDefinition, got {empty_name:?}"
    );
    let bad_parameters = try_define_tool(
        "bad-params",
        "d",
        json!("not-an-object"),
        echo_output(),
        Rc::new(SuccessBody),
    )
    .expect_err("non-object parameters must be rejected");
    assert!(
        matches!(bad_parameters, ToolFault::InvalidDefinition { .. }),
        "non-object parameters => InvalidDefinition, got {bad_parameters:?}"
    );

    // 值层源码断言（方案 §4.2 规则 ①，收紧到正文）：四个值层文件的正文（含注释）一个
    // `session_store` 子串都不出现；服务 / 管线 / 钩子在 `use` 语句里也不出现。
    let tools_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/tools");
    let mod_source = fs::read_to_string(tools_dir.join("mod.rs")).expect("read src/tools/mod.rs");
    for module in ["definition", "json_schema", "result", "execution"] {
        assert!(
            mod_source.contains(&format!("pub mod {module};")),
            "tools/mod.rs declares the {module} submodule"
        );
        let path = tools_dir.join(format!("{module}.rs"));
        let source = fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {path:?}: {err}"));
        assert!(
            !source.contains(FORBIDDEN_VALUE_BODY),
            "src/tools/{module}.rs is the value layer: its body (comments included) must not contain {FORBIDDEN_VALUE_BODY}"
        );
        for statement in use_statements(&source) {
            for forbidden in FORBIDDEN_VALUE_IMPORTS {
                assert!(
                    !statement.contains(forbidden),
                    "src/tools/{module}.rs is the value layer and must not import {forbidden}: {statement}"
                );
            }
        }
    }
    // 会话句柄只在模块根转一手：`tools/mod.rs` 恰有一处 `use crate::session_store::Session;`。
    assert_eq!(
        mod_source
            .lines()
            .filter(|line| line.trim() == SESSION_RELAY_IMPORT)
            .count(),
        1,
        "src/tools/mod.rs carries exactly one relay import ({SESSION_RELAY_IMPORT}); the value layer itself never names session_store"
    );

    // error.rs 的 37 条 session.* 码表仍成立；工具侧 14 码是独立的第三个错误族。
    assert_eq!(
        ErrorCode::ALL.len(),
        37,
        "error.rs keeps the 37 session.* codes (the tool side is the third error family)"
    );
    // ToolErrorCode::ALL 与 as_str() 逐项一致（覆盖全部 14 个变体，码 = 变体名的大写蛇形）。
    assert_eq!(ToolErrorCode::ALL.len(), 14);
    let mut machine_codes = Vec::new();
    for code in ToolErrorCode::ALL {
        let expected = match code {
            ToolErrorCode::Aborted => "ABORTED",
            ToolErrorCode::AbortedBeforeDispatch => "ABORTED_BEFORE_DISPATCH",
            ToolErrorCode::UnknownTool => "UNKNOWN_TOOL",
            ToolErrorCode::InvalidToolOutput => "INVALID_TOOL_OUTPUT",
            ToolErrorCode::InvalidToolComposition => "INVALID_TOOL_COMPOSITION",
            ToolErrorCode::ToolContextUnavailable => "TOOL_CONTEXT_UNAVAILABLE",
            ToolErrorCode::ToolTimeout => "TOOL_TIMEOUT",
            ToolErrorCode::ToolRegistryUnavailable => "TOOL_REGISTRY_UNAVAILABLE",
            ToolErrorCode::UnsupportedSchema => "UNSUPPORTED_SCHEMA",
            ToolErrorCode::ApprovalRejected => "APPROVAL_REJECTED",
            ToolErrorCode::ApprovalCancelled => "APPROVAL_CANCELLED",
            ToolErrorCode::ApprovalUnavailable => "APPROVAL_UNAVAILABLE",
            ToolErrorCode::CodeRunUnavailable => "CODE_RUN_UNAVAILABLE",
            ToolErrorCode::CodeRunFailed => "CODE_RUN_FAILED",
        };
        assert_eq!(code.as_str(), expected, "as_str() matches the variant name");
        assert_eq!(code.to_string(), expected, "Display matches as_str()");
        machine_codes.push(code.as_str());
    }
    machine_codes.sort_unstable();
    machine_codes.dedup();
    assert_eq!(machine_codes.len(), 14, "the 14 machine codes are distinct");

    // 未知工具的 error.name 是 ToolNotFoundError（上游 ToolNotFoundError；持久日志里不能留空串）。
    assert_eq!(TOOL_NOT_FOUND_ERROR_NAME, "ToolNotFoundError");
    let unknown_tool = ToolErrorInfo::new(
        TOOL_NOT_FOUND_ERROR_NAME,
        ToolErrorCode::UnknownTool.as_str(),
    );
    assert_eq!(unknown_tool.name, "ToolNotFoundError");
    assert_eq!(unknown_tool.code, "UNKNOWN_TOOL");

    // 构造期 InvalidDefinition 两档的稳定消息有常量 / 构造器（T2 / T3 不靠手抄文案）。
    let empty_name_fault = ToolFault::empty_tool_name();
    assert_eq!(
        empty_name_fault,
        ToolFault::InvalidDefinition {
            message: EMPTY_TOOL_NAME_MESSAGE.to_string()
        }
    );
    assert_eq!(empty_name_fault.to_string(), "tool name must not be empty");
    let non_object_fault = ToolFault::non_object_parameters("bad-params");
    assert_eq!(
        non_object_fault.to_string(),
        non_object_parameters_message("bad-params")
    );
    assert_eq!(
        non_object_fault.to_string(),
        "tool \"bad-params\" parameters must be a JSON Schema object"
    );
    // 走 try_define_tool 的两档拒绝与上面的构造器逐字一致（消息是契约，不是凑出来的）。
    assert_eq!(empty_name, empty_name_fault);
    assert_eq!(bad_parameters, non_object_fault);
}

// ---- P105-B2：输出声明 { schema, render } ----

/// P105-B2：`ToolOutputDefinition` 的成功值过 schema、由 `render(args, value)` 出内容块；
/// 合法值 ⇒ 内容块按 `render` 的顺序；值违约 / `render` 抛错 ⇒ `INVALID_TOOL_OUTPUT`
/// （后者消息点名 `output.render failed`）。
#[test]
fn p105_b2_output_contract() {
    // 合法值：两个文本块，顺序即 render 的顺序；render 拿到的是 (args, value)。
    let seen = Rc::new(RefCell::new(Vec::new()));
    let recorder = seen.clone();
    let output = ToolOutputDefinition::new(echo_output_schema(), move |args, value| {
        recorder.borrow_mut().push((args.clone(), value.clone()));
        vec![text_block("first"), text_block("second")]
    });
    let args = json!({"text": "hi"});
    let success: ToolSuccess =
        create_success_result("echo", &output, &args, json!({"echo": "hi"})).expect("valid value");
    assert_eq!(success.value, json!({"echo": "hi"}));
    assert_eq!(
        success.content,
        vec![text_block("first"), text_block("second")]
    );
    assert_eq!(success.meta, None);
    assert!(success.additional_contexts.is_empty());
    assert!(!success.concludes_turn);
    let recorded = seen.borrow().clone();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0, args);
    assert_eq!(recorded[0].1, json!({"echo": "hi"}));

    // 夹具的 echo 输出声明同样按 render 顺序给两块。
    let echoed = create_success_result("echo", &echo_output(), &args, json!({"echo": "hi"}))
        .expect("valid value");
    assert_eq!(echoed.content, vec![text_block("echo: "), text_block("hi")]);

    // 值违约 ⇒ INVALID_TOOL_OUTPUT（消息带违规清单）。
    let invalid = create_success_result("echo", &echo_output(), &args, json!({"echo": 1}))
        .expect_err("a value violating output.schema must fail");
    assert_eq!(
        invalid.info,
        Some(ToolErrorInfo::new(
            "ToolOutputError",
            ToolErrorCode::InvalidToolOutput.as_str()
        ))
    );
    assert_eq!(
        invalid.message,
        "tool \"echo\" returned invalid output: \"value.echo\" must be a string"
    );

    // render 抛错（panic）⇒ 同码，消息点名 output.render failed（不带栈）。
    let panicking = ToolOutputDefinition::new(echo_output_schema(), |_args, _value| {
        panic!("render exploded");
    });
    let failure = create_success_result("echo", &panicking, &args, json!({"echo": "hi"}))
        .expect_err("a panicking render must fail as INVALID_TOOL_OUTPUT");
    assert_eq!(
        failure.info,
        Some(ToolErrorInfo::new(
            "ToolOutputError",
            ToolErrorCode::InvalidToolOutput.as_str()
        ))
    );
    assert!(
        failure
            .message
            .starts_with("tool \"echo\" returned invalid output: "),
        "message keeps the output-error envelope: {}",
        failure.message
    );
    assert!(
        failure.message.contains("output.render failed"),
        "message names output.render failed: {}",
        failure.message
    );
    assert!(
        !failure.message.contains("render.rs") && !failure.message.contains("src/tools"),
        "message must not leak internal paths: {}",
        failure.message
    );
}

// ---- P105-B3：模型可见投影只给三键 ----

/// P105-B3：`project_tool_schema` 的键集逐字等于 `{name, description, parameters}`；
/// `timeout_ms` / `output` / `guidance` 三个键一个都不出现（逐键断言）。
#[test]
fn p105_b3_project_tool_schema() {
    let guidance = ToolGuidance {
        section: None,
        order: "tools".to_string(),
        text: "guidance body".to_string(),
        retirement: Some("retired".to_string()),
    };
    let definition = success_tool("echo").timeout_ms(250).guidance(guidance);
    let projected = project_tool_schema(&definition);
    assert_eq!(projected.name, "echo");
    assert_eq!(projected.description.as_deref(), Some("success fixture"));
    assert_eq!(projected.parameters, Some(echo_parameters()));
    assert_eq!(projected.defer_loading, None);
    assert!(projected.extra.is_empty());

    let value = serde_json::to_value(&projected).expect("serialize projected schema");
    let object = value.as_object().expect("projected schema is an object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, vec!["description", "name", "parameters"]);
    for hidden in ["timeout_ms", "timeoutMs", "output", "guidance"] {
        assert!(
            !object.contains_key(hidden),
            "projected schema must not carry the {hidden} key"
        );
    }
    assert_eq!(object["name"], json!("echo"));
    assert_eq!(object["description"], json!("success fixture"));
    assert_eq!(object["parameters"], echo_parameters());

    // 没有描述的定义：description 键也不出现（ToolSchema 的 skip_serializing_if）。
    let mut without_description = success_tool("echo");
    without_description.description = None;
    let value = serde_json::to_value(project_tool_schema(&without_description)).expect("serialize");
    let keys: Vec<&str> = value
        .as_object()
        .expect("projected schema is an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, vec!["name", "parameters"]);
}

// ---- P105-B4：JSON Schema 闭环关键字表 ----

/// P105-B4：12 个关键字各一条正例（8 约束 + 4 注解）；`pattern` / `$ref` / `allOf` /
/// `oneOf` 与 `properties` 同级 各一条负例；`try_define_tool` 回 `UnsupportedSchema`，
/// 消息逐条给 `路径.关键字`。
#[test]
fn p105_b4_json_schema_keyword_set() {
    assert_eq!(
        dsh_core::tools::CONSTRAINT_KEYWORDS,
        [
            "type",
            "oneOf",
            "properties",
            "required",
            "additionalProperties",
            "items",
            "enum",
            "const"
        ]
    );
    assert_eq!(
        dsh_core::tools::ANNOTATION_KEYWORDS,
        ["description", "title", "default", "examples"]
    );
    assert_eq!(
        dsh_core::tools::CONSTRAINT_KEYWORDS.len() + dsh_core::tools::ANNOTATION_KEYWORDS.len(),
        12,
        "8 constraints + 4 annotations"
    );
    assert_eq!(
        dsh_core::tools::SCHEMA_TYPES,
        ["object", "array", "string", "number", "integer", "boolean", "null"]
    );

    // 12 个关键字各一条正例。
    let positives: Vec<(&str, Value)> = vec![
        ("type", json!({"type": "string"})),
        (
            "oneOf",
            json!({"oneOf": [{"type": "string"}, {"type": "number"}]}),
        ),
        (
            "properties",
            json!({"type": "object", "properties": {"a": {"type": "string"}}}),
        ),
        (
            "required",
            json!({"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]}),
        ),
        (
            "additionalProperties",
            json!({"type": "object", "properties": {"a": {"type": "string"}}, "additionalProperties": false}),
        ),
        (
            "items",
            json!({"type": "array", "items": {"type": "string"}}),
        ),
        ("enum", json!({"type": "string", "enum": ["a", "b"]})),
        ("const", json!({"type": "string", "const": "a"})),
        (
            "description",
            json!({"type": "string", "description": "a string"}),
        ),
        ("title", json!({"type": "string", "title": "A"})),
        ("default", json!({"type": "string", "default": "a"})),
        (
            "examples",
            json!({"type": "string", "examples": ["a", "b"]}),
        ),
    ];
    for (keyword, schema) in &positives {
        assert!(
            schema.get(*keyword).is_some(),
            "the positive case carries the {keyword} keyword"
        );
        assert_eq!(
            assert_supported_schema(schema),
            Ok(()),
            "keyword {keyword} must be supported"
        );
    }
    // 注解-only 的节点也合法（任意无损 JSON 的形式）。
    assert_eq!(
        assert_supported_schema(&json!({"description": "anything"})),
        Ok(())
    );

    // 负例：多余关键字（pattern / $ref / allOf）与 oneOf 同级冲突 —— 每条违规带 路径.关键字。
    let pattern = assert_supported_schema(&json!({
        "type": "object",
        "properties": {"a": {"type": "string", "pattern": "^a"}}
    }))
    .expect_err("pattern is outside the closed keyword set");
    assert_eq!(pattern.len(), 1);
    assert!(
        pattern[0].starts_with("schema.properties.a.pattern "),
        "the violation names 路径.关键字: {}",
        pattern[0]
    );
    assert!(pattern[0].contains("is not a supported keyword"));

    let reference = assert_supported_schema(&json!({
        "type": "object",
        "properties": {"a": {"$ref": "#/defs/a"}}
    }))
    .expect_err("$ref is outside the closed keyword set");
    assert_eq!(reference.len(), 1);
    assert!(
        reference[0].starts_with("schema.properties.a.$ref "),
        "the violation names 路径.关键字: {}",
        reference[0]
    );

    let all_of = assert_supported_schema(&json!({
        "type": "object",
        "allOf": [{"type": "object"}]
    }))
    .expect_err("allOf is outside the closed keyword set");
    assert_eq!(all_of.len(), 1);
    assert!(
        all_of[0].starts_with("schema.allOf "),
        "the violation names 路径.关键字: {}",
        all_of[0]
    );

    let one_of_sibling = assert_supported_schema(&json!({
        "oneOf": [{"type": "string"}, {"type": "number"}],
        "properties": {"a": {"type": "string"}}
    }))
    .expect_err("oneOf beside properties is rejected");
    assert_eq!(
        one_of_sibling,
        vec!["schema.properties is not supported beside oneOf".to_string()]
    );

    // 构造期：`try_define_tool` 把 schema 违约落成 `UnsupportedSchema`，消息逐条带 路径.关键字。
    let fault = try_define_tool(
        "bad-params",
        "d",
        json!({"type": "object", "properties": {"a": {"type": "string", "pattern": "^a"}}}),
        echo_output(),
        Rc::new(SuccessBody),
    )
    .expect_err("unsupported parameters schema must fail construction");
    match &fault {
        ToolFault::UnsupportedSchema { violations } => {
            assert_eq!(violations.len(), 1);
            assert!(violations[0].starts_with("schema.properties.a.pattern "));
        }
        other => panic!("expected UnsupportedSchema, got {other:?}"),
    }
    let message = fault.to_string();
    assert!(
        message.starts_with("unsupported JSON schema: "),
        "the fault message keeps the upstream envelope: {message}"
    );
    assert!(
        message.contains("schema.properties.a.pattern"),
        "the fault message carries 路径.关键字: {message}"
    );
    assert_eq!(
        ToolErrorCode::UnsupportedSchema.as_str(),
        "UNSUPPORTED_SCHEMA"
    );

    let bad_output = ToolOutputDefinition::new(
        json!({"type": "object", "$ref": "#/defs/out"}),
        |_args, _value| Vec::<ContentBlock>::new(),
    );
    let fault = try_define_tool(
        "bad-output",
        "d",
        echo_parameters(),
        bad_output,
        Rc::new(SuccessBody),
    )
    .expect_err("unsupported output schema must fail construction");
    assert!(matches!(fault, ToolFault::UnsupportedSchema { .. }));
    assert!(fault.to_string().contains("schema.$ref"));
}

// ---- P105-B5：值校验的违规顺序（写死期望表） ----

/// P105-B5：`type` / `enum` / `const` / `required` / `additionalProperties` / `items` /
/// `oneOf` 各一条；嵌套违规按「先父后子、先键序后数组下标」给出（写死期望表）。
#[test]
fn p105_b5_validate_value() {
    // 单个关键字的违规。
    assert_eq!(
        validate_value(&json!({"type": "string"}), &json!({"a": 1}), "value"),
        vec!["\"value\" must be a string".to_string()]
    );
    assert_eq!(
        validate_value(
            &json!({"type": "string", "enum": ["a", "b"]}),
            &json!("c"),
            "value"
        ),
        vec!["\"value\" must be one of [\"a\",\"b\"]".to_string()]
    );
    assert_eq!(
        validate_value(
            &json!({"type": "string", "const": "a"}),
            &json!("b"),
            "value"
        ),
        vec!["\"value\" must be \"a\"".to_string()]
    );
    assert_eq!(
        validate_value(
            &json!({"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]}),
            &json!({}),
            "value"
        ),
        vec!["missing required property \"value.a\"".to_string()]
    );
    assert_eq!(
        validate_value(
            &json!({"type": "object", "properties": {"a": {"type": "string"}}, "additionalProperties": false}),
            &json!({"a": "ok", "b": 1}),
            "value"
        ),
        vec!["\"value.b\" is not a declared property (additionalProperties: false)".to_string()]
    );
    assert_eq!(
        validate_value(
            &json!({"type": "array", "items": {"type": "number"}}),
            &json!(["x", 2, "y"]),
            "value"
        ),
        vec![
            "\"value[0]\" must be a number".to_string(),
            "\"value[2]\" must be a number".to_string(),
        ]
    );
    assert_eq!(
        validate_value(
            &json!({"oneOf": [{"type": "string"}, {"type": "number"}]}),
            &json!(true),
            "value"
        ),
        vec!["\"value\" must match exactly one oneOf branch (matched 0)".to_string()]
    );
    assert_eq!(
        validate_value(
            &json!({"oneOf": [{"type": "string"}, {"type": "number"}]}),
            &json!("a"),
            "value"
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        validate_value(
            &json!({"oneOf": [{"type": "number"}, {"type": "integer"}]}),
            &json!(1),
            "value"
        ),
        vec!["\"value\" must match exactly one oneOf branch (matched 2)".to_string()]
    );

    // 整数只收整数值（1.0 是整数值；1.5 不是）。
    assert_eq!(
        validate_value(&json!({"type": "integer"}), &json!(1.0), "value"),
        Vec::<String>::new()
    );
    assert_eq!(
        validate_value(&json!({"type": "integer"}), &json!(1.5), "value"),
        vec!["\"value\" must be an integer".to_string()]
    );

    // 嵌套违规：先父后子、先键序（字典序：alpha → delta → gamma）后数组下标。
    let schema = json!({
        "type": "object",
        "properties": {
            "alpha": {
                "type": "object",
                "properties": {"beta": {"type": "integer"}},
                "required": ["beta"],
                "additionalProperties": false
            },
            "delta": {"type": "string", "enum": ["x", "y"]},
            "gamma": {"type": "array", "items": {"type": "string"}}
        },
        "required": ["alpha", "delta"],
        "additionalProperties": false
    });
    let value = json!({
        "alpha": {"beta": 1.5, "extra": true},
        "gamma": [1, "ok", 2],
        "unexpected": null
    });
    let expected = vec![
        // 根上的 required 先于子节点（父先于子）。
        "missing required property \"value.delta\"".to_string(),
        // alpha 子树：beta 先于 additionalProperties 尾检查。
        "\"value.alpha.beta\" must be an integer".to_string(),
        "\"value.alpha.extra\" is not a declared property (additionalProperties: false)"
            .to_string(),
        // gamma 数组：按数组下标升序（0 → 2）。
        "\"value.gamma[0]\" must be a string".to_string(),
        "\"value.gamma[2]\" must be a string".to_string(),
        // 根上的 additionalProperties 在所有子节点之后。
        "\"value.unexpected\" is not a declared property (additionalProperties: false)".to_string(),
    ];
    assert_eq!(validate_value(&schema, &value, "value"), expected);

    // 合法值没有违规。
    let valid = json!({
        "alpha": {"beta": 2},
        "delta": "x",
        "gamma": ["ok"]
    });
    assert_eq!(
        validate_value(&schema, &valid, "value"),
        Vec::<String>::new()
    );

    // 空根：诊断路径写作 arguments；对象属性路径不带前缀（上游 diagnosticPath / propertyPath）。
    assert_eq!(
        validate_value(&json!({"type": "string"}), &json!(1), ""),
        vec!["\"arguments\" must be a string".to_string()]
    );
    assert_eq!(
        validate_value(
            &json!({"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]}),
            &json!({}),
            ""
        ),
        vec!["missing required property \"a\"".to_string()]
    );
}

// ---- P105-B29：参数整形 ----

/// P105-B29：`shape_arguments` 空串 ⇒ `{}`；`{"a":1}` ⇒ 对象；`"{oops"` ⇒ 字符串 `"{oops"`
/// （工具拿到原文）；非无损 JSON 被 0a 的门拒绝（`validate_arguments`，策略前判，管线接线在 T3）。
#[test]
fn p105_b29_argument_snapshot() {
    assert_eq!(shape_arguments(""), json!({}));
    assert_eq!(shape_arguments("{\"a\":1}"), json!({"a": 1}));
    assert_eq!(shape_arguments("{oops"), Value::String("{oops".to_string()));
    // 合法 JSON 一律原值（不只对象）；空白串不是合法 JSON，保留原文。
    assert_eq!(shape_arguments("[1, 2]"), json!([1, 2]));
    assert_eq!(shape_arguments("null"), json!(null));
    assert_eq!(shape_arguments("42"), json!(42));
    assert_eq!(shape_arguments("   "), Value::String("   ".to_string()));

    // 工具拿到的就是整形后的值：坏 JSON 是一个字符串值（原文）。
    assert_eq!(shape_arguments("{oops").as_str(), Some("{oops"));

    // 整形后的三个分支都是无损 JSON：0a 的门放行。
    for raw in ["", "{\"a\":1}", "{oops"] {
        assert_eq!(
            validate_arguments(&shape_arguments(raw)),
            Ok(()),
            "shaped arguments for {raw:?} pass the 0a gate"
        );
    }

    // 非无损 JSON（负零）⇒ 0a 门拒绝：规范失败文案逐字同上游，info 为 None。
    assert!(!is_lossless_json(&json!(-0.0)));
    let failure = validate_arguments(&json!(-0.0)).expect_err("negative zero is not lossless JSON");
    assert_eq!(
        failure,
        ToolFailure::new("tool execution arguments must be losslessly JSON-serializable")
    );
    assert_eq!(failure.info, None);

    // 嵌套无损 JSON 照常放行。
    assert!(is_lossless_json(&json!({"a": [1, 2.5, "x", null, true]})));

    // 步声明夹具：声明按定义身份钉住（同名另一份对象不算声明）。
    let declared: Rc<ToolDefinition> = Rc::new(success_tool("echo"));
    let other_same_name: Rc<ToolDefinition> = Rc::new(success_tool("echo"));
    let declarations = step_declarations(vec![declared.clone()]);
    assert!(declarations.declares(&declared));
    assert!(!declarations.declares(&other_same_name));
    assert_eq!(
        declarations
            .declared("echo")
            .map(|entry| entry.name.clone()),
        Some("echo".to_string())
    );
    assert!(declarations.declared("missing").is_none());
    assert_eq!(declarations.declarations().len(), 1);

    // 规范结果构造的值形状（六个构造之一的 aborted 形态：失败没有 value）。
    let aborted = aborted_result(Vec::new());
    assert!(aborted.is_error());
    assert_eq!(aborted.value(), None);
    let outcome: ToolOutcome = aborted;
    let failure = outcome
        .into_failure()
        .expect("aborted is a failure outcome");
    assert_eq!(failure.failure.message, "tool call aborted");
    assert_eq!(
        failure.failure.info,
        Some(ToolErrorInfo::new("AbortError", "ABORTED"))
    );
    assert_eq!(
        failure.content,
        vec![text_block("Error: tool call aborted")]
    );
}
