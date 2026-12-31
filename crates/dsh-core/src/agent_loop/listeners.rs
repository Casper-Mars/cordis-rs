//! 驱动层的**内建监听者**（方案 v1.3 §6.5 / §6.6 的初始化清单；结构评审 minor「监听者落点不统一」的位置约定）。
//!
//! ## 位置约定
//!
//! 内建监听者（loop 插件自己挂上去、消费者不挂的那些）一律放这个文件，一处一个函数 + 一份登记顺序表；
//! [`crate::agent_loop::hardening::AgentLoopPlugin`] 的 `apply` 按这张表的顺序注册（是 `ctx.effect`，
//! 卸载即摘）。
//!
//! | # | 监听者 | 事件 | 归属 |
//! |---|---|---|---|
//! | ① | [`model_switch_listener`] | `agent/pre-step`（waterfall） | **T3**：路由变了才插一条 `model_switch_notice`（账本 P106-B22） |
//! | ② | [`retry_listener`] | `agent/request-finish`（waterfall） | **T4**：读 `payload.retry_policy` → `plan_retry` → 命中回 `Retry{before_resend: None}`（§6.6 的初始化清单第 ⑥ 项；账本 P106-B24） |
//!
//! 两条的落点：① 在本文件；② 的实现与 `llm/retry` / `llm/retry-started` 的落盘、[`crate::agent_loop::retry::RetryWait`] 的等待
//! 都在 [`crate::agent_loop::retry`]（本文件只登记并转出，免得「监听者散在两处」）。两者的注册序见
//! [`crate::agent_loop::hardening::AgentLoopPlugin`] 的 `apply`（① 之后紧跟 ②）。
//!
//! ## 变量取值口
//!
//! [`variable_reader`] 是 `{{provider}}` / `{{model}}` 两个变量的取值闭包（读装配上下文里的
//! `ModelSelection` 扩展）—— 与监听者同属「插件自己挂上去的东西」，所以放同一处。

use std::rc::Rc;

use cordis_core::LocalBoxFuture;

use crate::agent::events::{Next, PreStepPayload};
use crate::agent::model_selection::{model_switch_notice, selection_of_header};
use crate::agent::values::{ModelSelection, PreStepDecision};
use crate::agent_loop::hardening::VariableReader;
use crate::system_prompt::context::AssembleContext;

/// ② 重试决策（`agent/request-finish` waterfall；实现在 [`crate::agent_loop::retry`]）。
///
/// 本文件只做**登记**：实现、`llm/retry` 与 `llm/retry-started` 的落盘、[`crate::agent_loop::retry::RetryWait`]
/// 的等待与三处取消检查都在 `retry` 模块（模块 doc 写明了为什么 2.5 步在监听者里）。
pub use crate::agent_loop::retry::retry_listener;

/// `{{provider}}` / `{{model}}` 的取值：从装配上下文里捕获的 `ModelSelection` 扩展读（`None` = 没捕获）。
pub fn variable_reader(pick: fn(&ModelSelection) -> String) -> VariableReader {
    Rc::new(move |context: &AssembleContext| {
        context
            .extension::<ModelSelection>()
            .map(|selection| pick(&selection))
    })
}

/// ① 模型切换通知（上游 `installModelSelection` 的切换通知那半，账本 P106-B22）。
///
/// 这一步的选择与**上一份请求头**的路由（provider + model）不同才插一条 `model_switch_notice`，
/// 插在 `next()` 回来的那批消息**之前**（链尾的 runtime-context 快照因此在它后面）。
/// 只换推理档位（effort-only）不写。`reject` 原样放过。
pub fn model_switch_listener(
    payload: &PreStepPayload,
    next: Next<PreStepDecision>,
) -> LocalBoxFuture<'static, PreStepDecision> {
    let previous = payload
        .agent
        .session()
        .request_header()
        .ok()
        .flatten()
        .and_then(|header| selection_of_header(&header).ok());
    let selection = payload.model_selection.clone();
    Box::pin(async move {
        let decision = next.call().await;
        let Some(previous) = previous else {
            return decision;
        };
        if previous.same_route(&selection) {
            return decision;
        }
        let Ok(notice) = model_switch_notice(&previous, &selection) else {
            return decision;
        };
        match decision {
            PreStepDecision::Reject => PreStepDecision::Reject,
            PreStepDecision::Enter {
                messages,
                starts_request_series,
            } => {
                let mut prefixed = Vec::with_capacity(messages.len() + 1);
                prefixed.push(notice);
                prefixed.extend(messages);
                PreStepDecision::Enter {
                    messages: prefixed,
                    starts_request_series,
                }
            }
        }
    })
}
