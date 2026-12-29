//! 可见性模型（纯算法 + 作用域层表；方案 §5.6 / §6.2；账本 P105-B7 / B8 / B9）。
//!
//! 三件事：
//!
//! 1. [`ToolCandidate`] 与合并 / 收集 / 判定（上游 `entries.ts`）：一个名字在一个「地方」的候选要么
//!    是一个定义、要么是多个不同定义的冲突（[`CompositionFault::Ambiguous`]）；
//! 2. [`ToolEntries`]（无作用域的注册表条目；[`crate::tools::registry::NativeToolRegistry`] 的内核）：
//!    `register` / `include` / `get` / `get_all` 与「包含成环」检测（[`CompositionFault::Cycle`]）；
//! 3. [`ToolLayers`] 与 [`ToolLayer`]：全局层 + 每个作用域一层的贡献表（注册 / 包含 / 限制 / 守卫），
//!    `visible`（近者遮蔽 + 限制求交 + 本层注册豁免）、`registered`（单名解析）、
//!    `names`（`known` / `restrictable`）与 `compile_restriction`（四类拒绝）。
//!
//! 作用域层表用 `Vec` + `ScopeKey` 的指针相等做线性扫（D-P1-05-12：`ScopeKey` 没有 `Hash`，层数个位数）。
//! 层表不带锁 / `RefCell`：状态的读写由 [`crate::tools::service`] 持有（纯算法层不读时钟、不查服务）。
//!
//! 替换契约（方案 §6.2 的 5 条，[`ToolRegistry`] 的任何实现都要满足）：
//!
//! 1. 不可见 = `Ok(None)` / `Ok(vec![])`；组合失败（歧义 / 环 / 重名）才 `Err(CompositionFault)`；
//! 2. 不 panic（重名注册、包含成环都回 `Err`）；
//! 3. `get_all` 的顺序 = 注册序，包含来的条目接在被包含处；同一次查询里同一个定义不重复；
//! 4. disposer 幂等（重复 dispose 不报错、不重复摘）；
//! 5. `include` 读的是源的活视图（源后来的新增 / 删除在下一次查询里可见），且成环能报出来。

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fmt;
use std::rc::Rc;

use cordis_core::Disposer;

use crate::scope::{scope_chain_of, ScopeKey};
use crate::tools::definition::ToolDefinition;
use crate::tools::execution::{ToolExecution, ToolGuardDenial, ToolRestriction};
use crate::tools::registry::ToolRegistry;
use crate::tools::result::CompositionFault;

/// PTC 程序入口的保留名（`"run_code"`）：`restrict` 拒它（allow / deny 都不许点名），注册面不拒
/// （方案 §5.1）；`tool_registry_ptc` 的 `RUN_CODE_NAME` 必须是同一条常量。
pub const RUN_CODE_NAME: &str = "run_code";

/// 守卫（方案 §4.3 / §6.3）：单调拒绝 —— `Some(denial)` 拒绝，`None` 放行。
/// 由 `ctx.tools.guard()` 挂到调用方 ctx 的作用域层上；求值位置归管线（T3）。
pub type ToolGuard = Rc<dyn Fn(&ToolExecution) -> Option<ToolGuardDenial>>;

/// 一处的名字候选（上游 `ToolCandidate`）：一个定义，或同一名字下的多个不同定义（冲突）。
#[derive(Debug, Clone)]
pub enum ToolCandidate {
    /// 一个定义。
    One(Rc<ToolDefinition>),
    /// 多个不同定义（`get` 报 `Ambiguous`；`get_all` 逐个列出，让包含它的地方自己判）。
    Many(Vec<Rc<ToolDefinition>>),
}

impl ToolCandidate {
    /// 候选里的全部定义（`One` 一个；`Many` 按出现序全部）。
    pub fn definitions(&self) -> Vec<Rc<ToolDefinition>> {
        match self {
            ToolCandidate::One(definition) => vec![definition.clone()],
            ToolCandidate::Many(definitions) => definitions.clone(),
        }
    }

    /// 合并两个候选：同一个定义（`Rc` 身份相等）只留一份，不同定义进 `Many`。
    fn merge(&self, other: &ToolCandidate) -> ToolCandidate {
        let mut definitions = self.definitions();
        for definition in other.definitions() {
            if !definitions
                .iter()
                .any(|existing| Rc::ptr_eq(existing, &definition))
            {
                definitions.push(definition);
            }
        }
        match definitions.len() {
            1 => ToolCandidate::One(definitions.remove(0)),
            _ => ToolCandidate::Many(definitions),
        }
    }
}

/// 把一个定义并进候选（`None` ⇒ 新候选）。
fn merge_definition(
    existing: Option<ToolCandidate>,
    definition: &Rc<ToolDefinition>,
) -> ToolCandidate {
    let incoming = ToolCandidate::One(definition.clone());
    match existing {
        Some(candidate) => candidate.merge(&incoming),
        None => incoming,
    }
}

