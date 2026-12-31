//! P1-06 / T5 的 flow 面账本用例（方案 v1.6 §9.1 / §6.12；附录 A 的 P106-B30）。
//!
//! | 用例 | 账本行 | 判据 |
//! |---|---|---|
//! | [`p106_b30_default_model`] | P106-B30 | 三份配置三条断言（provider / model / effort 齐）；effort 缺省时 `current_selection()` 的形状里**没有这个键**（不写 `null`）；两份不同 config 的装配得到不同结果（不加全局单例）；`save_selection` 是空操作（例外 E3） |
//! | [`p106_b30_default_model_rejects_bad_config`] | P106-B30 的边界 | 空 provider / 空 model / 空 effort / 缺字段 / 未知键 / 非对象 ⇒ 插件加载失败，消息点名配置键 |
//!
//! B29 的用例 `p106_b29_assistant_stream_frames` 按卡片留在 `tests/p106_turn.rs`（§9.1 的归属表里
//! `p106_flow` 写的是 B29、B30，但 B29 已由 T3 落在 `p106_turn.rs`，**不搬**）。
//!
//! 判法口径（§6.12 / §5.2）：`current_selection()` 回一条 [`ModelSelection`]，它的落盘形状就是
//! `{provider, model, reasoningEffort?}` —— `reasoning_effort` 缺省时**结构里没有这个键**，不写 `null`。

mod support;

use std::rc::Rc;

use cordis_core::{Context, Fiber};
use dsh_core::agent::ModelSelection;
use dsh_core::agent_default_model::{
    AgentDefaultModel, AgentDefaultModelConfig, AgentDefaultModelPlugin, AGENT_DEFAULT_MODEL,
};
use serde_json::{json, Value as JsonValue};
use support::runtime::block_on;

/// 装一份 `agent-default-model` 插件（注入 config），交回（根上下文、fiber、服务）。
///
/// 每次调用都起一份**新的**根上下文：配置由装配注入，不靠任何全局状态。
fn mount(config: JsonValue) -> (Context, Fiber, Rc<AgentDefaultModel>) {
    let root = Context::root();
    let fiber = root
        .plugin(AgentDefaultModelPlugin, config)
        .expect("load agent-default-model");
    block_on(fiber.await_settled()).expect("agent-default-model active");
    let service = root
        .get(&AGENT_DEFAULT_MODEL)
        .expect("agent_default_model service");
    (root, fiber, service)
}

/// P106-B30：默认模型 —— 从装配注入的 volatile 配置读 `provider / model / effort`，
/// 判法是 `current_selection()`。
#[test]
fn p106_b30_default_model() {
    // ---- 一：三份配置三条断言（provider / model / effort 齐；effort 缺省不写 null）----
    // ① 只给 provider + model（effort 缺省 ⇒ 走适配器默认，返回结构里没有这个键）。
    let (_root_a, _fiber_a, service_a) = mount(json!({ "provider": "mock", "model": "mock-a" }));
    let selection_a = service_a.current_selection();
    assert_eq!(selection_a.provider(), "mock");
    assert_eq!(selection_a.model(), "mock-a");
    assert_eq!(
        selection_a.reasoning_effort(),
        None,
        "a missing reasoning_effort stays unset (the adapter default applies)"
    );
    let shape_a = selection_a.to_json();
    let object_a = shape_a
        .as_object()
        .expect("a model selection shape is an object");
    assert!(
        !object_a.contains_key("reasoningEffort"),
        "a defaulted reasoning_effort is absent from the shape, not null: {shape_a}"
    );
    assert_eq!(shape_a, json!({ "provider": "mock", "model": "mock-a" }));
    let serialized = serde_json::to_string(&shape_a).expect("serialize the selection shape");
    assert!(
        !serialized.contains("null"),
        "the shape never writes null for a missing effort, got {serialized}"
    );

    // ② provider + model + effort（三份字段齐）。
    let (_root_b, _fiber_b, service_b) = mount(json!({
        "provider": "mock",
        "model": "mock-b",
        "reasoningEffort": "high"
    }));
    let selection_b = service_b.current_selection();
    assert_eq!(selection_b.provider(), "mock");
    assert_eq!(selection_b.model(), "mock-b");
    assert_eq!(selection_b.reasoning_effort(), Some("high"));
    assert_eq!(
        selection_b.to_json(),
        json!({ "provider": "mock", "model": "mock-b", "reasoningEffort": "high" })
    );
    assert_eq!(
        service_b.config().reasoning_effort.as_deref(),
        Some("high"),
        "the injected config is kept as-is"
    );

    // ③ 另一组 provider / model / effort（配置面不是写死的一份路由）。
    let (_root_c, _fiber_c, service_c) = mount(json!({
        "provider": "deepseek",
        "model": "deepseek-chat",
        "reasoningEffort": "low"
    }));
    let selection_c = service_c.current_selection();
    assert_eq!(
        (
            selection_c.provider(),
            selection_c.model(),
            selection_c.reasoning_effort()
        ),
        ("deepseek", "deepseek-chat", Some("low"))
    );

    // ---- 二：两份不同 config 的装配得到不同结果（不建全局单例）----
    // 三个根上下文**同时活着**：各读各的；再按 ① 的 config 新装一份，仍旧回到 ①（②③ 没留下全局状态）。
    assert_ne!(
        selection_a, selection_c,
        "two assemblies with different configs must not collapse into one value"
    );
    assert_ne!(selection_a, selection_b);
    let (_root_d, _fiber_d, service_d) = mount(json!({ "provider": "mock", "model": "mock-a" }));
    assert_eq!(
        service_d.current_selection(),
        selection_a,
        "a fresh assembly with config ① reproduces ① (no global singleton to clobber)"
    );
    assert!(
        !Rc::ptr_eq(&service_a, &service_d),
        "each assembly gets its own service instance"
    );

    // ---- 三：`save_selection` 是空操作（例外 E3：本期没有 configEditor / settings）----
    let replacement = ModelSelection::new("other-provider", "other-model", Some("low".to_string()))
        .expect("a valid replacement selection");
    block_on(service_b.save_selection(replacement));
    assert_eq!(
        service_b.current_selection(),
        selection_b,
        "save_selection is a no-op: the default model is read-only in this unit (E3)"
    );
    assert_eq!(
        service_b.config().provider,
        "mock",
        "the injected config is not written back"
    );
}

