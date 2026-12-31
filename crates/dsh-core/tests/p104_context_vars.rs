//! P1-04 / T1 的值层与纯算法面账本用例（方案 §9.1 / 附录 A）。
//!
//! 三个逐字对账本的用例名（T7 登记账本时按名比对）：
//! `p104_b14_interpolation_faults` / `p104_b15_render_prompt` / `p104_b16_context_snapshot`。
//!
//! 其余用例名字面不带 `p104_b<n>_` 前缀（各自的账本行归 T2 / T4 / T5），承的是 T1 卡面的值层契约：
//! `PromptFault` 19 变体与文案、33 + 8 的名字与数字表 + UTF-16 码元名序、有序变量表、工具序纯决策、
//! 准入判定表（§6.9 第一层）、`source.sections` 读写，以及值层 / 纯算法层的源码断言。
//!
//! 全部用例**不装任何插件**（`system-prompt` 的服务面还没落，纯值进值出）。

mod support;

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use dsh_core::error::{DshError, ErrorCode};
use dsh_core::system_prompt::admission::{
    assemble_system_admission, assert_distinct_sections, section_replaced_notice,
    section_retired_notice, supersession_notice, SystemAdmission, SystemPromptSource, COMPLETE_KEY,
    RESET_KEY, SECTIONS_KEY, SECTION_REPLACED_DEFAULT, SECTION_RETIRED_DEFAULT,
    SUPERSESSION_COMPLETE, SUPERSESSION_NONE, SUPERSESSION_SECTIONS, SYSTEM_PROMPT_SOURCE_KIND,
};
use dsh_core::system_prompt::context::{PromptKind, PromptOwner};
use dsh_core::system_prompt::fault::{
    duplicate_context_message, duplicate_section_message, duplicate_variable_message,
    empty_retirement_message, invalid_variable_name_message, invalid_variable_reference_message,
    malformed_variable_group_message, multiple_complete_message, non_finite_order_message,
    reserved_tool_name_message, tool_order_duplicate_message, tool_order_missing_rest_message,
    tool_order_unknown_message, unknown_section_order_message, unknown_variable_message,
    variable_reference, variable_without_value_message, PromptFault, EMPTY_SECTION_NAME_MESSAGE,
    VARIABLE_NAME_PATTERN,
};
use dsh_core::system_prompt::order::{
    compare_names, compare_section_order, get_context_order, get_section_order, PromptContextOrder,
    PromptSectionOrder,
};
use dsh_core::system_prompt::render::{
    interpolate, join_context_sections, render_context_sections, render_context_snapshot,
    render_prompt, CONTEXT_SNAPSHOT_HEADER,
};
use dsh_core::system_prompt::tool_order::{order_tools, validate_tool_order, TOOL_ORDER_REST};
use dsh_core::system_prompt::values::{PromptVariables, RenderedSection, SectionState};
use dsh_core::values::{ContentBlock, Message, MessageId, MessageRole, MessageSource, ToolSchema};
use serde_json::{json, Map as JsonMap, Value as JsonValue};
use support::prompt::{
    admissions, assembled, assembled_context, assembly, committed, ordered_section, prompt_context,
    rendered_active, rendered_retired, section, tool_schema, variables,
};

// ---- P104-B14：严格插值的四类报错 + 孤立 `{{` + 不二次扫描 ----

/// P104-B14：四类报错各一条**整串**断言（文案照方案 §5.6 逐字）；孤立 `{{` 保持字面；
/// `{{constructor}}` 按未知变量（原型链不算变量）；替换值里的 `{{sneaky}}` 不再二次替换。
#[test]
fn p104_b14_interpolation_faults() {
    let owner = PromptOwner::section("s");
    let vars = variables(&[("model", Some("m"))]);

    // 一：`{{` 之后还有 `}}`，但这一段不成组（内含 `{`）⇒ MalformedVariableGroup。
    let err = interpolate("x {{a{b}} y", &vars, &owner).expect_err("a mangled group must fail");
    assert!(
        matches!(err, PromptFault::MalformedVariableGroup { .. }),
        "got {err:?}"
    );
    assert_eq!(
        err.to_string(),
        "malformed prompt variable reference at \"{{a{b}} y…\" in section \"s\" (references are complete simple {{name}} groups)"
    );
    assert_eq!(
        err.to_string(),
        malformed_variable_group_message(&owner, "{{a{b}} y")
    );

    // 二：成组但名字不合 /^[a-z][a-z0-9_]*$/（`{{ model }}` 与 `{{}}`）⇒ InvalidVariableReference。
    let err = interpolate("on {{ model }}", &vars, &owner).expect_err("inner spaces must fail");
    assert!(
        matches!(err, PromptFault::InvalidVariableReference { .. }),
        "got {err:?}"
    );
    assert_eq!(
        err.to_string(),
        "malformed prompt variable reference \"{{ model }}\" in section \"s\" (variable names match /^[a-z][a-z0-9_]*$/)"
    );
    assert_eq!(
        err.to_string(),
        format!("malformed prompt variable reference \"{{{{ model }}}}\" in section \"s\" (variable names match {VARIABLE_NAME_PATTERN})")
    );
    assert_eq!(
        err.to_string(),
        invalid_variable_reference_message(&owner, " model ")
    );
    let empty_name = interpolate("a {{}} b", &vars, &owner).expect_err("{{}} is malformed");
    assert_eq!(
        empty_name.to_string(),
        "malformed prompt variable reference \"{{}}\" in section \"s\" (variable names match /^[a-z][a-z0-9_]*$/)"
    );

    // 三：引用了没注册的变量 ⇒ UnknownVariable（附已注册清单；空则 `(none)`）。
    let persona = PromptOwner::section("persona");
    let err = interpolate("on {{modle}}", &vars, &persona).expect_err("unregistered name");
    assert!(
        matches!(err, PromptFault::UnknownVariable { .. }),
        "got {err:?}"
    );
    assert_eq!(
        err.to_string(),
        "unknown prompt variable \"{{modle}}\" in section \"persona\"; registered variables: model"
    );
    assert_eq!(
        err.to_string(),
        unknown_variable_message(&persona, "modle", &["model".to_string()])
    );
    let empty_table = PromptVariables::new();
    let err = interpolate("{{x}}", &empty_table, &owner).expect_err("no variables registered");
    assert_eq!(
        err.to_string(),
        "unknown prompt variable \"{{x}}\" in section \"s\"; registered variables: (none)"
    );

    // `{{constructor}}` 按**未知变量**（原型链上的名字不是变量）。
    let err = interpolate("on {{constructor}}", &vars, &owner)
        .expect_err("prototype names are not variables");
    assert!(
        matches!(err, PromptFault::UnknownVariable { .. }),
        "got {err:?}"
    );
    assert_eq!(
        err.to_string(),
        "unknown prompt variable \"{{constructor}}\" in section \"s\"; registered variables: model"
    );

    // 四：注册了但本次没有值 ⇒ VariableWithoutValue。
    let unset = variables(&[("cwd", None)]);
    let err = interpolate("in {{cwd}}", &unset, &persona).expect_err("registered without a value");
    assert!(
        matches!(err, PromptFault::VariableWithoutValue { .. }),
        "got {err:?}"
    );
    assert_eq!(
        err.to_string(),
        "prompt variable \"{{cwd}}\" has no value for this assembly (section \"persona\")"
    );
    assert_eq!(
        err.to_string(),
        variable_without_value_message(&persona, "cwd")
    );

    // 孤立 `{{`：后面没有任何 `}}` 时保持字面（上游 spec 逐字）。
    assert_eq!(
        interpolate("shell ${X:-{{fallback} stays", &empty_table, &owner)
            .expect("lone {{ is literal"),
        "shell ${X:-{{fallback} stays"
    );
    assert_eq!(
        interpolate("a {{ b", &empty_table, &owner).expect("lone {{ is literal"),
        "a {{ b"
    );

    // 替换值不再二次扫描（值里的 `{{sneaky}}` 保持字面）。
    let sneaky = variables(&[("model", Some("literal {{sneaky}} inside"))]);
    assert_eq!(
        interpolate("v = {{model}}!", &sneaky, &owner)
            .expect("substituted values are not rescanned"),
        "v = literal {{sneaky}} inside!"
    );

    // 其余：正常替换 + 成组之后继续扫描（多个引用）。
    let both = variables(&[("a", Some("A")), ("b", Some("B"))]);
    assert_eq!(
        interpolate("[{{a}}|{{b}}]", &both, &owner).expect("two groups"),
        "[A|B]"
    );
    assert_eq!(
        interpolate("no groups here", &both, &owner).expect("no groups"),
        "no groups here"
    );
}