/// 往有序候选表里放一条（第一次出现的位置保留；同名不同定义并进 `Many`）。
fn put_candidate(
    candidates: &mut Vec<(String, ToolCandidate)>,
    name: &str,
    incoming: ToolCandidate,
) {
    match candidates.iter_mut().find(|(existing, _)| existing == name) {
        Some((_, existing)) => *existing = existing.merge(&incoming),
        None => candidates.push((name.to_string(), incoming)),
    }
}

/// 往有序候选表里**替换**一条（同名就换掉、位置不变；没有就追加）—— 层间覆盖即「近者遮蔽」
/// （上游 `Map.set` 的语义：近层的那一份**替换**远层的，不并成冲突）。
fn set_candidate(
    candidates: &mut Vec<(String, ToolCandidate)>,
    name: &str,
    incoming: ToolCandidate,
) {
    match candidates.iter_mut().find(|(existing, _)| existing == name) {
        Some((_, existing)) => *existing = incoming,
        None => candidates.push((name.to_string(), incoming)),
    }
}

/// 单名解析（上游 `resolveToolCandidate`）：一个定义 ⇒ `Some`，没有 ⇒ `None`，
/// 多个不同定义 ⇒ `Err(Ambiguous)`。
pub fn resolve_candidate(
    name: &str,
    candidate: Option<ToolCandidate>,
) -> Result<Option<Rc<ToolDefinition>>, CompositionFault> {
    match candidate {
        None => Ok(None),
        Some(ToolCandidate::One(definition)) => Ok(Some(definition)),
        Some(ToolCandidate::Many(_)) => Err(CompositionFault::Ambiguous {
            name: name.to_string(),
        }),
    }
}

/// 逐名解析（上游 `resolveToolCandidates`）：候选表里任何一名冲突 ⇒ `Err(Ambiguous)`。
pub fn resolve_candidates(
    candidates: &[(String, ToolCandidate)],
) -> Result<Vec<Rc<ToolDefinition>>, CompositionFault> {
    let mut definitions = Vec::with_capacity(candidates.len());
    for (name, candidate) in candidates {
        if let Some(definition) = resolve_candidate(name, Some(candidate.clone()))? {
            definitions.push(definition);
        }
    }
    Ok(definitions)
}

/// 把候选表摊平成定义列表（上游 `listToolCandidates`）：冲突名字的每个定义都列出来
/// （让包含它的地方自己判）。
pub fn list_candidates(candidates: &[(String, ToolCandidate)]) -> Vec<Rc<ToolDefinition>> {
    let mut definitions = Vec::new();
    for (_, candidate) in candidates {
        definitions.extend(candidate.definitions());
    }
    definitions
}

/// 收集一处候选（上游 `collectToolCandidates`）：自己的注册（注册序）再接每个被包含注册表的
/// `get_all(scope)`（包含序）；同一个定义到达两次只留一份，不同定义并进 `Many`。
pub fn collect_candidates(
    own: &[Rc<ToolDefinition>],
    sources: &[Rc<dyn ToolRegistry>],
    scope: Option<&ScopeKey>,
) -> Result<Vec<(String, ToolCandidate)>, CompositionFault> {
    let mut candidates: Vec<(String, ToolCandidate)> = Vec::new();
    for definition in own {
        put_candidate(
            &mut candidates,
            &definition.name,
            ToolCandidate::One(definition.clone()),
        );
    }
    for source in sources {
        for definition in source.get_all(scope)? {
            let name = definition.name.clone();
            put_candidate(&mut candidates, &name, ToolCandidate::One(definition));
        }
    }
    Ok(candidates)
}

/// 单名收集（上游 `findToolCandidate`）：自己的那一个定义 + 每个被包含注册表的 `get(name, scope)`。
pub fn find_candidate(
    own: Option<Rc<ToolDefinition>>,
    sources: &[Rc<dyn ToolRegistry>],
    name: &str,
    scope: Option<&ScopeKey>,
) -> Result<Option<ToolCandidate>, CompositionFault> {
    let mut found: Option<ToolCandidate> = own.map(ToolCandidate::One);
    for source in sources {
        if let Some(definition) = source.get(name, scope)? {
            found = Some(merge_definition(found, &definition));
        }
    }
    Ok(found)
}

/// 把一个 `get_all()` 的结果列表解析成「一名一个定义」（上游 `resolveToolList`）：
/// 列表里同名不同定义 ⇒ `Err(Ambiguous)`；同一个定义出现多次只留一份（首次出现序）。
pub fn resolve_tool_list(
    definitions: &[Rc<ToolDefinition>],
) -> Result<Vec<Rc<ToolDefinition>>, CompositionFault> {
    let candidates = collect_candidates(definitions, &[], None)?;
    resolve_candidates(&candidates)
}

/// 编译过的限制（方案 §5.6）：`allow` / `deny` 各编成 `HashSet`（限制里允许哈希）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompiledRestriction {
    /// 只留这些名字（`None` = 不按 allow 过滤）。
    pub allow: Option<HashSet<String>>,
    /// 摘掉这些名字（`None` = 不按 deny 过滤）。
    pub deny: Option<HashSet<String>>,
}

impl CompiledRestriction {
    /// 这条限制是否放行一个**继承来的**名字：每条限制都要放行（求交）。
    pub fn admits(&self, name: &str) -> bool {
        let allowed = self.allow.as_ref().is_none_or(|allow| allow.contains(name));
        let denied = self.deny.as_ref().is_some_and(|deny| deny.contains(name));
        allowed && !denied
    }
}

