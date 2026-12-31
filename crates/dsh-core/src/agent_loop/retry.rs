//! 重试面（方案 v1.5 §6.6 初始化清单第 ⑥ 项 / §6.9；账本 P106-B24；D-P1-06-10）。
//!
//! | 面 | 在哪 |
//! |---|---|
//! | 决策（内置监听者 [`retry_listener`]） | `agent/request-finish`（waterfall）：读 `payload.retry_policy` → [`plan_retry`] → 命中**不调 `next()`**、回 `Retry{before_resend: None}` |
//! | `llm/retry` 的落盘 | §6.9 的**第 2.5 步**（`assistant/attempt` 结算之后、`before_resend` 之前）：监听者里按序做，见下 |
//! | 等待 | 注入的 [`RetryWait`] 端口（给 millis 与 [`CancelToken`]）；**被打断就不写** `llm/retry-started` |
//! | `llm/retry-started` | 等到点之后、`before_resend` 之前 |
//! | 状态账 | `RetryState`：**每 step 开头**从 `llmRetry` 投影读一次，本 step 内按 [`apply_llm_retry_event`] 推进，**不跨 step 缓存** |
//!
//! ## 为什么 2.5 步在监听者里（而不是驱动里）
//!
//! `RetryRequest` 只带 `before_resend`（`agent::values`，本单元不改），**带不回** `plan_retry` 的决策
//! （第几次 / `retryId` / `delayMs` / `policyKey`）。要让驱动自己落盘就得把决策再算一遍（抖动样本与
//! `retryId` 会分叉）。所以决策、落盘、等待、`llm/retry-started` 全在同一个监听者里做完，监听者只把
//! 「要不要重发」回给驱动。**时序**逐条满足 §6.9：`agent/request-finish` 在 `assistant/attempt` 结算
//! **之后**被调用（`driver/step.rs`），而 `before_resend`（第 3 步）在 waterfall **返回之后**才跑
//! （驱动里此时 `before_resend` 恒为 `None`，但顺序照旧成立）。
//!
//! ## `always` 策略先委托下游（上游 `recover` 的 `settleDownstream`）
//!
//! `mode === "always"` 时上游**先** `settleDownstream(next)`：下游回 `Retry` 就用下游的，否则才自排程。
//! 本监听者照同一条编排做（`policy.max_retries().is_none()` 即 `always`）—— 不委托的话 P1-11 的压缩恢复
//! 之类的下游监听者永远拿不到这次失败。`normal` 策略仍是不命中就交给下游、命中就自己回。
//!
//! **与上游差一处（照实写）**：本 crate 的 `agent/request-finish` 契约是 `Option<RetryRequest>`，
//! **没有错误通道** ⇒ 下游「抛错」在这里只能是 panic（会打断整条链，无从回落），没有「抛错 ⇒ 记一条 warn
//! 再回落自己的重发」那半。下游回 `None`（含它自己决定不重试）就是「没有更优先的重试」，本监听者接着
//! 按策略排程 —— 与上游「下游没回 Retry 就自己兜底」同形。
//!
//! 两条跟着来的规矩（二审收口，别改回去）：
//!
//! - **取消检查排在委托下游之前**（上游 `recover` 也是在 `always` 分支之前先看 `signal.aborted`）⇒
//!   已取消的活动**不把这次失败交下游**、也不写 `llm/retry`；
//! - `always` 已经问过下游一次（它回了 `None`）⇒ 后面 `llm/retry` / `llm/retry-started` 写不下时的回落
//!   **不再问第二遍**（直接回 `None`）；`normal` 没预委托，写不下才交给下游。
//!
//! ## 取消（§6.9 的第 2 / 4 步）
//!
//! 三处各一次取消检查：写 `llm/retry` 之前（**排在 `always` 的委托下游之前**；已取消 ⇒ **连 `llm/retry` 都不写**）、
//! 等待回来之后
//! （被取消 ⇒ **不写** `llm/retry-started`）、写 `llm/retry-started` 之后。三处都回
//! `Retry{before_resend: None}`，交给驱动在重发前的那次取消检查结算 ⇒ `turn/end{aborted}`
//! （`driver/step.rs` 的 `if token.is_cancelled() { return StepOutcome::Aborted }`）。
//!
//! ## 两处写进来的口径（写死，别现场改）
//!
//! - **抖动样本取定值 `0.5`**：`dsh-core` 不引随机数、不读时钟（`plan_retry` 的 `random` 是注入口），
//!   取中值 `0.5` ⇒ 抖动因子回到 `1.0`，`delayMs` 就是 `min(initial * 2^(retry-1), maxDelay)`
//!   —— 确定、可断言（默认策略下第一次重试恰 `500`）；
//! - **`retryId` 由引擎的单调计数给**（`retry-1` / `retry-2` / …，整生命期唯一）；同一条链的后续重试
//!   复用状态账里的那一份（`plan_retry` 只在没有 `previous.retryId` 时调 `new_id`）。
//!
//! ## 不重试的三类（都不调 `next()` 之外的活；各自记一条 warn 或不记）
//!
//! 1. `reason` 不是 `error`（`aborted` / `stop` / `max-tokens`）⇒ 交给下游；`payload.retry_policy` 缺席同理
//!    —— 那一支**今天不可达**（`prepared.retry_policy` 只在 `prepare_call` 没绑到适配器时是 `None`，而
//!    `NO_ADAPTER` 属分派前失败、进不了这条 waterfall，见 `driver/step.rs` 的 `started` 门）。留着是给
//!    「`NO_ADAPTER` 走中间件接流」那类跨单元变化的防御分支：读不懂就把失败原样交回下游；
//! 2. `plan_retry` 回 `NoRetry`（码不可重试 / 次数用完 / `providerRetryAfterMs` 超上界）⇒ 交给下游；
//! 3. 落盘失败（`llm/retry` 写不下）⇒ 记一条 warn、**不重试**（交给下游：这一 turn 以原失败结束）；
//!    `llm/retry-started` 写不下 ⇒ 记一条 warn、不重发（`llm/retry` 已落盘，状态账不倒退）。
//!
//! **分派前失败不进这条 waterfall**（`NO_ADAPTER` / 请求前闸门拒绝 / `INVALID_PREPARED_CALL`）：
//! 那是 T3 留下的锚点 2，T4 的裁定是**一律不重试**（上游直接抛；`always` 模式会无限重试配置性失败），
//! 由 `driver/step.rs` 的 `started` 门把关 —— 到这里来的失败都是「已经拿到流」的那一种。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::{LocalBoxFuture, Logger};

