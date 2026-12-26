//! 适配器接缝（P1-03 方案 §6.2 / §4.1）：`LlmAdapter` / `PreparedAdapterCall` / `PreparedCall`。
//!
//! `LlmAdapter` 是全系统唯一的扩展点：只有 `stream` 必须实现，`provider_info` /
//! `provider_retry_policy` / `resolve_model` 都有安全缺省（缺省不编任何能力）。本模块不出现服务商
//! 名字，也不出现任何协议字样。

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use super::failure::{LlmError, LlmFailure, LlmFailureCode};
use super::model_info::{ProviderInfo, ResolvedModelInfo};
use super::request::GenerateRequest;
use super::retry_policy::ResolvedRetryPolicy;
use super::sink::ChunkSink;
use crate::values::{AdapterDefaults, CallConfig};

/// 一次分派的函数形状：把请求推进 sink。
pub type AdapterStreamFn = Rc<dyn Fn(&GenerateRequest, &mut dyn ChunkSink) -> Result<(), LlmError>>;

/// provider 协议适配器（路由注册表接的就是它）。
///
/// 只有 [`LlmAdapter::stream`] 必须实现：
///
/// - [`LlmAdapter::provider_info`] 缺省回 `{id: provider, name: provider}`；
/// - [`LlmAdapter::provider_retry_policy`] 缺省回 `None`（用缺省策略）；
/// - [`LlmAdapter::resolve_model`] 缺省只回 `{provider, id, name}`（不编上下文窗口）。
pub trait LlmAdapter {
    /// 描述一条 provider 路由（id 必须等于注册时用的路由名，name 非空）。
    fn provider_info(&self, provider: &str) -> ProviderInfo {
        ProviderInfo::minimal(provider)
    }

    /// 这条路由的重试策略（`None` = 用缺省 `normal` 策略）。
    fn provider_retry_policy(&self, _provider: &str) -> Option<ResolvedRetryPolicy> {
        None
    }

    /// 解析一个精确模型的元数据。
    ///
    /// # Errors
    ///
    /// 适配器自己的失败（例如模型不在目录里）。
    fn resolve_model(&self, provider: &str, model: &str) -> Result<ResolvedModelInfo, LlmError> {
        Ok(ResolvedModelInfo::minimal(provider, model))
    }

    /// 流式发起一次模型调用（唯一必须实现的方法）。
    ///
    /// 适配器契约：`usage` 在 `finish` 之前；`finish` 恰好一次；`finish` 之后不再发 chunk。
    /// 适配器可以回 `Err`（运行会把它归一成一个终态 `finish`），也可以自己发过终态 `finish`。
    ///
    /// # Errors
    ///
    /// 适配器自己的失败（失败的归一在 `LlmRuntime` 的归一化 sink 里做）。
    fn stream(&self, request: &GenerateRequest, sink: &mut dyn ChunkSink) -> Result<(), LlmError>;
}

/// 绑定到一代适配器的模型解析结果 + 分派入口（prepared call 的零件）。
pub struct PreparedAdapterCall {
    model: ResolvedModelInfo,
    dispatch: AdapterStreamFn,
}

impl PreparedAdapterCall {
    /// 绑定「模型元数据 + 分派入口」。
    pub fn new(model: ResolvedModelInfo, dispatch: AdapterStreamFn) -> Self {
        PreparedAdapterCall { model, dispatch }
    }

    /// 解析出的模型元数据。
    pub fn model(&self) -> &ResolvedModelInfo {
        &self.model
    }

    /// 通过这一代适配器分派一次请求。
    ///
    /// # Errors
    ///
    /// 适配器自己的失败。
    pub fn stream(
        &self,
        request: &GenerateRequest,
        sink: &mut dyn ChunkSink,
    ) -> Result<(), LlmError> {
        (self.dispatch)(request, sink)
    }
}

impl fmt::Debug for PreparedAdapterCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedAdapterCall")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// 一次已准备好的模型调用（方案 §6.2 / §7.1）：冻结的配置 + 捕获的策略 + 模型元数据 +
/// 适配器补的缺省标记 + 一次性分派闭包。
///
/// 只许分派一次；分派前调用配置变了（按 `CallConfig::equals` 的 6 个字段）也拒——
/// 两个拒绝都是 `INVALID_PREPARED_CALL` 且不消耗这一次分派。
pub struct PreparedCall {
    config: CallConfig,
    retry_policy: ResolvedRetryPolicy,
    model: ResolvedModelInfo,
    adapter_defaults: AdapterDefaults,
    dispatched: Cell<bool>,
    dispatch: AdapterStreamFn,
}

impl PreparedCall {
    /// 组装一份 prepared call（工厂用；调用方一般走 `LlmRuntime::prepare_call`）。
    pub fn new(
        config: CallConfig,
        retry_policy: ResolvedRetryPolicy,
        model: ResolvedModelInfo,
        adapter_defaults: AdapterDefaults,
        dispatch: AdapterStreamFn,
    ) -> Self {
        PreparedCall {
            config,
            retry_policy,
            model,
            adapter_defaults,
            dispatched: Cell::new(false),
            dispatch,
        }
    }

    /// 冻结的调用配置（缺省已补齐）。
    pub fn config(&self) -> &CallConfig {
        &self.config
    }

    /// 捕获的重试策略。
    pub fn retry_policy(&self) -> &ResolvedRetryPolicy {
        &self.retry_policy
    }

    /// 捕获的模型元数据。
    pub fn model(&self) -> &ResolvedModelInfo {
        &self.model
    }

    /// 适配器补齐的缺省标记（哪些字段是适配器补的而不是调用方给的）。
    pub fn adapter_defaults(&self) -> &AdapterDefaults {
        &self.adapter_defaults
    }

    /// 分派这一次调用（只许一次）。
    ///
    /// # Errors
    ///
    /// - `INVALID_PREPARED_CALL`：已分派过（「a prepared call can only be dispatched once」）；
    /// - `INVALID_PREPARED_CALL`：请求的调用配置与捕获的 `CallConfig` 不等；
    /// - 闸门拒绝的错原样上抛；分派之后的适配器失败由归一化 sink 变成终态 `finish`。
    pub fn stream(
        &self,
        request: &GenerateRequest,
        sink: &mut dyn ChunkSink,
    ) -> Result<(), LlmError> {
        if self.dispatched.get() {
            return Err(LlmError::new(LlmFailure::new(
                "a prepared call can only be dispatched once",
                LlmFailureCode::InvalidPreparedCall,
            )));
        }
        if !request.call_config().equals(&self.config) {
            return Err(LlmError::new(LlmFailure::new(
                "config changed before adapter dispatch",
                LlmFailureCode::InvalidPreparedCall,
            )));
        }
        self.dispatched.set(true);
        (self.dispatch)(request, sink)
    }
}

impl fmt::Debug for PreparedCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedCall")
            .field("config", &self.config)
            .field("retry_policy", &self.retry_policy)
            .field("model", &self.model)
            .field("adapter_defaults", &self.adapter_defaults)
            .field("dispatched", &self.dispatched.get())
            .finish_non_exhaustive()
    }
}