/// 一个作用域（或全局）的完整贡献（方案 §5.6 / 上游 `ToolLayer`）：注册 / 包含 / 限制 / 守卫。
#[derive(Default)]
pub struct ToolLayer {
    /// 本层自己的注册（注册序）。
    tools: Vec<Rc<ToolDefinition>>,
    /// 被包含的注册表（包含序；每次查询读它们的活视图）。
    includes: Vec<Rc<dyn ToolRegistry>>,
    /// 本层的限制（注册序；求交）。
    restrictions: Vec<CompiledRestriction>,
    /// 本层的守卫（注册序）。
    guards: Vec<ToolGuard>,
}

impl fmt::Debug for ToolLayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolLayer")
            .field("tools", &self.tools)
            .field("includes", &self.includes.len())
            .field("restrictions", &self.restrictions)
            .field("guards", &self.guards.len())
            .finish()
    }
}

impl ToolLayer {
    /// 空层。
    fn new() -> Self {
        Self::default()
    }

    /// 本层的注册 + 被包含注册表的活视图，按「同名冲突合并」收集候选。
    fn candidates(
        &self,
        scope: Option<&ScopeKey>,
    ) -> Result<Vec<(String, ToolCandidate)>, CompositionFault> {
        collect_candidates(&self.tools, &self.includes, scope)
    }

    /// 单名候选：本层注册（同名的那一个）再接被包含注册表的 `get(name, scope)`。
    fn candidate(
        &self,
        name: &str,
        scope: Option<&ScopeKey>,
    ) -> Result<Option<ToolCandidate>, CompositionFault> {
        let own = self.tools.iter().find(|tool| tool.name == name).cloned();
        find_candidate(own, &self.includes, name, scope)
    }

    /// 本层能给出的全部名字：自己的注册 + 每个被包含注册表的无作用域条目（上游 `names()`）。
    fn names(&self) -> Result<Vec<String>, CompositionFault> {
        let mut names: Vec<String> = self.tools.iter().map(|tool| tool.name.clone()).collect();
        for source in &self.includes {
            for definition in source.get_all(None)? {
                match names.iter().any(|existing| *existing == definition.name) {
                    true => {}
                    false => names.push(definition.name.clone()),
                }
            }
        }
        Ok(names)
    }

    /// 本层每条限制都放行这个名字（求交；本层自己的注册不走这里 —— 豁免）。
    fn admits(&self, name: &str) -> bool {
        self.restrictions
            .iter()
            .all(|restriction| restriction.admits(name))
    }

    /// 本层四张表是否全空（空的作用域层会被回收）。
    fn is_empty(&self) -> bool {
        self.tools.is_empty()
            && self.includes.is_empty()
            && self.restrictions.is_empty()
            && self.guards.is_empty()
    }

    /// 本层自己的四张表条数（诊断用）。
    fn counts(&self) -> LayerCounts {
        LayerCounts {
            tools: self.tools.len(),
            includes: self.includes.len(),
            restrictions: self.restrictions.len(),
            guards: self.guards.len(),
        }
    }
}

/// 层表的计数（诊断用）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LayerCounts {
    /// 活着的注册数（各层自己的注册，不含包含来的条目）。
    pub tools: usize,
    /// 活着的包含数。
    pub includes: usize,
    /// 活着的限制数。
    pub restrictions: usize,
    /// 活着的守卫数。
    pub guards: usize,
}

/// 一个作用域能看到的两个名字集合（方案 §5.6 / 上游 `ToolNames`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolNames {
    /// 本作用域自己的 + 继承来的贡献能给出的全部名字。
    pub known: HashSet<String>,
    /// 继承来的贡献能给出的名字（`restrict` 的 `allow` 只能点名它们）。
    pub restrictable: HashSet<String>,
}

/// 这一层是不是调用方自己的层（按 scope 键判，**不按引用地址**：层的存储位置变了也不会判错）。
fn is_own_scope(scope: Option<&ScopeKey>, key: &ScopeKey) -> bool {
    scope.is_some_and(|own| own == key)
}

/// 全局层 + 每个作用域一层的贡献表（方案 §5.6 / 上游 `ScopedLayers<ToolLayer>`）。
///
/// 层表用 `Vec` 线性扫（D-P1-05-12）；`chain_layers` 的顺序 = **远祖先在前、本作用域最后**
/// （逐层覆盖即近者遮蔽）。`peek` 只读**本作用域**那一层（链盲：`restrict` / `guard` 只认自己的层）。
#[derive(Default)]
pub struct ToolLayers {
    global: ToolLayer,
    scoped: Vec<(ScopeKey, ToolLayer)>,
}

impl fmt::Debug for ToolLayers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolLayers")
            .field("global", &self.global)
            .field("scoped", &self.scoped.len())
            .finish()
    }
}

impl ToolLayers {
    /// 空层表（全局层空、没有作用域层）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 某作用域的本层（`None` 或没有层 ⇒ `None`）。
    fn peek(&self, scope: Option<&ScopeKey>) -> Option<&ToolLayer> {
        let key = scope?;
        self.scoped
            .iter()
            .find(|(existing, _)| existing == key)
            .map(|(_, layer)| layer)
    }

