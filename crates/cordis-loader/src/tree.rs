//! entry 树与组（设计 §6.3 / §8.1 / §8.4、API-15；账本 L2、L5、P11、U1；行为断言
//! S-LD-01–04、S-LD-07）。
//!
//! 形状对齐 dsh 的 `tree.ts` / `group.ts`：
//!
//! - [`EntryTree`]：一个 `Context` + 根组 + 树内 `store`（局部 id → [`Entry`] 的登记表）与
//!   分隔符 `':'`（[`EntryTree::SEP`]）。`resolve(id)` 按 `':'` 切分、沿 `entry.subtree` 走嵌套
//!   子树；`entries()` 递归枚举含子树的全部 entry；`commit(EntryChange)` 是**树侧变更的同步
//!   上报口**（根树是空实现，子类 / Include 经 [`EntryCommit`] 注入；文件驱动的组内对账不产
//!   报告，L2 边界）。
//! - [`EntryGroup`]：一个 `Context` + 树 + `data: Vec<EntryOptions>`（组员的选项表）；
//!   `create / remove / unlink / update / stop`。`create` 的校验失败走 `_reject`（先反注册
//!   已建的 entry 再 dispose 再抛；`loader/partial-dispose` 事件的接线归 L11 的实现）。
//! - 跨树移动（U1）：`members` 收集同组同树成员 → 查目标树 `store` 占用（占用直接抛错，
//!   两棵树都不变）→ 源树 `unlink` → 目标树 `splice` → 成员的 `store` 登记与
//!   `subgroup.tree` 一起转移。跨树移动报两次（源树 remove + 目标树 create），同树移动报一次
//!   （带 `from`）。
//! - `disabled` 语义：不在这里判（[`Entry::disabled`] 沿父链）；父链 disabled 让子项不启动。
//! - `inject` 合并：树在构造时注册 `internal/plugin` 的 Pending 接缝——entry 根 fiber 的父
//!   上下文正是 entry 自己的 ctx 时，把 `entry.options.inject` 的服务名追加进 fiber 依赖表
//!   （对象里的 `{ await: true }` 等待语义归后续 Loader 的实现，这里只合并名字；S-LD-08）。
//! - 匿名 id：`ensure_id` 分配 8 位十六进制、树内唯一；[`AnonymousIds`] 是「形状相同 + 同父
//!   时复用旧 id」的分配器（S-LD-02；Include 的 `_assignIds` 数据层，Include 的实现直接调用）。
//!
//! ## 边界
//!
//! - **校验先于任何树变更**：可选 [`EntryTree::create`] 先 `resolve_group`、再
//!   `validate_options(deep = true)`，有 issue 立即返回 [`EntryValidationError`]，`store` 与组
//!   `data` 都不动；[`EntryTree::update`] 先把合并结果校验通过再解析目标组、再查跨树占用，
//!   之后才开始 `unlink` / `splice` / 登记转移。
//! - **树操作是 async 的**：涉及 fiber 生命周期的部分（`update` 的停用、`remove` 的 dispose）
//!   等 fiber 收敛（`Fiber::dispose`）；没有执行器时由等待点驱动（core 的无执行器口径），测试用
//!   本地 `block_on` 轮询即可。
//! - **重装入口**（API-26；D-M3-07 / D-M3-17）：[`EntryTree::reload_entry`]（按 `name` 重新解析）
//!   与 [`EntryTree::reload_entry_with`]（装显式指定的工厂，回滚用），一次只动一条 entry、用当前
//!   选项绕开「没变就返回」重挂一次，结果记在 [`ReloadOutcome`] 里；[`Entry::current_factory`] 是
//!   「当前实例用的那个工厂」的取数口。
//! - **更新判定在 [`Entry::update`]**（§8.2 第 1–7 步）：树只把选项合并、移动与上报送到
//!   entry，更新本身（没变就返回、disabled 停机、volatile-only 提交、`loader/patch-context`
//!   重挂、group 子项重排）由 entry 做（[`crate::entry`]）。树的 [`EntryTree::update`] 与
//!   组的 [`EntryGroup::create`] 传 `force = true`：移动 / 建条目即使选项没变也跑重挂钩子
//!   （换父指针 + 换覆盖表）。
//! - **group 载体与子树**（L5、S-LD-07）：树构造时默认把 [`group_factory`] 登记在
//!   `BuiltinKind::Group` 上（`cordis:group` 直接可用；[`EntryTree::register_builtin`] 可换）；
//!   `EntryGroup` 的 `data` 与组 entry 的 `options.config` 保持镜像（dsh 里它们是同一个数组对象）。
//! - **错误码**（设计 §7.3）：[`TreeError::code`] 与 `From<TreeError> for CordisError` 把树操作
//!   错误接到 `loader.entry_invalid` / 插件自己的码上。
//! - **`internal/plugin` 的两个视图**（§8.1 第 7 步 / §8.9）：Pending 视图把 entry 的 `inject` 合并进
//!   entry 根 fiber 的依赖表（S-LD-08）；Disposed 视图是 **8 分支自 dispose 判定**（`self_dispose`，
//!   顺序即行为）与 `unload` 日志。两个视图都由树自己注册（不依赖 Loader 插件本体）；
//! - **不在本模块**：`cordis:include` 的载体插件本体（归 Include 的实现）。

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use cordis_core::internal::{self, PluginEvent, PluginPhase};
use cordis_core::{Context, CordisError, ErrorCode, Fiber, FiberState, Hook};

use crate::entry::{
    direct_entry_of, entry_of, show_log, validate_options, Entry, EntryOptions,
    EntryValidationError, InjectSpec, BASE_URL_KEY,
};
use crate::events;
use crate::group::{group_children, group_factory};
use crate::isolation::Realms;
use crate::observer::EntryPhase;
use crate::resolve::{
    resolve_name, BuiltinKind, Builtins, PluginFactory, PluginResolver, ResolveError,
    ResolvedModule,
};
use crate::util::{collect_explicit_ids, next_random};
use crate::value::ConfigValue;
use crate::yaml::SourceLocation;

/// 一次树侧变更（设计 §6.3、U1）：在 `entry.options` / `group.data` 已经改完之后同步交给
/// `commit` 的报告。
///
/// - `options` 缺席：entry 从 `group` 移除；
/// - `legacy` 缺席：entry 在 `group` 新建；
/// - 两者都在：entry 更新后住在 `group`；`from` 是同树内移动时离开的组。**跨树移动报两次**：
///   源树一条移除（没有 `options`）+ 目标树一条创建（没有 `legacy`）。
///
/// `id` 是**接收树内**的局部 id（`Entry.id` 才会拼父树路径）。只有 `EntryTree` 的变更方法与
/// 显式 fiber 保存会报告；文件驱动的 `EntryGroup` 对账不产报告（L2 边界）。
#[derive(Clone, Debug, PartialEq)]
pub struct EntryChange {
    /// 树内局部 id（`options.id` 的取值）。
    pub id: String,
    /// 变更后 entry 所在的组。
    pub group: EntryGroup,
    /// 同树内移动时离开的组；没移动 / 跨树移动时没有。
    pub from: Option<EntryGroup>,
    /// 变更后的选项；移除时没有。
    pub options: Option<EntryOptions>,
    /// 变更前的选项；创建时没有。
    pub legacy: Option<EntryOptions>,
}

/// 树侧变更的上报接收方（设计 `EntryTree.commit` 的「由子类实现」）：根树给空实现（[`EntryTree::new`]），
/// Include / 测试给 [`EntryTree::with_commit`]。
pub trait EntryCommit {
    /// 收一条已经应用到树上的变更（同步；不返回错误）。
    fn commit(&self, change: &EntryChange);
}

impl<F> EntryCommit for F
where
    F: Fn(&EntryChange) + 'static,
{
    fn commit(&self, change: &EntryChange) {
        self(change);
    }
}

struct NoopCommit;

impl EntryCommit for NoopCommit {
    fn commit(&self, _change: &EntryChange) {}
}

/// `EntryTree::update` 的目标组（对齐 dsh 的 `parent?` 三态）：
/// 不移动（传 `None`）/ 移到本树根组（[`TargetGroup::Root`]）/ 移到某个 group 条目
/// （[`TargetGroup::Entry`]，按树的 `resolve_group` 解析，可跨子树）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetGroup<'a> {
    /// 本树根组（dsh 的 `parent = null`）。
    Root,
    /// 某个 group 条目的 id（dsh 的 `parent = '<id>'`；按本树解析，可穿过子树边界）。
    Entry(&'a str),
}

/// 建一棵 entry 树需要的注入物：解析器（API-22）、内置名表、base（配置文件路径）。
#[derive(Clone)]
pub struct TreeDeps {
    /// 宿主注入的模块解析器。
    pub resolver: Rc<dyn PluginResolver>,
    /// `cordis:` 内置名表（默认 [`Builtins::preinstalled`]）。
    pub builtins: Builtins,
    /// base 路径（相对路径解析与项目 scope 的锚点；配置文件路径的文件系统形态）。
    pub base: PathBuf,
}