// ---- P104-B15：renderPrompt 的过滤 / trim / 连接 ----

/// P104-B15：上游 spec「trims rendered sections and filters whitespace-only text from renderPrompt」逐字；
/// 段间恰两个换行、段内部空白保留、纯空白段被丢、全空 ⇒ ''、`retire` 的段不出现。
#[test]
fn p104_b15_render_prompt() {
    let mut sections = vec![
        assembled("empty", 0.0, ""),
        assembled("blank", 1.0, " \n\t "),
        assembled("real", 2.0, " \ncontent  inside\n\nnext line\t "),
        assembled("variable", 3.0, "{{value}}"),
        assembled("literal", 4.0, " {{value}} "),
    ];
    sections[4].interpolate = false;
    let vars = variables(&[("value", Some("  interpolated \n"))]);
    let rendered = render_prompt(&assembly(sections, vec![], vars)).expect("no faults");
    assert_eq!(
        rendered,
        "content  inside\n\nnext line\n\ninterpolated\n\n{{value}}"
    );

    // 全空（含纯空白）⇒ 空串。
    let all_empty = assembly(
        vec![assembled("a", 0.0, ""), assembled("b", 1.0, "   ")],
        vec![],
        PromptVariables::new(),
    );
    assert_eq!(render_prompt(&all_empty).expect("no faults"), "");

    // retire 的段不出现，也不参与插值（未注册变量不报错）。
    let mut retired = assembled("gone", 0.0, "{{nope}}");
    retired.retire = true;
    let with_retired = assembly(
        vec![retired, assembled("keep", 1.0, "hi")],
        vec![],
        PromptVariables::new(),
    );
    assert_eq!(
        render_prompt(&with_retired).expect("retired sections are filtered first"),
        "hi"
    );

    // 段间恰两个换行；顺序即 sections 的顺序（装配已排好）。
    let joined = assembly(
        vec![assembled("a", 0.0, "a"), assembled("b", 1.0, "b")],
        vec![],
        PromptVariables::new(),
    );
    assert_eq!(render_prompt(&joined).expect("no faults"), "a\n\nb");

    // `interpolate: false` 的段原样（除去首尾空白）——即便变量已注册。
    let mut literal = assembled("literal", 0.0, "  {{model}}  ");
    literal.interpolate = false;
    let literal_assembly = assembly(vec![literal], vec![], variables(&[("model", Some("m"))]));
    assert_eq!(
        render_prompt(&literal_assembly).expect("no faults"),
        "{{model}}"
    );
}

// ---- P104-B16：renderContextSections / joinContextSections / 快照头 ----

/// P104-B16：快照头逐字；没有活跃 context ⇒ ''（不是只有头）；空 text 被过滤（**不 trim**）；
/// `interpolate: false` 原样；插值失败归到 context。
#[test]
fn p104_b16_context_snapshot() {
    assert_eq!(
        CONTEXT_SNAPSHOT_HEADER,
        "Current runtime context. This snapshot supersedes earlier runtime-context snapshots."
    );

    // 没有活跃 context ⇒ 分段空、快照是空串（不是只有头）。
    let empty = assembly(vec![], vec![], PromptVariables::new());
    assert_eq!(
        render_context_sections(&empty).expect("no faults"),
        Vec::new()
    );
    assert_eq!(render_context_snapshot(&empty).expect("no faults"), "");
    assert_eq!(join_context_sections(&[]), "");

    // 离线字面量保留 + 插值 + 归因 + 快照头（上游 spec 逐字）。
    let literal = "/workspace/{{project}}/{{unregistered}}/{{malformed-name}}";
    let mut contexts = vec![
        assembled_context("literal", literal),
        assembled_context("template", "{{project}}"),
        assembled_context("default", "{{project}}"),
    ];
    contexts[0].interpolate = false;
    let snapshot_assembly = assembly(
        vec![],
        contexts,
        variables(&[("project", Some("expanded"))]),
    );
    let sections = render_context_sections(&snapshot_assembly).expect("literal keeps its text");
    assert_eq!(sections.len(), 3);
    assert_eq!(sections[0].name, "literal");
    assert_eq!(sections[0].text, literal);
    assert_eq!(sections[1].name, "template");
    assert_eq!(sections[1].text, "expanded");
    assert_eq!(sections[2].text, "expanded");
    let expected = format!("{CONTEXT_SNAPSHOT_HEADER}\n\n{literal}\n\nexpanded\n\nexpanded");
    assert_eq!(join_context_sections(&sections), expected);
    assert_eq!(
        render_context_snapshot(&snapshot_assembly).expect("no faults"),
        expected
    );

    // 空 text 被过滤；纯空白不 trim（留在快照里）。
    let filtered = assembly(
        vec![],
        vec![
            assembled_context("empty", ""),
            assembled_context("blank", "  "),
        ],
        PromptVariables::new(),
    );
    let sections = render_context_sections(&filtered).expect("no faults");
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].name, "blank");
    assert_eq!(sections[0].text, "  ");
    assert_eq!(
        join_context_sections(&sections),
        format!("{CONTEXT_SNAPSHOT_HEADER}\n\n  ")
    );

    // 插值失败归到 context（kind = context）。
    let bad = assembly(
        vec![],
        vec![assembled_context("policy", "Mode: {{missing}}.")],
        PromptVariables::new(),
    );
    let err = render_context_snapshot(&bad).expect_err("a missing variable must fail");
    assert!(
        matches!(err, PromptFault::UnknownVariable { .. }),
        "got {err:?}"
    );
    assert_eq!(
        err.to_string(),
        "unknown prompt variable \"{{missing}}\" in context \"policy\"; registered variables: (none)"
    );

    // 已注册变量在 context 里照常替换（插值默认开）。
    let ok = assembly(
        vec![],
        vec![assembled_context("policy", "Mode: {{mode}}.")],
        variables(&[("mode", Some("read-only"))]),
    );
    assert_eq!(
        render_context_snapshot(&ok).expect("no faults"),
        format!("{CONTEXT_SNAPSHOT_HEADER}\n\nMode: read-only.")
    );
}

// ---- 文案面：PromptFault 的 19 个变体 + 常量 + Display / Error ----

/// 变体名（给「19 个变体都在」的集合断言用；`_` 臂只是 `#[non_exhaustive]` 对外部 crate 的要求）。
fn variant_name(fault: &PromptFault) -> &'static str {
    match fault {
        PromptFault::NonFiniteOrder { .. } => "NonFiniteOrder",
        PromptFault::EmptyRetirement { .. } => "EmptyRetirement",
        PromptFault::InvalidVariableName { .. } => "InvalidVariableName",
        PromptFault::DuplicateContext { .. } => "DuplicateContext",
        PromptFault::DuplicateVariable { .. } => "DuplicateVariable",
        PromptFault::MultipleComplete { .. } => "MultipleComplete",
        PromptFault::ReservedToolName { .. } => "ReservedToolName",
        PromptFault::ToolOrderDuplicate { .. } => "ToolOrderDuplicate",
        PromptFault::ToolOrderMissingRest { .. } => "ToolOrderMissingRest",
        PromptFault::ToolOrderUnknown { .. } => "ToolOrderUnknown",
        PromptFault::EmptySectionName => "EmptySectionName",
        PromptFault::DuplicateSection { .. } => "DuplicateSection",
        PromptFault::MalformedVariableGroup { .. } => "MalformedVariableGroup",
        PromptFault::InvalidVariableReference { .. } => "InvalidVariableReference",
        PromptFault::UnknownVariable { .. } => "UnknownVariable",
        PromptFault::VariableWithoutValue { .. } => "VariableWithoutValue",
        PromptFault::UnknownSectionOrder { .. } => "UnknownSectionOrder",
        PromptFault::Invariant { .. } => "Invariant",
        PromptFault::Session(_) => "Session",
        _ => "unlisted",
    }
}

