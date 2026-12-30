//! 作用域层表与每会话保留表（方案 §4.1 / §5.2 / §5.3 / §6.2；账本 P104-B1 / B7 / B8 / B13）。
//!
//! 两件事：
//!
//! 1. [`PromptLayers`]：全局层 + 每个作用域一层的五类注册（段 / context / suppressor / 工具 provider /
//!    变量）。层表用 `Vec` + `ScopeKey` 的身份相等做线性扫（`ScopeKey` 没有 `Hash`，层数个位数，
//!    D-P1-04-03 照 P1-05 的 `tools/layers.rs`）；每个注册带一个 `u64` 句柄，释放**精确**删那一条
//!    （同值不同实例也分得开），某作用域层空了就 prune；
//! 2. [`RetainedSources`]：每会话保留的段定义（`HashMap<SessionId, HashMap<String, RetainedSource>>`，
//!    只记段；进程本地，账本 §10 例外 E6）。
//!
//! 合并口径（方案 §6.5 第 2 步；上游 `assemble` 的 `visibleLayers`）：可见层 = **全局层在前、
//! 作用域链远祖在前**（`scope_chain_of(scope).rev()`），同名后写覆盖（近者遮蔽）；同层内同名多条
//! 取**最新注册**（`Vec` 的最后一条），释放最新那条会**揭示**同层前一条；
//! [`PromptLayers::collect_sections`] 等收集方法只做这一层合并，**不排序**（排序在第 7 步，
//! 归 `service::assemble`）。
//!
//! 校验在服务面调（[PromptLayers::validate_section] / [PromptLayers::validate_context] /
//! [PromptLayers::validate_variable]）：任何一条失败都不改表（失败不留痕）。
//!
//! 层表不带锁 / `RefCell`：读写的可变状态由 [`crate::system_prompt::service`] 持有（纯表，照
//! `tools/layers.rs` 的先例）。

use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use crate::scope::{scope_chain_of, ScopeKey};
use crate::session::SessionId;
use crate::system_prompt::context::{AssembleContext, PromptKind};
use crate::system_prompt::fault::PromptFault;
use crate::system_prompt::values::{PromptContext, PromptSection, ToolProviderResult};

/// 一个工具 provider 注册（上游 `ToolProvider`）：每次装配求值一次，带本次 [`AssembleContext`]。
pub type ToolProvider = Rc<dyn Fn(&AssembleContext) -> ToolProviderResult>;

/// 一个变量注册（上游 `VariableProvider`）：每次装配求值一次；`None` = 已注册但本次无值。
pub type VariableProvider = Rc<dyn Fn(&AssembleContext) -> Option<String>>;

/// 变量名是否合 `/^[a-z][a-z0-9_]*$/`（上游 `VARIABLE_NAME`；文案形见
/// [`crate::system_prompt::fault::VARIABLE_NAME_PATTERN`]）。
fn is_valid_variable_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

/// 层表的计数（诊断用）：一层的注册条数，五类各一个。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LayerCounts {
    /// 活着的段注册数（同名多条各算一条）。
    pub sections: usize,
    /// 活着的 context 注册数（同层不并存同名）。
    pub contexts: usize,
    /// 活着的 suppressor 条数（匿名条目）。
    pub suppressors: usize,
    /// 活着的工具 provider 数。
    pub tool_providers: usize,
    /// 活着的变量注册数（同层不并存同名）。
    pub variables: usize,
}

impl LayerCounts {
    /// 累计另一层的计数（`PromptLayers::counts` 的聚合）。
    fn add(&mut self, other: LayerCounts) {
        self.sections += other.sections;
        self.contexts += other.contexts;
        self.suppressors += other.suppressors;
        self.tool_providers += other.tool_providers;
        self.variables += other.variables;
    }
}

/// 层表里的一条段注册（`id` 是精确释放的句柄）。
struct SectionEntry {
    id: u64,
    section: PromptSection,
}

/// 层表里的一条 context 注册。
struct ContextEntry {
    id: u64,
    context: PromptContext,
}