impl TreeDeps {
    /// 用解析器 + base 造注入物（内置名表取 [`Builtins::preinstalled`]）。
    pub fn new(resolver: Rc<dyn PluginResolver>, base: impl Into<PathBuf>) -> Self {
        Self {
            resolver,
            builtins: Builtins::preinstalled(),
            base: base.into(),
        }
    }

    /// 换内置名表。
    #[must_use]
    pub fn with_builtins(mut self, builtins: Builtins) -> Self {
        self.builtins = builtins;
        self
    }
}

impl fmt::Debug for TreeDeps {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TreeDeps")
            .field("resolver", &"<plugin resolver>")
            .field("builtins", &self.builtins)
            .field("base", &self.base)
            .finish()
    }
}

/// 一条 entry 的源位置查询（Include 的 `getLocation` 接缝）：树内局部 id → 源位置。
///
/// 没有装这个接缝的树（内存树、根树）快照里的 `source` 一律是 `None`。
pub type EntrySourceLocate = Rc<dyn Fn(&str) -> Option<SourceLocation>>;

/// 树的核心状态（`Rc` 共享；组与 entry 经弱引用回指）。
pub(crate) struct TreeInner {
    ctx: Context,
    root: Rc<GroupInner>,
    store: RefCell<BTreeMap<String, Rc<Entry>>>,
    resolver: Rc<dyn PluginResolver>,
    builtins: Builtins,
    base: PathBuf,
    carriers: RefCell<HashMap<BuiltinKind, Rc<dyn PluginFactory>>>,
    realms: Rc<Realms>,
    commit: Rc<dyn EntryCommit>,
    /// 带持久化的树（`with_commit`）：`commit` 前发 `loader/config-update`（根树 `new` 不发）。
    observes_commit: bool,
    /// entry 源位置查询（`set_entry_source` 装；默认没有）。
    entry_source: RefCell<Option<EntrySourceLocate>>,
    /// 树级的 apply / reload / unload 日志开关（dsh 的 `EntryTree.enableLogs`；默认关，Include
    /// 按配置打开）。`show_log` 只在它为真且 entry 不是 group 时打日志（§8.9）。
    enable_logs: Cell<bool>,
    seed: Cell<u64>,
}

/// 组的核心状态（组句柄是 `Rc`；树弱引用避免 `tree → store → entry → group → tree` 的强环）。
pub(crate) struct GroupInner {
    ctx: Context,
    tree: RefCell<Weak<TreeInner>>,
    data: RefCell<Vec<EntryOptions>>,
}

/// 一棵 entry 树（`Clone` 句柄，内部 `Rc`）。
///
/// 根树（`EntryTree::new`）的 `commit` 是空实现（内存树不落盘，对齐 L11 边界）；需要持久化 /
/// 观察变更的调用方用 [`EntryTree::with_commit`]（Include / 测试）。
#[derive(Clone)]
pub struct EntryTree {
    inner: Rc<TreeInner>,
}

impl EntryTree {
    /// 树 id 的分隔符（`':'`；显式 id 可含它，但 `resolve` 仍按它切分，含 `':'` 的 id
    /// 不能按嵌套路径寻址，P11）。
    pub const SEP: char = ':';

    /// 造一棵根树（`commit` 空实现）。`ctx` 的父链上有 entry 注解时（子树 / Include 的 ctx），
    /// 本树会回填那个 entry 的 `subtree`，根组会回填它的 `subgroup`（对齐 dsh 的构造副作用）。
    ///
    /// # Errors
    ///
    /// `internal/plugin` 的 inject 接缝注册失败时返回 core 错误（ctx 所属 fiber 已 dispose /
    /// 正在卸载）。
    pub fn new(ctx: Context, deps: TreeDeps) -> Result<Self, CordisError> {
        Self::build(ctx, deps, Rc::new(NoopCommit), false)
    }

    /// 造一棵带变更上报接收方的树（`EntryTree.commit` 的「子类实现」在 Rust 侧就是注入
    /// [`EntryCommit`]）。
    ///
    /// 带接收方的树（Include 的形状）与根树（[EntryTree::new]）的区别之一：树侧变更进入接收方
    /// **之前**会发一次 `loader/config-update`（[crate::events::config_update]）；根树不发（内存树
    /// 没有 journal，对齐 dsh 的 `Loader.commit` 空实现）。
    ///
    /// # Errors
    ///
    /// 同 [`EntryTree::new`]。
    pub fn with_commit(
        ctx: Context,
        deps: TreeDeps,
        commit: Rc<dyn EntryCommit>,
    ) -> Result<Self, CordisError> {
        Self::build(ctx, deps, commit, true)
    }

    fn build(
        ctx: Context,
        deps: TreeDeps,
        commit: Rc<dyn EntryCommit>,
        observes_commit: bool,
    ) -> Result<Self, CordisError> {
        let ctx = ctx
            .extend()
            .annotate(BASE_URL_KEY, Rc::new(deps.base.clone()));
        register_entry_plugin_hook(&ctx)?;
        // 子树（Include 的 ctx 挂在某个 entry 下）继承父树的共享 realm 登记表：同一张表里的 entry
        // 用同一个 label 拿到同一枚 `Label`；独立构造的树各自一张（不做模块级全局状态）。
        let realms = entry_of(&ctx)
            .and_then(|owner| owner.parent().tree())
            .map_or_else(Realms::new, |tree| tree.inner.realms.clone());
        let root_ctx = ctx.clone();
        let inner = Rc::new_cyclic(move |weak| {
            let root = Rc::new(GroupInner {
                ctx: root_ctx.clone(),
                tree: RefCell::new(weak.clone()),
                data: RefCell::new(Vec::new()),
            });
            if let Some(owner) = entry_of(&root_ctx) {
                owner.install_subgroup(EntryGroup {
                    inner: root.clone(),
                });
            }
            TreeInner {
                ctx: root_ctx,
                root,
                store: RefCell::new(BTreeMap::new()),
                resolver: deps.resolver,
                builtins: deps.builtins,
                base: deps.base,
                // 树默认只带 `cordis:group` 载体；`cordis:include` 的载体由 Loader 与 include 子树各自
                // 登记（它要 `loader` 服务与注入的 `FileStore`）；`register_builtin` 可换。
                carriers: RefCell::new(HashMap::from([(BuiltinKind::Group, group_factory())])),
                realms,
                commit,
                observes_commit,
                entry_source: RefCell::new(None),
                enable_logs: Cell::new(false),
                seed: Cell::new(0),
            }
        });
        let tree = EntryTree { inner };
        let mut seed = (Rc::as_ptr(&tree.inner) as usize as u64) ^ 0x9E37_79B9_7F4A_7C15;
        if seed == 0 {
            seed = 0x9E37_79B9_7F4A_7C15;
        }
        tree.inner.seed.set(seed);
        if let Some(owner) = entry_of(&tree.inner.ctx) {
            owner.install_subtree(tree.clone());
        }
        Ok(tree)
    }

    /// 树的上下文（已扩展 + 带 [`BASE_URL_KEY`] 注解）。
    pub fn ctx(&self) -> Context {
        self.inner.ctx.clone()
    }

    /// base 路径（相对路径解析与 scope 的锚点）。
    pub fn base(&self) -> &Path {
        &self.inner.base
    }

    /// 给子树（`cordis:include` 的文件树）造一份注入物：沿用本树的解析器与内置名表，base 换成
    /// 子树自己的（include 文件路径，设计 §8.4「`base_url` 改成 include 文件自身」）。
    ///
    /// 载体工厂（`carriers`）**不**跟着复制：`cordis:group` 是每棵树的默认载体，
    /// `cordis:include` 由 Loader / include 子树各自登记（它需要 `loader` 服务与注入的 `FileStore`）。
    pub fn deps_with_base(&self, base: impl Into<PathBuf>) -> TreeDeps {
        TreeDeps {
            resolver: self.inner.resolver.clone(),
            builtins: self.inner.builtins.clone(),
            base: base.into(),
        }
    }

    /// 本树的共享 realm 登记表（`GlobalRealm` 的引用与回收；子树与父树是同一张）。
    ///
    /// 诊断 / 断言用（[`Realms::shared_label`] / [`Realms::shared_count`]）；换表本身由 entry 做。
    pub fn realms(&self) -> Rc<Realms> {
        self.inner.realms.clone()
    }

    /// 本树的内置名表（`cordis:` 内置名是数据契约；[`crate::loader::Loader::builtins`] 读它）。
    pub fn builtins(&self) -> &Builtins {
        &self.inner.builtins
    }

    /// 给树装一条 entry 源位置查询（Include 的 `getLocation` 接缝；`None` 卸掉）。
    ///
    /// 装上之后 [`crate::observer::EntrySnapshot::source`]（`Entry::source()`）按 entry 的局部 id
    /// 问它；没装就是 `None`（内存树 / 根树的默认）。
    pub fn set_entry_source(&self, locate: Option<EntrySourceLocate>) {
        *self.inner.entry_source.borrow_mut() = locate;
    }

    /// 按局部 id 查源位置（`set_entry_source` 装的那个；没装 / 查不到就是 `None`）。
    pub fn entry_source(&self, id: &str) -> Option<SourceLocation> {
        let locate = self.inner.entry_source.borrow().clone();
        locate.and_then(|locate| locate(id))
    }