/// `PromptFault`：19 个变体各一条 `Display` 整串断言（§5.6 逐字）、文案常量与文案函数对得上、
/// `std::error::Error` + `Session` 变体保留内层码与文案。
#[test]
fn p104_fault_surface() {
    let owner = PromptOwner::section("s");
    let cases: Vec<(PromptFault, &str)> = vec![
        (
            PromptFault::non_finite_order(PromptKind::Section, "bad"),
            "prompt section \"bad\" order must be a finite number",
        ),
        (
            PromptFault::non_finite_order(PromptKind::Context, "bad"),
            "prompt context \"bad\" order must be a finite number",
        ),
        (
            PromptFault::empty_retirement("s"),
            "retirement for prompt section \"s\" requires nonempty literal text",
        ),
        (
            PromptFault::invalid_variable_name("Not Valid"),
            "invalid prompt variable name \"Not Valid\" (must match /^[a-z][a-z0-9_]*$/)",
        ),
        (
            PromptFault::DuplicateContext {
                name: "c".to_string(),
                scoped: false,
            },
            "prompt context \"c\" is already registered (for a per-agent override, register through that agent's `agent.ctx` instead)",
        ),
        (
            PromptFault::DuplicateContext {
                name: "c".to_string(),
                scoped: true,
            },
            "prompt context \"c\" is already registered in this scope",
        ),
        (
            PromptFault::DuplicateVariable {
                name: "v".to_string(),
                scoped: false,
            },
            "prompt variable \"v\" is already registered (for a per-agent value, register through that agent's `agent.ctx` instead)",
        ),
        (
            PromptFault::DuplicateVariable {
                name: "v".to_string(),
                scoped: true,
            },
            "prompt variable \"v\" is already registered in this scope",
        ),
        (
            PromptFault::MultipleComplete {
                names: vec!["a".to_string(), "b".to_string()],
            },
            "multiple complete prompt sections are active: \"a\", \"b\"",
        ),
        (
            PromptFault::ReservedToolName {
                name: TOOL_ORDER_REST.to_string(),
            },
            "tool provider returned reserved tool name \"<unlisted-tools>\" (reserved for toolOrder's rest entry)",
        ),
        (
            PromptFault::ToolOrderDuplicate {
                name: "bash".to_string(),
            },
            "toolOrder lists \"bash\" more than once",
        ),
        (
            PromptFault::ToolOrderMissingRest {
                rest: TOOL_ORDER_REST.to_string(),
            },
            "toolOrder must contain the \"<unlisted-tools>\" rest entry (where unlisted tools are inserted)",
        ),
        (
            PromptFault::ToolOrderUnknown {
                names: vec!["ghost".to_string()],
                known: Vec::new(),
            },
            "toolOrder lists unregistered tool \"ghost\"; known tools: (none)",
        ),
        (
            PromptFault::ToolOrderUnknown {
                names: vec!["ghost".to_string(), "wraith".to_string()],
                known: vec!["todo_write".to_string(), "bash".to_string()],
            },
            "toolOrder lists unregistered tools \"ghost\", \"wraith\"; known tools: bash, todo_write",
        ),
        (PromptFault::EmptySectionName, EMPTY_SECTION_NAME_MESSAGE),
        (
            PromptFault::DuplicateSection {
                name: "d".to_string(),
            },
            "duplicate assembled prompt section \"d\"",
        ),
        (
            PromptFault::MalformedVariableGroup {
                owner: owner.clone(),
                at: "{{a".to_string(),
            },
            "malformed prompt variable reference at \"{{a…\" in section \"s\" (references are complete simple {{name}} groups)",
        ),
        (
            PromptFault::InvalidVariableReference {
                owner: owner.clone(),
                name: " model ".to_string(),
            },
            "malformed prompt variable reference \"{{ model }}\" in section \"s\" (variable names match /^[a-z][a-z0-9_]*$/)",
        ),
        (
            PromptFault::UnknownVariable {
                owner: owner.clone(),
                name: "x".to_string(),
                registered: vec!["a".to_string(), "b".to_string()],
            },
            "unknown prompt variable \"{{x}}\" in section \"s\"; registered variables: a, b",
        ),
        (
            PromptFault::VariableWithoutValue {
                owner: owner.clone(),
                name: "cwd".to_string(),
            },
            "prompt variable \"{{cwd}}\" has no value for this assembly (section \"s\")",
        ),
        (
            PromptFault::UnknownSectionOrder {
                tool: "t".to_string(),
                name: "NOPE".to_string(),
            },
            "guidance for tool \"t\" names unknown prompt section order \"NOPE\"",
        ),
        (
            PromptFault::Invariant {
                message: "system-prompt/assemble next was called more than once".to_string(),
            },
            "system-prompt/assemble next was called more than once",
        ),
    ];
    for (fault, expected) in &cases {
        assert_eq!(fault.to_string(), *expected, "Display of {fault:?}");
        let as_error: &dyn std::error::Error = fault;
        assert_eq!(as_error.to_string(), *expected);
        assert_ne!(
            variant_name(fault),
            "unlisted",
            "unlisted variant: {fault:?}"
        );
    }
    // 19 个变体都在（前面已逐条覆盖 18 个无载荷的 + 下面的 Session）。
    let mut names: Vec<&'static str> = cases.iter().map(|(fault, _)| variant_name(fault)).collect();
    let inner = DshError::new(ErrorCode::LogCorrupt, "systemSections: boom");
    let wrapped = PromptFault::Session(inner.clone());
    names.push(variant_name(&wrapped));
    names.sort_unstable();
    names.dedup();
    assert_eq!(
        names.len(),
        19,
        "PromptFault covers exactly 19 variants: {names:?}"
    );

    // Session 变体转印内层（保留原码 + 文案），source() 可追。
    assert_eq!(wrapped.to_string(), inner.to_string());
    assert!(std::error::Error::source(&wrapped).is_some());
    assert_eq!(
        PromptFault::Invariant {
            message: "x".to_string()
        }
        .clone(),
        PromptFault::invariant("x")
    );
    // Session 变体不等于别的变体（PartialEq 可用）。
    assert_ne!(wrapped, PromptFault::invariant("systemSections: boom"));

    // 文案常量与文案函数对得上（用例断言常量，不手抄）。
    assert_eq!(
        EMPTY_SECTION_NAME_MESSAGE,
        "assembled prompt section name must be nonempty"
    );
    assert_eq!(VARIABLE_NAME_PATTERN, "/^[a-z][a-z0-9_]*$/");
    assert_eq!(variable_reference("model"), "{{model}}");
    assert_eq!(
        non_finite_order_message(PromptKind::Section, "bad"),
        "prompt section \"bad\" order must be a finite number"
    );
    assert_eq!(
        empty_retirement_message("s"),
        "retirement for prompt section \"s\" requires nonempty literal text"
    );
    assert_eq!(
        invalid_variable_name_message("Not Valid"),
        "invalid prompt variable name \"Not Valid\" (must match /^[a-z][a-z0-9_]*$/)",
    );
    assert_eq!(
        duplicate_context_message("c", false),
        "prompt context \"c\" is already registered (for a per-agent override, register through that agent's `agent.ctx` instead)",
    );
    assert_eq!(
        duplicate_context_message("c", true),
        "prompt context \"c\" is already registered in this scope"
    );
    assert_eq!(
        duplicate_variable_message("v", false),
        "prompt variable \"v\" is already registered (for a per-agent value, register through that agent's `agent.ctx` instead)",
    );
    assert_eq!(
        duplicate_variable_message("v", true),
        "prompt variable \"v\" is already registered in this scope"
    );
    assert_eq!(
        multiple_complete_message(&["a".to_string(), "b".to_string()]),
        "multiple complete prompt sections are active: \"a\", \"b\""
    );
    assert_eq!(
        reserved_tool_name_message(TOOL_ORDER_REST),
        "tool provider returned reserved tool name \"<unlisted-tools>\" (reserved for toolOrder's rest entry)"
    );
    assert_eq!(
        tool_order_duplicate_message("bash"),
        "toolOrder lists \"bash\" more than once"
    );
    assert_eq!(
        tool_order_missing_rest_message(TOOL_ORDER_REST),
        "toolOrder must contain the \"<unlisted-tools>\" rest entry (where unlisted tools are inserted)"
    );
    assert_eq!(
        tool_order_unknown_message(&["ghost".to_string()], &[]),
        "toolOrder lists unregistered tool \"ghost\"; known tools: (none)"
    );
    assert_eq!(
        duplicate_section_message("d"),
        "duplicate assembled prompt section \"d\""
    );
    assert_eq!(
        malformed_variable_group_message(&owner, "{{a"),
        "malformed prompt variable reference at \"{{a…\" in section \"s\" (references are complete simple {{name}} groups)"
    );
    assert_eq!(
        invalid_variable_reference_message(&owner, " model "),
        "malformed prompt variable reference \"{{ model }}\" in section \"s\" (variable names match /^[a-z][a-z0-9_]*$/)",
    );
    assert_eq!(
        unknown_variable_message(&owner, "x", &["a".to_string()]),
        "unknown prompt variable \"{{x}}\" in section \"s\"; registered variables: a"
    );
    assert_eq!(
        variable_without_value_message(&owner, "cwd"),
        "prompt variable \"{{cwd}}\" has no value for this assembly (section \"s\")"
    );
    assert_eq!(
        unknown_section_order_message("t", "NOPE"),
        "guidance for tool \"t\" names unknown prompt section order \"NOPE\""
    );
}

