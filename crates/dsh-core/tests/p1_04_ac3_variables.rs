//! P1-04 / T3 · AC3 契约：服务面端到端的 variables 替换与四类插值报错（方案 §6.1 / §7 AC3 / 账本 P104-B14）。
//!
//! 用例：`p1_04_ac3_model_variable_replaced`（`variable("model", …)` → `{{model}}` 被替换；
//! `interpolate: false` 保留字面量；孤立 `{{` 字面保留；替换值不再二次扫描）、
//! `p1_04_ac3_invalid_reference_and_malformed_group`、`p1_04_ac3_unknown_variable`、
//! `p1_04_ac3_variable_without_value`（四类插值报错各一条，整串断言走常量）。

mod support;

use std::rc::Rc;

use dsh_core::system_prompt::context::{AssembleContext, PromptOwner};
use dsh_core::system_prompt::fault::{
    invalid_variable_reference_message, malformed_variable_group_message, unknown_variable_message,
    variable_without_value_message, PromptFault,
};
use dsh_core::system_prompt::render::render_prompt;
use dsh_core::system_prompt::service::HARNESS_IDENTITY_TEXT;
use dsh_core::system_prompt::values::{PromptSection, RenderedSection};
use support::prompt::prompt_harness;
use support::runtime::block_on;

/// 渲染面的段文本（已插值 + trim）。
fn rendered_text(assembly: &dsh_core::system_prompt::values::PromptAssembly, name: &str) -> String {
    match assembly
        .rendered
        .iter()
        .find(|section| section.name() == name)
        .unwrap_or_else(|| panic!("missing rendered section {name}"))
    {
        RenderedSection::Active { text, .. } => text.clone(),
        RenderedSection::Retired { notice, .. } => notice.clone(),
    }
}

/// `p1_04_ac3_model_variable_replaced`：`variable("model", …)` → `{{model}}` 被替换（服务面端到端：
/// 注册 → 装配 → `rendered` / `render_prompt` 都生效）；`interpolate: false` 保留字面量；孤立 `{{`
/// 字面保留；替换值不再二次扫描。
#[test]
fn p1_04_ac3_model_variable_replaced() {
    let harness = prompt_harness();
    harness
        .prompt
        .variable(
            &harness.root,
            "model",
            Rc::new(|_context: &AssembleContext| Some("deepseek-chat".to_string())),
        )
        .expect("register model variable");
    harness
        .prompt
        .variable(
            &harness.root,
            "raw",
            Rc::new(|_context: &AssembleContext| Some("{{model}}".to_string())),
        )
        .expect("register raw variable");
    for section in [
        PromptSection::new("model:note", 10.0, "You are {{model}}."),
        PromptSection::new("literal:note", 20.0, "Literal {{model}} and lone {{ stays")
            .interpolate(false),
        PromptSection::new("raw:note", 30.0, "raw {{raw}} end"),
        PromptSection::new("open:note", 40.0, "open {{ stays"),
    ] {
        harness
            .prompt
            .section(&harness.root, section)
            .expect("register section");
    }

    let (session, _entered) = harness.open_session("ac3-model");
    let assembly = harness
        .assemble(&AssembleContext::new().with_session(session))
        .expect("assemble with session");

    assert_eq!(
        rendered_text(&assembly, "model:note"),
        "You are deepseek-chat."
    );
    assert_eq!(
        rendered_text(&assembly, "literal:note"),
        "Literal {{model}} and lone {{ stays",
        "interpolate: false 保留字面量（即便变量已注册）"
    );
    assert_eq!(
        rendered_text(&assembly, "raw:note"),
        "raw {{model}} end",
        "替换值不再二次扫描（{{model}} 保持字面）"
    );
    assert_eq!(
        rendered_text(&assembly, "open:note"),
        "open {{ stays",
        "孤立 {{ 字面保留"
    );
    assert_eq!(
        render_prompt(&assembly).expect("render"),
        [
            HARNESS_IDENTITY_TEXT,
            "You are deepseek-chat.",
            "Literal {{model}} and lone {{ stays",
            "raw {{model}} end",
            "open {{ stays",
        ]
        .join("\n\n"),
        "render_prompt 端到端同一份替换结果"
    );
}