use crate::agent::events::Next;
use crate::agent::values::{RequestFinishAction, RequestFinishPayload, RetryRequest};
use crate::cancel::CancelToken;
use crate::error::DshError;
use crate::llm::chunk::FinishReason;
use crate::llm::LlmFailure;
use crate::llm_retry::state::apply_llm_retry_event;
use crate::llm_retry::{
    plan_retry, policy_key, LlmRetryEventData, LlmRetryStartedEventData, RetryId, RetryPlan,
    RetryState,
};
use crate::session::{EventInput, EventPayload, SessionEvent, SessionId};
use crate::session_store::Session;

// ---- 等待端口（D-P1-06-10）----

/// 等待的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryWaitOutcome {
    /// 等到点（或者宿主选择立刻放行）。
    Elapsed,
    /// 等待途中被取消令牌打断。
    Cancelled,
}

/// 重试等待端口（D-P1-06-10）：给一段毫秒与取消令牌，回一个 future。
///
/// **本单元只给端口**：`dsh-core` 不引运行时依赖、不读系统时钟，真实等待由宿主（P1-14）实现并注入
/// （[`AgentLoop::set_retry_wait`](crate::agent_loop::AgentLoop::set_retry_wait)）；测试注入手控实现
/// （`tests/support` 的 `ManualRetryWait`，不读系统时钟）。
///
/// 宿主可以**不真的等**（回 [`RetryWaitOutcome::Elapsed`] 立刻放行）——延迟被略过、语义不变；
/// 但**必须**在同一次 `wait` 里看取消令牌（被取消就回 [`RetryWaitOutcome::Cancelled`]）。
pub trait RetryWait {
    /// 等到点或被打断。
    fn wait(&self, millis: u64, cancel: CancelToken) -> LocalBoxFuture<'static, RetryWaitOutcome>;
}