    /// 某作用域的本层（可变；不创建）。
    fn peek_mut(&mut self, scope: Option<&ScopeKey>) -> Option<&mut ToolLayer> {
        let key = scope?;
        self.scoped
            .iter_mut()
            .find(|(existing, _)| existing == key)
            .map(|(_, layer)| layer)
    }

    /// `ownLayer()`：调用方作用域的现有层（无作用域 ctx 就是全局层）。
    fn own_layer(&self, scope: Option<&ScopeKey>) -> Option<&ToolLayer> {
        match scope {
            None => Some(&self.global),
            Some(_) => self.peek(scope),
        }
    }

    /// 沿父链的现有作用域层**连同各自的键**（**远祖先在前、本作用域最后**；没有层的作用域跳过）。
    fn chain_entries(&self, scope: Option<&ScopeKey>) -> Vec<(&ScopeKey, &ToolLayer)> {
        let chain = scope_chain_of(scope);
        let mut entries = Vec::new();
        for key in chain.iter().rev() {
            if let Some((existing, layer)) = self.scoped.iter().find(|(found, _)| found == key) {
                entries.push((existing, layer));
            }
        }
        entries
    }

    /// 沿父链的现有作用域层（**远祖先在前、本作用域最后**；没有层的作用域跳过）。
    fn chain_layers(&self, scope: Option<&ScopeKey>) -> Vec<&ToolLayer> {
        self.chain_entries(scope)
            .into_iter()
            .map(|(_, layer)| layer)
            .collect()
    }

    /// 取（必要时创建）某作用域的本层：返回 `true` 表示这次新建了层。
    fn ensure_layer(&mut self, scope: Option<&ScopeKey>) -> bool {
        let Some(key) = scope else {
            return false;
        };
        match self.scoped.iter().any(|(existing, _)| existing == key) {
            true => false,
            false => {
                self.scoped.push((key.clone(), ToolLayer::new()));
                true
            }
        }
    }

    /// 某作用域层空了就回收（`Some` 且本层四张表全空）。
    fn prune_layer(&mut self, scope: Option<&ScopeKey>) {
        let Some(key) = scope else {
            return;
        };
        if self.peek(scope).is_some_and(|layer| layer.is_empty()) {
            self.scoped.retain(|(existing, _)| existing != key);
        }
    }

    /// 作用域链上的可见候选（方案 §5.6；上游 `visible`）：
    ///
    /// 1. 继承来的候选：全局层做底，沿链从远到近覆盖（**近者遮蔽**）；
    /// 2. 过链上每一层的 `admits`（限制求交；每层的限制作用于继承来的名字）；
    /// 3. 最后把**本层自己的注册 / 包含**覆盖上去（本层注册豁免自己的限制）。
    pub fn visible(
        &self,
        scope: Option<&ScopeKey>,
    ) -> Result<Vec<(String, ToolCandidate)>, CompositionFault> {
        let entries = self.chain_entries(scope);
        let own = self.peek(scope);
        let mut inherited = self.global.candidates(scope)?;
        for (key, layer) in &entries {
            if is_own_scope(scope, key) {
                continue;
            }
            for (name, candidate) in layer.candidates(scope)? {
                set_candidate(&mut inherited, &name, candidate);
            }
        }
        let mut visible: Vec<(String, ToolCandidate)> = Vec::new();
        for (name, candidate) in inherited {
            if entries.iter().all(|(_, layer)| layer.admits(&name)) {
                visible.push((name, candidate));
            }
        }
        if let Some(own) = own {
            for (name, candidate) in own.candidates(scope)? {
                set_candidate(&mut visible, &name, candidate);
            }
        }
        Ok(visible)
    }

    /// 可见候选摊平成定义列表（`visible` + `list_candidates`；给注册表视图的 `get_all` 用：
    /// 冲突名字的每个定义都列出来，让根在自己的地方判）。
    pub fn visible_list(
        &self,
        scope: Option<&ScopeKey>,
    ) -> Result<Vec<Rc<ToolDefinition>>, CompositionFault> {
        Ok(list_candidates(&self.visible(scope)?))
    }

    /// 单名解析（上游 `registered`）：本层自己的候选先判（近者遮蔽），再过链上限制，然后从最近的
    /// 继承层往远找（不含本层），最后全局层；命中多个不同定义 ⇒ `Err(Ambiguous)`。
    pub fn registered(
        &self,
        name: &str,
        scope: Option<&ScopeKey>,
    ) -> Result<Option<Rc<ToolDefinition>>, CompositionFault> {
        let entries = self.chain_entries(scope);
        let own_candidate = match self.peek(scope) {
            Some(layer) => layer.candidate(name, scope)?,
            None => None,
        };
        if let Some(candidate) = own_candidate {
            return resolve_candidate(name, Some(candidate));
        }
        if !entries.iter().all(|(_, layer)| layer.admits(name)) {
            return Ok(None);
        }
        for (key, layer) in entries.iter().rev() {
            if is_own_scope(scope, key) {
                continue;
            }
            if let Some(candidate) = layer.candidate(name, scope)? {
                return resolve_candidate(name, Some(candidate));
            }
        }
        resolve_candidate(name, self.global.candidate(name, scope)?)
    }