    /// 树级的 apply / reload / unload 日志开关（对齐 dsh 的 `EntryTree.enableLogs`；默认关）。
    ///
    /// 只有它（以及子树继承的那份）为真时 [`crate::entry::show_log`] 才打日志；Include 的实现按自己的
    /// `enable_logs` 配置打开（§9.3 / §8.9）。
    pub fn enable_logs(&self) -> bool {
        self.inner.enable_logs.get()
    }

    /// 设置树级日志开关（见 [`EntryTree::enable_logs`]）。
    pub fn set_enable_logs(&self, enabled: bool) {
        self.inner.enable_logs.set(enabled);
    }

    /// 根组句柄。
    pub fn root(&self) -> EntryGroup {
        EntryGroup {
            inner: self.inner.root.clone(),
        }
    }

    /// 本树所挂的 entry（`ctx` 父链上最近的 entry 注解；根树没有）。
    pub(crate) fn owner_entry(&self) -> Option<Rc<Entry>> {
        entry_of(&self.inner.ctx)
    }

    /// 递归枚举本树与全部嵌套子树（`entry.subtree`）的 entry；按各自 `store` 的局部 id 字典序。
    pub fn entries(&self) -> Vec<Rc<Entry>> {
        let mut entries = Vec::new();
        self.collect_entries(&mut entries);
        entries
    }

    /// 递归找第一个满足 `predicate` 的 entry（含嵌套子树；**命中即返回**，不为整棵树分配列表）。
    ///
    /// 给 [`crate::loader::Loader`] 的 await 拦截快路径用：`loader_check` 在**每次依赖 epoch
    /// 重算**里都要问「树里还有没有在飞任务」，只要一个是 / 否，不需要 `Vec<TaskHandle>`。
    ///
    /// ## `predicate` 只许做读（踩上去的后果很难看出来）
    ///
    /// 调 `predicate` 时 **`store` 的 `RefCell` 正被借用着**（`store.borrow()` 没放），所以在里面
    /// 改树（`create` / `update` / `remove` 会走到 `store_insert` / `store_remove`，同理别碰别的
    /// 可变借用）会 `BorrowMutError` panic。**而这条路径上的 panic 不会被看见**：`any_entry` 只从
    /// `loader_check`（`loader` 服务的可用性谓词）里被调，那条谓词在 `cordis-core` 的
    /// `service.rs` 里被 `check_ok` 的 `catch_unwind` 包着 —— panic 收口成「服务不可用」（只在
    /// `cordis.services` 记一条 `plugin.panicked` warn，没有 loader 侧的提示），依赖方停在
    /// `Pending`、每次 epoch 重算都再撞一次同样的 panic，永远起不来。
    /// 需要改树的调用方走 [`EntryTree::entries`] 先取列表（本方法只给「有没有」的纯判断用）。
    pub(crate) fn any_entry(&self, mut predicate: impl FnMut(&Rc<Entry>) -> bool) -> bool {
        self.any_entry_in(&mut predicate)
    }

    fn any_entry_in(&self, predicate: &mut dyn FnMut(&Rc<Entry>) -> bool) -> bool {
        for entry in self.inner.store.borrow().values() {
            if predicate(entry) {
                return true;
            }
            if let Some(subtree) = entry.subtree() {
                if subtree.any_entry_in(predicate) {
                    return true;
                }
            }
        }
        false
    }

    fn collect_entries(&self, entries: &mut Vec<Rc<Entry>>) {
        let values: Vec<Rc<Entry>> = self.inner.store.borrow().values().cloned().collect();
        for entry in values {
            let subtree = entry.subtree();
            entries.push(entry);
            if let Some(subtree) = subtree {
                subtree.collect_entries(entries);
            }
        }
    }

    /// 按 id 解析 entry：按 [`EntryTree::SEP`] 切分，前缀段沿 `entry.subtree` 进入嵌套子树，
    /// 最后一段是本树 `store` 的键。
    ///
    /// 含 `':'` 的显式 id 在 `store` 里能命中，但按嵌套路径解析不到（P11）：
    /// `resolve("a:b")` 会把 `a` 当父树路径去找 `store["a"].subtree`，找不到即报错。
    ///
    /// # Errors
    ///
    /// 任一段的 entry / 子树不存在 → [`TreeError::NotFound`]（`cannot resolve entry <id>`）。
    pub fn resolve(&self, id: &str) -> Result<Rc<Entry>, TreeError> {
        let not_found = || TreeError::NotFound { id: id.to_owned() };
        let mut parts: Vec<&str> = id.split(Self::SEP).collect();
        let final_part = parts.pop().ok_or_else(not_found)?;
        let mut tree = self.clone();
        for part in parts {
            let entry = tree.store_get(part).ok_or_else(not_found)?;
            let subtree = entry.subtree().ok_or_else(not_found)?;
            tree = subtree;
        }
        tree.store_get(final_part).ok_or_else(not_found)
    }

    /// 解析一个组（对齐 dsh 的 `resolveGroup`）：`None` 是本树根组；`Some(id)` 是
    /// `resolve(id)` 命中 entry 的 `subgroup`（跨子树可解析）。
    ///
    /// # Errors
    ///
    /// entry 不存在 → [`TreeError::NotFound`]；命中的 entry 不是 group →
    /// [`TreeError::NotAGroup`]（`entry <id> is not a group`）。
    pub fn resolve_group(&self, id: Option<&str>) -> Result<EntryGroup, TreeError> {
        let Some(id) = id else {
            return Ok(self.root());
        };
        let entry = self.resolve(id)?;
        entry
            .subgroup()
            .ok_or_else(|| TreeError::NotAGroup { id: id.to_owned() })
    }

    /// 给缺 id 的选项分配一个 8 位十六进制、树内唯一的局部 id（写进 `options.id` 并返回）。
    ///
    /// 显式 id（非空字符串）原样返回；空串按缺省处理（对齐 dsh 的 `if (!options.id)`）。
    /// 只查 `store`（树内唯一；调用时尚未登记的选项由调用方保证不冲突）。
    pub fn ensure_id(&self, options: &mut EntryOptions) -> String {
        if let Some(id) = options.id() {
            if !id.is_empty() {
                return id.to_owned();
            }
        }
        let mut seed = self.inner.seed.get();
        loop {
            let candidate = format!("{:08x}", next_random(&mut seed));
            if !self.inner.store.borrow().contains_key(&candidate) {
                self.inner.seed.set(seed);
                options.set_id(&candidate);
                return candidate;
            }
        }
    }

    /// 按 L10 的优先级把一个 `name` 解析成插件工厂：`cordis:` 内置名（查内置表再查已登记的
    /// 载体工厂）→ 相对路径按 base 解析 → 宿主解析器；入口是 [`resolve_name`]。
    ///
    /// # Errors
    ///
    /// 见 [`resolve_name`]；内置名命中但本树没登记载体工厂时回 [`ResolveError::Other`]
    /// （内置名本身是认识的，缺的是载体接线）。
    pub fn import(&self, name: &str) -> Result<Rc<dyn PluginFactory>, ResolveError> {
        match resolve_name(
            name,
            &self.inner.base,
            &self.inner.builtins,
            &*self.inner.resolver,
        )? {
            ResolvedModule::Plugin(factory) => Ok(factory),
            ResolvedModule::Builtin(kind) => self
                .inner
                .carriers
                .borrow()
                .get(&kind)
                .cloned()
                .ok_or_else(|| {
                    ResolveError::Other(format!(
                        "no plugin carrier is registered for builtin {name}"
                    ))
                }),
        }
    }

    /// 给某个 `cordis:` 内置名登记载体工厂（Group / Include 插件壳的接线点；返回被替换的旧工厂）。
    pub fn register_builtin(
        &self,
        kind: BuiltinKind,
        factory: Rc<dyn PluginFactory>,
    ) -> Option<Rc<dyn PluginFactory>> {
        self.inner.carriers.borrow_mut().insert(kind, factory)
    }

    /// 上报一次树侧变更（`EntryTree.commit` 的入口；根树空实现、子类经 [`EntryTree::with_commit`]）。
    ///
    /// 带接收方的树（`with_commit`）在进入接收方（Include 的 journal）**之前**发一次
    /// `loader/config-update`（设计 §7.2：树侧变更进入 journal 前）；根树不发。
    pub fn commit(&self, change: EntryChange) {
        if self.inner.observes_commit {
            events::emit_config_update(&self.inner.ctx);
        }
        self.inner.commit.commit(&change);
    }