/// 层表里的一条变量注册。
struct VariableEntry {
    id: u64,
    name: String,
    provider: VariableProvider,
}

/// 层表里的一条工具 provider 注册。
struct ToolProviderEntry {
    id: u64,
    provider: ToolProvider,
}

/// 一个作用域（或全局）的完整贡献（方案 §5.2 / 上游 `PromptLayer`）。
///
/// 五张表各自的同名语义：
///
/// | 表 | 形状 | 同名语义 |
/// |---|---|---|
/// | 段 | 按名字分组、组内按注册序 | 同层**最新注册**赢；释放最新那条揭示前一条 |
/// | context | 注册序 | 同层**重名拒绝**（不并存） |
/// | suppressor | 匿名条目（只计释放） | 多个可分别释放 |
/// | 工具 provider | 注册序 | 合并（都跑） |
/// | 变量 | 注册序 | 同层**重名拒绝**（不并存） |
pub struct PromptLayer {
    sections: Vec<(String, Vec<SectionEntry>)>,
    contexts: Vec<ContextEntry>,
    suppressors: Vec<u64>,
    tool_providers: Vec<ToolProviderEntry>,
    variables: Vec<VariableEntry>,
}

impl Default for PromptLayer {
    fn default() -> Self {
        PromptLayer::new()
    }
}

impl fmt::Debug for PromptLayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let counts = self.counts();
        f.debug_struct("PromptLayer")
            .field("sections", &counts.sections)
            .field("contexts", &counts.contexts)
            .field("suppressors", &counts.suppressors)
            .field("tool_providers", &counts.tool_providers)
            .field("variables", &counts.variables)
            .finish()
    }
}

impl PromptLayer {
    /// 空层（五张表全空）。
    pub fn new() -> Self {
        PromptLayer {
            sections: Vec::new(),
            contexts: Vec::new(),
            suppressors: Vec::new(),
            tool_providers: Vec::new(),
            variables: Vec::new(),
        }
    }

    /// 本层五类注册的条数。
    pub fn counts(&self) -> LayerCounts {
        LayerCounts {
            sections: self.sections.iter().map(|(_, entries)| entries.len()).sum(),
            contexts: self.contexts.len(),
            suppressors: self.suppressors.len(),
            tool_providers: self.tool_providers.len(),
            variables: self.variables.len(),
        }
    }

    /// 本层五张表是否全空（空的作用域层会被回收）。
    pub fn is_empty(&self) -> bool {
        let counts = self.counts();
        counts.sections == 0
            && counts.contexts == 0
            && counts.suppressors == 0
            && counts.tool_providers == 0
            && counts.variables == 0
    }
}

/// 全局层 + 每个作用域一层的贡献表（方案 §5.2 / 上游 `ScopedLayers<PromptLayer>`）。
///
/// 层表用 `Vec` 线性扫（`ScopeKey` 无 `Hash`）；可见层顺序 = **全局层 → 远祖 → … → 本作用域**
/// （后写覆盖 = 近者遮蔽）。某作用域层空了就从 `scoped` 里摘掉（[PromptLayers::scoped_layers] 回 0）。
#[derive(Default)]
pub struct PromptLayers {
    global: PromptLayer,
    scoped: Vec<(ScopeKey, PromptLayer)>,
}

impl fmt::Debug for PromptLayers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PromptLayers")
            .field("global", &self.global)
            .field("scoped", &self.scoped.len())
            .finish()
    }
}

impl PromptLayers {
    /// 空层表（全局层空、没有作用域层）。
    pub fn new() -> Self {
        PromptLayers::default()
    }

    /// 某作用域的现有层（`None` 或没有层 ⇒ `None`）。
    fn peek(&self, scope: Option<&ScopeKey>) -> Option<&PromptLayer> {
        let key = scope?;
        self.scoped
            .iter()
            .find(|(existing, _)| existing == key)
            .map(|(_, layer)| layer)
    }

    /// 某作用域的现有层（可变；不创建）。
    fn peek_mut(&mut self, scope: Option<&ScopeKey>) -> Option<&mut PromptLayer> {
        let key = scope?;
        self.scoped
            .iter_mut()
            .find(|(existing, _)| existing == key)
            .map(|(_, layer)| layer)
    }

