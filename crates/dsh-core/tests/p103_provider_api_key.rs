//! P1-03 / T5 的凭据面用例（账本 P103-B32 / B33）：
//!
//! - `p103_b32_api_key_provider`：环境变量取 key（缺省 `DEEPSEEK_API_KEY`、名字可配）、`x-api-key`
//!   只注在这个连接的端点、没设 ⇒ `MISSING_CREDENTIAL`（点名 provider 与变量名 + 设环境变量的动作）、
//!   空值 ⇒ `INVALID_CREDENTIAL`、key 的值不出现在错误 / `Debug` 里、`deepseek-official` 路由注册
//!   （`provider_info` 的 name = `DeepSeek API`，卸载即摘）、端点安全（明文缺省拒、显式放行能发）；
//! - `p103_b33_catalog_model_info`：两个内置模型的静态目录与 `resolve_model` 的能力字段。

// 凭据面的函数把 `LlmError` 当 `Result<_, LlmError>` 传（形状由方案 §5.3 钉死）；例外就近关在本测试目标。
#![allow(clippy::result_large_err)]

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use cordis_core::Context;
use dsh_core::llm::transport::Transport;
use dsh_core::llm::{LlmAdapter, LlmFailureCode, LlmRuntime, LlmServicePlugin, LLM};
use dsh_core::llm_deepseek::catalog::OFFICIAL_CONTEXT_WINDOW;
use dsh_core::llm_deepseek::config::{
    DEFAULT_BASE_URL, DEFAULT_CONTEXT_WINDOW, DEFAULT_MAX_TOKENS,
};
use dsh_core::llm_deepseek::{
    catalog_model_info, default_models, resolve_options, DeepSeekAdapter, DeepSeekOptions,
    DeepSeekProvider, ThinkingMode, FLASH_MODEL_ID, PRO_MODEL_ID,
};
use dsh_core::llm_deepseek_api_key::{
    ApiKeyOptions, ApiKeySource, DeepSeekApiKeyPlugin, DeepSeekApiKeyProvider, API_KEY_HEADER,
    DEFAULT_API_KEY_ENV, PROVIDER_NAME, PROVIDER_ROUTE,
};
use serde_json::Value;
use support::deepseek as ds;
use support::runtime::block_on;
use support::transport::{ScriptedReply, ScriptedTransport};

// ---- 夹具 ----

/// 把 key 固定在内存里的凭据来源（不碰进程环境），并记下被问到的变量名 —— 断言 `api_key_env` 真被用上。
struct FixedSource {
    value: Option<String>,
    asked: RefCell<Vec<String>>,
}

impl FixedSource {
    fn new(value: Option<&str>) -> Rc<Self> {
        Rc::new(FixedSource {
            value: value.map(str::to_string),
            asked: RefCell::new(Vec::new()),
        })
    }

    fn asked(&self) -> Vec<String> {
        self.asked.borrow().clone()
    }
}

impl ApiKeySource for FixedSource {
    fn read(&self, name: &str) -> Option<String> {
        self.asked.borrow_mut().push(name.to_string());
        self.value.clone()
    }
}

fn scripted(replies: Vec<ScriptedReply>) -> Rc<ScriptedTransport> {
    Rc::new(ScriptedTransport::new(replies))
}

/// 一个走内存来源的 provider（连接全缺省；`DSH_P103_B32_*` 这类名字不会是真实的 key）。
fn provider(
    transport: &Rc<ScriptedTransport>,
    api_key_env: &str,
    key: Option<&str>,
) -> (DeepSeekApiKeyProvider, Rc<FixedSource>) {
    let source = FixedSource::new(key);
    let options =
        ApiKeyOptions::new(Rc::clone(transport) as Rc<dyn Transport>).with_api_key_env(api_key_env);
    let provider =
        DeepSeekApiKeyProvider::with_source(options, Rc::clone(&source) as Rc<dyn ApiKeySource>)
            .expect("the default connection resolves");
    (provider, source)
}