    /// 在根组或某个嵌套组里创建一条 entry（设计 §8.1 的 create 步骤 1–7 中已落地的部分）。
    ///
    /// 顺序即行为：`resolve_group(parent)` → `validate_options(deep = true)`（有 issue 即
    /// [`TreeError::InvalidOptions`]，**树不动**）→ `ensure_id` → **自引用 id 检查**（行 id 指向
    /// 本组所属的 entry 或它的任一层祖先 → [`TreeError::AlreadyExists`]，**树不动**）→ 组 `data`
    /// 按 `position` 插入（`None` = 末尾）→ `commit(create)` → [`EntryGroup::create`]（建 / 复用
    /// 节点、启动 fiber）。
    ///
    /// 返回 entry 的**完整 id**（子树里的 entry 带父树路径前缀；`commit` 里的 id 是局部 id）。
    ///
    /// # Errors
    ///
    /// 目标组解析失败（[`TreeError::NotFound`] / [`TreeError::NotAGroup`]）、选项校验失败
    /// （[`TreeError::InvalidOptions`]）、自引用 id（[`TreeError::AlreadyExists`]）、插件启动失败
    /// （[`TreeError::Plugin`]）或树已释放（[`TreeError::Detached`]）。
    pub async fn create(
        &self,
        mut options: EntryOptions,
        parent: Option<&str>,
        position: Option<usize>,
    ) -> Result<String, TreeError> {
        let group = self.resolve_group(parent)?;
        let issues = validate_options(&options, true);
        if !issues.is_empty() {
            return Err(TreeError::InvalidOptions(EntryValidationError::new(issues)));
        }
        let tree = group.tree().ok_or(TreeError::Detached)?;
        let id = tree.ensure_id(&mut options);
        // 自引用 id（行 id 指向本组所属的 entry 或它的祖先）在动树之前就拒绝：收进来会让 parent
        // 链成环，`sync_owner_config` 的逐层回写 / `Entry::disabled` 的父链判定 / `members()` 的
        // 递归收集都会转不出来。
        if let Some(existing) = tree.store_get(&id) {
            if group.is_own_ancestor(&existing) {
                return Err(TreeError::AlreadyExists { id });
            }
        }
        group.insert_data_at(position, options.clone());
        tree.commit(EntryChange {
            id,
            group: group.clone(),
            from: None,
            options: Some(options.clone()),
            legacy: None,
        });
        group.create(options).await
    }

    /// 更新一条 entry，并可选地把它移动到另一个组（同树或跨树）。
    ///
    /// `options` 是局部选项（`null` 删键；`id` / `name` 不参与，对齐 dsh 的
    /// `Omit<EntryOptions, 'id' | 'name'>`）。顺序即行为：
    ///
    /// 1. 与旧选项合并后 `validate_options(deep = true)` —— 失败 [`TreeError::InvalidOptions`]，
    ///    **树不动**；
    /// 2. 给 `target` 时按本树 `resolve_group` 解析目标组（`None` = 不移动）；
    /// 3. 跨树时先 `members(entry)` 收集同组同树成员，再查目标树 `store` 是否已占这些 id ——
    ///    占用直接 [`TreeError::AlreadyExists`]，**两棵树都不变**；
    /// 4. 源组 `unlink` → 目标组 `data` 按 `position` 插入 → 重设 `entry.parent` →
    ///    成员的 `store` 登记与 `subgroup.tree` 一起转移；
    /// 5. [`Entry::update`]（合并选项、disabled 停机 / 启动 fiber）；
    /// 6. 上报：跨树两条（源树 remove + 目标树 create），同树一条（带 `from`）。**`entry.update`
    ///    失败（`Err(Plugin)`）也照样上报**：树已经改了（对齐 dsh 的「先改树再报」），只是 fiber
    ///    没起来，错误原样回给调用方。
    ///
    /// # Errors
    ///
    /// 见上；另有 `NotFound`（要更新的 entry / 目标组不存在）、`NotAGroup`、`Detached`。
    pub async fn update(
        &self,
        id: &str,
        mut options: EntryOptions,
        target: Option<TargetGroup<'_>>,
        position: Option<usize>,
    ) -> Result<(), TreeError> {
        let entry = self.resolve(id)?;
        let source = entry.parent();
        let source_tree = source.tree().ok_or(TreeError::Detached)?;
        let legacy = entry.options();
        let local_id = legacy
            .id()
            .filter(|local| !local.is_empty())
            .ok_or_else(|| TreeError::NotFound { id: id.to_owned() })?
            .to_owned();
        options.strip_keys(&["id", "name"]);
        let mut merged = legacy.clone();
        merged.merge(&options);
        let issues = validate_options(&merged, true);
        if !issues.is_empty() {
            return Err(TreeError::InvalidOptions(EntryValidationError::new(issues)));
        }
        let target_group = match target {
            None => None,
            Some(TargetGroup::Root) => Some(self.root()),
            Some(TargetGroup::Entry(group_id)) => Some(self.resolve_group(Some(group_id))?),
        };
        if let Some(target_group) = &target_group {
            let target_tree = target_group.tree().ok_or(TreeError::Detached)?;
            let cross_tree = !Rc::ptr_eq(&target_tree.inner, &source_tree.inner);
            let moved = if cross_tree {
                members(&entry)
            } else {
                Vec::new()
            };
            for member in &moved {
                let member_id = member.options().id().unwrap_or_default().to_owned();
                if target_tree.store_contains(&member_id) {
                    return Err(TreeError::AlreadyExists { id: member_id });
                }
            }
            // 占用检查全过之后才开始动树。
            source.unlink(&local_id);
            target_group.insert_data_at(position, legacy.clone());
            entry.set_parent(target_group.clone());
            let target_realms = target_tree.realms();
            for member in moved {
                let member_id = member.options().id().unwrap_or_default().to_owned();
                source_tree.store_remove(&member_id);
                target_tree.store_insert(member_id, member.clone());
                if let Some(subgroup) = member.subgroup() {
                    if subgroup.tree_matches(&source_tree) {
                        subgroup.set_tree(&target_tree);
                    }
                }
                // realm 归属一起转移到目标树的登记表（子树与父树同一张表时是空操作）。
                member.transfer_realms(&target_realms);
            }
        }
        let outcome = entry.update(options, false, true).await;
        let parent_now = entry.parent();
        let parent_tree = parent_now.tree().ok_or(TreeError::Detached)?;
        let next_options = entry.options();
        if !Rc::ptr_eq(&parent_tree.inner, &source_tree.inner) {
            // 跨树移动报两次：源树 remove（无 options）+ 目标树 create（无 legacy），U1。
            source_tree.commit(EntryChange {
                id: local_id.clone(),
                group: source.clone(),
                from: None,
                options: None,
                legacy: Some(legacy.clone()),
            });
            parent_tree.commit(EntryChange {
                id: local_id,
                group: parent_now,
                from: None,
                options: Some(next_options),
                legacy: None,
            });
        } else {
            let from = if Rc::ptr_eq(&parent_now.inner, &source.inner) {
                None
            } else {
                Some(source.clone())
            };
            parent_tree.commit(EntryChange {
                id: local_id,
                group: parent_now,
                from,
                options: Some(next_options),
                legacy: Some(legacy),
            });
        }
        outcome
    }

    /// 停掉并移除一条 entry（按本树的 `resolve` 解析 id）。
    ///
    /// 顺序：先 `group.remove` 反注册（`store` 删）再 dispose fiber（**这个顺序是 L11 区分
    /// 「移除」与「自 dispose」的判据**），最后 `commit` 一条移除报告（无 `options`、带
    /// `legacy`）。
    ///
    /// # Errors
    ///
    /// id 解析不到 → [`TreeError::NotFound`]；树已释放 → [`TreeError::Detached`]。
    pub async fn remove(&self, id: &str) -> Result<(), TreeError> {
        let entry = self.resolve(id)?;
        let group = entry.parent();
        let legacy = entry.options();
        let local_id = legacy
            .id()
            .filter(|local| !local.is_empty())
            .ok_or_else(|| TreeError::NotFound { id: id.to_owned() })?
            .to_owned();
        let tree = group.tree().ok_or(TreeError::Detached)?;
        group.remove_with_dispose(&local_id, false).await;
        tree.commit(EntryChange {
            id: local_id,
            group,
            from: None,
            options: None,
            legacy: Some(legacy),
        });
        Ok(())
    }

    /// 按 entry id 把一条装配行用**当前选项**重挂一次（API-26；D-M3-07）。
    ///
    /// **只动这一条**：不碰别的 entry、不改选项、不报 [`EntryChange`]（选项没变就不是配置变更）。
    /// **选项一个字都没变也重装一次**（既有「没变就返回」的语义一个字不改）：落地是
    /// 取产物 → 发 `loader/partial-dispose`（`active = true`，与 [`Entry::update`] 第 6 步同一个发点与
    /// 同一个条件：**重装前真有存活 fiber** 才发；没 fiber 的行什么都没卸，不发）
    /// → 摘掉根 fiber 句柄再停掉旧实例 → 走 [`Entry::update`] 第 7 步那同一个 `Entry::init`（既有的
    /// `loader/patch-context` 的 `alive = false` 终端 + `apply` 日志 + spawn）→ 等新实例收敛，
    /// 不另写第二条卸载 / 装载路径。没有存活 fiber ⇒ `Entry::update` 第 3 步（`changed_keys` 差异
    /// 比较）**不成立**、必落到第 7 步 `init`，所以这里不经 `Entry::update` 的判定链，直接调那同一个
    /// `init`（方案原文那句「置 `force = true`」在本路径上不产生行为差异，见 `entry::Entry::reload`）。
    /// 工厂按 entry 的 `name` **重新解析**（拿到解析器的新结果）；要装指定的工厂
    /// （回滚装回旧产物）用 [`EntryTree::reload_entry_with`]。
    ///
    /// 停用的行（`disabled` 自身或沿父链）**不重挂**、不解析产物、不碰 fiber、**不发事件**，结果里
    /// `to` 是 `Disabled`（不是错误）。取产物失败时旧实例**原样继续跑**（不卸、不记错、不换工厂、
    /// 不发事件），错误进 [`ReloadOutcome::current`]。
    ///
    /// # Errors
    ///
    /// id 解析不到 → [`TreeError::NotFound`]（树不动）；树已释放 → [`TreeError::Detached`]。
    /// 插件装不上（spawn / 激活失败）**不是** `Err`：错误在 [`ReloadOutcome::current`] 里、`to` 是
    /// `Failed`。半卸载状态的口径：**重装前有 fiber** ⇒ 旧句柄放回原处（entry 仍有 fiber，状态
    /// `Disposed`）；**重装前就无 fiber** 的 entry 保持无 fiber + `to = Failed`（与 M2 的 `Entry::init`
    /// 失败同一形状）。
    pub async fn reload_entry(&self, id: &str) -> Result<ReloadOutcome, TreeError> {
        self.resolve(id)?.reload(None).await
    }

