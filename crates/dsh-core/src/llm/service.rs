//! `llm` 服务（P1-03 方案 §6.2 / §4.1）：`LlmRuntime` 门面 + 四个内部单元。
//!
//! `LlmRuntime` 只做门面：路由 → 适配器的注册表（`AdapterRegistry`）、请求前的同步闸门链
//! （`PreflightChain`）、prepared call 的工厂（`PreparedCallFactory`）与归一的推式 sink
//! （`NormalizingSink`）各自成单元。服务键 [`LLM`] = `llm`，由 [`LlmServicePlugin`] 提供。
//!
//! **统一调用面的失败约定**：
//!
//! - 分派前就失败的（`NO_ADAPTER`、闸门拒绝、prepared call 的两次拒绝）**原样回 `Err`**，一个
//!   chunk 都不发、适配器一次都没被调（fail-closed）；
//! - 分派之后适配器回 `Err`：运行把它**归一**成一个终态 `finish`（`ABORTED` ⇒ `aborted`，其余 ⇒
//!   `error`，失败事实原样带），恰好一次（适配器自己已经发过终态 `finish` 的不再补），`stream` 回 `Ok`；
//! - 适配器成功返回但一次 `finish` 都没发过：防御性补一个 `stop`（记一条 warn 级日志）。
//!
//! `stream` 的重入不保证（sink 回调里再调 `stream` 不在用例覆盖范围）；本服务单线程（`Rc` /
//! `RefCell`），与 `cordis-core` 的单线程模型一致。

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::rc::{Rc, Weak};

use cordis_core::{
    Context, CordisError, Disposer, Event, EventScope, LocalBoxFuture, Plugin, ServiceKey,
};
use serde_json::Value;

use super::adapter::{AdapterStreamFn, LlmAdapter, PreparedAdapterCall, PreparedCall};
use super::chunk::{FinishReason, StreamChunk};
use super::failure::{LlmError, LlmFailure, LlmFailureCode};
use super::model_info::{ProviderInfo, ResolvedModelInfo};
use super::request::GenerateRequest;
use super::retry_policy::{resolve_retry_policy, ResolvedRetryPolicy};
use super::sink::ChunkSink;
use crate::values::{AdapterDefaults, CallConfig};

/// 服务键：`llm`（P1-03 / T1 定形）。
pub const LLM: ServiceKey<LlmRuntime> = ServiceKey::new("llm");

/// 请求前同步闸门端口：只判「放行 / 拒绝」。
///
/// 语义（端口契约）：`Ok(())` 才进适配器；任何 `Err` 都把那个错**原样**上抛、适配器一次都不被调
/// （fail-closed）。闸门不能替换流（那是本期不做的瀑布）；实现的检查必须是同步可结算的。
pub trait StreamGate {
    /// 一次模型请求之前的判定。
    ///
    /// # Errors
    ///
    /// 拒绝的理由（原样上抛给 `stream` 的调用方）。
    fn before_request(&self, request: &GenerateRequest) -> Result<(), LlmError>;
}

/// 一条已注册路由（适配器实例 + 路由元数据 + 捕获的重试策略 + 注册代）。
#[derive(Clone)]
struct RouteEntry {
    provider: ProviderInfo,
    adapter: Rc<dyn LlmAdapter>,
    retry_policy: ResolvedRetryPolicy,
    generation: u64,
}

/// 路由 → 适配器的注册表（全系统唯一的扩展点，内部单元 1）。
struct AdapterRegistry {
    routes: BTreeMap<String, RouteEntry>,
    next_generation: u64,
}

impl AdapterRegistry {
    fn new() -> Self {
        AdapterRegistry {
            routes: BTreeMap::new(),
            next_generation: 0,
        }
    }

    fn get(&self, provider: &str) -> Option<RouteEntry> {
        self.routes.get(provider).cloned()
    }