// ---- 段名表 33 / context 名表 8 / 码元名序 ----

/// 33 个段名位置与 8 个 context 名位置逐字（名字 + 数字，取自上游 `SECTION_ORDERS` / `CONTEXT_ORDERS`）、
/// 位置唯一、`from_name` 往返；名字比较按 **UTF-16 码元序**（`zeta` 在 `äther` 前 + 补充平面名字）；
/// 段排序 `f64::total_cmp` 再退化到名字。
#[test]
fn p104_order_tables_and_code_unit_names() {
    const SECTIONS: [(&str, f64); 33] = [
        ("HARNESS_IDENTITY", -1000.0),
        ("DEPLOYMENT_PERSONA_PREFIX", 0.0),
        ("BEHAVIOR_PROGRESS_UPDATES", 100.0),
        ("PLAN_POLICY", 500.0),
        ("TEAM_POLICY", 600.0),
        ("PTC_ONLY", 800.0),
        ("FILE_REFERENCE", 900.0),
        ("TOOL_BASH", 1000.0),
        ("TOOL_PWSH", 1010.0),
        ("TOOL_READ", 1100.0),
        ("TOOL_WRITE", 1200.0),
        ("TOOL_EDIT", 1300.0),
        ("TOOL_APPLY_PATCH", 1350.0),
        ("TOOL_GLOB", 1400.0),
        ("TOOL_GREP", 1500.0),
        ("TOOL_JOBS", 1600.0),
        ("TOOL_PTY", 1700.0),
        ("TOOL_PTY_PANEL", 1710.0),
        ("TOOL_WEB_SEARCH", 2000.0),
        ("TOOL_WEB_FETCH", 2100.0),
        ("TOOL_LSP", 2200.0),
        ("TOOL_SESSION_QUERY", 2300.0),
        ("TOOL_GOAL", 2400.0),
        ("TOOL_SCHEDULE", 2500.0),
        ("TOOL_SUBAGENT", 2800.0),
        ("TOOL_REPORT", 2900.0),
        ("TOOL_COMPUTER_USE", 3000.0),
        ("MCP_SERVERS", 3100.0),
        ("TOOLS_SDK", 5000.0),
        ("DELIVERABLE_FILE_REFERENCES", 9000.0),
        ("HARNESS_SOURCE", 10000.0),
        ("WEB_SURFACE", 10100.0),
        ("DEPLOYMENT_PERSONA_SUFFIX", 10200.0),
    ];
    assert_eq!(PromptSectionOrder::ALL.len(), 33, "33 section placements");
    for (index, order) in PromptSectionOrder::ALL.into_iter().enumerate() {
        assert_eq!(order.as_str(), SECTIONS[index].0);
        assert_eq!(order.order(), SECTIONS[index].1);
        assert_eq!(get_section_order(order), SECTIONS[index].1);
        assert_eq!(PromptSectionOrder::from_name(order.as_str()), Some(order));
    }
    let mut section_orders: Vec<f64> = PromptSectionOrder::ALL.iter().map(|o| o.order()).collect();
    section_orders.sort_by(|a, b| a.total_cmp(b));
    for pair in section_orders.windows(2) {
        assert!(
            pair[0] < pair[1],
            "33 section placements are unique: {pair:?}"
        );
    }
    assert_eq!(PromptSectionOrder::from_name("NOT_A_SECTION"), None);

    const CONTEXTS: [(&str, f64); 8] = [
        ("WORKING_DIRECTORY", 100.0),
        ("OTHER_DIRECTORIES", 105.0),
        ("SANDBOX_POLICY", 110.0),
        ("APPROVAL_POLICY", 115.0),
        ("SUBAGENT_DELEGATION", 120.0),
        ("HARNESS_SOURCE", 200.0),
        ("WEB_SURFACE", 210.0),
        ("PLUGIN_CLIS", 220.0),
    ];
    assert_eq!(PromptContextOrder::ALL.len(), 8, "8 context placements");
    for (index, order) in PromptContextOrder::ALL.into_iter().enumerate() {
        assert_eq!(order.as_str(), CONTEXTS[index].0);
        assert_eq!(order.order(), CONTEXTS[index].1);
        assert_eq!(get_context_order(order), CONTEXTS[index].1);
        assert_eq!(PromptContextOrder::from_name(order.as_str()), Some(order));
    }
    let mut context_orders: Vec<f64> = PromptContextOrder::ALL.iter().map(|o| o.order()).collect();
    context_orders.sort_by(|a, b| a.total_cmp(b));
    for pair in context_orders.windows(2) {
        assert!(
            pair[0] < pair[1],
            "8 context placements are unique: {pair:?}"
        );
    }
    assert_eq!(PromptContextOrder::from_name("WORKING_DIRECTORY "), None);

    // 表喂给注册值：位置一致（`section` / `context` 的链式构造面）。
    assert_eq!(
        ordered_section(
            PromptSectionOrder::HarnessIdentity,
            "harness:identity",
            "id"
        )
        .order,
        -1000.0
    );
    assert_eq!(
        prompt_context(PromptContextOrder::WorkingDirectory, "cwd", "x").order,
        100.0
    );

    // 码元名序：`zeta` 在 `äther` 前（z = 0x7A < ä = 0xE4）。
    assert_eq!(compare_names("zeta", "äther"), Ordering::Less);
    assert_eq!(compare_names("äther", "zeta"), Ordering::Greater);
    assert_eq!(compare_names("same", "same"), Ordering::Equal);
    assert_eq!(compare_names("a", "ab"), Ordering::Less);

    // 补充平面名字：U+20000 在 UTF-16 里以代理 0xD840 开头，排在 U+FFFF 之前；
    // 而 `str` 的序（UTF-8 字节 / 标量值）正相反（F0 A0 80 80 > EF BF BF）——两条口径在这一对上分得开。
    assert_eq!(compare_names("\u{20000}", "\u{ffff}"), Ordering::Less);
    assert_eq!(compare_names("\u{ffff}", "\u{20000}"), Ordering::Greater);
    assert!(
        "\u{ffff}" < "\u{20000}",
        "str::cmp is UTF-8 / scalar order and disagrees with UTF-16 code-unit order on this pair"
    );

    // 同 order 的段按码元名序排（与注册顺序无关）。
    let mut sorted = [("äther", 10.0_f64), ("zeta", 10.0_f64)];
    sorted.sort_by(|a, b| compare_section_order(a.1, a.0, b.1, b.0));
    assert_eq!(
        sorted.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        vec!["zeta", "äther"]
    );
    let mut reversed = [("zeta", 10.0_f64), ("äther", 10.0_f64)];
    reversed.sort_by(|a, b| compare_section_order(a.1, a.0, b.1, b.0));
    assert_eq!(
        reversed.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        vec!["zeta", "äther"]
    );
    // 数值不同按 total_cmp（NaN 也有确定位置），同名再退化到名字。
    assert_eq!(
        compare_section_order(f64::NAN, "a", 0.0, "b"),
        f64::NAN.total_cmp(&0.0)
    );
    assert_eq!(compare_section_order(1.0, "b", 1.0, "a"), Ordering::Greater);
    assert_eq!(compare_section_order(0.0, "a", 1.0, "b"), Ordering::Less);
}