/// P106-B30 的边界：配置不合法 ⇒ 插件加载失败，消息点名配置键（provider / model 必填非空，
/// effort 给了也不能是空串；没有别的键）。
#[test]
fn p106_b30_default_model_rejects_bad_config() {
    let cases: [(JsonValue, &str); 7] = [
        (
            json!({ "provider": "", "model": "m" }),
            "config key \"provider\" must be a non-empty string",
        ),
        (
            json!({ "provider": "p", "model": "" }),
            "config key \"model\" must be a non-empty string",
        ),
        (
            json!({ "provider": "p", "model": "m", "reasoningEffort": "" }),
            "config key \"reasoningEffort\" must be a non-empty string",
        ),
        (
            json!({ "model": "m" }),
            "config key \"provider\" is required",
        ),
        (
            json!({ "provider": "p" }),
            "config key \"model\" is required",
        ),
        (
            json!({ "provider": "p", "model": "m", "effort": "low" }),
            "unexpected config key \"effort\"",
        ),
        (json!([]), "config must be an object"),
    ];
    for (config, fragment) in cases {
        let root = Context::root();
        let fiber = root
            .plugin(AgentDefaultModelPlugin, config.clone())
            .expect("spawning the plugin records the failure on the fiber");
        let err = block_on(fiber.await_settled())
            .expect_err("an invalid default-model config must fail the plugin load");
        assert!(
            err.to_string().contains(fragment),
            "the message names the offending config key \"{fragment}\" for {config}: {err}"
        );
        assert!(
            root.get(&AGENT_DEFAULT_MODEL).is_none(),
            "a failed load provides no agent_default_model service"
        );
    }
    // 字段本身的口径与 ModelSelection::new 同一份：空串被拒。
    let err =
        AgentDefaultModelConfig::new("", "m", None).expect_err("an empty provider is rejected");
    assert_eq!(err.code(), dsh_core::error::ErrorCode::MessageShape);
    let err = AgentDefaultModelConfig::new("p", "m", Some(String::new()))
        .expect_err("an empty reasoning_effort is rejected");
    assert_eq!(err.code(), dsh_core::error::ErrorCode::MessageShape);
    // 合法配置能造出来，而且三份字段原样留着。
    let config = AgentDefaultModelConfig::new("p", "m", None).expect("a valid config");
    assert_eq!(config.provider, "p");
    assert_eq!(config.model, "m");
    assert_eq!(config.reasoning_effort, None);
    let service = AgentDefaultModel::new(config).expect("a valid service");
    assert_eq!(
        service.current_selection().to_json(),
        json!({ "provider": "p", "model": "m" })
    );
}