    fn provider_info(&self, provider: &str) -> Option<ProviderInfo> {
        self.routes
            .get(provider)
            .map(|entry| entry.provider.clone())
    }

    fn remove_generation(&mut self, generation: u64, providers: &[String]) -> usize {
        let mut removed = 0;
        for provider in providers {
            if self
                .routes
                .get(provider)
                .is_some_and(|entry| entry.generation == generation)
            {
                self.routes.remove(provider);
                removed += 1;
            }
        }
        removed
    }
}

/// 请求前闸门链（内部单元 2）：按注册顺序跑，任一拒即停。
struct PreflightChain {
    entries: Vec<(u64, Rc<dyn StreamGate>)>,
    next_id: u64,
}

impl PreflightChain {
    fn new() -> Self {
        PreflightChain {
            entries: Vec::new(),
            next_id: 0,
        }
    }

    fn push(&mut self, gate: Rc<dyn StreamGate>) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push((id, gate));
        id
    }

    fn remove(&mut self, id: u64) -> bool {
        match self
            .entries
            .iter()
            .position(|(entry_id, _)| *entry_id == id)
        {
            Some(position) => {
                self.entries.remove(position);
                true
            }
            None => false,
        }
    }

    fn gates(&self) -> Vec<Rc<dyn StreamGate>> {
        self.entries
            .iter()
            .map(|(_, gate)| Rc::clone(gate))
            .collect()
    }
}

/// 归一化的推式 sink（内部单元 4）：数 `finish`、记下游失败。
struct NormalizingSink<'a> {
    sink: &'a mut dyn ChunkSink,
    finish_count: usize,
    sink_error: Option<LlmError>,
}

impl<'a> NormalizingSink<'a> {
    fn new(sink: &'a mut dyn ChunkSink) -> Self {
        NormalizingSink {
            sink,
            finish_count: 0,
            sink_error: None,
        }
    }
}

impl ChunkSink for NormalizingSink<'_> {
    fn chunk(&mut self, chunk: StreamChunk) -> Result<(), LlmError> {
        if chunk.is_finish() {
            self.finish_count += 1;
        }
        match self.sink.chunk(chunk) {
            Ok(()) => Ok(()),
            Err(err) => {
                self.sink_error = Some(err.clone());
                Err(err)
            }
        }
    }
}

/// `LlmRuntime` 的内部状态：上下文 + 注册表 + 闸门链。
struct RuntimeInner {
    ctx: Context,
    registry: RefCell<AdapterRegistry>,
    gates: RefCell<PreflightChain>,
}

impl RuntimeInner {
    fn route(&self, provider: &str) -> Result<RouteEntry, LlmError> {
        self.registry.borrow().get(provider).ok_or_else(|| {
            LlmError::new(LlmFailure::new(
                format!("no adapter registered for provider \"{provider}\""),
                LlmFailureCode::NoAdapter,
            ))
        })
    }

    /// 按注册顺序跑闸门；任一拒就停，并把那个错原样上抛（fail-closed：不进适配器）。
    fn run_preflight(&self, request: &GenerateRequest) -> Result<(), LlmError> {
        let gates = self.gates.borrow().gates();
        for gate in gates {
            gate.before_request(request)?;
        }
        Ok(())
    }

    fn emit_adapters_updated(&self) {
        let event: Event<()> = Event::new("llm/adapters-updated");
        if self.ctx.emit(&event, (), EventScope::Unfiltered).is_err() {
            self.ctx
                .logger("llm")
                .warn("llm: an llm/adapters-updated listener failed");
        }
    }