// ---- 有序变量表 ----

/// `PromptVariables` 有序（重复赋值原位改值）；`registered variables:` 清单按插入序输出；
/// 段 / context 注册值的链式构造面（默认值 + 设值）。
#[test]
fn p104_variables_ordered() {
    let mut table = PromptVariables::new();
    table.insert("a", Some("1".to_string()));
    table.insert("b", Some("2".to_string()));
    table.insert("c", None);
    // 重复赋值原位改值：键位不动。
    table.insert("b", Some("22".to_string()));
    assert_eq!(table.names().collect::<Vec<_>>(), vec!["a", "b", "c"]);
    assert_eq!(table.get("b"), Some(&Some("22".to_string())));
    assert_eq!(table.get("c"), Some(&None));
    assert_eq!(table.get("missing"), None);
    assert!(table.contains_key("c"));
    assert_eq!(table.len(), 3);
    assert!(!table.is_empty());
    assert_eq!(
        table.iter().collect::<Vec<_>>(),
        vec![("a", Some("1")), ("b", Some("22")), ("c", None)]
    );
    assert!(PromptVariables::new().is_empty());

    // 报错的已知清单按插入序（首次注册序）。
    let owner = PromptOwner::section("s");
    let err = interpolate("{{nope}}", &table, &owner).expect_err("missing variable");
    assert_eq!(
        err.to_string(),
        "unknown prompt variable \"{{nope}}\" in section \"s\"; registered variables: a, b, c"
    );

    // 段注册值：默认 interpolate=true / complete=false / 无 replacement 与 retirement。
    let plain = section("s", 5.0, "text");
    assert_eq!(plain.name, "s");
    assert_eq!(plain.order, 5.0);
    assert!(plain.interpolate);
    assert!(!plain.complete);
    assert_eq!(plain.replacement, None);
    assert_eq!(plain.retirement, None);
    let tuned = section("s", 5.0, "text")
        .interpolate(false)
        .complete(true)
        .replacement("replaced")
        .retirement("gone");
    assert!(!tuned.interpolate);
    assert!(tuned.complete);
    assert_eq!(tuned.replacement.as_deref(), Some("replaced"));
    assert_eq!(tuned.retirement.as_deref(), Some("gone"));

    // context 注册值：默认 required=false；`required` 可设。
    let context = prompt_context(PromptContextOrder::SandboxPolicy, "sandbox", "x");
    assert!(!context.required);
    assert!(context.interpolate);
    let required = prompt_context(PromptContextOrder::SandboxPolicy, "sandbox", "x").required(true);
    assert!(required.required);
}

// ---- 工具序纯决策面 ----

fn tool_names(tools: &[ToolSchema]) -> Vec<String> {
    tools.iter().map(|tool| tool.name.clone()).collect()
}

fn known_of(names: &[&str]) -> HashSet<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

/// `validate_tool_order`（重复名 / 缺 rest / `None`）与 `order_tools`（未知名消息含 `known tools:` 清单，
/// 空则 `(none)`；保留名 `<unlisted-tools>` 被拒；rest 插入；同名稳定）。
#[test]
fn p104_tool_order_pure() {
    assert_eq!(TOOL_ORDER_REST, "<unlisted-tools>");
    let schemas = vec![
        tool_schema("bash", "bash tool"),
        tool_schema("echo_b", "echo b"),
        tool_schema("todo_write", "todo"),
        tool_schema("echo_a", "echo a"),
    ];
    let known = known_of(&["bash", "echo_b", "todo_write", "echo_a"]);

    // 无配置顺序 ⇒ 按名字字典序（稳定）。
    let sorted = order_tools(schemas.clone(), None, &known).expect("no configured order");
    assert_eq!(
        tool_names(&sorted),
        vec!["bash", "echo_a", "echo_b", "todo_write"]
    );

    // 有配置序 ⇒ 列名依次取，rest 处插入未列名的（按名字）。
    let order = vec![
        "todo_write".to_string(),
        TOOL_ORDER_REST.to_string(),
        "bash".to_string(),
    ];
    let ordered = order_tools(schemas.clone(), Some(&order), &known).expect("known order");
    assert_eq!(
        tool_names(&ordered),
        vec!["todo_write", "echo_a", "echo_b", "bash"]
    );

    // 未知名：单个 ⇒ `(none)`；多个 ⇒ 排序后的 known 清单。
    let ghost = vec!["ghost".to_string(), TOOL_ORDER_REST.to_string()];
    let err = order_tools(Vec::new(), Some(&ghost), &HashSet::new()).expect_err("ghost is unknown");
    assert_eq!(
        err.to_string(),
        "toolOrder lists unregistered tool \"ghost\"; known tools: (none)"
    );
    let two_unknown = vec![
        "todo_write".to_string(),
        "ghost".to_string(),
        TOOL_ORDER_REST.to_string(),
        "wraith".to_string(),
    ];
    let err = order_tools(
        schemas.clone(),
        Some(&two_unknown),
        &known_of(&["todo_write", "bash"]),
    )
    .expect_err("two unknowns");
    assert_eq!(
        err.to_string(),
        "toolOrder lists unregistered tools \"ghost\", \"wraith\"; known tools: bash, todo_write"
    );

    // `known` 有、`schemas` 无（被限制 / 没声明）⇒ 不报错且不出现。
    let known_extra = known_of(&["bash", "echo_b", "todo_write", "echo_a", "restricted"]);
    let restricted = vec!["restricted".to_string(), TOOL_ORDER_REST.to_string()];
    let ordered = order_tools(schemas.clone(), Some(&restricted), &known_extra)
        .expect("a known but absent name is not an error");
    assert_eq!(
        tool_names(&ordered),
        vec!["bash", "echo_a", "echo_b", "todo_write"]
    );

    // 保留名 `<unlisted-tools>` 被拒（有没有配置序都拒）。
    let reserved = vec![tool_schema(TOOL_ORDER_REST, "reserved")];
    for order in [None, Some(&[TOOL_ORDER_REST.to_string()][..])] {
        let err = order_tools(reserved.clone(), order, &known).expect_err("reserved tool name");
        assert_eq!(
            err.to_string(),
            "tool provider returned reserved tool name \"<unlisted-tools>\" (reserved for toolOrder's rest entry)"
        );
    }

    // 同名工具保持收集序（稳定排序）。
    let duplicates = vec![
        tool_schema("dup", "first"),
        tool_schema("anchor", "anchor"),
        tool_schema("dup", "second"),
    ];
    let sorted = order_tools(duplicates, None, &HashSet::new()).expect("no configured order");
    assert_eq!(
        sorted
            .iter()
            .map(|tool| tool.description.clone().unwrap_or_default())
            .collect::<Vec<_>>(),
        vec!["anchor", "first", "second"]
    );

    // validate_tool_order：`None`（缺省 / null）⇒ Ok(None)。
    assert_eq!(validate_tool_order(None), Ok(None));
    // 空数组与缺 rest ⇒ ToolOrderMissingRest（文案逐字）。
    let missing = validate_tool_order(Some(&[])).expect_err("an empty order lacks the rest entry");
    assert_eq!(
        missing,
        PromptFault::ToolOrderMissingRest {
            rest: TOOL_ORDER_REST.to_string()
        }
    );
    assert_eq!(
        missing.to_string(),
        "toolOrder must contain the \"<unlisted-tools>\" rest entry (where unlisted tools are inserted)"
    );
    let no_rest = validate_tool_order(Some(&["bash".to_string()])).expect_err("no rest entry");
    assert_eq!(
        no_rest,
        PromptFault::ToolOrderMissingRest {
            rest: TOOL_ORDER_REST.to_string()
        }
    );
    // 重复名 / 重复 rest ⇒ ToolOrderDuplicate。
    let duplicate = validate_tool_order(Some(&[
        "bash".to_string(),
        "bash".to_string(),
        TOOL_ORDER_REST.to_string(),
    ]))
    .expect_err("duplicate tool name");
    assert_eq!(
        duplicate,
        PromptFault::ToolOrderDuplicate {
            name: "bash".to_string()
        }
    );
    assert_eq!(
        duplicate.to_string(),
        "toolOrder lists \"bash\" more than once"
    );
    let duplicate_rest = validate_tool_order(Some(&[
        TOOL_ORDER_REST.to_string(),
        "bash".to_string(),
        TOOL_ORDER_REST.to_string(),
    ]))
    .expect_err("duplicate rest entry");
    assert_eq!(
        duplicate_rest,
        PromptFault::ToolOrderDuplicate {
            name: TOOL_ORDER_REST.to_string()
        }
    );
    // 合法 ⇒ 列序原样回传。
    assert_eq!(validate_tool_order(Some(&order)), Ok(Some(order.clone())));
}