/// 端口缺席时的缺省实现：**不等**（立刻回 `Elapsed`），延迟被略过并记一条 warn。
#[derive(Debug, Clone, Copy, Default)]
pub struct ImmediateRetryWait;

impl RetryWait for ImmediateRetryWait {
    fn wait(
        &self,
        _millis: u64,
        _cancel: CancelToken,
    ) -> LocalBoxFuture<'static, RetryWaitOutcome> {
        Box::pin(async { RetryWaitOutcome::Elapsed })
    }
}

// ---- 状态读手 ----

/// `llmRetry` 投影的读端口（按会话读状态；键 `llmRetry` v1 归 P1-03 定义，注册在硬化面）。
pub type ReadRetryState = Rc<dyn Fn() -> Result<RetryState, DshError>>;

/// 状态读手的工厂：按会话给出读端口（硬化面注入；`retry` 因此不依赖 `hardening`）。
pub type RetryStateReader = Rc<dyn Fn(&Rc<Session>) -> ReadRetryState>;

// ---- 引擎 ----

/// 本 step 的状态账缓存（**不跨 step**：`turn` / `step` / 会话 id 变了就重读投影）。
struct StepState {
    session: SessionId,
    turn: u64,
    step: u64,
    state: RetryState,
}

/// 重试引擎：内置监听者要的全部状态（投影读手 / 等待端口 / `retryId` 计数 / 本 step 的状态账 / 日志）。
pub struct RetryEngine {
    reader: RetryStateReader,
    /// 等待端口（`None` = 还没挂过 ⇒ 用 [`ImmediateRetryWait`] 并记一条 warn）。
    wait: RefCell<Option<Rc<dyn RetryWait>>>,
    ids: Cell<u64>,
    step: RefCell<Option<StepState>>,
    logger: Logger,
}

impl std::fmt::Debug for RetryEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RetryEngine")
            .field("has_wait_port", &self.wait.borrow().is_some())
            .field("ids", &self.ids.get())
            .finish_non_exhaustive()
    }
}

impl RetryEngine {
    /// 造一个引擎（等待端口先缺省为 [`ImmediateRetryWait`]，宿主 / 测试可以后挂）。
    #[must_use]
    pub fn new(reader: RetryStateReader, logger: Logger) -> Rc<RetryEngine> {
        Rc::new(RetryEngine {
            reader,
            wait: RefCell::new(None),
            ids: Cell::new(0),
            step: RefCell::new(None),
            logger,
        })
    }

    /// 挂上等待端口（宿主 / 测试注入；**现读**，挂晚了也生效）。
    pub fn set_wait_port(&self, port: Rc<dyn RetryWait>) {
        *self.wait.borrow_mut() = Some(port);
    }

    /// 当前等待端口（`None` = 还没挂过 ⇒ 调用方用 [`ImmediateRetryWait`] 并记一条 warn）。
    fn wait_port(&self) -> Option<Rc<dyn RetryWait>> {
        self.wait.borrow().as_ref().map(Rc::clone)
    }

    /// 下一条重试链的身份（`retry-<n>`；整生命期单调）。
    fn next_retry_id(&self) -> RetryId {
        let id = self.ids.get() + 1;
        self.ids.set(id);
        RetryId::new(format!("retry-{id}"))
    }