    /// 走完「闸门 → 适配器 → 归一」：闸门拒原样回 `Err`；适配器失败归一成终态 `finish` 后回 `Ok`。
    ///
    /// `dispatch` 是这一次的分派入口（普通 `stream` 直接走适配器；prepared call 走捕获的那次绑定），
    /// 两处共用这一条归一化路径，不再各拼一遍闭包。
    fn stream_with<F>(
        &self,
        request: &GenerateRequest,
        sink: &mut dyn ChunkSink,
        dispatch: F,
    ) -> Result<(), LlmError>
    where
        F: FnOnce(&GenerateRequest, &mut dyn ChunkSink) -> Result<(), LlmError>,
    {
        self.run_preflight(request)?;
        let mut normalized = NormalizingSink::new(sink);
        let outcome = dispatch(request, &mut normalized);
        if let Some(sink_error) = normalized.sink_error.clone() {
            // 下游自己失败：不再往它写 chunk，原错交回调用方。
            return Err(sink_error);
        }
        match outcome {
            Ok(()) => {
                if normalized.finish_count == 0 {
                    self.ctx.logger("llm").warn(format!(
                        "provider \"{}\" returned without a terminal finish chunk; synthesizing a stop finish",
                        request.provider
                    ));
                    normalized.chunk(StreamChunk::Finish {
                        reason: FinishReason::Stop,
                        replay_state: None,
                        request_id: None,
                        trace_id: None,
                    })?;
                }
                Ok(())
            }
            Err(err) => {
                if normalized.finish_count == 0 {
                    let failure = err.failure.clone();
                    let reason = match failure.code {
                        LlmFailureCode::Aborted => FinishReason::Aborted { failure },
                        _ => FinishReason::Error { failure },
                    };
                    normalized.chunk(StreamChunk::Finish {
                        reason,
                        replay_state: None,
                        request_id: None,
                        trace_id: None,
                    })?;
                }
                Ok(())
            }
        }
    }
}

/// prepared call 的工厂（内部单元 3）：捕获模型元数据、补齐缺省配置、绑定一次性分派。
struct PreparedCallFactory;

impl PreparedCallFactory {
    fn prepare(
        inner: &Rc<RuntimeInner>,
        provider: &str,
        model: &str,
        config: &CallConfig,
    ) -> Result<PreparedCall, LlmError> {
        let route = inner.route(provider)?;
        let model_info = route.adapter.resolve_model(provider, model)?;
        let mut resolved = config.clone();
        resolved.provider = provider.to_string();
        resolved.model = model.to_string();
        let mut adapter_defaults = AdapterDefaults::default();
        if resolved.max_tokens.is_none() {
            if let Some(default_max_tokens) = model_info.default_max_tokens {
                resolved.max_tokens = Some(Value::from(default_max_tokens));
                adapter_defaults.max_tokens = Some(true);
            }
        }
        match &model_info.reasoning {
            Some(reasoning) => {
                let requested = resolved.reasoning_effort.clone();
                let effective = requested
                    .clone()
                    .or_else(|| reasoning.default_effort.clone());
                if let Some(effective) = effective {
                    if !reasoning
                        .efforts
                        .iter()
                        .any(|effort| effort.id == effective)
                    {
                        return Err(unsupported_reasoning_effort(provider, model, &effective));
                    }
                    if requested.as_deref() != Some(effective.as_str()) {
                        resolved.reasoning_effort = Some(effective);
                        adapter_defaults.reasoning_effort = Some(true);
                    }
                }
            }
            None => {
                if let Some(requested) = &resolved.reasoning_effort {
                    return Err(unsupported_reasoning_effort(provider, model, requested));
                }
            }
        }
        let adapter_call = PreparedAdapterCall::new(model_info.clone(), {
            let adapter = Rc::clone(&route.adapter);
            let dispatch: AdapterStreamFn =
                Rc::new(move |request: &GenerateRequest, sink: &mut dyn ChunkSink| {
                    adapter.stream(request, sink)
                });
            dispatch
        });
        let dispatch: AdapterStreamFn = {
            let inner = Rc::clone(inner);
            Rc::new(move |request: &GenerateRequest, sink: &mut dyn ChunkSink| {
                inner.stream_with(request, sink, |request, sink| {
                    adapter_call.stream(request, sink)
                })
            })
        };
        Ok(PreparedCall::new(
            resolved,
            route.retry_policy.clone(),
            model_info,
            adapter_defaults,
            dispatch,
        ))
    }
}