fn key_request() -> dsh_core::llm::GenerateRequest {
    ds::request(ds::durable(vec![ds::user("hi")]))
}

fn headers_of(request: &dsh_core::llm::transport::TransportRequest) -> Vec<(String, String)> {
    request.headers.clone()
}

// ---- P103-B32 ----

/// P103-B32：api-key provider 的四条行为 + 路由注册 + 端点安全。
#[test]
fn p103_b32_api_key_provider() {
    const KEY: &str = "sk-p103-b32-secret-value";

    // ── (1) 选项缺省：变量名 = DEEPSEEK_API_KEY；名字可配 ──
    let idle = scripted(Vec::new());
    let defaults = ApiKeyOptions::new(Rc::clone(&idle) as Rc<dyn Transport>);
    assert_eq!(DEFAULT_API_KEY_ENV, "DEEPSEEK_API_KEY");
    assert_eq!(defaults.api_key_env, DEFAULT_API_KEY_ENV);
    let renamed = defaults.clone().with_api_key_env("MY_DEEPSEEK_KEY");
    assert_eq!(renamed.api_key_env, "MY_DEEPSEEK_KEY");
    assert!(format!("{:?}", defaults).contains("api_key_env"));

    // ── (2) 缺省来源读进程环境（`std::env::var`）：换个变量名也照读 ──
    const ENV_NAME: &str = "DSH_P103_B32_API_KEY";
    std::env::set_var(ENV_NAME, KEY);
    let payload = scripted(vec![ScriptedReply::response(
        200,
        ds::sse_text(&ds::text_events()),
    )]);
    let env_provider = DeepSeekApiKeyProvider::new(
        ApiKeyOptions::new(Rc::clone(&payload) as Rc<dyn Transport>).with_api_key_env(ENV_NAME),
    )
    .expect("the default connection resolves");
    assert_eq!(
        env_provider.api_key_env(),
        ENV_NAME,
        "the provider exposes the variable name for the assembly / diagnostics side"
    );
    let connection = env_provider.connection();
    assert_eq!(connection.base_url, DEFAULT_BASE_URL);
    let auth = env_provider
        .resolve_auth(&connection, &connection.base_url)
        .expect("a key in the environment resolves")
        .expect("the default source read the environment");
    assert_eq!(
        auth.headers().to_vec(),
        vec![(API_KEY_HEADER.to_string(), KEY.to_string())],
        "the injected header is x-api-key and carries the key"
    );

    // ── (3) x-api-key 只加在这个连接的端点上（别的端点一个头都不带） ──
    let under = format!("{}/v1/messages", connection.base_url);
    assert!(
        env_provider
            .resolve_auth(&connection, &under)
            .expect("an endpoint under the base URL resolves")
            .is_some(),
        "a URL under the connection base_url carries the credential"
    );
    assert!(
        env_provider
            .resolve_auth(&connection, "https://api.other.example/anthropic")
            .expect("a foreign endpoint is not an error")
            .is_none(),
        "a foreign endpoint gets no credential"
    );
    let sibling = format!("{}-evil/v1/messages", connection.base_url);
    assert!(
        env_provider
            .resolve_auth(&connection, &sibling)
            .expect("a look-alike endpoint is not an error")
            .is_none(),
        "only a path below the base URL counts, not a string prefix"
    );
    std::env::remove_var(ENV_NAME);

    // ── (4) 没设 ⇒ MISSING_CREDENTIAL（点名 provider 与变量名 + 设环境变量的动作） ──
    let empty_transport = scripted(Vec::new());
    let (missing, source) = provider(&empty_transport, "DSH_P103_B32_UNSET", None);
    let connection = missing.connection();
    assert!(
        missing
            .resolve_auth(&connection, &connection.base_url)
            .expect("a missing key is not an error here")
            .is_none(),
        "no key in the source means no credential for the adapter to inject"
    );
    assert_eq!(
        source.asked(),
        vec!["DSH_P103_B32_UNSET".to_string()],
        "the provider reads the variable named by api_key_env"
    );
    let err = missing.missing_credential(&connection, PROVIDER_ROUTE);
    assert_eq!(err.code(), &LlmFailureCode::MissingCredential);
    assert!(
        err.message().contains(PROVIDER_ROUTE),
        "the message names the provider route: {:?}",
        err.message()
    );
    assert!(
        err.message().contains("DSH_P103_B32_UNSET"),
        "the message names the variable: {:?}",
        err.message()
    );
    assert!(
        err.message().contains("set the environment variable"),
        "the message tells the operator to set the environment variable: {:?}",
        err.message()
    );
    let adapter = DeepSeekAdapter::new(
        Rc::clone(&empty_transport) as Rc<dyn Transport>,
        Rc::new(missing),
    );
    let mut sink = ds::VecSink::default();
    let err = adapter
        .stream(&key_request(), &mut sink)
        .expect_err("a missing credential fails before any network I/O");
    assert_eq!(err.code(), &LlmFailureCode::MissingCredential);
    assert!(err.message().contains(PROVIDER_ROUTE));
    assert_eq!(
        empty_transport.call_count(),
        0,
        "no credential means the transport is never called"
    );
    assert!(sink.chunks.is_empty(), "no chunk is emitted");

    // ── (5) 设了但空 / 只有空白 ⇒ INVALID_CREDENTIAL（修的是值不是「去设一个」） ──
    for blank in ["", "   ", " \t\n "] {
        let blank_transport = scripted(Vec::new());
        let (blank_provider, blank_source) =
            provider(&blank_transport, "DSH_P103_B32_BLANK", Some(blank));
        let connection = blank_provider.connection();
        let err = blank_provider
            .resolve_auth(&connection, &connection.base_url)
            .expect_err("a blank key is INVALID_CREDENTIAL");
        assert_eq!(err.code(), &LlmFailureCode::InvalidCredential);
        assert!(err.message().contains("DSH_P103_B32_BLANK"));
        assert!(err.message().contains(PROVIDER_NAME));
        assert!(
            err.message().contains("fix the value"),
            "a blank value is a value problem, not a missing setting: {:?}",
            err.message()
        );
        assert_eq!(blank_source.asked(), vec!["DSH_P103_B32_BLANK".to_string()]);
        let adapter = DeepSeekAdapter::new(
            Rc::clone(&blank_transport) as Rc<dyn Transport>,
            Rc::new(blank_provider),
        );
        let mut sink = ds::VecSink::default();
        let err = adapter
            .stream(&key_request(), &mut sink)
            .expect_err("a blank key is rejected");
        assert_eq!(err.code(), &LlmFailureCode::InvalidCredential);
        assert_eq!(
            blank_transport.call_count(),
            0,
            "a blank key means the transport is never called"
        );
    }

    // ── (6) key 的值不外泄：错误消息 / Debug 输出 / 日志面都不含它 ──
    const SECRET: &str = "sk-p103-b32-DO-NOT-LEAK";
    let leak_transport = scripted(vec![ScriptedReply::response(
        401,
        b"{\"error\":{\"type\":\"authentication_error\",\"message\":\"invalid api key\"}}".to_vec(),
    )]);
    let (secret_provider, _) = provider(&leak_transport, "DSH_P103_B32_SECRET", Some(SECRET));
    assert!(
        !format!("{:?}", secret_provider).contains(SECRET),
        "the provider Debug must not leak the key"
    );
    let connection = secret_provider.connection();
    let auth = secret_provider
        .resolve_auth(&connection, &connection.base_url)
        .expect("the key resolves")
        .expect("a credential is injected");
    assert_eq!(
        auth.headers().to_vec(),
        vec![(API_KEY_HEADER.to_string(), SECRET.to_string())]
    );
    assert!(
        !format!("{:?}", auth).contains(SECRET),
        "RequestAuth Debug redacts credential headers"
    );
    assert!(format!("{:?}", auth).contains("<redacted>"));
    let adapter = DeepSeekAdapter::new(
        Rc::clone(&leak_transport) as Rc<dyn Transport>,
        Rc::new(secret_provider),
    );
    let mut sink = ds::VecSink::default();
    let err = adapter
        .stream(&key_request(), &mut sink)
        .expect_err("a 401 is an AUTH failure");
    assert_eq!(err.code(), &LlmFailureCode::Auth);
    assert!(
        !format!("{:?}", err).contains(SECRET),
        "the error Debug must not leak the key: {:?}",
        err
    );
    assert!(
        !err.to_string().contains(SECRET),
        "the error text must not leak the key"
    );
    assert!(!err.failure().message.contains(SECRET));
    let sent = leak_transport.requests();
    assert_eq!(sent.len(), 1);
    assert!(
        headers_of(&sent[0]).contains(&(API_KEY_HEADER.to_string(), SECRET.to_string())),
        "the key really goes out on the wire (positive control)"
    );
    assert!(
        !format!("{:?}", sent[0]).contains(SECRET),
        "the TransportRequest Debug redacts the credential header"
    );

    // ── (7) 端点安全：明文 http:// 缺省拒（传输零调用）；显式放行后同 URL 能发 ──
    let refused_transport = scripted(vec![ScriptedReply::response(
        200,
        ds::sse_text(&ds::text_events()),
    )]);
    let plaintext = DeepSeekOptions::default().with_base_url("http://127.0.0.1:9/anthropic");
    let refused = ApiKeyOptions::new(Rc::clone(&refused_transport) as Rc<dyn Transport>)
        .with_api_key_env("DSH_P103_B32_INSECURE")
        .with_connection(plaintext.clone());
    let err = DeepSeekApiKeyProvider::with_source(
        refused,
        FixedSource::new(Some(KEY)) as Rc<dyn ApiKeySource>,
    )
    .expect_err("plaintext http:// is refused by default");
    assert_eq!(err.code(), &LlmFailureCode::InvalidConfig);
    assert!(
        err.message().contains("allow_insecure_http"),
        "{:?}",
        err.message()
    );
    assert_eq!(
        refused_transport.call_count(),
        0,
        "the plaintext refusal happens before any transport call"
    );

    let allowed_transport = scripted(vec![ScriptedReply::response(
        200,
        ds::sse_text(&ds::text_events()),
    )]);
    let allowed = ApiKeyOptions::new(Rc::clone(&allowed_transport) as Rc<dyn Transport>)
        .with_api_key_env("DSH_P103_B32_INSECURE")
        .with_connection(plaintext.with_allow_insecure_http(true));
    let allowed_provider = DeepSeekApiKeyProvider::with_source(
        allowed,
        FixedSource::new(Some(KEY)) as Rc<dyn ApiKeySource>,
    )
    .expect("explicitly allowed plaintext resolves");
    let adapter = DeepSeekAdapter::new(
        Rc::clone(&allowed_transport) as Rc<dyn Transport>,
        Rc::new(allowed_provider),
    );
    let mut sink = ds::VecSink::default();
    adapter
        .stream(&key_request(), &mut sink)
        .expect("the same URL sends once allowed");
    assert_eq!(allowed_transport.call_count(), 1);
    let sent = allowed_transport.requests();
    assert_eq!(sent[0].url, "http://127.0.0.1:9/anthropic/v1/messages");
    assert!(sent[0].allow_insecure_http);
    assert!(headers_of(&sent[0]).contains(&(API_KEY_HEADER.to_string(), KEY.to_string())));

    // ── (8) 路由注册：`deepseek-official`，`provider_info` 的 name = `DeepSeek API`，卸载即摘 ──
    let route_transport = scripted(vec![ScriptedReply::response(
        200,
        ds::sse_text(&ds::text_events()),
    )]);
    let root = Context::root();
    let llm_fiber = root
        .plugin(LlmServicePlugin, Value::Null)
        .expect("mount llm plugin");
    block_on(llm_fiber.await_settled()).expect("llm plugin active");
    let plugin = DeepSeekApiKeyPlugin::with_source(
        ApiKeyOptions::new(Rc::clone(&route_transport) as Rc<dyn Transport>)
            .with_api_key_env("DSH_P103_B32_PLUGIN"),
        FixedSource::new(Some(KEY)) as Rc<dyn ApiKeySource>,
    );
    assert!(format!("{:?}", plugin).contains("api_key_env"));
    let api_key_fiber = root
        .plugin(plugin, Value::Null)
        .expect("mount the api-key provider plugin");
    block_on(api_key_fiber.await_settled()).expect("api-key provider plugin active");
    let llm: Rc<LlmRuntime> = root.get(&LLM).expect("llm service");
    let info = llm
        .provider_info(PROVIDER_ROUTE)
        .expect("the deepseek-official route is registered");
    assert_eq!(info.id, "deepseek-official");
    assert_eq!(info.name, "DeepSeek API");
    assert_eq!(PROVIDER_NAME, "DeepSeek API");
    let mut sink = ds::VecSink::default();
    llm.stream(&key_request(), &mut sink)
        .expect("a stream through the llm service");
    assert_eq!(route_transport.call_count(), 1);
    assert!(
        headers_of(&route_transport.requests()[0])
            .contains(&(API_KEY_HEADER.to_string(), KEY.to_string())),
        "the request sent through the registered route carries x-api-key"
    );
    assert!(sink.chunks.last().is_some_and(|chunk| chunk.is_finish()));
    block_on(api_key_fiber.dispose());
    assert!(
        llm.provider_info(PROVIDER_ROUTE).is_none(),
        "disposing the plugin removes the route it registered"
    );
    let mut sink = ds::VecSink::default();
    let err = llm
        .stream(&key_request(), &mut sink)
        .expect_err("no adapter after the plugin is disposed");
    assert_eq!(err.code(), &LlmFailureCode::NoAdapter);
    assert_eq!(
        route_transport.call_count(),
        1,
        "an unloaded route never reaches the transport"
    );
    // ── (9) 缺省的凭据来源（进程环境）走插件那条路：`DeepSeekApiKeyPlugin::new`（不注入替身） ──
    const ENV_SOURCE: &str = "DSH_P103_B32_ENV_SOURCE";
    std::env::set_var(ENV_SOURCE, KEY);
    let env_transport = scripted(vec![ScriptedReply::response(
        200,
        ds::sse_text(&ds::text_events()),
    )]);
    let env_root = Context::root();
    let env_llm_fiber = env_root
        .plugin(LlmServicePlugin, Value::Null)
        .expect("mount llm plugin");
    block_on(env_llm_fiber.await_settled()).expect("llm plugin active");
    let env_plugin = DeepSeekApiKeyPlugin::new(
        ApiKeyOptions::new(Rc::clone(&env_transport) as Rc<dyn Transport>)
            .with_api_key_env(ENV_SOURCE),
    );
    let env_fiber = env_root
        .plugin(env_plugin, Value::Null)
        .expect("mount the api-key plugin with the default (process environment) source");
    block_on(env_fiber.await_settled()).expect("the process-environment-sourced plugin is active");
    let env_llm: Rc<LlmRuntime> = env_root.get(&LLM).expect("llm service");
    let env_info = env_llm
        .provider_info(PROVIDER_ROUTE)
        .expect("the deepseek-official route is registered by the default-source plugin");
    assert_eq!(env_info.id, "deepseek-official");
    assert_eq!(env_info.name, "DeepSeek API");
    let mut env_sink = ds::VecSink::default();
    env_llm
        .stream(&key_request(), &mut env_sink)
        .expect("a stream through the default-source plugin");
    assert_eq!(env_transport.call_count(), 1);
    assert!(
        headers_of(&env_transport.requests()[0])
            .contains(&(API_KEY_HEADER.to_string(), KEY.to_string())),
        "the default ProcessEnvSource read the variable and injected x-api-key"
    );
    assert!(env_sink
        .chunks
        .last()
        .is_some_and(|chunk| chunk.is_finish()));
    block_on(env_fiber.dispose());
    block_on(env_llm_fiber.dispose());
    std::env::remove_var(ENV_SOURCE);
    block_on(llm_fiber.dispose());
}