    /// 某作用域的名字集合（方案 §5.6；上游 `names`）：`restrictable` = 继承层（全局 + 父链，不含
    /// 本层）能给出的名字；`known` = `restrictable` ∪ 本层自己的名字。
    pub fn names(&self, scope: Option<&ScopeKey>) -> Result<ToolNames, CompositionFault> {
        let entries = self.chain_entries(scope);
        let own = self.peek(scope);
        let mut restrictable: HashSet<String> = self.global.names()?.into_iter().collect();
        for (key, layer) in &entries {
            if !is_own_scope(scope, key) {
                restrictable.extend(layer.names()?);
            }
        }
        let mut known = restrictable.clone();
        if let Some(own) = own {
            known.extend(own.names()?);
        }
        Ok(ToolNames {
            known,
            restrictable,
        })
    }

    /// 编译并校验一份限制（方案 §6.2 / §6.13 的四类拒绝，按这个顺序判）：
    ///
    /// 1. 调用方 ctx 没有作用域 ⇒ `Unscoped`；
    /// 2. `allow` 与 `deny` 都没给 ⇒ `EmptyFilter`；
    /// 3. `allow` / `deny` 点名了保留名 `run_code` ⇒ `ReservedName`；
    /// 4. `allow` 点名了不在继承名集合（`restrictable`）里的名字 ⇒ `UnknownAllowName`。
    pub fn compile_restriction(
        &self,
        scope: Option<&ScopeKey>,
        filter: &ToolRestriction,
    ) -> Result<CompiledRestriction, CompositionFault> {
        let Some(scope) = scope else {
            return Err(CompositionFault::Unscoped);
        };
        if filter.allow.is_none() && filter.deny.is_none() {
            return Err(CompositionFault::EmptyFilter);
        }
        let reserved = filter
            .allow
            .iter()
            .flatten()
            .chain(filter.deny.iter().flatten())
            .find(|name| name.as_str() == RUN_CODE_NAME)
            .cloned();
        if let Some(name) = reserved {
            return Err(CompositionFault::ReservedName { name });
        }
        let names = self.names(Some(scope))?;
        if let Some(allow) = &filter.allow {
            let unknown = allow
                .iter()
                .find(|name| !names.restrictable.contains(*name))
                .cloned();
            if let Some(name) = unknown {
                return Err(CompositionFault::UnknownAllowName { name });
            }
        }
        Ok(CompiledRestriction {
            allow: filter
                .allow
                .as_ref()
                .map(|list| list.iter().cloned().collect()),
            deny: filter
                .deny
                .as_ref()
                .map(|list| list.iter().cloned().collect()),
        })
    }

    /// 校验一次注册（方案 §6.2 / §6.13）：先判与被包含注册表的同名冲突（不同定义 ⇒ `Ambiguous`；
    /// 同一个定义不算冲突），再判本层重名（⇒ `Duplicate`）。
    pub fn prepare_register(
        &self,
        scope: Option<&ScopeKey>,
        tool: &Rc<ToolDefinition>,
    ) -> Result<(), CompositionFault> {
        let layer = self.own_layer(scope);
        let includes: &[Rc<dyn ToolRegistry>] = layer.map_or(&[], |layer| &layer.includes);
        if let Some(candidate) = find_candidate(None, includes, &tool.name, None)? {
            resolve_candidate(&tool.name, Some(merge_definition(Some(candidate), tool)))?;
        }
        let duplicate = layer.is_some_and(|layer| {
            layer
                .tools
                .iter()
                .any(|existing| existing.name == tool.name)
        });
        if duplicate {
            Err(CompositionFault::Duplicate {
                name: tool.name.clone(),
            })
        } else {
            Ok(())
        }
    }

    /// 校验一次包含（方案 §6.2）：源的无作用域条目里每一个名字都要能与本层已有的注册 / 包含
    /// （外加这次新包含的源）判出一个定义 —— 同名不同定义 ⇒ `Ambiguous`，源自己成环 / 歧义 ⇒
    /// 源的 `Err` 原样上抛。
    pub fn prepare_include(
        &self,
        scope: Option<&ScopeKey>,
        registry: &Rc<dyn ToolRegistry>,
    ) -> Result<(), CompositionFault> {
        let layer = self.own_layer(scope);
        let mut sources: Vec<Rc<dyn ToolRegistry>> =
            layer.map_or(Vec::new(), |layer| layer.includes.clone());
        sources.push(registry.clone());
        let mut names: Vec<String> = Vec::new();
        for definition in registry.get_all(None)? {
            match names.iter().any(|name| *name == definition.name) {
                true => {}
                false => names.push(definition.name.clone()),
            }
        }
        for name in names {
            let own =
                layer.and_then(|layer| layer.tools.iter().find(|tool| tool.name == name).cloned());
            resolve_candidate(&name, find_candidate(own, &sources, &name, None)?)?;
        }
        Ok(())
    }