fn unsupported_reasoning_effort(provider: &str, model: &str, effort: &str) -> LlmError {
    LlmError::new(LlmFailure::new(
        format!(
            "provider \"{provider}\" model \"{model}\" does not support reasoning effort \"{effort}\""
        ),
        LlmFailureCode::UnsupportedReasoningEffort,
    ))
}

fn invalid_config(detail: impl AsRef<str>) -> LlmError {
    LlmError::new(LlmFailure::new(
        detail.as_ref().to_string(),
        LlmFailureCode::InvalidConfig,
    ))
}

/// 一次适配器注册的清理槽（注册句柄与 `ctx.effect` 的清理共用；幂等）。
struct RegistrationSlot {
    inner: Weak<RuntimeInner>,
    routes: Vec<String>,
    generation: u64,
    active: Cell<bool>,
}

impl RegistrationSlot {
    fn dispose(&self) {
        if !self.active.replace(false) {
            return;
        }
        if let Some(inner) = self.inner.upgrade() {
            let removed = inner
                .registry
                .borrow_mut()
                .remove_generation(self.generation, &self.routes);
            if removed > 0 {
                inner.emit_adapters_updated();
            }
        }
    }
}

/// `register_adapter` 的注册句柄：记着这次注册占的路由与注册代。
///
/// 注册归 `ctx.effect` 拥有（`llm` 服务卸载时路由一起摘掉）；句柄本身`dispose()` 也幂等。
/// 不实现 `Drop`（有意的）：句柄被 drop 不等于注销（同 P1-02 的投影句柄口径）。
#[derive(Clone)]
pub struct AdapterRegistration {
    slot: Rc<RegistrationSlot>,
}

impl AdapterRegistration {
    /// 这次注册占的 provider 路由（注册顺序）。
    pub fn providers(&self) -> &[String] {
        &self.slot.routes
    }

    /// 这次注册是否还活着（`dispose` 之后为 `false`）。
    pub fn is_active(&self) -> bool {
        self.slot.active.get()
    }

    /// 摘掉这次注册的全部路由（幂等；卸载即摘路由）。
    pub fn dispose(&self) {
        self.slot.dispose();
    }
}

impl fmt::Debug for AdapterRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdapterRegistration")
            .field("providers", &self.slot.routes)
            .field("active", &self.slot.active.get())
            .finish()
    }
}

/// `on_stream_preflight` 的注册句柄：`dispose()` 把这条闸门从链上摘掉（幂等）。
///
/// 不实现 `Drop`：注册归 `ctx.effect` 拥有（调用方把句柄的 `dispose` 放进自己的 effect 清理）。
#[derive(Debug)]
pub struct PreflightRegistration {
    inner: Weak<RuntimeInner>,
    id: u64,
}

impl PreflightRegistration {
    /// 把这条闸门从链上摘掉（幂等）。
    pub fn dispose(&self) {
        if let Some(inner) = self.inner.upgrade() {
            inner.gates.borrow_mut().remove(self.id);
        }
    }
}

/// `llm` 服务门面（服务键 [`LLM`]）：统一调用面 + 路由注册表 + 请求前闸门链。
pub struct LlmRuntime {
    inner: Rc<RuntimeInner>,
}

impl LlmRuntime {
    /// 用给定上下文造一个运行时（`ctx.emit` 的 `llm/adapters-updated` 与注册的生命周期都挂它）。
    pub fn new(ctx: Context) -> Self {
        LlmRuntime {
            inner: Rc::new(RuntimeInner {
                ctx,
                registry: RefCell::new(AdapterRegistry::new()),
                gates: RefCell::new(PreflightChain::new()),
            }),
        }
    }