    /// 同 [`EntryTree::reload_entry`]，但用**显式指定的工厂**重装（API-26；D-M3-17）。
    ///
    /// 回滚走这条：把 [`Entry::current_factory`] 取到的旧工厂交回来，装回的是**同一份工厂、同一份
    /// 选项** —— 不是重新解析一次名字（重新解析只会又拿到那个坏产物）。
    ///
    /// # Errors
    ///
    /// 同 [`EntryTree::reload_entry`]。
    pub async fn reload_entry_with(
        &self,
        id: &str,
        factory: Rc<dyn PluginFactory>,
    ) -> Result<ReloadOutcome, TreeError> {
        self.resolve(id)?.reload(Some(factory)).await
    }

    fn store_get(&self, id: &str) -> Option<Rc<Entry>> {
        self.inner.store.borrow().get(id).cloned()
    }

    fn store_contains(&self, id: &str) -> bool {
        self.inner.store.borrow().contains_key(id)
    }

    fn store_remove(&self, id: &str) -> Option<Rc<Entry>> {
        self.inner.store.borrow_mut().remove(id)
    }

    fn store_insert(&self, id: String, entry: Rc<Entry>) {
        self.inner.store.borrow_mut().insert(id, entry);
    }
}

impl PartialEq for EntryTree {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for EntryTree {}

impl fmt::Debug for EntryTree {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EntryTree")
            .field("base", &self.inner.base)
            .field("entries", &self.inner.store.borrow().len())
            .finish()
    }
}

/// 一组子 entry 的运行时归属（设计 §6.3 / §8.4）：同树的 entry 分组（group 载体）与树的根组。
///
/// 构造器 [`EntryGroup::new`] 是 Group 载体的挂载点：它把组挂到 `ctx` 父链上最近的 entry 的
/// `subgroup` 上（根组由 [`EntryTree`] 构造时挂给子树所属 entry）。
#[derive(Clone)]
pub struct EntryGroup {
    inner: Rc<GroupInner>,
}

impl EntryGroup {
    /// 在 `ctx` 所指的 entry 下挂一个组（Group 载体的挂载点；根组由树构造器建立）。
    ///
    /// `ctx` 父链上没有 entry 注解时（例如根 `Context`）只造一个无主组（不会回填任何 entry）。
    /// `tree` 是本组当前所属的树（跨树移动时由树一起改）。
    pub fn new(ctx: Context, tree: &EntryTree) -> EntryGroup {
        let group = EntryGroup {
            inner: Rc::new(GroupInner {
                tree: RefCell::new(Rc::downgrade(&tree.inner)),
                data: RefCell::new(Vec::new()),
                ctx: ctx.clone(),
            }),
        };
        if let Some(owner) = entry_of(&ctx) {
            owner.install_subgroup(group.clone());
        }
        group
    }

    /// 组的上下文（根组是树的上下文；子组是 Group 载体的上下文）。
    pub fn ctx(&self) -> Context {
        self.inner.ctx.clone()
    }

    /// 本组当前所属的树（弱引用；树已释放时为 `None`）。
    pub fn tree(&self) -> Option<EntryTree> {
        self.inner
            .tree
            .borrow()
            .upgrade()
            .map(|inner| EntryTree { inner })
    }

    /// 本组的 entry 选项表快照（树侧变更后与此同步；文件驱动的对账改的就是它）。
    pub fn data(&self) -> Vec<EntryOptions> {
        self.inner.data.borrow().clone()
    }

    /// 本组所属的 entry（`ctx` 父链上最近的 entry 注解；根树根组没有）。
    pub fn owner_entry(&self) -> Option<Rc<Entry>> {
        entry_of(&self.inner.ctx)
    }

    /// 创建或替换一条 entry（对齐 dsh 的 `EntryGroup.create`）：先校验（`deep = false`，组
    /// 内子项由各自的 `create` 校验），有 issue 走 `_reject`（若 `options.id` 指向已登记的
    /// entry，先反注册再 dispose 再抛；`loader/partial-dispose` 事件归 L11 的实现），然后
    /// `ensure_id` → 取 / 建节点 → [`Entry::update(create = true)`]。
    ///
    /// 注意：本方法**不**改 `data`（调用方负责：`EntryTree::create` 先 splice、`update` 先换表，
    /// 对齐 dsh）；返回 entry 的完整 id。
    ///
    /// # Errors
    ///
    /// 选项非法 → [`TreeError::InvalidOptions`]；`options.id` 指向本组所属的 entry 或它的任一层
    /// 祖先（自引用 / 把祖先收进自己的子树会让 parent 链成环）→ [`TreeError::AlreadyExists`]；
    /// 树已释放 → [`TreeError::Detached`]；插件启动失败 → [`TreeError::Plugin`]。
    pub async fn create(&self, mut options: EntryOptions) -> Result<String, TreeError> {
        let issues = validate_options(&options, false);
        if !issues.is_empty() {
            let error = EntryValidationError::new(issues);
            if let Some(id) = options.id().filter(|id| !id.is_empty()) {
                if let Some(tree) = self.tree() {
                    if let Some(entry) = tree.store_get(id) {
                        // 先反注册再 dispose：disposal 不会被当成自 dispose（L11 判据）。
                        tree.store_remove(id);
                        entry.dispose_fiber().await;
                        entry.release_realms();
                        // 被拒的条目：fiber 已经 dispose、entry 已经反注册 → active = false。
                        // （legacy 取被移除前的选项快照，对齐 dsh 的 `_reject`。）
                        let legacy = entry.options();
                        events::emit_partial_dispose(&self.ctx(), entry.clone(), legacy, false);
                    }
                }
            }
            return Err(TreeError::InvalidOptions(error));
        }
        let tree = self.tree().ok_or(TreeError::Detached)?;
        let id = tree.ensure_id(&mut options);
        let entry = match tree.store_get(&id) {
            Some(entry) => {
                // 组自己的 config 里出现「id 等于本组所属 entry（或它的祖先）」的行：拒绝，别把它
                // 当成「从别组挪来的成员」去 `set_parent` —— 那会让 parent 链成环（`sync_owner_config`
                // 的逐层回写、`Entry::disabled` 的父链判定、`members()` 的递归收集都会转不出来）。
                if self.is_own_ancestor(&entry) {
                    return Err(TreeError::AlreadyExists { id });
                }
                // 可能是从别的组挪来的：重设 parent（对齐 dsh）。
                entry.set_parent(self.clone());
                entry
            }
            None => {
                let entry = Entry::new(self, &tree.realms());
                tree.store_insert(id, entry.clone());
                entry
            }
        };
        entry.update(options, true, true).await?;
        Ok(entry.id())
    }

    /// 从本组的 `data` 里摘掉指定局部 id 的那一行（不碰 `store` / fiber；跨树移动的源树
    /// `unlink` 与 `remove` 都用它）。
    pub fn unlink(&self, id: &str) {
        {
            let mut data = self.inner.data.borrow_mut();
            if let Some(index) = data.iter().position(|options| options.id() == Some(id)) {
                data.remove(index);
            }
        }
        self.sync_owner_config();
    }

    /// 停掉并移除本组的一条 entry（局部 id；对齐 dsh 的 `EntryGroup.remove`）。
    ///
    /// 顺序：`store` 删（**先反注册**）→ 等 fiber dispose 完成 → `data` 摘行（`isDispose`
    /// 为真时不摘，`stop` 用）→ `loader/partial-dispose` 事件未接。
    /// 不在本组 / 不存在的 id 静默返回（对齐 dsh）。
    pub async fn remove(&self, id: &str) {
        self.remove_with_dispose(id, false).await;
    }

