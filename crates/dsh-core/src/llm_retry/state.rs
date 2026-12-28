//! 重试状态账与投影转移（P1-03 方案 §5.4 / §6.5；账本 P103-B31）。
//!
//! 形状照上游 `llmRetry` 投影（`stateVersion 1`）：按 `(provider, policyKey)` 记
//! `{ retry, retryId }`。转移与上游 `index.ts` 的 `apply` 同形：
//!
//! - `step/start` / `turn/end` ⇒ **清空**（新的一步 / 新的一轮重新计次）；
//! - `llm/retry` ⇒ 按 `(provider, policyKey)` 记下事件里的 `retry` 与 `retryId`（同一序列复用同一
//!   个 `retryId`）；同一条事件重放（同 `retry` 同 `retryId`）得到同一个状态（**幂等**，不重复
//!   计数）；
//! - 其它事件（含 `llm/retry-started`）⇒ 不动状态。
//!
//! 本模块**不注册投影**（注册归 P1-06 的插件；投影键与 `stateVersion` 见
//! [`super::LLM_RETRY_PROJECTION_KEY`] / [`super::LLM_RETRY_STATE_VERSION`]）。
//!
//! [`apply_llm_retry_event`] 是 §6.5 的签名（回 `RetryState`）：一条 `llm/retry` 的载荷读不懂时
//! 原样返回 state（与上游 `apply` 不校验载荷同形，不 panic）。要把坏载荷变成可报的错，用严格版
//! [`try_apply_llm_retry_event`]：同一条转移，载荷不合法回 `session.log_corrupt`（与 P1-02 关系
//! 账本对 `llm/retry` 坏载荷的码同口径，不新增码）——`SessionStateDefinition::apply` 那种
//! `Result<S, DshError>` 的注册面要的就是它。

use std::collections::BTreeMap;

use crate::error::DshError;
use crate::session::SessionEvent;

use super::payload::{LlmRetryEventData, RetryId};

/// 状态账的一条：这条重试链排到第几次、身份是什么。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryStateEntry {
    /// 已排程到第几次重试（从 1 起；`plan_retry` 的 `retry`）。
    pub retry: u32,
    /// 重试链身份（同一序列复用同一个）。
    pub retry_id: RetryId,
}

impl RetryStateEntry {
    /// 造一条状态账条目。
    pub fn new(retry: u32, retry_id: impl Into<RetryId>) -> Self {
        RetryStateEntry {
            retry,
            retry_id: retry_id.into(),
        }
    }
}

/// 重试状态账（投影键 `llmRetry`，`stateVersion 1`）：`(provider, policyKey) → { retry, retryId }`。
///
/// 键按 `(provider, policyKey)` 分组：同一 provider 的不同策略键各自计次，不同 provider 的同一
/// 策略键也各自计次（上游 `retryStateKey(provider, policyKey)` 同口径）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetryState {
    entries: BTreeMap<(String, String), RetryStateEntry>,
}

impl RetryState {
    /// 空账（状态定义的初值）。
    pub fn new() -> Self {
        RetryState::default()
    }

    /// 取某 `(provider, policyKey)` 的当前条目（没有就 `None`）。
    pub fn entry(&self, provider: &str, policy_key: &str) -> Option<&RetryStateEntry> {
        self.entries
            .get(&(provider.to_string(), policy_key.to_string()))
    }

    /// 记下某 `(provider, policyKey)` 的条目（返回旧条目）。
    pub fn set(
        &mut self,
        provider: impl Into<String>,
        policy_key: impl Into<String>,
        entry: RetryStateEntry,
    ) -> Option<RetryStateEntry> {
        self.entries
            .insert((provider.into(), policy_key.into()), entry)
    }

    /// 条目数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空（`step/start` / `turn/end` 之后是空的）。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 清空（`step/start` / `turn/end` 的转移结果）。
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// 按 `(provider, policyKey)` 的字典序遍历（确定性；测试与诊断用）。
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str, &RetryStateEntry)> {
        self.entries
            .iter()
            .map(|((provider, policy_key), entry)| (provider.as_str(), policy_key.as_str(), entry))
    }
}

/// 一条事件要做的转移（先判一次、再落，两个入口共用同一份判定）。
enum Transition {
    /// 不动状态。
    Keep,
    /// 清空状态账。
    Clear,
    /// 记下一条 `(provider, policyKey)` 的条目。
    Set {
        provider: String,
        policy_key: String,
        entry: RetryStateEntry,
    },
}

fn transition(event: &SessionEvent) -> Result<Transition, DshError> {
    match event.type_name() {
        "step/start" | "turn/end" => Ok(Transition::Clear),
        "llm/retry" => {
            let data = LlmRetryEventData::from_json(&event.data_json())?;
            Ok(Transition::Set {
                provider: data.provider().to_string(),
                policy_key: data.policy_key().to_string(),
                entry: RetryStateEntry::new(data.retry(), data.retry_id().clone()),
            })
        }
        _ => Ok(Transition::Keep),
    }
}

fn apply_transition(mut state: RetryState, transition: Transition) -> RetryState {
    match transition {
        Transition::Keep => state,
        Transition::Clear => {
            state.clear();
            state
        }
        Transition::Set {
            provider,
            policy_key,
            entry,
        } => {
            if state.entry(&provider, &policy_key) == Some(&entry) {
                // 同一条 `llm/retry` 重放：条目没变，原样返回（幂等）。
                return state;
            }
            state.set(provider, policy_key, entry);
            state
        }
    }
}

/// 一条事件对状态账的转移（方案 §6.5 的签名，纯函数）：见模块文档的转移表。
///
/// 返回的是**下一个**状态；入参不被修改（值传递）。读不懂的 `llm/retry` 载荷原样返回 state
/// （严格版见 [`try_apply_llm_retry_event`]，注册到状态表时用它）。
pub fn apply_llm_retry_event(state: RetryState, event: &SessionEvent) -> RetryState {
    match transition(event) {
        Ok(transition) => apply_transition(state, transition),
        Err(_) => state,
    }
}

/// 严格版转移：与 [`apply_llm_retry_event`] 同一条判定，但一条 `llm/retry` 的载荷读不懂时回
/// `Err`（码 `session.log_corrupt`，消息点名字段），不静默吞掉。
pub fn try_apply_llm_retry_event(
    state: RetryState,
    event: &SessionEvent,
) -> Result<RetryState, DshError> {
    let transition = transition(event)?;
    Ok(apply_transition(state, transition))
}