    /// 注册一个适配器（它是全系统唯一的扩展点）。
    ///
    /// 一次注册占 `providers` 里的全部路由；同一 provider 已被注册（或集合内有重复 / 空名）⇒
    /// `DUPLICATE_ADAPTER` / `INVALID_CONFIG`，且全有或全无（失败不改表）。注册 / 卸载时发
    /// `llm/adapters-updated`（无载荷）。注册的生命周期挂在 `llm` 服务的 `ctx.effect` 上。
    ///
    /// # Errors
    ///
    /// - `DUPLICATE_ADAPTER`：路由已被别的适配器注册（或集合内重复）；
    /// - `INVALID_CONFIG`：空路由集合 / 空路由名 / 适配器元数据不合（id 不等于路由名、name 为空）。
    pub fn register_adapter(
        &self,
        providers: Vec<String>,
        adapter: Rc<dyn LlmAdapter>,
    ) -> Result<AdapterRegistration, LlmError> {
        if providers.is_empty() {
            return Err(invalid_config(
                "an adapter must register at least one provider",
            ));
        }
        let existing: Vec<String> = self
            .inner
            .registry
            .borrow()
            .routes
            .keys()
            .cloned()
            .collect();
        let mut seen: Vec<String> = Vec::with_capacity(providers.len());
        let mut prepared: Vec<(String, ProviderInfo, ResolvedRetryPolicy)> =
            Vec::with_capacity(providers.len());
        for provider in &providers {
            if provider.is_empty() {
                return Err(invalid_config("adapter provider names must be non-empty"));
            }
            if seen.contains(provider) || existing.contains(provider) {
                return Err(LlmError::new(LlmFailure::new(
                    format!("an adapter for provider \"{provider}\" is already registered"),
                    LlmFailureCode::DuplicateAdapter,
                )));
            }
            seen.push(provider.clone());
            let info = adapter.provider_info(provider);
            if info.id != *provider || info.name.is_empty() {
                return Err(invalid_config(format!(
                    "adapter metadata for provider \"{provider}\" must preserve its id and have a non-empty name"
                )));
            }
            let retry_policy = match adapter.provider_retry_policy(provider) {
                Some(policy) => policy,
                None => resolve_retry_policy(None)?,
            };
            prepared.push((provider.clone(), info, retry_policy));
        }
        let generation = {
            let mut registry = self.inner.registry.borrow_mut();
            let generation = registry.next_generation;
            registry.next_generation += 1;
            for (provider, info, retry_policy) in prepared {
                registry.routes.insert(
                    provider,
                    RouteEntry {
                        provider: info,
                        adapter: Rc::clone(&adapter),
                        retry_policy,
                        generation,
                    },
                );
            }
            generation
        };
        self.inner.emit_adapters_updated();
        let slot = Rc::new(RegistrationSlot {
            inner: Rc::downgrade(&self.inner),
            routes: providers,
            generation,
            active: Cell::new(true),
        });
        let cleanup_slot = Rc::clone(&slot);
        let effect = self.inner.ctx.effect("llm.registerAdapter", move |_scope| {
            Ok(Disposer::from_fn(move || cleanup_slot.dispose()))
        });
        if let Err(err) = effect {
            slot.dispose();
            return Err(invalid_config(format!(
                "adapter routes cannot be registered: {err}"
            )));
        }
        Ok(AdapterRegistration { slot })
    }

    /// 一条已注册路由的展示元数据（没注册 ⇒ `None`）。
    pub fn provider_info(&self, provider: &str) -> Option<ProviderInfo> {
        self.inner.registry.borrow().provider_info(provider)
    }

    /// 一条已注册路由捕获的重试策略（没注册 ⇒ `None`；适配器没给 ⇒ 缺省 `normal` 策略）。
    pub fn provider_retry_policy(&self, provider: &str) -> Option<ResolvedRetryPolicy> {
        self.inner
            .registry
            .borrow()
            .get(provider)
            .map(|entry| entry.retry_policy)
    }