// ---- P103-B33 ----

/// P103-B33：两个内置模型的静态目录与 `resolve_model` 的能力字段（含缺省 `maxTokens` 回落连接值）。
#[test]
fn p103_b33_catalog_model_info() {
    // 静态目录只有两个内置模型（不做 listing）。
    let models = default_models();
    assert_eq!(models.len(), 2);
    let flash_entry = &models[0];
    assert_eq!(flash_entry.id, FLASH_MODEL_ID);
    assert_eq!(flash_entry.id, "deepseek-flash");
    assert_eq!(flash_entry.name.as_deref(), Some("DeepSeek-V4.1-Flash"));
    assert_eq!(flash_entry.context_window, Some(OFFICIAL_CONTEXT_WINDOW));
    assert_eq!(flash_entry.context_window, Some(1_048_576));
    assert_eq!(
        flash_entry.max_tokens, None,
        "no per-model cap: falls back to the connection"
    );
    assert_eq!(
        flash_entry.system_prompt_update.as_deref(),
        Some("in-history")
    );
    assert_eq!(flash_entry.tool_update.as_deref(), Some("addition-only"));
    let pro_entry = &models[1];
    assert_eq!(pro_entry.id, PRO_MODEL_ID);
    assert_eq!(pro_entry.id, "deepseek-v4-pro");
    assert_eq!(pro_entry.name.as_deref(), Some("DeepSeek-V4-Pro"));
    assert_eq!(pro_entry.context_window, Some(OFFICIAL_CONTEXT_WINDOW));
    assert_eq!(pro_entry.max_tokens, None);
    assert!(
        pro_entry
            .description
            .as_deref()
            .is_some_and(|text| !text.is_empty()),
        "the pro model carries a description"
    );
    assert_eq!(pro_entry.system_prompt_update, None);
    assert_eq!(pro_entry.tool_update, None);

    // `resolve_model` 的能力字段（缺省连接）。
    let connection = resolve_options(&DeepSeekOptions::default()).expect("the default connection");
    assert_eq!(connection.max_tokens, DEFAULT_MAX_TOKENS);
    assert_eq!(connection.default_context_window, DEFAULT_CONTEXT_WINDOW);
    let flash = catalog_model_info(&connection, PROVIDER_ROUTE, FLASH_MODEL_ID);
    assert_eq!(flash.provider, PROVIDER_ROUTE);
    assert_eq!(flash.id, "deepseek-flash");
    assert_eq!(flash.name, "DeepSeek-V4.1-Flash");
    assert_eq!(flash.context_window, Some(1_048_576));
    assert_eq!(
        flash.default_max_tokens,
        Some(DEFAULT_MAX_TOKENS),
        "the model has no cap of its own: the connection maxTokens is the default"
    );
    let reasoning = flash.reasoning.as_ref().expect("the reasoning efforts");
    let effort_ids: Vec<&str> = reasoning
        .efforts
        .iter()
        .map(|effort| effort.id.as_str())
        .collect();
    assert_eq!(effort_ids, ["off", "low", "high", "max"]);
    assert_eq!(reasoning.default_effort.as_deref(), Some("high"));
    assert!(
        reasoning
            .efforts
            .iter()
            .all(|effort| !effort.name.is_empty() && effort.description.is_some()),
        "every effort carries a name and a description"
    );
    assert_eq!(flash.system_prompt_update.as_deref(), Some("in-history"));
    assert_eq!(flash.tool_update.as_deref(), Some("addition-only"));

    let pro = catalog_model_info(&connection, PROVIDER_ROUTE, PRO_MODEL_ID);
    assert_eq!(pro.provider, PROVIDER_ROUTE);
    assert_eq!(pro.id, "deepseek-v4-pro");
    assert_eq!(pro.name, "DeepSeek-V4-Pro");
    assert_eq!(pro.context_window, Some(1_048_576));
    assert_eq!(pro.default_max_tokens, Some(DEFAULT_MAX_TOKENS));
    let pro_efforts: Vec<&str> = pro
        .reasoning
        .as_ref()
        .expect("the reasoning efforts")
        .efforts
        .iter()
        .map(|effort| effort.id.as_str())
        .collect();
    assert_eq!(pro_efforts, ["off", "low", "high", "max"]);
    assert_eq!(
        pro.reasoning
            .as_ref()
            .expect("reasoning")
            .default_effort
            .as_deref(),
        Some("high")
    );
    assert_eq!(pro.system_prompt_update, None);
    assert_eq!(pro.tool_update, None);

    // 不在目录里的模型不拒：连接级缺省能力（上下文容量 = defaultContextWindow，两种中途更新都没有）。
    let unknown = catalog_model_info(&connection, PROVIDER_ROUTE, "deepseek-unknown");
    assert_eq!(unknown.provider, PROVIDER_ROUTE);
    assert_eq!(unknown.id, "deepseek-unknown");
    assert_eq!(unknown.name, "deepseek-unknown");
    assert_eq!(unknown.context_window, Some(DEFAULT_CONTEXT_WINDOW));
    assert_eq!(unknown.default_max_tokens, Some(DEFAULT_MAX_TOKENS));
    assert_eq!(unknown.system_prompt_update, None);
    assert_eq!(unknown.tool_update, None);

    // 连接换了 maxTokens 与 thinking 档位 ⇒ 目录条目的回落值与推理档位跟着走。
    let tuned = resolve_options(&DeepSeekOptions {
        max_tokens: Some(4_096),
        thinking: Some(ThinkingMode::Disabled),
        ..DeepSeekOptions::default()
    })
    .expect("a tuned connection");
    let tuned_flash = catalog_model_info(&tuned, PROVIDER_ROUTE, FLASH_MODEL_ID);
    assert_eq!(tuned_flash.default_max_tokens, Some(4_096));
    let tuned_reasoning = tuned_flash
        .reasoning
        .as_ref()
        .expect("the reasoning efforts");
    let tuned_ids: Vec<&str> = tuned_reasoning
        .efforts
        .iter()
        .map(|effort| effort.id.as_str())
        .collect();
    assert_eq!(tuned_ids, ["off"], "thinking disabled leaves one effort");
    assert_eq!(tuned_reasoning.default_effort.as_deref(), Some("off"));
    // 目录给的能力照旧：上下文容量不受连接的 maxTokens 影响。
    assert_eq!(tuned_flash.context_window, Some(1_048_576));

    // 经适配器（provider 的连接事实就是它）：`resolve_model` 走同一条。
    let transport = scripted(Vec::new());
    let (provider, _) = provider(&transport, "DSH_P103_B33_KEY", Some("sk-p103-b33-key"));
    let adapter = DeepSeekAdapter::new(
        Rc::clone(&transport) as Rc<dyn Transport>,
        Rc::new(provider),
    );
    let resolved = adapter
        .resolve_model(PROVIDER_ROUTE, FLASH_MODEL_ID)
        .expect("resolve_model through the adapter");
    assert_eq!(resolved, flash);
    assert_eq!(
        adapter
            .resolve_model(PROVIDER_ROUTE, PRO_MODEL_ID)
            .expect("resolve_model through the adapter"),
        pro
    );
}