    /// 调用方自己的层（无作用域 ⇒ 全局层；作用域还没注册过 ⇒ `None`）。
    fn own_layer(&self, scope: Option<&ScopeKey>) -> Option<&PromptLayer> {
        match scope {
            None => Some(&self.global),
            Some(_) => self.peek(scope),
        }
    }

    /// 可变的「调用方自己的层」（无作用域 ⇒ 全局层；作用域还没注册过 ⇒ `None`）。
    fn own_layer_mut(&mut self, scope: Option<&ScopeKey>) -> Option<&mut PromptLayer> {
        match scope {
            None => Some(&mut self.global),
            Some(_) => self.peek_mut(scope),
        }
    }

    /// 取（必要时创建）某作用域层并交给 `edit`（无作用域 ⇒ 全局层）。
    fn with_layer_mut(&mut self, scope: Option<&ScopeKey>, edit: impl FnOnce(&mut PromptLayer)) {
        match scope {
            None => edit(&mut self.global),
            Some(key) => {
                if !self.scoped.iter().any(|(existing, _)| existing == key) {
                    self.scoped.push((key.clone(), PromptLayer::new()));
                }
                if let Some(layer) = self.peek_mut(scope) {
                    edit(layer);
                }
            }
        }
    }

    /// 某作用域层空了就回收（`Some` 且本层五张表全空）。
    fn prune(&mut self, scope: Option<&ScopeKey>) {
        let Some(key) = scope else {
            return;
        };
        if self.peek(scope).is_some_and(PromptLayer::is_empty) {
            self.scoped.retain(|(existing, _)| existing != key);
        }
    }

    /// 可见层（**全局层在前，作用域链远祖在前**；没有层的作用域跳过）。
    fn visible_layers(&self, scope: Option<&ScopeKey>) -> Vec<&PromptLayer> {
        let mut layers = vec![&self.global];
        for key in scope_chain_of(scope).iter().rev() {
            if let Some((_, layer)) = self.scoped.iter().find(|(existing, _)| existing == key) {
                layers.push(layer);
            }
        }
        layers
    }

    // ---- 校验（服务面在注册前调；失败不改表）----

    /// 校验一个段注册：`order` 必须有限（⇒ [PromptFault::NonFiniteOrder]，`kind` = section）；
    /// `retirement` 若给必须 trim 后非空（⇒ [PromptFault::EmptyRetirement]）。段名不校验。
    pub fn validate_section(&self, section: &PromptSection) -> Result<(), PromptFault> {
        if !section.order.is_finite() {
            return Err(PromptFault::non_finite_order(
                PromptKind::Section,
                &section.name,
            ));
        }
        if section
            .retirement
            .as_deref()
            .is_some_and(|text| text.trim().is_empty())
        {
            return Err(PromptFault::empty_retirement(&section.name));
        }
        Ok(())
    }

    /// 校验一个 context 注册：`order` 必须有限（⇒ [PromptFault::NonFiniteOrder]，`kind` = context）；
    /// **同层**重名拒绝（⇒ [PromptFault::DuplicateContext]，`scoped` 看是不是作用域层 —— 跨层同名是
    /// 遮蔽，不是重名）。
    pub fn validate_context(
        &self,
        scope: Option<&ScopeKey>,
        context: &PromptContext,
    ) -> Result<(), PromptFault> {
        if !context.order.is_finite() {
            return Err(PromptFault::non_finite_order(
                PromptKind::Context,
                &context.name,
            ));
        }
        let duplicate = self.own_layer(scope).is_some_and(|layer| {
            layer
                .contexts
                .iter()
                .any(|entry| entry.context.name == context.name)
        });
        if duplicate {
            return Err(PromptFault::DuplicateContext {
                name: context.name.clone(),
                scoped: scope.is_some(),
            });
        }
        Ok(())
    }