    /// 层表的计数（全局 + 全部作用域层，只看自己的四张表；不含被包含注册表的条目）。
    pub fn counts(&self) -> LayerCounts {
        let mut counts = self.global.counts();
        for (_, layer) in &self.scoped {
            let layer = layer.counts();
            counts.tools += layer.tools;
            counts.includes += layer.includes;
            counts.restrictions += layer.restrictions;
            counts.guards += layer.guards;
        }
        counts
    }

    /// 全部层里被包含的注册表（诊断用：`registrations` 的「含包含来的」部分要读它们）。
    pub fn include_sources(&self) -> Vec<Rc<dyn ToolRegistry>> {
        let mut sources: Vec<Rc<dyn ToolRegistry>> = self.global.includes.clone();
        for (_, layer) in &self.scoped {
            sources.extend(layer.includes.iter().cloned());
        }
        sources
    }

    /// 某作用域沿链的守卫（全局层在前，然后沿链从远到近；位置与求值归管线 T3）。
    pub fn guards_for(&self, scope: Option<&ScopeKey>) -> Vec<ToolGuard> {
        let mut guards = self.global.guards.clone();
        for layer in self.chain_layers(scope) {
            guards.extend(layer.guards.iter().cloned());
        }
        guards
    }

    /// 本作用域层（或全局层）加一条注册。
    pub fn add_tool(&mut self, scope: Option<&ScopeKey>, tool: Rc<ToolDefinition>) {
        self.ensure_layer(scope);
        match scope {
            None => self.global.tools.push(tool),
            Some(_) => {
                if let Some(layer) = self.peek_mut(scope) {
                    layer.tools.push(tool);
                }
            }
        }
    }

    /// 摘掉本层的一个注册（按名字；空层回收）。返回是否摘到。
    pub fn remove_tool(&mut self, scope: Option<&ScopeKey>, name: &str) -> bool {
        let removed = match scope {
            None => remove_tool_from(&mut self.global, name),
            Some(_) => match self.peek_mut(scope) {
                Some(layer) => remove_tool_from(layer, name),
                None => false,
            },
        };
        self.prune_layer(scope);
        removed
    }

    /// 本作用域层（或全局层）加一条包含。
    pub fn add_include(&mut self, scope: Option<&ScopeKey>, registry: Rc<dyn ToolRegistry>) {
        self.ensure_layer(scope);
        match scope {
            None => self.global.includes.push(registry),
            Some(_) => {
                if let Some(layer) = self.peek_mut(scope) {
                    layer.includes.push(registry);
                }
            }
        }
    }

    /// 摘掉本层的一条包含（按 `Rc` 身份找第一条；空层回收）。返回是否摘到。
    pub fn remove_include(
        &mut self,
        scope: Option<&ScopeKey>,
        registry: &Rc<dyn ToolRegistry>,
    ) -> bool {
        let removed = match scope {
            None => remove_include_from(&mut self.global, registry),
            Some(_) => match self.peek_mut(scope) {
                Some(layer) => remove_include_from(layer, registry),
                None => false,
            },
        };
        self.prune_layer(scope);
        removed
    }

    /// 本作用域层加一条编译过的限制（`Some` 才加 —— 无作用域的 `restrict` 已被拒）。
    pub fn add_restriction(&mut self, scope: Option<&ScopeKey>, restriction: CompiledRestriction) {
        self.ensure_layer(scope);
        match scope {
            None => self.global.restrictions.push(restriction),
            Some(_) => {
                if let Some(layer) = self.peek_mut(scope) {
                    layer.restrictions.push(restriction);
                }
            }
        }
    }

    /// 摘掉本层的一条限制（先找到等值的那一条；空层回收）。返回是否摘到。
    pub fn remove_restriction(
        &mut self,
        scope: Option<&ScopeKey>,
        restriction: &CompiledRestriction,
    ) -> bool {
        let removed = match scope {
            None => remove_restriction_from(&mut self.global, restriction),
            Some(_) => match self.peek_mut(scope) {
                Some(layer) => remove_restriction_from(layer, restriction),
                None => false,
            },
        };
        self.prune_layer(scope);
        removed
    }

    /// 本作用域层加一个守卫。
    pub fn add_guard(&mut self, scope: Option<&ScopeKey>, guard: ToolGuard) {
        self.ensure_layer(scope);
        match scope {
            None => self.global.guards.push(guard),
            Some(_) => {
                if let Some(layer) = self.peek_mut(scope) {
                    layer.guards.push(guard);
                }
            }
        }
    }

    /// 摘掉本层的一个守卫（按 `Rc` 身份；空层回收）。返回是否摘到。
    pub fn remove_guard(&mut self, scope: Option<&ScopeKey>, guard: &ToolGuard) -> bool {
        let removed = match scope {
            None => remove_guard_from(&mut self.global, guard),
            Some(_) => match self.peek_mut(scope) {
                Some(layer) => remove_guard_from(layer, guard),
                None => false,
            },
        };
        self.prune_layer(scope);
        removed
    }
}

fn remove_tool_from(layer: &mut ToolLayer, name: &str) -> bool {
    match layer.tools.iter().position(|tool| tool.name == name) {
        Some(index) => {
            layer.tools.remove(index);
            true
        }
        None => false,
    }
}