    async fn remove_with_dispose(&self, id: &str, is_dispose: bool) {
        let Some(tree) = self.tree() else {
            return;
        };
        let Some(entry) = tree.store_get(id) else {
            return;
        };
        if !Rc::ptr_eq(&entry.parent().inner, &self.inner) {
            return;
        }
        // 先反注册再 dispose：这个顺序是 L11 区分「移除」与「自 dispose」的判据（§8.4）。
        tree.store_remove(id);
        entry.dispose_fiber().await;
        // 移除的 entry 放掉自己的 realm 引用：共享 realm 没有其他 entry 引用时被收掉（S-LD-09）。
        entry.release_realms();
        if !is_dispose {
            self.unlink(id);
        }
        // 移除 / 销毁路径：先反注册、再 dispose、再发（L11 的判据是「先反注册」那一步）。
        let legacy = entry.options();
        events::emit_partial_dispose(&self.ctx(), entry, legacy, false);
    }

    /// 按 id 做组内对账（对齐 dsh 的 `EntryGroup.update`）：`config` 整份替换 `data`，然后
    /// 对旧 / 新 id 的并集逐条 `create`（失败只记 `loader` error 日志、同级继续）或 `remove`。
    ///
    /// 文件驱动的对账**不产 `commit` 报告**（L2 边界）：本方法只调 [`EntryGroup::create`] /
    /// [`EntryGroup::remove`]，不碰树的 `commit`。
    pub async fn update(&self, mut config: Vec<EntryOptions>) {
        let old = self.data();
        let Some(tree) = self.tree() else {
            self.set_data(config);
            return;
        };
        for options in config.iter_mut() {
            if options.id().is_none_or(|id| id.is_empty()) {
                tree.ensure_id(options);
            }
        }
        self.set_data(config.clone());
        let mut ids: Vec<String> = old
            .iter()
            .filter_map(|options| options.id().filter(|id| !id.is_empty()).map(str::to_owned))
            .collect();
        for options in &config {
            if let Some(id) = options.id().filter(|id| !id.is_empty()) {
                if !ids.iter().any(|existing| existing == id) {
                    ids.push(id.to_owned());
                }
            }
        }
        for id in ids {
            match config
                .iter()
                .find(|options| options.id() == Some(id.as_str()))
                .cloned()
            {
                Some(options) => {
                    if let Err(error) = self.create(options).await {
                        self.ctx().logger("loader").error(error.to_string());
                    }
                }
                None => self.remove(&id).await,
            }
        }
    }

    /// 停掉本组的全部子项（对齐 dsh 的 `EntryGroup.stop`）：逐个按 `data` 的 id 调
    /// `remove(id, isDispose = true)`（`store` 删 + fiber dispose；`data` 保留）。
    pub async fn stop(&self) {
        for options in self.data() {
            if let Some(id) = options.id().filter(|id| !id.is_empty()) {
                self.remove_with_dispose(id, true).await;
            }
        }
    }

    fn set_data(&self, config: Vec<EntryOptions>) {
        *self.inner.data.borrow_mut() = config;
        self.sync_owner_config();
    }

    fn insert_data_at(&self, position: Option<usize>, options: EntryOptions) {
        {
            let mut data = self.inner.data.borrow_mut();
            let index = position.map_or(data.len(), |index| index.min(data.len()));
            data.insert(index, options);
        }
        self.sync_owner_config();
    }

    /// 选项更新后把 `data` 里同 id 的那一行同步成新选项（保留行位置）。
    pub(crate) fn replace_options(&self, id: &str, options: &EntryOptions) {
        {
            let mut data = self.inner.data.borrow_mut();
            if let Some(row) = data.iter_mut().find(|row| row.id() == Some(id)) {
                *row = options.clone();
            }
        }
        self.sync_owner_config();
    }

    /// 把组员的当前内容镜像回组 entry 的 `options.config`，再**逐层向上**镜像它的那一行。
    ///
    /// dsh 里 `EntryGroup.data` 与组 entry 的 `options.config` 是**同一个数组对象**（`Group` 的
    /// config 就是它），所以 `tree.create(child, Some(groupId))` 追加的那一行自动出现在
    /// `options.config` 里、给匿名子行 `ensureId` 也写在同一批对象上；Rust 的 `Vec` 是拷贝，不镜像
    /// 的话下一次按新选项重排 children 会把追加的行当成「新配置里没有」删掉。
    ///
    /// 向上那一跳也是必需的：组可以嵌套，组 entry 自己也是外层组 `data` 里的一行。anonymous 子行
    /// 的 id 是在重排时由 `ensure_id` 分配的，只改组 entry 自己的 `options.config` 的话，外层组
    /// data 里那一行仍停在「子行没有 id」的旧版本 —— 外层下次重排（`create(row)` → 组 entry
    /// `update(create = true)` 整份换 `options.config`）会给孙项重新 `ensure_id`，旧 id 走 remove
    /// （fiber dispose）、新 id 走 create（新 fiber），S-LD-02「改邻居不重挂」就失效了。
    ///
    /// 链的尽头是根组（它没有 owner entry，直接返回）。
    fn sync_owner_config(&self) {
        let Some(owner) = self.owner_entry() else {
            return;
        };
        // 只镜像到 **group 载体**的组 entry（`group: true`）：dsh 里只有 `Group` 的 `data` 与组
        // entry 的 `options.config` 是同一个数组对象。Include 的子树根组也挂在 include entry 的
        // `subgroup` 上，但它的行是文件数据，不是 include entry 的 `options.config`（那是
        // `{ path, patches, initial }`）—— 不能往那里镜像。
        if !owner.options().group() {
            return;
        }
        let rows: Vec<ConfigValue> = self
            .data()
            .into_iter()
            .map(EntryOptions::into_value)
            .collect();
        let mut options = owner.options();
        options.set_key("config", ConfigValue::array(rows));
        owner.set_options(options.clone());
        // 继续向上：owner entry 在它自己的父组 `data` 里也有一行，那一行要带上刚分配的子行 id。
        let Some(id) = options.id().filter(|id| !id.is_empty()) else {
            return;
        };
        let parent = owner.parent();
        // 终止条件：owner 的父组就是本组（自引用 / 成环的畸形 parent 链）→ 不再向上，否则
        // `replace_options → sync_owner_config` 会转回自己（无限递归）。成环的行在 `create` 入口
        // 就被拒了，这里只是兜底。
        if parent == *self {
            return;
        }
        parent.replace_options(id, &options);
    }

    /// `entry` 是不是「本组所属的 entry」或它的任一层祖先。
    ///
    /// 组自己的 `config` 里出现 id 指向自己（或祖先）的行、或把祖先收进自己的子树，都会让 parent
    /// 链成环；`EntryGroup::create` 与 `EntryTree::create` 在动树之前用这个判定拒掉（`AlreadyExists`）。
    /// 祖先链本身若是环（畸形状态）按「不是祖先」处理并停手，不在这里转不出来。
    fn is_own_ancestor(&self, entry: &Rc<Entry>) -> bool {
        let mut seen: Vec<*const Entry> = Vec::new();
        let mut cursor = self.owner_entry();
        while let Some(current) = cursor {
            let ptr = Rc::as_ptr(&current);
            if seen.contains(&ptr) {
                return false;
            }
            seen.push(ptr);
            if Rc::ptr_eq(&current, entry) {
                return true;
            }
            cursor = current.parent().owner_entry();
        }
        false
    }

    fn tree_matches(&self, tree: &EntryTree) -> bool {
        self.inner
            .tree
            .borrow()
            .upgrade()
            .is_some_and(|inner| Rc::ptr_eq(&inner, &tree.inner))
    }

    fn set_tree(&self, tree: &EntryTree) {
        *self.inner.tree.borrow_mut() = Rc::downgrade(&tree.inner);
    }
}

impl PartialEq for EntryGroup {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for EntryGroup {}

impl fmt::Debug for EntryGroup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EntryGroup")
            .field("ctx", &self.inner.ctx.id())
            .field("entries", &self.inner.data.borrow().len())
            .finish()
    }
}

/// 一次重装的记账（API-26；方案 §7.1 / §7.4 的 D-M3-07 与 D-M3-17 / §8.4）：
/// [`EntryTree::reload_entry`] 与 [`EntryTree::reload_entry_with`] 的返回值。
///
/// - `id`：被重装 entry 的**完整 id**（[`Entry::id`]：父树路径 + [`EntryTree::SEP`] + 局部 id）；
/// - `from` / `to`：重装前后的观察态（[`EntryPhase`]）——停用的行是 `Disabled`、装不上是 `Failed`；
/// - `previous`：重装**前**这条 entry 的失败原因（entry 侧的导入 / 启动失败优先，其次 fiber 的最后
///   一次失败 —— 与观察面 [`crate::observer::EntrySnapshot::error`] 同一口径；没失败过 / 已恢复是 `None`）；
/// - `current`：**这次**重装产生的错误（成功是 `None`；spawn / 激活失败、取产物失败都在这里）。
///
/// 一趟重装只有「新 → 旧」一级：不重试（方案 §8.4）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReloadOutcome {
    /// 被重装 entry 的完整 id（`Entry::id()`）。
    pub id: String,
    /// 重装前的观察态。
    pub from: EntryPhase,
    /// 重装后的观察态（停用的行是 `Disabled`、装不上是 `Failed`）。
    pub to: EntryPhase,
    /// 重装前这条 entry 的失败原因（重装前没失败过 / 已恢复是 `None`）。
    pub previous: Option<CordisError>,
    /// 这次重装产生的错误（成功是 `None`）。
    pub current: Option<CordisError>,
}