    /// 校验一个变量注册：名字合 `/^[a-z][a-z0-9_]*$/`（⇒ [PromptFault::InvalidVariableName]）；
    /// **同层**重名拒绝（⇒ [PromptFault::DuplicateVariable]，`scoped` 看是不是作用域层）。
    pub fn validate_variable(
        &self,
        scope: Option<&ScopeKey>,
        name: &str,
    ) -> Result<(), PromptFault> {
        if !is_valid_variable_name(name) {
            return Err(PromptFault::invalid_variable_name(name));
        }
        let duplicate = self
            .own_layer(scope)
            .is_some_and(|layer| layer.variables.iter().any(|entry| entry.name == name));
        if duplicate {
            return Err(PromptFault::DuplicateVariable {
                name: name.to_string(),
                scoped: scope.is_some(),
            });
        }
        Ok(())
    }

    // ---- 增删（每个注册带一个 `id` 句柄；空层 prune）----

    /// 往调用方层加一个段注册（同名多条按注册序；最新那条是有效定义）。
    pub fn add_section(&mut self, scope: Option<&ScopeKey>, id: u64, section: PromptSection) {
        let name = section.name.clone();
        self.with_layer_mut(scope, |layer| {
            match layer
                .sections
                .iter_mut()
                .find(|(existing, _)| *existing == name)
            {
                Some((_, entries)) => entries.push(SectionEntry { id, section }),
                None => layer
                    .sections
                    .push((name, vec![SectionEntry { id, section }])),
            }
        });
    }

    /// 精确删掉某层里的那一条段注册（`false` = 已经不在表里）；层空了就 prune。
    pub fn remove_section(&mut self, scope: Option<&ScopeKey>, id: u64) -> bool {
        let Some(layer) = self.own_layer_mut(scope) else {
            return false;
        };
        let mut removed = false;
        layer.sections.retain_mut(|(_, entries)| {
            let before = entries.len();
            entries.retain(|entry| entry.id != id);
            removed |= entries.len() != before;
            !entries.is_empty()
        });
        self.prune(scope);
        removed
    }

    /// 往调用方层加一个 context 注册（同层重名由校验面拒）。
    pub fn add_context(&mut self, scope: Option<&ScopeKey>, id: u64, context: PromptContext) {
        self.with_layer_mut(scope, |layer| {
            layer.contexts.push(ContextEntry { id, context });
        });
    }

    /// 精确删掉某层里的那一条 context 注册；层空了就 prune。
    pub fn remove_context(&mut self, scope: Option<&ScopeKey>, id: u64) -> bool {
        let Some(layer) = self.own_layer_mut(scope) else {
            return false;
        };
        let before = layer.contexts.len();
        layer.contexts.retain(|entry| entry.id != id);
        let removed = layer.contexts.len() != before;
        self.prune(scope);
        removed
    }

    /// 往调用方层加一个 runtime context 抑制条目（匿名；多个可分别释放）。
    pub fn add_suppressor(&mut self, scope: Option<&ScopeKey>, id: u64) {
        self.with_layer_mut(scope, |layer| layer.suppressors.push(id));
    }

    /// 精确删掉某层里的那一个 suppressor；层空了就 prune。
    pub fn remove_suppressor(&mut self, scope: Option<&ScopeKey>, id: u64) -> bool {
        let Some(layer) = self.own_layer_mut(scope) else {
            return false;
        };
        let before = layer.suppressors.len();
        layer.suppressors.retain(|existing| *existing != id);
        let removed = layer.suppressors.len() != before;
        self.prune(scope);
        removed
    }

    /// 往调用方层加一个工具 provider 注册（全局与匹配作用域的 provider 都贡献）。
    pub fn add_tool_provider(&mut self, scope: Option<&ScopeKey>, id: u64, provider: ToolProvider) {
        self.with_layer_mut(scope, |layer| {
            layer
                .tool_providers
                .push(ToolProviderEntry { id, provider });
        });
    }