    /// 解析一个精确模型的元数据（走该路由的适配器）。
    ///
    /// # Errors
    ///
    /// `NO_ADAPTER`（路由没注册）或适配器自己的失败。
    pub fn resolve_model(
        &self,
        provider: &str,
        model: &str,
    ) -> Result<ResolvedModelInfo, LlmError> {
        let route = self.inner.route(provider)?;
        route.adapter.resolve_model(provider, model)
    }

    /// 准备一次模型调用：捕获 `(provider, model)` 的模型元数据、补齐缺省后的调用配置
    /// （`adapter_defaults` 标记 `reasoningEffort` / `maxTokens` 哪些是适配器补的）、注册时捕获的
    /// 重试策略，以及绑着该注册的一次性分派闭包。
    ///
    /// **调用方契约**：`PreparedCall::stream` 会拿 `GenerateRequest::call_config()` 与捕获的配置比
    /// （6 个字段，不等 ⇒ `INVALID_PREPARED_CALL`）；捕获的配置**已把适配器的缺省物化进去**
    /// （`default_max_tokens` / `default_effort`，`adapter_defaults` 标位）。所以 `GenerateRequest` 的
    /// `reasoning_effort` / `max_tokens` 必须带 `prepared.config()` 里的那两个值（`CallConfig.max_tokens`
    /// 是 `JsonValue`、`GenerateRequest.max_tokens` 是 `Option<u64>`，调用方自己转一下）。
    ///
    /// # Errors
    ///
    /// `NO_ADAPTER`、适配器 `resolve_model` 的失败、`UNSUPPORTED_REASONING_EFFORT`（档位不支持）。
    pub fn prepare_call(
        &self,
        provider: &str,
        model: &str,
        config: &CallConfig,
    ) -> Result<PreparedCall, LlmError> {
        PreparedCallFactory::prepare(&self.inner, provider, model, config)
    }

    /// 统一调用面：按路由找适配器 → 跑请求前闸门 → 调适配器 → 把适配器的失败归一成终态 `finish`。
    ///
    /// 分派前失败（`NO_ADAPTER`、闸门拒绝）原样回 `Err` 且一个 chunk 都不发。
    ///
    /// # Errors
    ///
    /// - `NO_ADAPTER`：`request.provider` 没有适配器；
    /// - 闸门拒绝的错（原样）；
    /// - sink 自己的失败（原样）。
    pub fn stream(
        &self,
        request: &GenerateRequest,
        sink: &mut dyn ChunkSink,
    ) -> Result<(), LlmError> {
        let route = self.inner.route(&request.provider)?;
        self.inner.stream_with(request, sink, move |request, sink| {
            route.adapter.stream(request, sink)
        })
    }

    /// 把一条请求前闸门挂到链尾（按注册顺序跑）；返回摘除句柄。
    pub fn on_stream_preflight(&self, gate: Rc<dyn StreamGate>) -> PreflightRegistration {
        let id = self.inner.gates.borrow_mut().push(gate);
        PreflightRegistration {
            inner: Rc::downgrade(&self.inner),
            id,
        }
    }
}

impl fmt::Debug for LlmRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let registry = self.inner.registry.borrow();
        let gates = self.inner.gates.borrow();
        f.debug_struct("LlmRuntime")
            .field("providers", &registry.routes.keys().collect::<Vec<_>>())
            .field("gates", &gates.entries.len())
            .finish()
    }
}

/// `llm` 插件：提供 `ctx.llm`（[`LLM`]）服务。
///
/// 注册的适配器与闸门挂在这个服务的上下文上：插件卸载时服务与路由一起消失。
#[derive(Debug, Clone, Copy, Default)]
pub struct LlmServicePlugin;

impl Plugin for LlmServicePlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "llm"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let runtime = LlmRuntime::new(ctx.clone());
            ctx.provide(LLM, Rc::new(runtime))?;
            Ok(())
        })
    }
}