/// 树操作的错误（设计 §7.3 的错误码口径由 [`TreeError::code`] / `From<TreeError> for CordisError` 接上）。
#[derive(Debug)]
#[non_exhaustive]
pub enum TreeError {
    /// 选项校验失败（[`EntryValidationError`]）；树不变。
    InvalidOptions(EntryValidationError),
    /// 按 id 解析不到 entry / 子树（消息：`cannot resolve entry <id>`）。
    NotFound {
        /// 解析用的 id。
        id: String,
    },
    /// 命中的 entry 不是 group（消息：`entry <id> is not a group`）。
    NotAGroup {
        /// 组的 id。
        id: String,
    },
    /// 跨树移动的目标树已经占了这个 id（消息：`entry <id> already exists in the target tree`）；
    /// 两棵树都不变。
    AlreadyExists {
        /// 冲突的局部 id。
        id: String,
    },
    /// 插件启动失败（[`crate::resolve::PluginFactory::spawn`] 的 core 错误）。
    Plugin(CordisError),
    /// 树已经释放（组 / entry 的树弱引用失效）。
    Detached,
}

impl fmt::Display for TreeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOptions(error) => error.fmt(formatter),
            Self::NotFound { id } => write!(formatter, "cannot resolve entry {id}"),
            Self::NotAGroup { id } => write!(formatter, "entry {id} is not a group"),
            Self::AlreadyExists { id } => {
                write!(formatter, "entry {id} already exists in the target tree")
            }
            Self::Plugin(error) => error.fmt(formatter),
            Self::Detached => formatter.write_str("entry tree is no longer alive"),
        }
    }
}

impl std::error::Error for TreeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidOptions(error) => Some(error),
            Self::Plugin(error) => Some(error),
            _ => None,
        }
    }
}

impl TreeError {
    /// 稳定可机读的错误码（设计 §7.3）：
    ///
    /// - 选项校验失败 → `loader.entry_invalid`（校验先于树变更，树不变）；
    /// - 插件启动失败 → 它自己的码（[`CordisError::code`]）；
    /// - 其余树操作错误（找不到 entry / 不是 group / 跨树目标占用 / 树已释放）不属于 §7.3 的
    ///   loader 族五码，归 `internal`。
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::InvalidOptions(_) => ErrorCode::LoaderEntryInvalid,
            Self::Plugin(error) => error.code,
            _ => ErrorCode::Internal,
        }
    }
}

impl From<TreeError> for CordisError {
    fn from(error: TreeError) -> Self {
        match error {
            // 选项校验失败带 issues（`message` 是列表、`details` 逐条给路径）；有 `Locate` 的调用方
            // 用 `EntryValidationError::to_cordis_error(locate)` 把源位置一起带上。
            TreeError::InvalidOptions(validation) => validation.to_cordis_error(None),
            TreeError::Plugin(error) => error,
            other => CordisError::new(other.code(), other.to_string()),
        }
    }
}

impl From<EntryValidationError> for TreeError {
    fn from(error: EntryValidationError) -> Self {
        Self::InvalidOptions(error)
    }
}

impl From<CordisError> for TreeError {
    fn from(error: CordisError) -> Self {
        Self::Plugin(error)
    }
}

/// 匿名条目（没有显式 id 的行）的 id 分配与复用（S-LD-02；dsh Include 的 `_assignIds` 数据层）。
///
/// 一轮分配后保留「匿名记录」（id、父组 id、当时选项形状）。下一轮再 `assign`：
///
/// - 一条匿名条目在上一轮分配过 id、且**形状相同 + 同父**时复用旧 id（改邻居不会把它重挂）；
/// - 其余匿名条目分配新 id（8 位十六进制；不在 `used` / `reserved` 里、不与本轮已用 id 冲突）；
/// - 显式 id 不动；`used` 回调由调用方答「这个 id 是否被显式占用」（显式 id、patch 的 `insert`；
///   复用与新分配都避开它）；`reserved`（[`AnonymousIds::assign_avoiding`]）只管**新**分配的 id
///   （已挂载的 entry id 要避开，但旧匿名条目自己的 id 可以复用）；
/// - `group: true` 且 `config` 是数组时递归分配子条目，父组 id 是这条的（新 / 旧）id。
///
/// 这个结构只看选项列表，不碰树；Include 的实现读文件后直接调用（`previous` 状态跨轮保留）。
#[derive(Debug)]
pub struct AnonymousIds {
    previous: Vec<AnonymousRecord>,
    seed: Cell<u64>,
}

#[derive(Debug)]
struct AnonymousRecord {
    id: String,
    parent: Option<String>,
    options: EntryOptions,
}

impl AnonymousIds {
    /// 空分配器。
    pub fn new() -> Self {
        Self {
            previous: Vec::new(),
            seed: Cell::new(0x9E37_79B9_7F4A_7C15),
        }
    }

    /// 给一组条目（以及 group 子条目）里的匿名条目原地分配 id。
    ///
    /// `parent` 是这组条目的父组 id（顶层传 `None`）；`used` 是外部占用判定（显式 id 与
    /// 本轮已分配的 id 自动算占用，不用回调重复报）。
    pub fn assign(
        &mut self,
        entries: &mut [EntryOptions],
        parent: Option<&str>,
        used: &dyn Fn(&str) -> bool,
    ) {
        self.assign_avoiding(entries, parent, used, &|_| false);
    }

    /// 同 [`AnonymousIds::assign`]，但新分配的 id 还要避开 `reserved`（**只在生成新 id 时**问）。
    ///
    /// 为什么分开：file 树里「上一轮匿名条目分配过的 id」本来就在子树的 `store` 里 —— 复用旧 id
    /// 不能因为它在 `store` 里就被拒（那样改邻居就会把它重挂，S-LD-02 / S-LD-10 失效）；而**新**
    /// 分配的 id 才要避开已挂载的 entry。`used` 仍同时管「复用」与「新分配」（显式 id、patch 的
    /// `insert` 占用），`reserved` 只管新分配。
    pub fn assign_avoiding(
        &mut self,
        entries: &mut [EntryOptions],
        parent: Option<&str>,
        used: &dyn Fn(&str) -> bool,
        reserved: &dyn Fn(&str) -> bool,
    ) {
        let mut used_set = HashSet::new();
        collect_explicit_ids(entries, &mut used_set);
        let mut previous = std::mem::take(&mut self.previous);
        let mut assigned = Vec::new();
        let mut seed = self.seed.get();
        Self::assign_list(
            entries,
            parent,
            used,
            reserved,
            &mut used_set,
            &mut previous,
            &mut assigned,
            &mut seed,
        );
        self.previous = assigned;
        self.seed.set(seed);
    }

    #[allow(clippy::too_many_arguments)]
    fn assign_list(
        entries: &mut [EntryOptions],
        parent: Option<&str>,
        used: &dyn Fn(&str) -> bool,
        reserved: &dyn Fn(&str) -> bool,
        used_set: &mut HashSet<String>,
        previous: &mut Vec<AnonymousRecord>,
        assigned: &mut Vec<AnonymousRecord>,
        seed: &mut u64,
    ) {
        for options in entries.iter_mut() {
            if options.id().is_none_or(|id| id.is_empty()) {
                let mut chosen = None;
                for index in 0..previous.len() {
                    let candidate = &previous[index];
                    if candidate.parent.as_deref() == parent
                        && !used_set.contains(&candidate.id)
                        && !used(&candidate.id)
                        && candidate.options == *options
                    {
                        chosen = Some(previous.remove(index).id);
                        break;
                    }
                }
                let id = chosen.unwrap_or_else(|| loop {
                    let candidate = format!("{:08x}", next_random(seed));
                    if !used_set.contains(&candidate) && !used(&candidate) && !reserved(&candidate)
                    {
                        break candidate;
                    }
                });
                used_set.insert(id.clone());
                assigned.push(AnonymousRecord {
                    id: id.clone(),
                    parent: parent.map(str::to_owned),
                    options: options.clone(),
                });
                options.set_id(&id);
            }
            if options.group() {
                if let Some(mut children) = option_children(options) {
                    let parent_id = options.id().unwrap_or_default().to_owned();
                    Self::assign_list(
                        &mut children,
                        Some(&parent_id),
                        used,
                        reserved,
                        used_set,
                        previous,
                        assigned,
                        seed,
                    );
                    let values = children.into_iter().map(EntryOptions::into_value).collect();
                    options.set_key("config", ConfigValue::array(values));
                }
            }
        }
    }
}

impl Default for AnonymousIds {
    fn default() -> Self {
        Self::new()
    }
}

impl PartialEq for AnonymousIds {
    fn eq(&self, other: &Self) -> bool {
        self.previous.len() == other.previous.len()
            && self
                .previous
                .iter()
                .zip(other.previous.iter())
                .all(|(left, right)| {
                    left.id == right.id
                        && left.parent == right.parent
                        && left.options == right.options
                })
    }
}

impl Eq for AnonymousIds {}

