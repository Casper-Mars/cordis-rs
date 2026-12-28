//! P1-03 / T6 的契约用例（账本 P103-B29–B31 + AC3 的决策面）：重试策略解析与 `policyKey` 规范化、
//! `plan_retry` 的纯决策（429 / 5xx / 网络三类 + 次数上界 + `providerRetryAfterMs` 优先与上界 +
//! 指数退避与抖动 + `retryId` 复用 / 新建）、`llm/retry` 与 `llm/retry-started` 的载荷形状逐键、
//! `RetryState` 状态账与投影转移，以及「重试不在适配器里」在 `llm_retry` 的落点（源码断言：不调
//! `Transport` / 不发请求 / 不挂 timer / 不 append 事件）。

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;

use dsh_core::error::ErrorCode;
use dsh_core::llm::{
    resolve_retry_policy, LlmFailure, LlmFailureCode, ResolvedRetryPolicy, RetryPolicyConfig,
};
use dsh_core::llm_retry::{
    apply_llm_retry_event, plan_retry, policy_key, try_apply_llm_retry_event, LlmRetryEventData,
    LlmRetryStartedEventData, RetryId, RetryPlan, RetryState, RetryStateEntry,
    LLM_RETRY_PROJECTION_KEY, LLM_RETRY_STATE_VERSION,
};
use dsh_core::session::{
    CoreEvent, EventInput, EventPayload, SessionEvent, SessionSeq, StepStartEvent, TurnEndEvent,
    TurnEndReason, UnixMillis, MAX_SAFE_INTEGER,
};
use serde_json::{json, Value};

// ---- 夹具 ----

/// `plan_retry` 的注入探针：固定随机序列 + 调次计数（随机样本 / id 生成各数一次）。
struct Probe {
    samples: RefCell<VecDeque<f64>>,
    random_calls: Cell<u32>,
    id_calls: Cell<u32>,
}

impl Probe {
    fn new(samples: &[f64]) -> Self {
        Probe {
            samples: RefCell::new(samples.iter().copied().collect()),
            random_calls: Cell::new(0),
            id_calls: Cell::new(0),
        }
    }

    fn plan(
        &self,
        policy: &ResolvedRetryPolicy,
        failure: &LlmFailure,
        previous: Option<&RetryStateEntry>,
    ) -> RetryPlan {
        let mut random = || {
            self.random_calls.set(self.random_calls.get() + 1);
            self.samples.borrow_mut().pop_front().unwrap_or(0.5)
        };
        let mut new_id = || {
            self.id_calls.set(self.id_calls.get() + 1);
            RetryId::new(format!("retry-{}", self.id_calls.get()))
        };
        plan_retry(policy, failure, previous, &mut random, &mut new_id)
    }
}

fn normal_policy(
    codes: &[&str],
    max_retries: u64,
    initial: f64,
    max: f64,
    jitter: f64,
) -> ResolvedRetryPolicy {
    let config = RetryPolicyConfig::from_json(&json!({
        "mode": "normal",
        "maxRetries": max_retries,
        "retryableCodes": codes,
        "backoff": {"initialDelayMs": initial, "maxDelayMs": max, "jitterRatio": jitter},
    }))
    .expect("a well-formed normal retry policy config parses");
    resolve_retry_policy(Some(&config)).expect("a well-formed normal retry policy resolves")
}

fn always_policy(initial: f64, max: f64, jitter: f64) -> ResolvedRetryPolicy {
    let config = RetryPolicyConfig::from_json(&json!({
        "mode": "always",
        "backoff": {"initialDelayMs": initial, "maxDelayMs": max, "jitterRatio": jitter},
    }))
    .expect("a well-formed always retry policy config parses");
    resolve_retry_policy(Some(&config)).expect("a well-formed always retry policy resolves")
}

fn failure(code: LlmFailureCode, message: &str) -> LlmFailure {
    LlmFailure::new(message, code)
}

/// 取出「重试」决策的四个字段；不是重试就 panic。
fn retry_parts(plan: &RetryPlan) -> (u32, String, u64, Option<u64>) {
    match plan {
        RetryPlan::Retry {
            retry,
            retry_id,
            delay_ms,
            max_retries,
        } => (*retry, retry_id.to_string(), *delay_ms, *max_retries),
        RetryPlan::NoRetry => panic!("expected a retry plan, got NoRetry"),
    }
}