    /// 这一步的状态账：缓存命中就用它，否则**从 `llmRetry` 投影读一次**（每 step 开头一次）。
    ///
    /// 读的时机：`step/start` 已经把投影清零，本步的第一次 `llm/retry` 还没落 ⇒ 这里读到的就是
    /// 「step 开头读一次」的那一份；之后本步内按 [`apply_llm_retry_event`] 推进缓存，不再回读投影。
    /// `step` / `turn` / 会话变了就重读（**不跨 step 缓存**）。
    fn state_of_step(&self, session: &Rc<Session>, turn: u64, step: u64) -> RetryState {
        let id = session.id().clone();
        if let Some(cached) = self.step.borrow().as_ref() {
            if cached.session == id && cached.turn == turn && cached.step == step {
                return cached.state.clone();
            }
        }
        let state = match (self.reader)(session)() {
            Ok(state) => state,
            Err(err) => {
                self.logger.warn(format!(
                    "agent-loop: cannot read the llmRetry projection for session \"{id}\": {err}; retrying from an empty retry state"
                ));
                RetryState::new()
            }
        };
        *self.step.borrow_mut() = Some(StepState {
            session: id,
            turn,
            step,
            state: state.clone(),
        });
        state
    }

    /// 落了一条 `llm/retry` 之后推进本 step 的状态账（同 [`apply_llm_retry_event`]）。
    fn advance(&self, session: &SessionId, turn: u64, step: u64, event: &SessionEvent) {
        let mut slot = self.step.borrow_mut();
        if let Some(cached) = slot.as_mut() {
            if cached.session == *session && cached.turn == turn && cached.step == step {
                cached.state = apply_llm_retry_event(cached.state.clone(), event);
            }
        }
    }
}

// ---- 内置监听者 ----