/// 一条 entry 连同它同组同树成员的递归收集（dsh 的 `members`）：entry 本身 + 它的
/// `subgroup` 若与本组在同一棵树，则把组里每个登记在本组的成员的 `members` 也收进来。
fn members(entry: &Rc<Entry>) -> Vec<Rc<Entry>> {
    let mut result = vec![entry.clone()];
    let parent = entry.parent();
    let Some(tree) = parent.tree() else {
        return result;
    };
    let Some(subgroup) = entry.subgroup() else {
        return result;
    };
    if !subgroup.tree_matches(&tree) {
        return result;
    }
    for options in subgroup.data() {
        let Some(member_id) = options.id().filter(|id| !id.is_empty()) else {
            continue;
        };
        let Some(member) = tree.store_get(member_id) else {
            continue;
        };
        if Rc::ptr_eq(&member.parent().inner, &subgroup.inner) {
            result.extend(members(&member));
        }
    }
    result
}

/// group 子条目的 `config` 数组（不是数组 / 没有时给 `None`）：解析规则与
/// [`group_children`] 同一份，这里只多一层 `Option`（`AnonymousIds` 用「有没有子列表」区分）。
fn option_children(options: &EntryOptions) -> Option<Vec<EntryOptions>> {
    match options.config() {
        Some(config @ ConfigValue::Array(_)) => Some(group_children(Some(config))),
        _ => None,
    }
}

/// 在树上下文上注册 `internal/plugin` 的监听（设计 §8.1 第 7 步 / §8.9；D-M2-24）：两个视图
/// 各做一件事，都写在树构造里注册（不依赖 Loader 插件本体，只建树的调用方也拿得到）。
///
/// - **Pending 视图**（子 fiber 已建、未激活；§8.1 第 7 步「挂 fiber 的 entry 归属 + 合并
///   inject」）：把 `entry.options.inject` 的服务名与 intercept 配置合并进 fiber 的依赖表
///   （S-LD-08）。只认「fiber 的直接父上下文就是 entry 上下文」：用 `direct_entry_of` 与祖父
///   上下文比较注解指针，子插件 fiber（沿父链继承同一个 entry 注解）不会被误当成 entry 根 fiber；
/// - **Disposed 视图**（fiber 已 dispose）：**8 分支自 dispose 判定**（[`self_dispose`]，顺序
///   即行为）；全不命中才把 `entry.options.disabled` 写成 `true` 并按 [`EntryChange`] 的形状
///   `commit` 一次。
///
/// 「fiber 的 entry 归属」不另存一份：entry 上下文上挂着 [`ENTRY_KEY`](crate::entry::ENTRY_KEY)
/// 注解（[`entry_of`] 沿父链最近的赢）；entry 根 fiber 的父上下文就是 entry 自己的上下文
/// （[`direct_entry_of`] 认它），两个视图读的是同一份归属。
fn register_entry_plugin_hook(ctx: &Context) -> Result<(), CordisError> {
    ctx.on(
        internal::plugin(),
        Hook::plain(|event: &PluginEvent| {
            let fiber = event.fiber();
            match event.phase() {
                PluginPhase::Pending => merge_entry_inject(&fiber),
                PluginPhase::Disposed => self_dispose(&fiber),
            }
            Ok(())
        }),
    )?;
    Ok(())
}

/// `internal/plugin` 的 Pending 视图：把 entry 的 `inject` 合并进 entry 根 fiber 的依赖表
/// （S-LD-08；`{ loader: { await: true } }` 的名字与 intercept 配置一起落）。
fn merge_entry_inject(fiber: &Fiber) {
    let Some(parent) = fiber.ctx().parent() else {
        return;
    };
    let Some(entry) = direct_entry_of(&parent) else {
        return;
    };
    let options = entry.options();
    for name in options.inject_names() {
        fiber.add_inject(name);
    }
    // `inject` 的对象形态是「服务名 → intercept 配置」（`{ loader: { await: true } }`）：
    // 名字进依赖表（上面那行），配置原样（转成 JSON 值）记在这条依赖上，供服务提供方的
    // check 读（S-LD-08）。
    if let Some(InjectSpec::Map(object)) = options.inject() {
        for (name, value) in object.iter() {
            fiber.add_inject_intercept(name, Rc::new(value.to_json()));
        }
    }
}

/// `internal/plugin` 的 teardown 视图：**8 分支自 dispose 判定**（设计 §8.9；D-M2-24：
/// **顺序即行为，不能重排**）。
///
/// 8 条是「用户手动 dispose 一个插件会不会被写成 `disabled`」的全部判据，逐条写成显式条件，
/// 任一命中即返回（**不写** disabled）：
///
/// 1. `fiber.uid().is_some()` —— 这是「创建」视图（fiber 还在），不看；teardown 发射时 uid
///    已经清空，这一条照上游顺序留成显式防线；
/// 2. `entry` 为空 —— fiber 不被 loader 跟踪（直接挂在某个上下文上的普通插件）；
/// 3. 不是 entry 的根 fiber（entry 记着那条根 fiber 的句柄）—— 是 entry 的子插件 fiber；
/// 4. 插件身份已经不在内核的运行记录里（[`Fiber::plugin_registered`]）—— 由插件被删
///    （hmr / 动态后端）引起，不是用户手动（M2 没有删除插件身份的入口，这一条今天恒不命中）；
/// 5. entry 所属树的上下文所属 fiber 已经 dispose（`uid` 为 `None`）—— 树正在被销毁
///    （Loader 插件或父插件卸载时把整棵树的 entry 一起带走）；
/// 6. 父 fiber 状态是 `Unloading` —— 父正在卸载，把子一起带走（父可能还登在运行记录里）；
/// 7. `store` 里那个 id 已经不是本 entry —— loader 的 `remove` 走这条（先反注册再 dispose，
///    设计 §8.4）；
/// 8. `entry.disabled()` 沿父链为真 —— loader 行为导致的 dispose（依赖检查、文件更新、祖先
///    group 被禁）。
///
/// **全不命中**（用户手动 `fiber.dispose()` 一个未被停用的 entry 的根 fiber）→ 写
/// `entry.options.disabled = true`（连父组 `data` 的那一行一起改），并把 [`EntryChange`] 交给
/// `tree.commit`（根树的 `commit` 是空实现：内存树不落盘）。
///
/// `unload` 日志（[`show_log`]）打在 **第 5 条之后、第 6 条之前**（照上游的位置：6 / 7 / 8 也会
/// 先记一条 unload，只有「树正在被销毁」把它一起带走时不记）。
fn self_dispose(fiber: &Fiber) {
    let ctx = fiber.ctx();
    // 1. 创建视图（fiber 还在）。
    if fiber.uid().is_some() {
        return;
    }
    // 2. fiber 不被 loader 跟踪。
    let Some(entry) = entry_of(&ctx) else {
        return;
    };
    // 3. 是 entry 的子插件 fiber，不是 entry 的根 fiber（entry 记着自己那条根 fiber 的句柄：
    //    上下文节点的父指针是弱引用、子插件 fiber 的父节点在 apply 之后可能已经释放，
    //    所以按「与 entry 记的根 fiber 是不同一条」判，而不是回头沿父上下文找）。
    //    **重装（API-26 / `Entry::reload`）也命中这一条**：换实例的那一趟先把 entry 的根 fiber
    //    句柄摘下来再停旧实例，此刻 `entry.fiber()` 是空的、自然 `is_some_and` 不成立 → 重装不写
    //    `disabled`、不报 `EntryChange`（loader 行为，不是用户手动 dispose）。摘句柄只存在于重装
    //    窗口内，别的路径不会在 dispose 期间把句柄摘空，所以第 4–8 条的判定不受影响。
    if !entry.fiber().is_some_and(|root| root.same_fiber(fiber)) {
        return;
    }
    let parent_fiber = ctx.parent().map(|parent| parent.fiber());
    // 4. 插件身份已经不在内核的运行记录里（hmr / 动态后端删除）。
    if !fiber.plugin_registered() {
        return;
    }
    // 5. entry 所属的树正在被销毁。
    let Some(tree) = entry.parent().tree() else {
        return;
    };
    if tree.ctx().fiber().uid().is_none() {
        return;
    }
    show_log(&entry, "unload");
    // 6. 父正在卸载，把子一起带走。
    if let Some(parent_fiber) = &parent_fiber {
        if parent_fiber.state() == FiberState::Unloading {
            return;
        }
    }
    // 7. entry 已经不在树里（loader 的 remove 先反注册再 dispose）。
    let Some(id) = entry
        .options()
        .id()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
    else {
        return;
    };
    let live = tree.store_get(&id);
    if !live.is_some_and(|current| Rc::ptr_eq(&current, &entry)) {
        return;
    }
    // 8. loader 行为导致的 dispose（entry 或祖先 group 被禁）。
    if entry.disabled() {
        return;
    }
    // 全不命中：用户手动 dispose → 写回 disabled = true 并上报一条变更。
    let legacy = entry.options();
    let mut options = legacy.clone();
    options.set_key("disabled", ConfigValue::Bool(true));
    entry.set_options(options.clone());
    entry.parent().replace_options(&id, &options);
    tree.commit(EntryChange {
        id,
        group: entry.parent(),
        from: None,
        options: Some(options),
        legacy: Some(legacy),
    });
}