    /// 精确删掉某层里的那一条工具 provider；层空了就 prune。
    pub fn remove_tool_provider(&mut self, scope: Option<&ScopeKey>, id: u64) -> bool {
        let Some(layer) = self.own_layer_mut(scope) else {
            return false;
        };
        let before = layer.tool_providers.len();
        layer.tool_providers.retain(|entry| entry.id != id);
        let removed = layer.tool_providers.len() != before;
        self.prune(scope);
        removed
    }

    /// 往调用方层加一个变量注册（同层重名由校验面拒）。
    pub fn add_variable(
        &mut self,
        scope: Option<&ScopeKey>,
        id: u64,
        name: impl Into<String>,
        provider: VariableProvider,
    ) {
        let name = name.into();
        self.with_layer_mut(scope, |layer| {
            layer.variables.push(VariableEntry { id, name, provider });
        });
    }

    /// 精确删掉某层里的那一条变量注册；层空了就 prune。
    pub fn remove_variable(&mut self, scope: Option<&ScopeKey>, id: u64) -> bool {
        let Some(layer) = self.own_layer_mut(scope) else {
            return false;
        };
        let before = layer.variables.len();
        layer.variables.retain(|entry| entry.id != id);
        let removed = layer.variables.len() != before;
        self.prune(scope);
        removed
    }

    // ---- 收集（可见链合并；不排序 —— 排序在第 7 步，归 service::assemble）----

    /// 可见段的有效定义（**一个名字一条**）：可见层从全局到本作用域逐层覆盖（近者遮蔽），
    /// 同层内取最新注册。返回序 = 名字第一次出现的顺序（排序由调用方按
    /// `order::compare_section_order` 做）。
    pub fn collect_sections(&self, scope: Option<&ScopeKey>) -> Vec<PromptSection> {
        let mut effective: Vec<(String, PromptSection)> = Vec::new();
        for layer in self.visible_layers(scope) {
            for (name, entries) in &layer.sections {
                let Some(entry) = entries.last() else {
                    continue;
                };
                match effective.iter_mut().find(|(existing, _)| existing == name) {
                    Some((_, slot)) => *slot = entry.section.clone(),
                    None => effective.push((name.clone(), entry.section.clone())),
                }
            }
        }
        effective.into_iter().map(|(_, section)| section).collect()
    }

    /// 可见 context 的有效定义（一个名字一条；作用域层遮蔽全局层）。
    pub fn collect_contexts(&self, scope: Option<&ScopeKey>) -> Vec<PromptContext> {
        let mut effective: Vec<(String, PromptContext)> = Vec::new();
        for layer in self.visible_layers(scope) {
            for entry in &layer.contexts {
                match effective
                    .iter_mut()
                    .find(|(existing, _)| *existing == entry.context.name)
                {
                    Some((_, slot)) => *slot = entry.context.clone(),
                    None => effective.push((entry.context.name.clone(), entry.context.clone())),
                }
            }
        }
        effective.into_iter().map(|(_, context)| context).collect()
    }

    /// 可见的工具 provider（**合并**：全局层在前、作用域链远祖在前，层内按注册序；同名不遮蔽）。
    pub fn collect_tool_providers(&self, scope: Option<&ScopeKey>) -> Vec<ToolProvider> {
        self.visible_layers(scope)
            .into_iter()
            .flat_map(|layer| {
                layer
                    .tool_providers
                    .iter()
                    .map(|entry| entry.provider.clone())
            })
            .collect()
    }

    /// 可见的变量注册（全局层在前、远祖在前，层内按注册序；**同名都列出来** —— 装配时按层序
    /// 逐个求值并写进有序变量表，`PromptVariables::insert` 同名原位改值 ⇒ 键位 = 首次注册序，
    /// 值 = 最近作用域的值，D-P1-04-16）。
    pub fn collect_variables(&self, scope: Option<&ScopeKey>) -> Vec<(String, VariableProvider)> {
        self.visible_layers(scope)
            .into_iter()
            .flat_map(|layer| {
                layer
                    .variables
                    .iter()
                    .map(|entry| (entry.name.clone(), entry.provider.clone()))
            })
            .collect()
    }