// ---- 准入纯决策面（§6.9 第一 / 二层）----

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

fn source_of(message: &Message) -> SystemPromptSource {
    SystemPromptSource::from_message(message)
        .expect("the source must be readable")
        .expect("the source kind is system-prompt")
}

fn expect_append(
    state: &dsh_core::system_prompt::values::SectionAdmissions,
    sections: &[RenderedSection],
) -> Vec<Message> {
    match assemble_system_admission(state, sections) {
        SystemAdmission::Append { messages } => messages,
        other => panic!("expected append, got {other:?}"),
    }
}

fn expect_rebuild(
    state: &dsh_core::system_prompt::values::SectionAdmissions,
    sections: &[RenderedSection],
) -> Message {
    match assemble_system_admission(state, sections) {
        SystemAdmission::Rebuild { message } => message,
        other => panic!("expected rebuild, got {other:?}"),
    }
}

fn marked_complete(mut section: RenderedSection) -> RenderedSection {
    if let RenderedSection::Active { complete, .. } = &mut section {
        *complete = true;
    }
    section
}

fn with_replacement(mut section: RenderedSection, notice: &str) -> RenderedSection {
    if let RenderedSection::Active { replacement, .. } = &mut section {
        *replacement = Some(notice.to_string());
    }
    section
}