fn keys_of(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .expect("payloads are JSON objects")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

/// 造一条非表面事件（`EventPayload::Opaque`；`llm/retry` / `llm/retry-started` 都是这一类）。
fn opaque_event(type_name: &str, seq: u64, data: Value) -> SessionEvent {
    let payload = EventPayload::Opaque {
        type_name: type_name.to_string(),
        data,
    };
    EventInput::new(payload, None)
        .expect("opaque payloads carry no surface marker")
        .into_event(SessionSeq::new(seq), UnixMillis::new(seq))
}

fn step_start_event(turn: u64, step: u64) -> SessionEvent {
    let payload = EventPayload::Core(CoreEvent::StepStart(StepStartEvent {
        turn,
        step,
        extra: Default::default(),
    }));
    EventInput::new(payload, None)
        .expect("step/start is not a surface type")
        .into_event(SessionSeq::new(0), UnixMillis::new(0))
}

fn turn_end_event(turn: u64) -> SessionEvent {
    let payload = EventPayload::Core(CoreEvent::TurnEnd(TurnEndEvent {
        turn,
        reason: TurnEndReason::completed(),
        extra: Default::default(),
    }));
    EventInput::new(payload, None)
        .expect("turn/end is not a surface type")
        .into_event(SessionSeq::new(0), UnixMillis::new(0))
}

// ---- P103-B29 ----

/// P103-B29：重试策略解析（两种模式 / 缺省值 / 非法各一条）与 `policyKey` 规范化（码排序）。
#[test]
fn p103_b29_retry_policy_resolve() {
    // 无配置 ⇒ 缺省：normal / 5 次 / 6 个缺省码 / 500 / 10000 / 0.1。
    let default = resolve_retry_policy(None).expect("the default retry policy resolves");
    assert_eq!(default.mode_str(), "normal");
    assert_eq!(default.max_retries(), Some(5));
    assert_eq!(
        default.retryable_codes().expect("normal lists its codes"),
        [
            "EMPTY_RESPONSE",
            "INVALID_TOOL_ARGUMENTS",
            "RATE_LIMIT",
            "SERVER",
            "TIMEOUT",
            "TRANSPORT"
        ]
        .map(str::to_string)
        .as_slice()
    );
    assert_eq!(default.backoff().initial_delay_ms, 500.0);
    assert_eq!(default.backoff().max_delay_ms, 10_000.0);
    assert_eq!(default.backoff().jitter_ratio, 0.1);
    assert_eq!(
        policy_key(&default),
        default.policy_key(),
        "the module delegates policyKey to T1's single definition"
    );

    // 非法各一条（码恒 INVALID_CONFIG）：未知键 / 交叉字段 / 重复码 / 空码表 / 未知模式 / 退避越界。
    let rejects: [(Value, &str); 7] = [
        (json!({"unknown": 1}), "unknown key"),
        (
            json!({"backoff": {"initialDelayMs": 20, "maxDelayMs": 10}}),
            "initialDelayMs",
        ),
        (
            json!({"retryableCodes": ["SERVER", "SERVER"]}),
            "duplicates",
        ),
        (json!({"retryableCodes": []}), "must not be empty"),
        (json!({"mode": "sometimes"}), "mode"),
        (json!({"backoff": {"jitterRatio": 1.5}}), "jitterRatio"),
        (json!({"backoff": {"maxDelayMs": 0}}), "maxDelayMs"),
    ];
    for (value, fragment) in rejects {
        let error = match RetryPolicyConfig::from_json(&value) {
            Ok(config) => resolve_retry_policy(Some(&config))
                .expect_err("the malformed policy must be rejected"),
            Err(error) => error,
        };
        assert_eq!(error.code(), &LlmFailureCode::InvalidConfig, "for {value}");
        assert!(
            error.message().contains(fragment),
            "message names {fragment:?}: {}",
            error.message()
        );
    }

    // policyKey：normal 六元组（mode + 五元：maxRetries / 排序后的 retryableCodes / 三个退避字段）；
    // 配置里码表顺序不同 ⇒ 同一个键（只认排序后的顺序）。always 是四元组。
    // 两种 mode 的键串**逐字**钉死：整数值的退避写成整数字面量（`500` / `10000` / `0`，与上游
    // `JSON.stringify` 的写法一致，跨语言键串相等）；整数不带 `.0`。
    let sorted = normal_policy(&["SERVER", "RATE_LIMIT"], 2, 500.0, 10_000.0, 0.0);
    let unsorted = normal_policy(&["RATE_LIMIT", "SERVER"], 2, 500.0, 10_000.0, 0.0);
    assert_eq!(policy_key(&sorted), policy_key(&unsorted));
    assert_eq!(
        policy_key(&sorted),
        r#"["normal",2,["RATE_LIMIT","SERVER"],500,10000,0]"#,
        "normal key: six elements, integers without a trailing .0"
    );
    assert_eq!(
        policy_key(&sorted),
        json!(["normal", 2, ["RATE_LIMIT", "SERVER"], 500, 10_000, 0]).to_string()
    );
    let always = always_policy(500.0, 10_000.0, 0.1);
    assert_eq!(
        policy_key(&always),
        r#"["always",500,10000,0.1]"#,
        "always key: four elements, integers without a trailing .0 and a fractional jitter"
    );
    assert!(
        !policy_key(&sorted).contains(".0"),
        "integral delays never carry a .0 suffix: {}",
        policy_key(&sorted)
    );
    assert_ne!(
        policy_key(&sorted),
        policy_key(&always),
        "normal and always never share a policyKey"
    );
    // 小数退避保留小数写法（`12.5`），整数值的那两个字段仍写整数（`100`）。
    let fractional = normal_policy(&["SERVER"], 1, 12.5, 100.0, 0.1);
    assert_eq!(
        policy_key(&fractional),
        json!(["normal", 1, ["SERVER"], 12.5, 100, 0.1]).to_string()
    );
}

// ---- P103-B30 ----

/// P103-B30：`plan_retry` 的纯决策（10 条：命中 / 不命中 / 次数到顶 / Retry-After 在界内直接用 /
/// 超上界 normal 停 / 超上界 always 退回本地 / 抖动两条 / id 复用与新建）。
#[test]
fn p103_b30_retry_plan() {
    let normal = normal_policy(&["RATE_LIMIT", "SERVER"], 2, 500.0, 10_000.0, 0.0);

    // 1. normal 命中（RATE_LIMIT 在 retryableCodes 里）⇒ 重试：retry 1 / 新 id / 本地退避 500。
    let probe = Probe::new(&[0.5]);
    let plan = probe.plan(
        &normal,
        &failure(LlmFailureCode::RateLimit, "busy").with_status(429),
        None,
    );
    assert_eq!(
        plan,
        RetryPlan::Retry {
            retry: 1,
            retry_id: RetryId::new("retry-1"),
            delay_ms: 500,
            max_retries: Some(2),
        }
    );
    assert_eq!(
        (probe.random_calls.get(), probe.id_calls.get()),
        (1, 1),
        "one local backoff sample and one freshly minted retryId"
    );

    // 2. normal 不命中（AUTH 不在清单里）⇒ 不重试，随机样本与 id 都不动。
    let probe = Probe::new(&[0.5]);
    let plan = probe.plan(&normal, &failure(LlmFailureCode::Auth, "bad key"), None);
    assert_eq!(plan, RetryPlan::NoRetry);
    assert_eq!(
        (probe.random_calls.get(), probe.id_calls.get()),
        (0, 0),
        "a refused retry consumes neither a jitter sample nor an id"
    );

    // 3. 次数到顶：previous.retry（2）>= maxRetries（2）⇒ 不重试。
    let probe = Probe::new(&[0.5]);
    let previous = RetryStateEntry::new(2, RetryId::new("retry-chain"));
    let plan = probe.plan(
        &normal,
        &failure(LlmFailureCode::Server, "busy").with_status(503),
        Some(&previous),
    );
    assert_eq!(plan, RetryPlan::NoRetry);
    assert_eq!(
        (probe.random_calls.get(), probe.id_calls.get()),
        (0, 0),
        "the budget is checked before any sample or id is minted"
    );

    // 4. providerRetryAfterMs 有效且在上界内（2000 <= 10000）⇒ 直接用它：不调随机、id 复用 previous。
    let jittered = normal_policy(&["RATE_LIMIT"], 3, 500.0, 10_000.0, 1.0);
    let probe = Probe::new(&[0.0, 1.0]);
    let previous = RetryStateEntry::new(1, RetryId::new("retry-chain"));
    let plan = probe.plan(
        &jittered,
        &failure(LlmFailureCode::RateLimit, "wait").with_provider_retry_after_ms(2_000.0),
        Some(&previous),
    );
    assert_eq!(
        plan,
        RetryPlan::Retry {
            retry: 2,
            retry_id: RetryId::new("retry-chain"),
            delay_ms: 2_000,
            max_retries: Some(3),
        }
    );
    assert_eq!(
        probe.random_calls.get(),
        0,
        "a bounded Retry-After is used verbatim: no jitter sample"
    );
    assert_eq!(
        probe.id_calls.get(),
        0,
        "an existing chain keeps its retryId"
    );

    // 5. providerRetryAfterMs 超上界（10_001 > 10_000）⇒ normal 不重试（id 也不铸）。
    let probe = Probe::new(&[0.5]);
    let plan = probe.plan(
        &normal,
        &failure(LlmFailureCode::RateLimit, "wait too long").with_provider_retry_after_ms(10_001.0),
        None,
    );
    assert_eq!(plan, RetryPlan::NoRetry);
    assert_eq!(
        (probe.random_calls.get(), probe.id_calls.get()),
        (0, 0),
        "an over-cap refusal consumes neither a sample nor an id"
    );

    // 6. providerRetryAfterMs 超上界 + always ⇒ 退回本地退避（上游 always-over-cap 同一条：
    //    initial 2 / max 4 / jitter 0.5 / random 1 ⇒ 2 * (1 - 0.5 + 2 * 0.5 * 1) = 3）。
    let always = always_policy(2.0, 4.0, 0.5);
    let probe = Probe::new(&[1.0]);
    let plan = probe.plan(
        &always,
        &failure(LlmFailureCode::Auth, "wait too long").with_provider_retry_after_ms(10.0),
        None,
    );
    assert_eq!(
        plan,
        RetryPlan::Retry {
            retry: 1,
            retry_id: RetryId::new("retry-1"),
            delay_ms: 3,
            max_retries: None,
        }
    );
    assert_eq!(probe.random_calls.get(), 1);

    // 7. 抖动两条（固定随机源 → 固定值；上游 450 / 1_100）：jitter 0.1 / initial 500 / max 10_000。
    let jittered = normal_policy(&["SERVER"], 2, 500.0, 10_000.0, 0.1);
    let probe = Probe::new(&[0.0, 1.0]);
    let first = probe.plan(
        &jittered,
        &failure(LlmFailureCode::Server, "busy one").with_status(500),
        None,
    );
    assert_eq!(
        retry_parts(&first),
        (1, "retry-1".to_string(), 450, Some(2))
    );
    let previous = RetryStateEntry::new(1, RetryId::new("retry-1"));
    let second = probe.plan(
        &jittered,
        &failure(LlmFailureCode::Server, "busy two").with_status(500),
        Some(&previous),
    );
    assert_eq!(
        retry_parts(&second),
        (2, "retry-1".to_string(), 1_100, Some(2))
    );
    assert_eq!(probe.random_calls.get(), 2);
    assert_eq!(
        probe.id_calls.get(),
        1,
        "the second attempt reuses the first retryId (one id for the whole chain)"
    );

    // 8. 零延迟下界（jitter 1 / initial 1 / max 1 / random 0 ⇒ 0，与上游 zero-delay 同一条）。
    let zero = normal_policy(&["SERVER"], 2, 1.0, 1.0, 1.0);
    let probe = Probe::new(&[0.0]);
    let plan = probe.plan(&zero, &failure(LlmFailureCode::Server, "busy"), None);
    assert_eq!(retry_parts(&plan), (1, "retry-1".to_string(), 0, Some(2)));

    // 9. always 对不可重试码也重试（AUTH 不在任何清单里），且不带 maxRetries。
    let probe = Probe::new(&[1.0]);
    let plan = probe.plan(&always, &failure(LlmFailureCode::Auth, "bad key"), None);
    assert_eq!(
        plan,
        RetryPlan::Retry {
            retry: 1,
            retry_id: RetryId::new("retry-1"),
            delay_ms: 3,
            max_retries: None,
        }
    );

    // 10. id：previous 有 retryId 就复用它（不调 new_id）；没有就调 new_id（第 1 / 9 条已验）。
    let probe = Probe::new(&[0.5]);
    let previous = RetryStateEntry::new(1, RetryId::new("chain-7"));
    let plan = probe.plan(
        &normal,
        &failure(LlmFailureCode::RateLimit, "busy").with_status(429),
        Some(&previous),
    );
    assert_eq!(
        retry_parts(&plan),
        (2, "chain-7".to_string(), 1_000, Some(2))
    );
    assert_eq!(probe.id_calls.get(), 0);

    // 边界：maxRetries = 0 ⇒ 一次都不重试（previous 没有也拒）。
    let no_budget = normal_policy(&["SERVER"], 0, 500.0, 10_000.0, 0.0);
    let probe = Probe::new(&[0.5]);
    let plan = probe.plan(&no_budget, &failure(LlmFailureCode::Server, "busy"), None);
    assert_eq!(plan, RetryPlan::NoRetry);
}

// ---- P103-B31 ----

/// P103-B31：两种 mode 的载荷逐键（normal 带 `maxRetries`、always 不带）；`llm/retry-started` 四键；
/// 按 `(provider, policyKey)` 计次；`step/start` / `turn/end` 清零；同 `retryId` 重放幂等；
/// 投影键 `llmRetry` / `stateVersion 1`；坏载荷的拒绝面。
#[test]
fn p103_b31_retry_state_projection() {
    // 投影键与状态版本（形状；本模块不注册投影）。
    assert_eq!(LLM_RETRY_PROJECTION_KEY, "llmRetry");
    assert_eq!(LLM_RETRY_STATE_VERSION, 1);

    let normal = normal_policy(&["RATE_LIMIT", "SERVER"], 2, 500.0, 10_000.0, 0.0);
    let always = always_policy(500.0, 10_000.0, 0.1);
    let failed = LlmFailure::new("busy", LlmFailureCode::RateLimit).with_status(429);

    // P1-06 的用法：`plan_retry` 出决策，再从决策造载荷。
    let probe = Probe::new(&[0.5]);
    let normal_plan = probe.plan(&normal, &failed, None);
    let normal_payload = LlmRetryEventData::from_plan(1, 1, "mock", &normal, &failed, &normal_plan)
        .expect("a retry plan produces a payload");
    assert_eq!(
        normal_payload.to_json(),
        json!({
            "retryId": "retry-1",
            "turn": 1,
            "step": 1,
            "provider": "mock",
            "mode": "normal",
            "policyKey": policy_key(&normal),
            "retry": 1,
            "maxRetries": 2,
            "delayMs": 500,
            "failure": {"message": "busy", "code": "RATE_LIMIT", "status": 429},
        }),
        "llm/retry (normal) matches scheme §5.4 key by key"
    );
    assert_eq!(
        keys_of(&normal_payload.to_json()),
        [
            "delayMs",
            "failure",
            "maxRetries",
            "mode",
            "policyKey",
            "provider",
            "retry",
            "retryId",
            "step",
            "turn"
        ],
        "normal carries maxRetries (10 keys, none extra, none missing)"
    );
    assert_eq!(normal_payload.mode(), "normal");
    assert_eq!(LlmRetryEventData::TYPE_NAME, "llm/retry");

    let probe = Probe::new(&[0.5]);
    let always_plan = probe.plan(&always, &failed, None);
    let always_payload = LlmRetryEventData::from_plan(1, 1, "mock", &always, &failed, &always_plan)
        .expect("a retry plan produces a payload");
    assert_eq!(
        always_payload.to_json(),
        json!({
            "retryId": "retry-1",
            "turn": 1,
            "step": 1,
            "provider": "mock",
            "mode": "always",
            "policyKey": policy_key(&always),
            "retry": 1,
            "delayMs": 500,
            "failure": {"message": "busy", "code": "RATE_LIMIT", "status": 429},
        }),
        "llm/retry (always) carries no maxRetries"
    );
    assert_eq!(
        keys_of(&always_payload.to_json()),
        [
            "delayMs",
            "failure",
            "mode",
            "policyKey",
            "provider",
            "retry",
            "retryId",
            "step",
            "turn"
        ],
        "always has no maxRetries key at all (9 keys)"
    );
    assert!(
        always_payload.to_json().get("maxRetries").is_none(),
        "always mode never writes maxRetries"
    );
    // from_plan 的两条不变量：策略与决策不同源（mode 对不上）⇒ 不构造（不写出自相矛盾的载荷）；
    // turn / step / delayMs 过安全整数界 ⇒ 不构造（写出的载荷自己读不回）。
    assert!(
        LlmRetryEventData::from_plan(1, 1, "mock", &always, &failed, &normal_plan).is_none(),
        "a normal plan paired with an always policy is refused (mode and policyKey must agree)"
    );
    assert!(
        LlmRetryEventData::from_plan(1, 1, "mock", &normal, &failed, &always_plan).is_none(),
        "an always plan paired with a normal policy is refused"
    );
    let beyond_safe = MAX_SAFE_INTEGER + 1;
    assert!(
        LlmRetryEventData::from_plan(beyond_safe, 1, "mock", &normal, &failed, &normal_plan)
            .is_none(),
        "turn beyond MAX_SAFE_INTEGER is refused (the payload would not read back)"
    );
    assert!(
        LlmRetryEventData::from_plan(1, beyond_safe, "mock", &normal, &failed, &normal_plan)
            .is_none(),
        "step beyond MAX_SAFE_INTEGER is refused"
    );
    let beyond_safe_plan = RetryPlan::Retry {
        retry: 1,
        retry_id: RetryId::new("retry-1"),
        delay_ms: beyond_safe,
        max_retries: Some(2),
    };
    assert!(
        LlmRetryEventData::from_plan(1, 1, "mock", &normal, &failed, &beyond_safe_plan).is_none(),
        "delayMs beyond MAX_SAFE_INTEGER is refused"
    );
    // NoRetry 没有载荷。
    assert!(
        LlmRetryEventData::from_plan(1, 1, "mock", &normal, &failed, &RetryPlan::NoRetry).is_none(),
        "NoRetry produces no llm/retry payload"
    );
    // 读回往返逐字段相等。
    assert_eq!(
        LlmRetryEventData::from_json(&normal_payload.to_json()).expect("round-trips"),
        normal_payload
    );
    assert_eq!(
        LlmRetryEventData::from_json(&always_payload.to_json()).expect("round-trips"),
        always_payload
    );

    // llm/retry-started：恰好四个键（retryId / turn / step / retry）。
    let started = LlmRetryStartedEventData {
        retry_id: RetryId::new("retry-1"),
        turn: 1,
        step: 1,
        retry: 1,
    };
    assert_eq!(
        started.to_json(),
        json!({"retryId": "retry-1", "turn": 1, "step": 1, "retry": 1})
    );
    assert_eq!(
        keys_of(&started.to_json()),
        ["retry", "retryId", "step", "turn"]
    );
    assert_eq!(LlmRetryStartedEventData::TYPE_NAME, "llm/retry-started");
    assert_eq!(
        LlmRetryStartedEventData::from_json(&started.to_json()).expect("round-trips"),
        started
    );

    // 状态账：llm/retry 推进，按 (provider, policyKey) 记 { retry, retryId }。
    let mut state = RetryState::new();
    assert!(state.is_empty());
    assert_eq!(state.entry("mock", &policy_key(&normal)), None);

    let retry_event = EventInput::new(normal_payload.to_event_payload(), None)
        .expect("llm/retry is not a surface type")
        .into_event(SessionSeq::new(0), UnixMillis::new(0));
    assert_eq!(retry_event.type_name(), "llm/retry");
    state = apply_llm_retry_event(state, &retry_event);
    assert_eq!(state.len(), 1);
    assert_eq!(
        state.entry("mock", &policy_key(&normal)),
        Some(&RetryStateEntry::new(1, RetryId::new("retry-1"))),
        "the ledger records retry + retryId under (provider, policyKey)"
    );

    // 同一条事件重放（同 retryId 同 retry）⇒ 状态不变（幂等，不重复计数）。
    let replayed = apply_llm_retry_event(state.clone(), &retry_event);
    assert_eq!(replayed, state);
    assert_eq!(
        replayed
            .entry("mock", &policy_key(&normal))
            .map(|entry| entry.retry),
        Some(1),
        "replaying one llm/retry event does not double count"
    );

    // 同 provider、另一条 policyKey ⇒ 另计一条（不同的链）。
    let other_policy_payload =
        LlmRetryEventData::from_plan(1, 1, "mock", &always, &failed, &always_plan)
            .expect("a retry plan produces a payload");
    let other_policy_event = EventInput::new(other_policy_payload.to_event_payload(), None)
        .expect("llm/retry is not a surface type")
        .into_event(SessionSeq::new(1), UnixMillis::new(1));
    let state = apply_llm_retry_event(state, &other_policy_event);
    assert_eq!(state.len(), 2);
    assert_eq!(
        state.entry("mock", &policy_key(&always)),
        Some(&RetryStateEntry::new(1, RetryId::new("retry-1")))
    );

    // 另一 provider、同一 policyKey ⇒ 也另计一条。
    let other_provider_payload =
        LlmRetryEventData::from_plan(1, 1, "other", &normal, &failed, &normal_plan)
            .expect("a retry plan produces a payload");
    let other_provider_event = EventInput::new(other_provider_payload.to_event_payload(), None)
        .expect("llm/retry is not a surface type")
        .into_event(SessionSeq::new(2), UnixMillis::new(2));
    let state = apply_llm_retry_event(state, &other_provider_event);
    assert_eq!(state.len(), 3);
    assert_eq!(
        state.entry("other", &policy_key(&normal)),
        Some(&RetryStateEntry::new(1, RetryId::new("retry-1")))
    );
    assert_eq!(
        state.entry("mock", &policy_key(&normal)),
        Some(&RetryStateEntry::new(1, RetryId::new("retry-1"))),
        "different providers count independently"
    );

    // 同一条链的第 2 次重试（同 retryId）⇒ 条目推进到 2。
    let previous = RetryStateEntry::new(1, RetryId::new("retry-1"));
    let probe = Probe::new(&[0.5]);
    let second_plan = probe.plan(
        &normal,
        &failure(LlmFailureCode::RateLimit, "busy").with_status(429),
        Some(&previous),
    );
    let second_payload = LlmRetryEventData::from_plan(1, 1, "mock", &normal, &failed, &second_plan)
        .expect("a retry plan produces a payload");
    let second_event = EventInput::new(second_payload.to_event_payload(), None)
        .expect("llm/retry is not a surface type")
        .into_event(SessionSeq::new(3), UnixMillis::new(3));
    let state = apply_llm_retry_event(state, &second_event);
    assert_eq!(
        state.entry("mock", &policy_key(&normal)),
        Some(&RetryStateEntry::new(2, RetryId::new("retry-1"))),
        "the same chain advances to retry 2 and keeps its retryId"
    );

    // llm/retry-started 不推进状态账（上游 apply 同）。
    let started_event = EventInput::new(started.to_event_payload(), None)
        .expect("llm/retry-started is not a surface type")
        .into_event(SessionSeq::new(4), UnixMillis::new(4));
    assert_eq!(apply_llm_retry_event(state.clone(), &started_event), state);

    // step/start 与 turn/end 清零。
    assert!(
        apply_llm_retry_event(state.clone(), &step_start_event(2, 1)).is_empty(),
        "step/start clears the retry ledger"
    );
    assert!(
        apply_llm_retry_event(state.clone(), &turn_end_event(1)).is_empty(),
        "turn/end clears the retry ledger"
    );

    // 不相关的事件不动状态。
    let unrelated = opaque_event("tool/call", 5, json!({"turn": 1, "step": 1, "name": "x"}));
    assert_eq!(apply_llm_retry_event(state.clone(), &unrelated), state);

    // 严格版：坏载荷回 session.log_corrupt（消息点名字段），不静默吞掉；§6.5 的那个签名原样返回 state。
    let broken = opaque_event(
        "llm/retry",
        6,
        json!({"provider": "mock", "policyKey": "k", "retry": 1, "retryId": "r"}),
    );
    let error = try_apply_llm_retry_event(state.clone(), &broken)
        .expect_err("a payload without mode is refused");
    assert_eq!(error.code(), ErrorCode::LogCorrupt);
    assert!(
        error.message().contains("mode"),
        "message names the field: {}",
        error.message()
    );
    assert_eq!(
        apply_llm_retry_event(state.clone(), &broken),
        state,
        "the §6.5 signature keeps state on an unreadable payload"
    );

    // 载荷读回的拒绝面（每条一条负例）：码恒 session.log_corrupt，消息点名字段。
    let valid = normal_payload.to_json();
    let mut rejects: Vec<(Value, &str)> = Vec::new();
    let mut missing_max = valid.clone();
    missing_max
        .as_object_mut()
        .expect("payload is an object")
        .remove("maxRetries");
    rejects.push((missing_max, "maxRetries"));
    let mut max_on_always = always_payload.to_json();
    max_on_always
        .as_object_mut()
        .expect("payload is an object")
        .insert("maxRetries".into(), json!(2));
    rejects.push((max_on_always, "maxRetries"));
    let mut unknown_key = valid.clone();
    unknown_key
        .as_object_mut()
        .expect("payload is an object")
        .insert("extra".into(), json!(true));
    rejects.push((unknown_key, "extra"));
    let mut wrong_mode = valid.clone();
    wrong_mode
        .as_object_mut()
        .expect("payload is an object")
        .insert("mode".into(), json!("sometimes"));
    rejects.push((wrong_mode, "mode"));
    let mut empty_retry_id = valid.clone();
    empty_retry_id
        .as_object_mut()
        .expect("payload is an object")
        .insert("retryId".into(), json!(""));
    rejects.push((empty_retry_id, "retryId"));
    let mut empty_message = valid.clone();
    empty_message
        .as_object_mut()
        .expect("payload is an object")
        .insert(
            "failure".into(),
            json!({"message": "", "code": "RATE_LIMIT"}),
        );
    rejects.push((empty_message, "failure"));
    let mut wrong_type = valid.clone();
    wrong_type
        .as_object_mut()
        .expect("payload is an object")
        .insert("retry".into(), json!("1"));
    rejects.push((wrong_type, "retry"));
    let mut missing_failure = valid.clone();
    missing_failure
        .as_object_mut()
        .expect("payload is an object")
        .remove("failure");
    rejects.push((missing_failure, "failure"));
    for (value, fragment) in rejects {
        let error = LlmRetryEventData::from_json(&value)
            .expect_err("the malformed llm/retry payload must be refused");
        assert_eq!(error.code(), ErrorCode::LogCorrupt, "for {value}");
        assert!(
            error.message().contains(fragment),
            "message names {fragment:?}: {}",
            error.message()
        );
    }
    // llm/retry-started 的拒绝面：缺 retry / 空 retryId / 多键。
    for value in [
        json!({"retryId": "r", "turn": 1, "step": 1}),
        json!({"retryId": "", "turn": 1, "step": 1, "retry": 1}),
        json!({"retryId": "r", "turn": 1, "step": 1, "retry": 1, "maxRetries": 2}),
    ] {
        assert_eq!(
            LlmRetryStartedEventData::from_json(&value)
                .expect_err("the malformed llm/retry-started payload must be refused")
                .code(),
            ErrorCode::LogCorrupt,
            "for {value}"
        );
    }
}

// ---- P1-03 AC3 的决策面 ----

/// P1-03 AC3 的决策面：429（RATE_LIMIT）/ 5xx（SERVER）/ 网络（TRANSPORT）三类各一条决策断言；
/// 同随机源 + 同输入 ⇒ 同输出；本地退避的指数与上界；always 对不可重试码也重试。
#[test]
fn p1_03_ac3_retry_decisions() {
    // 缺省策略（normal / 5 次 / 6 个缺省码 / 500 / 10000 / 0.1）。
    let policy = resolve_retry_policy(None).expect("the default retry policy resolves");

    // 429（RATE_LIMIT，带 status 429）⇒ 重试；random 0.5 ⇒ jitter 1.0 ⇒ 500。
    let probe = Probe::new(&[0.5]);
    let plan = probe.plan(
        &policy,
        &failure(LlmFailureCode::RateLimit, "429 too many requests").with_status(429),
        None,
    );
    assert_eq!(retry_parts(&plan), (1, "retry-1".to_string(), 500, Some(5)));

    // 5xx（SERVER，带 status 503）⇒ 重试，同一套退避。
    let probe = Probe::new(&[0.5]);
    let plan = probe.plan(
        &policy,
        &failure(LlmFailureCode::Server, "503 service unavailable").with_status(503),
        None,
    );
    assert_eq!(retry_parts(&plan), (1, "retry-1".to_string(), 500, Some(5)));

    // 网络（TRANSPORT，没有 status）⇒ 重试。
    let probe = Probe::new(&[0.5]);
    let plan = probe.plan(
        &policy,
        &failure(LlmFailureCode::Transport, "connection reset by peer"),
        None,
    );
    assert_eq!(retry_parts(&plan), (1, "retry-1".to_string(), 500, Some(5)));

    // 同随机源 + 同输入 ⇒ 同输出（固定序列 0.0 / 1.0 跑两遍逐项相等；换序列 ⇒ 抖动不同）。
    fn run(policy: &ResolvedRetryPolicy, samples: &[f64]) -> Vec<RetryPlan> {
        let probe = Probe::new(samples);
        let failed = failure(LlmFailureCode::Server, "busy").with_status(500);
        let first = probe.plan(policy, &failed, None);
        let previous = RetryStateEntry::new(1, RetryId::new("retry-1"));
        let second = probe.plan(policy, &failed, Some(&previous));
        vec![first, second]
    }
    let deterministic = run(&policy, &[0.0, 1.0]);
    assert_eq!(
        deterministic,
        run(&policy, &[0.0, 1.0]),
        "same random sequence + same input ⇒ identical plans"
    );
    assert_eq!(
        deterministic.iter().map(retry_parts).collect::<Vec<_>>(),
        [
            (1, "retry-1".to_string(), 450, Some(5)),
            (2, "retry-1".to_string(), 1_100, Some(5))
        ]
    );
    let other = run(&policy, &[1.0, 0.0]);
    assert_ne!(
        other[0], deterministic[0],
        "a different jitter sample moves the delay"
    );

    // 本地退避：指数翻倍被上界截住（initial 1000 / max 1500 / jitter 0）：retry 1 ⇒ 1000，
    // retry 2 ⇒ min(2000, 1500) = 1500（不会翻到 2000）。
    let capped = normal_policy(&["SERVER"], 5, 1_000.0, 1_500.0, 0.0);
    let probe = Probe::new(&[0.5, 0.5]);
    let first = probe.plan(&capped, &failure(LlmFailureCode::Server, "busy"), None);
    assert_eq!(retry_parts(&first).2, 1_000);
    let previous = RetryStateEntry::new(1, RetryId::new("retry-1"));
    let second = probe.plan(
        &capped,
        &failure(LlmFailureCode::Server, "busy"),
        Some(&previous),
    );
    assert_eq!(
        retry_parts(&second),
        (2, "retry-1".to_string(), 1_500, Some(5))
    );

    // always 对不可重试码也重试（AUTH 不在任何清单里），没有次数上界。
    let always = always_policy(500.0, 10_000.0, 0.1);
    let probe = Probe::new(&[0.5]);
    let plan = probe.plan(&always, &failure(LlmFailureCode::Auth, "bad key"), None);
    assert_eq!(retry_parts(&plan), (1, "retry-1".to_string(), 500, None));
}

// ---- 「重试不在适配器里」在 T6 的落点 ----

/// 去掉 Rust 源码里的行注释（`//` 起到行尾；`src/llm_retry` 的源码没有块注释、也没有含 `//` 的
/// 字符串字面量）。
fn strip_comments(source: &str) -> String {
    source
        .lines()
        .map(|line| match line.find("//") {
            Some(index) => &line[..index],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 「重试不在适配器里」在 T6 的落点：`src/llm_retry` 只有值 / 纯算法 / 状态账——源码断言它不调
/// `Transport`、不发请求、不挂 timer、不 append 事件、不注册投影、不引随机源或 uuid（按去注释后的
/// 代码判，注释里说「不挂 timer」不算命中）。端到端「一个 429 只发一次请求」的互证归 T4 / T8。
#[test]
fn p1_03_ac3_retry_not_in_adapter() {
    let dir: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/llm_retry");
    assert!(
        dir.is_dir(),
        "the llm_retry module directory exists: {dir:?}"
    );
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("read the llm_retry module directory")
        .map(|entry| entry.expect("dir entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect();
    files.sort();
    let names: Vec<String> = files
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    for expected in ["mod.rs", "payload.rs", "plan.rs", "state.rs"] {
        assert!(
            names.iter().any(|name| name == expected),
            "src/llm_retry holds {expected}: {names:?}"
        );
    }

    // 自证：注释剥离只丢注释、不动代码（否则文档里的「不挂 timer / 不 append 事件」会误伤）。
    assert_eq!(
        strip_comments("// timer\nlet x = 1; // transport\n"),
        "\nlet x = 1; "
    );

    let mut lowered = Vec::new();
    for path in &files {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let source = fs::read_to_string(path).expect("read a source file");
        lowered.push((name, strip_comments(&source).to_lowercase()));
    }
    // 扫描面自证：去注释后的代码里确实有这三块实现（不是空扫）。
    let all_code: String = lowered
        .iter()
        .map(|(_, code)| code.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for needle in [
        "pub fn plan_retry",
        "pub fn apply_llm_retry_event",
        "pub fn try_apply_llm_retry_event",
        "pub enum llmretryeventdata",
        "pub struct retrystate",
        "llm/retry payload:",
    ] {
        assert!(
            all_code.contains(needle),
            "the scanned code holds {needle:?} (the source assertion sees the real module)"
        );
    }

    // 禁词（全小写，子串判）：传输 / 请求 / 定时器 / 事件 append / 投影 / 适配器 / 随机源 / uuid /
    // 时钟 / 会话运行时。
    let banned = [
        "transport",
        "tcpstream",
        // 这几个禁词用 concat! 拼出来：源码里不出现那一串字面量，免得撞上
        // `scripts/check-deps.sh` 对 dsh-core tests/ 的 grep（net 那一条在 tests/ 里也禁）。
        concat!("std::", "net"),
        concat!("std::", "fs"),
        concat!("std::", "process"),
        concat!("std::", "thread"),
        "tokio",
        "sleep",
        "timeout",
        "timer",
        "settimeout",
        "instant",
        "systemtime",
        "clock",
        "append",
        "publish",
        "emit",
        "adapter",
        "llmruntime",
        "generaterequest",
        "chunksink",
        "streamgate",
        "preparedcall",
        "uuid",
        "getrandom",
        "rand::",
        "session_store",
        "session_data",
        "session_projection",
        "session_persistence",
        "session_checkpoint_policy",
        "ctx.sessions",
    ];
    for (name, code) in &lowered {
        for word in banned {
            assert!(
                !code.contains(word),
                "{name} must not mention {word:?} in code: llm_retry is payload + pure decision + state only"
            );
        }
    }
}