    /// 可见链上任意一层有没有 runtime context 抑制条目（方案 §6.2 第 6 条；`!include_runtime_context`
    /// 那一半归服务配置，由调用方与自己这一位求或）。
    pub fn suppressed(&self, scope: Option<&ScopeKey>) -> bool {
        self.visible_layers(scope)
            .iter()
            .any(|layer| !layer.suppressors.is_empty())
    }

    /// 五类注册的合计条数（全局 + 各作用域层；`diagnostics` 的聚合源）。
    pub fn counts(&self) -> LayerCounts {
        let mut total = self.global.counts();
        for (_, layer) in &self.scoped {
            total.add(layer.counts());
        }
        total
    }

    /// 非空的非全局层数（释放后空层被 prune ⇒ 回 0）。
    pub fn scoped_layers(&self) -> usize {
        self.scoped.len()
    }
}

/// 一条保留下来的段定义（方案 §5.3）：最后一次观察到的有效定义 + 观察时刻（调用方给的计数）。
#[derive(Debug, Clone)]
pub struct RetainedSource {
    /// 观察到的有效定义（`PromptSection` 克隆）。
    pub definition: PromptSection,
    /// 观察时刻（上游按「最后观察 / 最后释放」排序用的单调计数；调用方给）。
    pub observed_at: u64,
}

/// 每会话的保留表（方案 §4.4 ⑥ / §5.3；账本 §10 例外 E6）：
/// `HashMap<SessionId, HashMap<String, RetainedSource>>`，**只记段**（含派生段），context / variable /
/// tools 不进。
///
/// 清理三点（方案 ⑥）：① 服务卸载时整表清空（归 T3 的插件接线）；② [RetainedSources::forget_session]
/// （给 P1-06 在会话结束 / 删除时调，服务面是 `SystemPrompt::forget_session`）；③ 装配时对照
/// `sessions`（归 T3）。表是**进程本地**：不在日志里，重启即丢。
#[derive(Debug, Default)]
pub struct RetainedSources {
    sessions: HashMap<SessionId, HashMap<String, RetainedSource>>,
}

impl RetainedSources {
    /// 空表。
    pub fn new() -> Self {
        RetainedSources::default()
    }

    /// 记下一个名字的有效定义（覆盖旧值）。
    pub fn record(
        &mut self,
        session: &SessionId,
        name: impl Into<String>,
        definition: PromptSection,
        observed_at: u64,
    ) -> Option<RetainedSource> {
        self.sessions.entry(session.clone()).or_default().insert(
            name.into(),
            RetainedSource {
                definition,
                observed_at,
            },
        )
    }

    /// 查某个会话记着的名字。
    pub fn get(&self, session: &SessionId, name: &str) -> Option<&RetainedSource> {
        self.sessions.get(session).and_then(|table| table.get(name))
    }

    /// 某个会话记着的名字（**UTF-16 码元序**：表本身无序，枚举要确定性）。
    pub fn names(&self, session: &SessionId) -> Vec<String> {
        let mut names: Vec<String> = self
            .sessions
            .get(session)
            .map(|table| table.keys().cloned().collect())
            .unwrap_or_default();
        names.sort_by(|a, b| crate::system_prompt::order::compare_names(a, b));
        names
    }

    /// 删掉某个会话的一条记录（返回删掉的那条）；会话条目空了就从表里摘掉。
    pub fn remove(&mut self, session: &SessionId, name: &str) -> Option<RetainedSource> {
        let removed = self
            .sessions
            .get_mut(session)
            .and_then(|table| table.remove(name));
        if self.sessions.get(session).is_some_and(HashMap::is_empty) {
            self.sessions.remove(session);
        }
        removed
    }

    /// 删掉一个会话的全部保留（`true` = 本来有）。
    pub fn forget_session(&mut self, session: &SessionId) -> bool {
        self.sessions.remove(session).is_some()
    }

    /// 整表清空（服务卸载）。
    pub fn clear(&mut self) {
        self.sessions.clear();
    }

    /// 保留表的条目数（`diagnostics().session_tables`：会话张数）。
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// 表是否空（没有任何会话的保留）。
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }
}