/// `assemble_system_admission` 的判定表（§6.9 第一层）+ 三条消息构造（第二层）：
/// 新段（空文本不发）/ 文本变（通知在前）/ 只 order 变无通知 / 未变不发 / retired（未提交不写）/
/// complete 进出 / rebuild 不带通知。
#[test]
fn p104_admission_pure() {
    // assert_distinct_sections：名字非空且唯一。
    assert_eq!(assert_distinct_sections(&[]), Ok(()));
    assert_eq!(
        assert_distinct_sections(&[rendered_active("", 0.0, "x")]),
        Err(PromptFault::EmptySectionName)
    );
    assert_eq!(
        assert_distinct_sections(&[
            rendered_active("a", 0.0, "x"),
            rendered_active("a", 1.0, "y")
        ]),
        Err(PromptFault::DuplicateSection {
            name: "a".to_string()
        })
    );
    assert_eq!(
        assert_distinct_sections(&[
            rendered_active("a", 0.0, "x"),
            rendered_retired("b", 1.0, "n")
        ]),
        Ok(())
    );

    // 1. 空状态 + 空渲染面 ⇒ 空 append。
    let empty_state = admissions(vec![], false, false);
    assert!(expect_append(&empty_state, &[]).is_empty());

    // 2. 新段（非空文本）⇒ 一条消息：文本块 + active 记录（contentIndex 0、无通知）。
    let sections = vec![rendered_active("a", 10.0, "Alpha")];
    let messages = expect_append(&empty_state, &sections);
    assert_eq!(messages.len(), 1);
    let message = &messages[0];
    assert_eq!(contents(message), vec!["Alpha"]);
    assert_eq!(message.role, MessageRole::System);
    assert_eq!(message.source.kind(), SYSTEM_PROMPT_SOURCE_KIND);
    assert!(message.id.as_str().starts_with("system-"));
    assert_eq!(message.id.as_str().len(), "system-".len() + 16);
    let source = source_of(message);
    assert_eq!(
        source.sections,
        Some(vec![SectionState::Active {
            name: "a".to_string(),
            order: 10.0,
            content_index: 0,
            notice_index: vec![],
        }])
    );
    assert!(!source.reset);
    assert!(!source.complete);
    assert_eq!(
        message.source.to_json()["sections"],
        json!([{"name": "a", "order": 10.0, "state": "active", "contentIndex": 0}])
    );
    assert!(
        message.source.to_json().get("reset").is_none(),
        "reset is written only when true"
    );
    assert!(message.source.to_json().get("complete").is_none());

    // 记录 JSON 的键逐字（camelCase；noticeIndex / contentIndex）。
    assert_eq!(
        SectionState::Active {
            name: "a".to_string(),
            order: 10.0,
            content_index: 2,
            notice_index: vec![0, 1],
        }
        .to_json(),
        json!({"name": "a", "order": 10.0, "state": "active", "contentIndex": 2, "noticeIndex": [0, 1]})
    );
    assert_eq!(
        SectionState::Retired {
            name: "a".to_string(),
            notice_index: vec![0],
        }
        .to_json(),
        json!({"name": "a", "state": "retired", "noticeIndex": [0]})
    );

    // 同一内容 + 同一来源 ⇒ 同一 id（E10 的内容派生口径）；文本变了 ⇒ id 变。
    assert_eq!(expect_append(&empty_state, &sections)[0].id, message.id);
    let changed_id = expect_append(&empty_state, &[rendered_active("a", 10.0, "Beta")]);
    assert_ne!(changed_id[0].id, message.id);

    // 3. 新段（空文本）⇒ 不写；同一渲染面对已提交状态 ⇒ 空。
    assert!(expect_append(&empty_state, &[rendered_active("a", 10.0, "")]).is_empty());
    let committed_state = admissions(vec![committed("a", 10.0, "Alpha")], false, false);
    assert!(expect_append(&committed_state, &sections).is_empty());

    // 4. 文本变 ⇒ 先通知块（noticeIndex 0）再文本块（contentIndex 1），默认通知逐字。
    let changed = vec![rendered_active("a", 10.0, "Beta")];
    let messages = expect_append(&committed_state, &changed);
    assert_eq!(messages.len(), 1);
    assert_eq!(
        contents(&messages[0]),
        vec![section_replaced_notice("a"), "Beta".to_string()]
    );
    assert_eq!(
        contents(&messages[0])[0],
        "The following replaces the earlier instructions from a."
    );
    let source = source_of(&messages[0]);
    assert_eq!(
        source.sections,
        Some(vec![SectionState::Active {
            name: "a".to_string(),
            order: 10.0,
            content_index: 1,
            notice_index: vec![0],
        }])
    );
    let records = source.sections.expect("sections");
    if let SectionState::Active {
        content_index,
        notice_index,
        ..
    } = &records[0]
    {
        assert!(
            notice_index[0] < *content_index,
            "notice block comes before the text block"
        );
    }

    // 5. 文本变空 ⇒ 默认 retired 通知 + 空文本块（contentIndex 指向它）。
    let emptied = vec![rendered_active("a", 10.0, "")];
    let messages = expect_append(&committed_state, &emptied);
    assert_eq!(
        contents(&messages[0]),
        vec![section_retired_notice("a"), String::new()]
    );
    assert_eq!(
        contents(&messages[0])[0],
        "The earlier instructions from a no longer apply."
    );
    assert_eq!(
        source_of(&messages[0]).sections,
        Some(vec![SectionState::Active {
            name: "a".to_string(),
            order: 10.0,
            content_index: 1,
            notice_index: vec![0],
        }])
    );

    // 6. 自定义 replacement 优先；空串 replacement ⇒ 不带通知。
    let custom = with_replacement(rendered_active("a", 10.0, "Beta"), "new rules");
    let messages = expect_append(&committed_state, &[custom]);
    assert_eq!(contents(&messages[0]), vec!["new rules", "Beta"]);
    let blank_notice = with_replacement(rendered_active("a", 10.0, "Beta"), "");
    let messages = expect_append(&committed_state, &[blank_notice]);
    assert_eq!(contents(&messages[0]), vec!["Beta"]);
    assert_eq!(
        source_of(&messages[0]).sections,
        Some(vec![SectionState::Active {
            name: "a".to_string(),
            order: 10.0,
            content_index: 0,
            notice_index: vec![],
        }])
    );

    // 7. 只改 order ⇒ 写，但**不带** replacement 通知。
    let order_only = vec![rendered_active("a", 20.0, "Alpha")];
    let messages = expect_append(&committed_state, &order_only);
    assert_eq!(contents(&messages[0]), vec!["Alpha"]);
    assert_eq!(
        source_of(&messages[0]).sections,
        Some(vec![SectionState::Active {
            name: "a".to_string(),
            order: 20.0,
            content_index: 0,
            notice_index: vec![],
        }])
    );

    // 8. retired：已提交 ⇒ 只加通知块；没提交过 ⇒ 不写（整条被过滤）。
    let retired = vec![rendered_retired(
        "a",
        10.0,
        "The earlier instructions from a no longer apply.",
    )];
    let messages = expect_append(&committed_state, &retired);
    assert_eq!(
        contents(&messages[0]),
        vec!["The earlier instructions from a no longer apply."]
    );
    assert_eq!(
        source_of(&messages[0]).sections,
        Some(vec![SectionState::Retired {
            name: "a".to_string(),
            notice_index: vec![0],
        }])
    );
    assert!(expect_append(&empty_state, &retired).is_empty());

    // 9. complete 进入（false → true）：reset + complete，先 supersession 块再文本块。
    let messages = expect_append(
        &committed_state,
        &[marked_complete(rendered_active("b", 20.0, "Beta"))],
    );
    assert_eq!(
        contents(&messages[0]),
        vec![SUPERSESSION_COMPLETE.to_string(), "Beta".to_string()]
    );
    assert_eq!(
        SUPERSESSION_COMPLETE,
        "From this point onward, the following complete system prompt replaces all earlier system-prompt sections."
    );
    let source = source_of(&messages[0]);
    assert!(source.reset);
    assert!(source.complete);
    assert_eq!(
        source.sections,
        Some(vec![SectionState::Active {
            name: "b".to_string(),
            order: 20.0,
            content_index: 1,
            notice_index: vec![],
        }])
    );
    assert_eq!(messages[0].source.to_json()["reset"], json!(true));
    assert_eq!(messages[0].source.to_json()["complete"], json!(true));

    // 10. complete 退出（true → false）：reset 且不带 complete；supersession 走「整份替换」。
    let complete_state = admissions(vec![committed("b", 20.0, "Beta")], true, false);
    let plain = vec![rendered_active("b", 20.0, "Beta")];
    let messages = expect_append(&complete_state, &plain);
    assert_eq!(
        contents(&messages[0]),
        vec![SUPERSESSION_SECTIONS.to_string(), "Beta".to_string()]
    );
    assert_eq!(
        SUPERSESSION_SECTIONS,
        "From this point onward, the following system-prompt sections replace all earlier system-prompt sections."
    );
    let source = source_of(&messages[0]);
    assert!(source.reset);
    assert!(!source.complete);
    assert!(messages[0].source.to_json().get("complete").is_none());

    // 没有任何非空指令 ⇒ 第一条 supersession（none）。
    let messages = expect_append(
        &committed_state,
        &[marked_complete(rendered_active("b", 20.0, ""))],
    );
    assert_eq!(
        contents(&messages[0]),
        vec![SUPERSESSION_NONE.to_string(), String::new()]
    );
    assert_eq!(
        SUPERSESSION_NONE,
        "From this point onward, none of the earlier system-prompt sections apply."
    );
    // 已提交为空 ⇒ 不写 supersession 块。
    let messages = expect_append(
        &empty_state,
        &[marked_complete(rendered_active("b", 20.0, "Beta"))],
    );
    assert_eq!(contents(&messages[0]), vec!["Beta"]);

    // 11. complete 不变且 updates 非空 ⇒ replace 用 updates 作贡献（已提交且文本变）。
    let messages = expect_append(
        &complete_state,
        &[marked_complete(rendered_active("b", 20.0, "Gamma"))],
    );
    assert_eq!(
        contents(&messages[0]),
        vec![SUPERSESSION_COMPLETE.to_string(), "Gamma".to_string()]
    );
    assert_eq!(supersession_notice(true, true), SUPERSESSION_COMPLETE);
    assert_eq!(supersession_notice(false, true), SUPERSESSION_SECTIONS);
    assert_eq!(supersession_notice(true, false), SUPERSESSION_NONE);

    // 12. needs_rebuild ⇒ Rebuild：只写有效指令、**不带任何通知**、reset: true。
    let rebuild_state = admissions(
        vec![committed("a", 10.0, "Alpha"), committed("old", 0.0, "Old")],
        false,
        true,
    );
    let rebuild_sections = vec![
        rendered_active("a", 10.0, "Alpha"),
        rendered_active("fresh", 30.0, "Fresh"),
        rendered_active("new", 20.0, ""),
        rendered_retired(
            "old",
            0.0,
            "The earlier instructions from old no longer apply.",
        ),
    ];
    let message = expect_rebuild(&rebuild_state, &rebuild_sections);
    assert_eq!(contents(&message), vec!["Alpha", "Fresh"]);
    let source = source_of(&message);
    assert!(source.reset);
    assert!(!source.complete);
    assert_eq!(
        source.sections,
        Some(vec![
            SectionState::Active {
                name: "a".to_string(),
                order: 10.0,
                content_index: 0,
                notice_index: vec![],
            },
            SectionState::Active {
                name: "fresh".to_string(),
                order: 30.0,
                content_index: 1,
                notice_index: vec![],
            },
        ])
    );
    // 已提交过的名字即使这次空文本也写（重建保留有效指令）。
    let message = expect_rebuild(&rebuild_state, &[rendered_active("a", 10.0, "")]);
    assert_eq!(contents(&message), vec![String::new()]);
    // 重建的 complete 跟着这次渲染面走。
    let message = expect_rebuild(
        &rebuild_state,
        &[marked_complete(rendered_active("a", 10.0, "Alpha"))],
    );
    assert!(source_of(&message).complete);
    // 文案常量（两条默认通知的模板）。
    assert_eq!(
        SECTION_RETIRED_DEFAULT,
        "The earlier instructions from {name} no longer apply."
    );
    assert_eq!(
        SECTION_REPLACED_DEFAULT,
        "The following replaces the earlier instructions from {name}."
    );
}

// ---- `source.sections` 的读写（§5.4）----

fn message_with_source(id: &str, kind: &str, fields: JsonMap<String, JsonValue>) -> Message {
    Message {
        id: MessageId::new(id).expect("message id"),
        role: MessageRole::System,
        content: Vec::new(),
        source: MessageSource::new(kind, fields).expect("source"),
        tool_call_id: None,
        is_error: None,
        extra: JsonMap::new(),
    }
}