/// `p1_04_ac3_invalid_reference_and_malformed_group`：成组但名字不合正则（`{{}}` / `{{ model }}`）⇒
/// `InvalidVariableReference`；`{{` 之后还有 `}}` 但不成组 ⇒ `MalformedVariableGroup`（整串走常量）。
#[test]
fn p1_04_ac3_invalid_reference_and_malformed_group() {
    let harness = prompt_harness();
    harness
        .prompt
        .variable(
            &harness.root,
            "model",
            Rc::new(|_context: &AssembleContext| Some("deepseek-chat".to_string())),
        )
        .expect("register model variable");
    let (session, _entered) = harness.open_session("ac3-invalid");

    // {{}} ⇒ InvalidVariableReference（名字为空串）。
    let disposer = harness
        .prompt
        .section(
            &harness.root,
            PromptSection::new("bad-empty", 10.0, "value {{}}"),
        )
        .expect("register bad-empty");
    let err = harness
        .assemble(&AssembleContext::new().with_session(session.clone()))
        .expect_err("{{}} must fail");
    match &err {
        PromptFault::InvalidVariableReference { owner, name } => {
            assert_eq!(*owner, PromptOwner::section("bad-empty"));
            assert_eq!(name, "");
        }
        other => panic!("expected InvalidVariableReference, got {other:?}"),
    }
    assert_eq!(
        err.to_string(),
        invalid_variable_reference_message(&PromptOwner::section("bad-empty"), ""),
        "整串文案走常量"
    );

    // {{ model }} ⇒ InvalidVariableReference（名字原样、不 trim）。
    block_on(disposer.dispose());
    let disposer = harness
        .prompt
        .section(
            &harness.root,
            PromptSection::new("bad-space", 10.0, "on {{ model }}"),
        )
        .expect("register bad-space");
    let err = harness
        .assemble(&AssembleContext::new().with_session(session.clone()))
        .expect_err("inner spaces must fail");
    match &err {
        PromptFault::InvalidVariableReference { owner, name } => {
            assert_eq!(*owner, PromptOwner::section("bad-space"));
            assert_eq!(name, " model ");
        }
        other => panic!("expected InvalidVariableReference, got {other:?}"),
    }
    assert_eq!(
        err.to_string(),
        invalid_variable_reference_message(&PromptOwner::section("bad-space"), " model "),
        "整串文案走常量"
    );

    // 不成组（{{ 之后还有 }}）⇒ MalformedVariableGroup（at 为出错位置起 16 个 UTF-16 码元）。
    block_on(disposer.dispose());
    let _disposer = harness
        .prompt
        .section(
            &harness.root,
            PromptSection::new("bad-group", 10.0, "start {{bad{{name}} end"),
        )
        .expect("register bad-group");
    let err = harness
        .assemble(&AssembleContext::new().with_session(session))
        .expect_err("a mangled group must fail");
    match &err {
        PromptFault::MalformedVariableGroup { owner, at } => {
            assert_eq!(*owner, PromptOwner::section("bad-group"));
            assert_eq!(at, "{{bad{{name}} en", "出错位置起 16 个 UTF-16 码元");
        }
        other => panic!("expected MalformedVariableGroup, got {other:?}"),
    }
    assert_eq!(
        err.to_string(),
        malformed_variable_group_message(&PromptOwner::section("bad-group"), "{{bad{{name}} en"),
        "整串文案走常量"
    );
}

/// `p1_04_ac3_unknown_variable`：引用了没注册的变量 ⇒ `UnknownVariable`（附已注册清单、插入序；
/// 空则 `(none)`）。
#[test]
fn p1_04_ac3_unknown_variable() {
    let harness = prompt_harness();
    harness
        .prompt
        .variable(
            &harness.root,
            "model",
            Rc::new(|_context: &AssembleContext| Some("deepseek-chat".to_string())),
        )
        .expect("register model variable");
    harness
        .prompt
        .section(
            &harness.root,
            PromptSection::new("unknown:note", 10.0, "Hi {{missing}}"),
        )
        .expect("register unknown:note");
    let (session, _entered) = harness.open_session("ac3-unknown");
    let err = harness
        .assemble(&AssembleContext::new().with_session(session))
        .expect_err("an unregistered variable must fail");
    match &err {
        PromptFault::UnknownVariable {
            owner,
            name,
            registered,
        } => {
            assert_eq!(*owner, PromptOwner::section("unknown:note"));
            assert_eq!(name, "missing");
            assert_eq!(registered, &vec!["model".to_string()], "已注册清单按插入序");
        }
        other => panic!("expected UnknownVariable, got {other:?}"),
    }
    assert_eq!(
        err.to_string(),
        unknown_variable_message(
            &PromptOwner::section("unknown:note"),
            "missing",
            &["model".to_string()]
        )
    );
    assert!(
        err.to_string().contains("registered variables: model"),
        "清单出现在文案里：{err}"
    );

    // 一个变量都没注册 ⇒ 清单写 (none)。
    let harness = prompt_harness();
    harness
        .prompt
        .section(
            &harness.root,
            PromptSection::new("unknown:note", 10.0, "Hi {{nope}}"),
        )
        .expect("register unknown:note");
    let (session, _entered) = harness.open_session("ac3-unknown-none");
    let err = harness
        .assemble(&AssembleContext::new().with_session(session))
        .expect_err("an unregistered variable must fail");
    match &err {
        PromptFault::UnknownVariable {
            owner,
            name,
            registered,
        } => {
            assert_eq!(*owner, PromptOwner::section("unknown:note"));
            assert_eq!(name, "nope");
            assert!(registered.is_empty());
        }
        other => panic!("expected UnknownVariable, got {other:?}"),
    }
    assert!(
        err.to_string().contains("registered variables: (none)"),
        "{err}"
    );
}

/// `p1_04_ac3_variable_without_value`：变量注册了但本次没有值 ⇒ `VariableWithoutValue`。
#[test]
fn p1_04_ac3_variable_without_value() {
    let harness = prompt_harness();
    harness
        .prompt
        .variable(
            &harness.root,
            "cwd",
            Rc::new(|_context: &AssembleContext| None),
        )
        .expect("register cwd variable without a value");
    harness
        .prompt
        .section(
            &harness.root,
            PromptSection::new("cwd:note", 10.0, "at {{cwd}}"),
        )
        .expect("register cwd:note");
    let (session, _entered) = harness.open_session("ac3-without-value");
    let err = harness
        .assemble(&AssembleContext::new().with_session(session))
        .expect_err("a registered variable without a value must fail");
    match &err {
        PromptFault::VariableWithoutValue { owner, name } => {
            assert_eq!(*owner, PromptOwner::section("cwd:note"));
            assert_eq!(name, "cwd");
        }
        other => panic!("expected VariableWithoutValue, got {other:?}"),
    }
    assert_eq!(
        err.to_string(),
        variable_without_value_message(&PromptOwner::section("cwd:note"), "cwd")
    );
}