/// ② `agent/request-finish` 的重试决策（§6.6 初始化清单的第 ⑥ 项；账本 P106-B24）。
///
/// 命中就回 `Retry{before_resend: None}` 且**不调 `next()`**；不命中交给下游（链尾默认 `None`）。
/// **例外是 `always` 策略**：先调一次 `next()` 把这次失败交给下游（上游 `recover` 的 `settleDownstream`），
/// 下游回了 `Retry` 就用它的，否则才按策略自排程（见模块文档）。
///
/// `llm/retry` / `llm/retry-started` 的落盘、[`RetryWait`] 的等待与三处取消检查都在这里。
pub fn retry_listener(
    engine: Rc<RetryEngine>,
) -> impl Fn(
    &RequestFinishPayload,
    Next<RequestFinishAction>,
) -> LocalBoxFuture<'static, RequestFinishAction> {
    move |payload: &RequestFinishPayload, next: Next<RequestFinishAction>| {
        let engine = Rc::clone(&engine);
        // 1. 没有策略 ⇒ 不重试（交给下游）。今天不可达：`prepared.retry_policy` 只有 `NO_ADAPTER` 那一路
        //    是 `None`，而分派前失败进不了这条 waterfall（`driver/step.rs` 的 `started` 门）。
        let Some(policy) = payload.retry_policy.clone() else {
            return next.call();
        };
        // 2. 只有 `error` 才谈得上重试（`stop` / `max-tokens` / `aborted` 都不是失败）。
        let Some(failure) = failure_of(&payload.reason).cloned() else {
            return next.call();
        };
        let session = payload.agent.session();
        let session_id = session.id().clone();
        let turn = payload.turn;
        let step = payload.step;
        let provider = payload.config.provider.clone();
        let cancel = payload.cancel.clone();
        let logger = engine.logger.clone();
        // `always`：委托下游一次（见下面第 3 步）。写失败的回落路径要看它 —— 已经问过下游的**不再问第二遍**。
        let delegated = policy.max_retries().is_none();
        Box::pin(async move {
            // §6.9 的第 2 步：取消检查。**排在委托下游之前**（上游 `recover` 也是在 `always` 分支之前先看
            // `signal.aborted` ⇒ 已取消的活动不把这次失败交下游、也不写 `llm/retry`）。
            if cancel.is_cancelled() {
                return Some(RetryRequest::plain());
            }
            // 3. `always` 先委托下游（上游 `settleDownstream`）：下游回 `Retry` 就用它的，否则自己排程。
            //    `normal` 不预委托（命中就自己回、不命中才交给下游）。
            if delegated {
                if let Some(downstream) = next.call().await {
                    return Some(downstream);
                }
            }
            // 4. 状态账：每 step 从投影读一次 ⇒ 这条 (provider, policyKey) 的 previous。
            let state = engine.state_of_step(&session, turn, step);
            let previous = state.entry(&provider, &policy_key(&policy)).cloned();
            // 5. plan_retry（抖动样本取 0.5：不引随机数、不读时钟；retryId 由引擎计数）。
            let plan = {
                let mut random = || 0.5_f64;
                let mut new_id = || engine.next_retry_id();
                plan_retry(
                    &policy,
                    &failure,
                    previous.as_ref(),
                    &mut random,
                    &mut new_id,
                )
            };
            let RetryPlan::Retry {
                retry,
                retry_id,
                delay_ms,
                ..
            } = &plan
            else {
                return next.call().await;
            };
            let (retry, retry_id, delay_ms) = (*retry, retry_id.clone(), *delay_ms);
            // 6. `llm/retry` 的载荷（`plan` 与 `policy` 不是同一条策略时 `from_plan` 回 `None`：不落盘、不重试）。
            let Some(data) = LlmRetryEventData::from_plan(
                turn,
                step,
                provider.clone(),
                &policy,
                &failure,
                &plan,
            ) else {
                return next.call().await;
            };
            let started = LlmRetryStartedEventData {
                retry_id,
                turn,
                step,
                retry,
            };
            // §6.9 的第 2.5 步：落 `llm/retry`。
            let event = match append(&session, data.to_event_payload()) {
                Ok(event) => event,
                Err(err) => {
                    logger.warn(format!(
                        "agent-loop: could not record llm/retry for session \"{session_id}\": {err}; the attempt is not retried"
                    ));
                    // `always` 已经委托过下游（它回了 `None`）⇒ 直接回 `None`，别再问第二遍；
                    // `normal` 还没问过 ⇒ 交给下游。
                    if delegated {
                        return None;
                    }
                    return next.call().await;
                }
            };
            engine.advance(&session_id, turn, step, &event);
            // 等到点（带取消令牌）。端口缺席 ⇒ 不等（延迟被略过，不静默：记一条 warn）。
            let port = match engine.wait_port() {
                Some(port) => port,
                None => {
                    logger.warn(format!(
                        "agent-loop: no retry wait port is installed (AgentLoop::set_retry_wait); the scheduled {delay_ms} ms retry delay of session \"{session_id}\" is skipped"
                    ));
                    Rc::new(ImmediateRetryWait) as Rc<dyn RetryWait>
                }
            };
            let outcome = port.wait(delay_ms, cancel.clone()).await;
            if outcome == RetryWaitOutcome::Cancelled || cancel.is_cancelled() {
                // 等待被打断：**不写** `llm/retry-started`，这一 turn 按取消结算。
                return Some(RetryRequest::plain());
            }
            // 落 `llm/retry-started`（写不下 ⇒ **不重发**：这一 turn 以原失败结束）。
            if let Err(err) = append(&session, started.to_event_payload()) {
                logger.warn(format!(
                    "agent-loop: could not record llm/retry-started for session \"{session_id}\": {err}; the attempt is not resent"
                ));
                // 同上面那条：`always` 已经问过下游，别再问第二遍。
                if delegated {
                    return None;
                }
                return next.call().await;
            }
            // §6.9 的第 4 步：取消复查。
            if cancel.is_cancelled() {
                return Some(RetryRequest::plain());
            }
            Some(RetryRequest::plain())
        })
    }
}

/// `reason` 里的失败事实（只有 `error` 带；其余 `None`）。
fn failure_of(reason: &FinishReason) -> Option<&LlmFailure> {
    match reason {
        FinishReason::Error { failure } => Some(failure),
        FinishReason::Stop | FinishReason::ToolCalls | FinishReason::MaxTokens { .. } => None,
        FinishReason::Aborted { .. } => None,
    }
}

/// 落一条**非表面**事件（`llm/retry` / `llm/retry-started` 都不是表面类型 ⇒ 表面意图必须是 `None`）。
fn append(session: &Rc<Session>, payload: EventPayload) -> Result<Rc<SessionEvent>, DshError> {
    session.append(EventInput::new(payload, None)?)
}