fn remove_include_from(layer: &mut ToolLayer, registry: &Rc<dyn ToolRegistry>) -> bool {
    match layer
        .includes
        .iter()
        .position(|existing| Rc::ptr_eq(existing, registry))
    {
        Some(index) => {
            layer.includes.remove(index);
            true
        }
        None => false,
    }
}

fn remove_restriction_from(layer: &mut ToolLayer, restriction: &CompiledRestriction) -> bool {
    match layer
        .restrictions
        .iter()
        .position(|existing| existing == restriction)
    {
        Some(index) => {
            layer.restrictions.remove(index);
            true
        }
        None => false,
    }
}

fn remove_guard_from(layer: &mut ToolLayer, guard: &ToolGuard) -> bool {
    match layer
        .guards
        .iter()
        .position(|existing| Rc::ptr_eq(existing, guard))
    {
        Some(index) => {
            layer.guards.remove(index);
            true
        }
        None => false,
    }
}

/// 一条贡献：本注册表自己的一条注册，或一条包含（**同一个有序表**，所以 `get_all` 的
/// 「包含来的条目接在被包含处」成立）。
#[derive(Clone)]
enum Contribution {
    /// 自己的一条注册（`id` 是这条注册的身份）。
    Tool {
        /// 注册身份（精确摘除用）。
        id: u64,
        /// 注册的定义。
        tool: Rc<ToolDefinition>,
    },
    /// 一条包含（`id` 是这条包含的身份）。
    Source {
        /// 包含身份（精确摘除用）。
        id: u64,
        /// 被包含的注册表（活视图）。
        registry: Rc<dyn ToolRegistry>,
    },
}

impl fmt::Debug for Contribution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Contribution::Tool { id, tool } => f
                .debug_struct("Contribution::Tool")
                .field("id", id)
                .field("name", &tool.name)
                .finish(),
            Contribution::Source { id, .. } => f
                .debug_struct("Contribution::Source")
                .field("id", id)
                .finish(),
        }
    }
}

impl Contribution {
    fn id(&self) -> u64 {
        match self {
            Contribution::Tool { id, .. } | Contribution::Source { id, .. } => *id,
        }
    }
}

/// 条目表的共享状态：[`ToolEntries`] 的 disposer 闭包与表本体共用一份（精确摘除不靠按名猜）。
#[derive(Debug)]
struct EntriesInner {
    owner: String,
    contributions: RefCell<Vec<Contribution>>,
    next_id: Cell<u64>,
    resolving: Cell<bool>,
}

impl EntriesInner {
    fn next_id(&self) -> u64 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        id
    }

    fn remove(&self, id: u64) {
        self.contributions
            .borrow_mut()
            .retain(|contribution| contribution.id() != id);
    }
}

/// 重入闸的 RAII 守卫：离开作用域时把 `resolving` 放回 `false`（出错 / panic 路径都不留脏状态）。
struct ResolveGuard<'a> {
    flag: &'a Cell<bool>,
}

impl Drop for ResolveGuard<'_> {
    fn drop(&mut self) {
        self.flag.set(false);
    }
}

/// 无作用域注册表的条目表（上游 `ToolEntries`；方案 §6.2）：`register` / `include` / `get` /
/// `get_all`，重名 ⇒ `Duplicate`，同名不同定义 ⇒ `Ambiguous`，包含成环 ⇒ `Cycle`。
///
/// 方法都只借 `&self`（[`ToolRegistry`] 的签名），状态在 `RefCell` / `Cell` 里；重入（包含成环）
/// 由一个每实例的 `resolving` 闸拦住 —— 不是锁，只是防重入。`Clone` 共享同一张表（disposer 闭包
/// 持有同一个共享状态）。
#[derive(Clone)]
pub struct ToolEntries {
    inner: Rc<EntriesInner>,
}

impl fmt::Debug for ToolEntries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolEntries")
            .field("owner", &self.inner.owner)
            .field("contributions", &self.inner.contributions.borrow().len())
            .finish()
    }
}

impl ToolEntries {
    /// 造一份空条目表（`owner` 只用于诊断）。
    pub fn new(owner: impl Into<String>) -> Self {
        Self {
            inner: Rc::new(EntriesInner {
                owner: owner.into(),
                contributions: RefCell::new(Vec::new()),
                next_id: Cell::new(1),
                resolving: Cell::new(false),
            }),
        }
    }

    /// 这张条目表的标签（诊断用）。
    pub fn owner(&self) -> &str {
        &self.inner.owner
    }