/// `SystemPromptSource` 的读写：三个键（`sections` / `reset` / `complete`）、只在 true 时写、
/// 读侧宽容（未知键忽略）、缺 `sections` 的旧消息、畸形 ⇒ `session.log_corrupt`。
#[test]
fn p104_source_records() {
    // 往返：写出去的字段读回来不变。
    let source = SystemPromptSource::new(
        vec![
            SectionState::Active {
                name: "a".to_string(),
                order: 10.0,
                content_index: 1,
                notice_index: vec![0],
            },
            SectionState::Retired {
                name: "b".to_string(),
                notice_index: vec![2],
            },
        ],
        true,
        true,
    );
    let fields = source.to_fields();
    assert_eq!(fields[SECTIONS_KEY][0]["state"], json!("active"));
    assert_eq!(fields[SECTIONS_KEY][0]["contentIndex"], json!(1));
    assert_eq!(fields[SECTIONS_KEY][1]["state"], json!("retired"));
    assert_eq!(fields[RESET_KEY], json!(true));
    assert_eq!(fields[COMPLETE_KEY], json!(true));
    let message = message_with_source("system-1", SYSTEM_PROMPT_SOURCE_KIND, fields);
    assert_eq!(
        SystemPromptSource::from_message(&message).expect("readable"),
        Some(source.clone())
    );

    // 空的 `sections: []` 也写（空 head 预留 / reset / 重建）。
    let empty = SystemPromptSource::new(Vec::new(), false, false);
    let fields = empty.to_fields();
    assert_eq!(fields[SECTIONS_KEY], json!([]));
    assert!(
        fields.get(RESET_KEY).is_none(),
        "reset is written only when true"
    );
    assert!(
        fields.get(COMPLETE_KEY).is_none(),
        "complete is written only when true"
    );

    // 旧消息：没有 `sections` 键 ⇒ `sections: None`（投影置 needsRebuild 的那一支）。
    let legacy = message_with_source("system-2", SYSTEM_PROMPT_SOURCE_KIND, JsonMap::new());
    let read = SystemPromptSource::from_message(&legacy)
        .expect("readable")
        .expect("system-prompt kind");
    assert_eq!(read.sections, None);
    assert!(!read.reset);
    assert!(!read.complete);

    // kind 不是 system-prompt ⇒ `Ok(None)`。
    let other = message_with_source("user-1", "user", JsonMap::new());
    assert_eq!(
        SystemPromptSource::from_message(&other).expect("readable"),
        None
    );

    // 读侧宽容：未知键忽略；显式 false 的 reset / complete 读成 false。
    let mut fields = JsonMap::new();
    fields.insert(SECTIONS_KEY.to_string(), json!([]));
    fields.insert("futureKey".to_string(), json!({"anything": true}));
    fields.insert(RESET_KEY.to_string(), json!(false));
    let message = message_with_source("system-3", SYSTEM_PROMPT_SOURCE_KIND, fields);
    let read = SystemPromptSource::from_message(&message)
        .expect("readable")
        .expect("system-prompt kind");
    assert_eq!(read.sections, Some(Vec::new()));
    assert!(!read.reset);
    assert!(!read.complete);

    // 畸形记录 ⇒ LogCorrupt（P1-01 既有码，不新增）：sections 不是数组 / state 不认识 / 缺 contentIndex。
    let malformed = |fields: JsonMap<String, JsonValue>| {
        let message = message_with_source("system-4", SYSTEM_PROMPT_SOURCE_KIND, fields);
        let err = SystemPromptSource::from_message(&message).expect_err("malformed record");
        assert_eq!(err.code(), ErrorCode::LogCorrupt, "{err:?}");
        err
    };
    let mut fields = JsonMap::new();
    fields.insert(SECTIONS_KEY.to_string(), json!("not-an-array"));
    let err = malformed(fields);
    assert!(
        err.message().starts_with("systemSections: "),
        "{}",
        err.message()
    );
    let mut fields = JsonMap::new();
    fields.insert(
        SECTIONS_KEY.to_string(),
        json!([{"name": "a", "state": "active", "order": 1.0}]),
    );
    assert!(malformed(fields).message().contains("contentIndex"));
    let mut fields = JsonMap::new();
    fields.insert(
        SECTIONS_KEY.to_string(),
        json!([{"name": "a", "state": "weird"}]),
    );
    assert!(malformed(fields).message().contains("weird"));
    let mut fields = JsonMap::new();
    fields.insert(SECTIONS_KEY.to_string(), json!([{"state": "retired"}]));
    assert!(malformed(fields).message().contains("name"));
}

// ---- 值层 / 纯算法层的源码断言（方案 §4.1 的硬约束）----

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

/// 值层四文件不 `use` 服务与注册表面（也不 `use` `cordis_core`）；`render` / `tool_order` / `admission`
/// 的公开函数不收 `Context`、不读 `RefCell`；`mod.rs` 声明 T1 的 7 个子模块且会话转手只有一处；
/// `lib.rs` 有 `pub mod system_prompt;` 与模块表一行。
#[test]
fn p104_value_layer_source_scope() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let dir = crate_dir.join("src/system_prompt");
    let mod_source = fs::read_to_string(dir.join("mod.rs")).expect("read src/system_prompt/mod.rs");
    for module in [
        "values",
        "context",
        "fault",
        "order",
        "render",
        "tool_order",
        "admission",
    ] {
        assert!(
            mod_source.contains(&format!("pub mod {module};")),
            "src/system_prompt/mod.rs declares the {module} submodule"
        );
    }
    // 会话句柄只在模块根转一手（照 P1-05 的 tools/mod.rs 先例）。
    assert_eq!(
        mod_source
            .lines()
            .filter(|line| line.trim() == "use crate::session_store::Session;")
            .count(),
        1,
        "src/system_prompt/mod.rs carries exactly one relay import"
    );

    const FORBIDDEN_VALUE_IMPORTS: [&str; 6] = [
        "cordis_core",
        "::service",
        "::layers",
        "::hooks",
        "::tools_bridge",
        "::projection",
    ];
    for module in ["values", "context", "fault", "order"] {
        let path = dir.join(format!("{module}.rs"));
        let source = fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {path:?}: {err}"));
        assert!(
            !source.contains("session_store"),
            "src/system_prompt/{module}.rs is the value layer: its body must not name session_store"
        );
        assert!(
            !source.contains("RefCell"),
            "src/system_prompt/{module}.rs is the value layer: no RefCell"
        );
        for statement in use_statements(&source) {
            for forbidden in FORBIDDEN_VALUE_IMPORTS {
                assert!(
                    !statement.contains(forbidden),
                    "src/system_prompt/{module}.rs is the value layer and must not import {forbidden}: {statement}"
                );
            }
        }
    }

    // 纯算法三文件：值进值出——不收 `Context`、不读 `RefCell`、不 `use` `cordis_core`。
    for module in ["render", "tool_order", "admission"] {
        let path = dir.join(format!("{module}.rs"));
        let source = fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {path:?}: {err}"));
        assert!(
            !source.contains("RefCell"),
            "src/system_prompt/{module}.rs is a pure algorithm: no RefCell"
        );
        assert!(
            !source.contains("cordis_core::Context") && !source.contains("AssembleContext"),
            "src/system_prompt/{module}.rs is a pure algorithm: no Context in its surface"
        );
        for statement in use_statements(&source) {
            assert!(
                !statement.contains("cordis_core"),
                "src/system_prompt/{module}.rs is a pure algorithm and must not import cordis_core: {statement}"
            );
            assert!(
                !statement.contains("::service") && !statement.contains("::layers"),
                "src/system_prompt/{module}.rs is a pure algorithm and must not reach the service surface: {statement}"
            );
        }
    }

    // lib.rs：模块声明 + 模块表一行。
    let lib_source = fs::read_to_string(crate_dir.join("src/lib.rs")).expect("read src/lib.rs");
    assert!(
        lib_source.contains("pub mod system_prompt;"),
        "src/lib.rs declares `pub mod system_prompt;`"
    );
    assert!(
        lib_source.contains("[`system_prompt`]"),
        "src/lib.rs carries the system_prompt row in the module table"
    );
}