    fn enter(&self) -> Result<ResolveGuard<'_>, CompositionFault> {
        match self.inner.resolving.get() {
            true => Err(CompositionFault::Cycle),
            false => {
                self.inner.resolving.set(true);
                Ok(ResolveGuard {
                    flag: &self.inner.resolving,
                })
            }
        }
    }

    fn snapshot(&self) -> Vec<Contribution> {
        self.inner.contributions.borrow().clone()
    }

    fn sources(&self) -> Vec<Rc<dyn ToolRegistry>> {
        self.inner
            .contributions
            .borrow()
            .iter()
            .filter_map(|contribution| match contribution {
                Contribution::Source { registry, .. } => Some(registry.clone()),
                Contribution::Tool { .. } => None,
            })
            .collect()
    }

    fn own_tool(&self, name: &str) -> Option<Rc<ToolDefinition>> {
        let contributions = self.inner.contributions.borrow();
        for contribution in contributions.iter() {
            if let Contribution::Tool { tool, .. } = contribution {
                if tool.name == name {
                    return Some(tool.clone());
                }
            }
        }
        None
    }

    fn candidates(
        &self,
        scope: Option<&ScopeKey>,
    ) -> Result<Vec<(String, ToolCandidate)>, CompositionFault> {
        let _guard = self.enter()?;
        let mut candidates: Vec<(String, ToolCandidate)> = Vec::new();
        for contribution in self.snapshot() {
            match contribution {
                Contribution::Tool { tool, .. } => {
                    let name = tool.name.clone();
                    put_candidate(&mut candidates, &name, ToolCandidate::One(tool));
                }
                Contribution::Source { registry, .. } => {
                    for definition in registry.get_all(scope)? {
                        let name = definition.name.clone();
                        put_candidate(&mut candidates, &name, ToolCandidate::One(definition));
                    }
                }
            }
        }
        Ok(candidates)
    }

    /// 注册一个定义（方案 §6.2）：同处重名 ⇒ `Duplicate`；被包含的注册表已经给了不同定义 ⇒
    /// `Ambiguous`。成功回一个只摘这一条的幂等 disposer。
    pub fn register(&self, tool: Rc<ToolDefinition>) -> Result<Disposer, CompositionFault> {
        if self.own_tool(&tool.name).is_some() {
            return Err(CompositionFault::Duplicate {
                name: tool.name.clone(),
            });
        }
        let id = self.inner.next_id();
        self.inner
            .contributions
            .borrow_mut()
            .push(Contribution::Tool {
                id,
                tool: tool.clone(),
            });
        let validation = (|| -> Result<(), CompositionFault> {
            let _guard = self.enter()?;
            let sources = self.sources();
            let candidate = find_candidate(Some(tool.clone()), &sources, &tool.name, None)?;
            resolve_candidate(&tool.name, candidate)?;
            Ok(())
        })();
        match validation {
            Ok(()) => {
                let inner = self.inner.clone();
                Ok(Disposer::from_fn(move || inner.remove(id)))
            }
            Err(fault) => {
                self.inner.remove(id);
                Err(fault)
            }
        }
    }

    /// 包含另一个注册表（方案 §6.2）：读它的活视图；它的每个名字都要能与本表判出一个定义
    /// （冲突 ⇒ `Ambiguous`，它自己成环 ⇒ `Cycle`）。成功回一个只摘这一条的幂等 disposer。
    pub fn include(&self, registry: Rc<dyn ToolRegistry>) -> Result<Disposer, CompositionFault> {
        let id = self.inner.next_id();
        self.inner
            .contributions
            .borrow_mut()
            .push(Contribution::Source {
                id,
                registry: registry.clone(),
            });
        let validation = (|| -> Result<(), CompositionFault> {
            let _guard = self.enter()?;
            let mut names: Vec<String> = Vec::new();
            for definition in registry.get_all(None)? {
                match names.iter().any(|name| *name == definition.name) {
                    true => {}
                    false => names.push(definition.name.clone()),
                }
            }
            let own = self.snapshot();
            let sources: Vec<Rc<dyn ToolRegistry>> = own
                .iter()
                .filter_map(|contribution| match contribution {
                    Contribution::Source { registry, .. } => Some(registry.clone()),
                    Contribution::Tool { .. } => None,
                })
                .collect();
            for name in names {
                let own_tool = own.iter().find_map(|contribution| match contribution {
                    Contribution::Tool { tool, .. } if tool.name == name => Some(tool.clone()),
                    _ => None,
                });
                resolve_candidate(&name, find_candidate(own_tool, &sources, &name, None)?)?;
            }
            Ok(())
        })();
        match validation {
            Ok(()) => {
                let inner = self.inner.clone();
                Ok(Disposer::from_fn(move || inner.remove(id)))
            }
            Err(fault) => {
                self.inner.remove(id);
                Err(fault)
            }
        }
    }

    /// 单名解析：本表自己的注册 + 每个被包含注册表的 `get(name, scope)`；
    /// 不可见 ⇒ `Ok(None)`，冲突 / 环 ⇒ `Err`。
    pub fn get(
        &self,
        name: &str,
        scope: Option<&ScopeKey>,
    ) -> Result<Option<Rc<ToolDefinition>>, CompositionFault> {
        let _guard = self.enter()?;
        let own = self.own_tool(name);
        let sources = self.sources();
        resolve_candidate(name, find_candidate(own, &sources, name, scope)?)
    }

    /// 列出全部条目（失败 / 冲突的名字每个定义都列出；顺序 = 注册序，包含来的条目接在被包含处）。
    pub fn get_all(
        &self,
        scope: Option<&ScopeKey>,
    ) -> Result<Vec<Rc<ToolDefinition>>, CompositionFault> {
        Ok(list_candidates(&self.candidates(scope)?))
    }
}
