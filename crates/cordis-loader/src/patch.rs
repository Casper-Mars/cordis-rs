//! patch 组合算法与归属索引（设计 §6.5 / §8.5、API-23、D-M2-21；账本 L7、L13、P5）。
//!
//! 这个模块是 **patch 组合算法的唯一一份实现**（D-M2-21）：输入一份 entry 列表和一份 patch 列表，
//! 输出组合后的 `data` 与每个条目 / 每个键的归属索引 `PatchIndex`（[`PatchResult`]）。
//! [`apply_entry_patches`] 只是 [`apply_patches`] 的再导出（L13 的组合导出），不是第二份算法。
//!
//! **顺序即行为**（§8.5、S-PATCH-01 / 02）：
//!
//! 1. 先深克隆 `data`（保共享：同一 `Rc` 节点在两处出现，克隆后仍是同一个新节点），再
//!    `mount(data, File)` 记下每个条目的归属与路径；
//! 2. 逐 patch 顺序处理：`insert` 追加进目标组 / 根列表后**立即** `mount`（`Embedded{insert}`），
//!    所以同一 patch 列表的后续项就能寻址刚插入的条目与被插入组里的后代；
//! 3. 非 `insert` 的覆盖：缺 `id` / 目标缺失 / `name` 与目标不符都**告警跳过**（不落任何键，
//!    没命中的 patch 不拥有任何条目）；替换 group 的 `config` 前先 `unmount` 旧子项，被替换掉的
//!    组子条目不再能被后续 patch 命中；
//! 4. `config` 覆盖后给新条目 `ensure_ids`（id 落在 patch 自身）→ 克隆 → `mount(Embedded{config})`。
//!
//! **patch 不跨 include 边界**：`mount` 只沿 `group: true` 且 `config` 是数组的条目向下走；
//! include 条目是一个普通插件配置，不是 group，所以它子树里的条目不在本模块的索引里，后续 patch
//! 也命不中（L7 的边界）。
//!
//! **journal 路由**（S-PATCH-04）：[`route_journal`] 把运行时改动的记录按归属分流——file 归属的
//! 改动写进 `data`，patch 归属的写进 `patches`（两者就地改），返回是否碰了 patch。条目新增 /
//! 移动 / 删除会改变后面记录的归属，所以改完要由调用方重新 [`apply_patches`] 重建索引；
//! journal 的记录形状（[`JournalRecord`] / [`Journal`]）在这里只有一份，Include 卡接同一份。
//! [`Journal`] 自己保证同 id 只有一条（[`Journal::insert`] 原位替换、保留首次插入序），
//! 合并规则（上游 `mergeRecords`）仍归 Include 卡。
//!
//! **边界**：本模块不做 include 本体 / 文件持久化（Include 卡），不做「不启动树输出生效配置」的
//! M3 库级接口（只交算法与索引），也不做 entry 树校验（`validate_options` 归 entry / tree）。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::entry::{EntryOptions, InjectSpec};
use crate::group::group_children;
use crate::util::next_random;
use crate::value::{ConfigObject, ConfigValue};

/// 告警回调：结构化 message + 字段（设计 §6.5 的 `Warn`；对应 dsh 的 `(format, ...args) => void`）。
///
/// `message` 是英文句式（沿用 dsh 的文案，字段用 `%C` 占位），`fields` 是按占位顺序给出的
/// 字段值。默认空实现见 [`no_warn`]。
pub type Warn = Rc<dyn Fn(&str, &[&str])>;

/// 默认告警实现：什么都不做（设计 §6.5 的「默认空实现」）。
pub fn no_warn() -> Warn {
    Rc::new(|_, _| {})
}

/// patch 内嵌条目的位置：来自 `patches[index].insert` 还是 `patches[index].config`
/// （设计 §6.5 的 `EntryOwner.Embedded.key`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbeddedSlot {
    /// 写在 `insert` 里的条目。
    Insert,
    /// 写在 `config`（组子项列表）里的条目。
    Config,
}

impl EmbeddedSlot {
    fn key_name(self) -> &'static str {
        match self {
            Self::Insert => "insert",
            Self::Config => "config",
        }
    }
}

/// 一个条目（或某个 key）的归属：来自文件、来自某个 patch 的覆盖、还是来自 patch 里的
/// `insert` / `config` 内嵌（设计 §6.5 的 `EntryOwner`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryOwner {
    /// 来自文件（`data`）。
    File,
    /// 来自 `patches[index]` 对某个 key 的覆盖（逐键归属）。
    Patch {
        /// patch 在输入列表里的下标。
        index: usize,
    },
    /// 条目本身写在 `patches[index][insert|config]` 里。
    Embedded {
        /// patch 在输入列表里的下标。
        index: usize,
        /// 内嵌的位置（`insert` 或 `config`）。
        key: EmbeddedSlot,
    },
}

/// 组合后每个条目与 key 的归属索引（设计 §6.5 的 `PatchIndex`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchIndex {
    owners: HashMap<String, EntryOwner>,
    keys: HashMap<String, HashMap<String, usize>>,
}

impl PatchIndex {
    /// 条目本身的归属；没有显式 id / 没被任何 patch 拥有时按文件（[`EntryOwner::File`]）算
    /// （对齐上游 `owners.get(id) ?? FILE`）。
    pub fn entry(&self, id: &str) -> EntryOwner {
        self.owners.get(id).copied().unwrap_or(EntryOwner::File)
    }

    /// 某个 key 的归属：被 patch 覆盖过就是 `Patch{index}`，否则回落到条目本身的归属
    /// （对齐上游 `keys.get(id)?.get(key) ?? entry(id)`）。
    pub fn key(&self, id: &str, key: &str) -> EntryOwner {
        match self.keys.get(id).and_then(|keys| keys.get(key)) {
            Some(index) => EntryOwner::Patch { index: *index },
            None => self.entry(id),
        }
    }

    /// 这个键（`None` 表示条目整体）是不是文件拥有的（对齐上游的
    /// `fileOwned(id, key: string | null)`）。include 的文件赢对账只检查文件能表达的键。
    pub fn file_owned(&self, id: &str, key: Option<&str>) -> bool {
        match key {
            Some(key) => self.key(id, key) == EntryOwner::File,
            None => self.entry(id) == EntryOwner::File,
        }
    }
}

/// 组合算法的唯一产出（设计 §6.5 的 `PatchResult`；L13 要带的就是它）。
#[derive(Clone, Debug, PartialEq)]
pub struct PatchResult {
    /// 组合后的 entry 列表（新克隆；输入 `data` 不被修改）。
    pub data: Vec<EntryOptions>,
    /// 组合后的归属索引。
    pub index: PatchIndex,
}

/// 一行 patch 选项（设计 §6.5 的 `PatchOptions`）：与 [`EntryOptions`] 同名的档位同义
/// （`id` / `name` / `config` / `group` / `disabled` / `inject` / `isolate` / `intercept` /
/// 未知字段原样保留的 `extra`）+ `insert`（插入若干条目）。
///
/// Rust 映射与 [`EntryOptions`] 一致：以原始对象形状承载（`ConfigValue` 的插入序对象），
/// 字段按访问器读、按 [`PatchOptions::set_key`] 写；未知字段不进 `extra` 之外的任何地方，
/// 写回时原样保留（patch 是文件里的原文，写回要保真）。等值按对象键序无关比较。
#[derive(Clone, Debug, PartialEq)]
pub struct PatchOptions {
    value: ConfigValue,
}

impl PatchOptions {
    /// 一条空 patch 对象（`{}`）。
    pub fn empty() -> Self {
        Self {
            value: ConfigValue::object(ConfigObject::new()),
        }
    }

    /// 从一个任意配置值造 patch（非对象形状在应用时按「缺 id」告警跳过）。
    pub fn from_value(value: ConfigValue) -> Self {
        Self { value }
    }

    /// 从 `serde_json::Value` 造 patch（边界转换显式，`ConfigValue::from_json`）。
    pub fn from_json(value: &serde_json::Value) -> Self {
        Self::from_value(ConfigValue::from_json(value))
    }

    /// 原始配置值（不校验）。
    pub fn value(&self) -> &ConfigValue {
        &self.value
    }

    /// 取走原始配置值。
    pub fn into_value(self) -> ConfigValue {
        self.value
    }

    /// patch 对象本身；非对象返回 `None`。
    pub fn as_object(&self) -> Option<&ConfigObject> {
        match &self.value {
            ConfigValue::Object(object) => Some(object),
            _ => None,
        }
    }

    /// 读一个原始键（未知键也能读）。
    pub fn get(&self, key: &str) -> Option<&ConfigValue> {
        match &self.value {
            ConfigValue::Object(object) => object.get(key),
            _ => None,
        }
    }

    /// 写一个键（仅对象形状有效；已存在的键原位替换，保持首次出现的顺序）。
    pub fn set_key(&mut self, key: &str, value: ConfigValue) {
        if let ConfigValue::Object(object) = &self.value {
            let mut next = (**object).clone();
            next.insert(key, value);
            self.value = ConfigValue::object(next);
        }
    }

    /// 删一个键（仅对象形状有效）。
    pub fn remove_key(&mut self, key: &str) {
        let ConfigValue::Object(object) = &self.value else {
            return;
        };
        let mut next = ConfigObject::new();
        for (name, value) in object.iter() {
            if name != key {
                next.insert(name, value.clone());
            }
        }
        self.value = ConfigValue::object(next);
    }

    /// 显式 `id`（字符串；缺省或非字符串返回 `None`）。
    pub fn id(&self) -> Option<&str> {
        match self.get("id") {
            Some(ConfigValue::Str(text)) => Some(text.as_ref()),
            _ => None,
        }
    }

    /// 插件名（`name`；缺省或非字符串返回 `None`）。
    pub fn name(&self) -> Option<&str> {
        match self.get("name") {
            Some(ConfigValue::Str(text)) => Some(text.as_ref()),
            _ => None,
        }
    }

    /// 插件配置原文（`config`）。
    pub fn config(&self) -> Option<&ConfigValue> {
        self.get("config")
    }

    /// `insert` 的条目列表（数组形状；缺省 / `null` / 非数组返回 `None`）。
    ///
    /// 返回的是原选项的克隆（`ConfigValue` 的 `Rc` 共享仍在），应用 patch 时由
    /// [`apply_patches`] 再深克隆一次，保证组合结果归调用方所有。
    pub fn insert(&self) -> Option<Vec<EntryOptions>> {
        match self.get("insert") {
            Some(ConfigValue::Array(items)) => Some(
                items
                    .iter()
                    .cloned()
                    .map(EntryOptions::from_value)
                    .collect(),
            ),
            _ => None,
        }
    }

    /// `group` 是否为 `true`（非布尔按 `false`；与 entry 选项同义）。
    pub fn group(&self) -> bool {
        matches!(self.get("group"), Some(ConfigValue::Bool(true)))
    }

    /// `disabled` 是否为 `true`（只认布尔；与 entry 选项同义）。
    pub fn disabled(&self) -> bool {
        matches!(self.get("disabled"), Some(ConfigValue::Bool(true)))
    }

    /// `inject` 的形状（数组或对象；与 entry 选项同义）。
    pub fn inject(&self) -> Option<InjectSpec<'_>> {
        match self.get("inject") {
            Some(ConfigValue::Array(items)) => Some(InjectSpec::List(items)),
            Some(ConfigValue::Object(object)) => Some(InjectSpec::Map(object)),
            _ => None,
        }
    }

    /// `isolate` 表（对象；与 entry 选项同义）。
    pub fn isolate(&self) -> Option<&ConfigObject> {
        match self.get("isolate") {
            Some(ConfigValue::Object(object)) => Some(object),
            _ => None,
        }
    }

    /// `intercept` 表（对象；与 entry 选项同义）。
    pub fn intercept(&self) -> Option<&ConfigObject> {
        match self.get("intercept") {
            Some(ConfigValue::Object(object)) => Some(object),
            _ => None,
        }
    }

    /// 未知字段（设计表的 `extra`）：已知键（含 `insert`）以外、保序保留的那些键。
    pub fn extra(&self) -> ConfigObject {
        let mut extra = ConfigObject::new();
        let Some(object) = self.as_object() else {
            return extra;
        };
        for (key, value) in object.iter() {
            if !matches!(
                key,
                "id" | "insert"
                    | "name"
                    | "config"
                    | "group"
                    | "disabled"
                    | "inject"
                    | "isolate"
                    | "intercept"
            ) {
                extra.insert(key, value.clone());
            }
        }
        extra
    }
}

impl From<ConfigValue> for PatchOptions {
    fn from(value: ConfigValue) -> Self {
        Self::from_value(value)
    }
}

/// journal 里一个 entry 的目标父组：根（`null`）或某个 group id（设计 / 上游
/// `JournalRecord.Upsert.parent: string | null | undefined` 的非 `undefined` 两支）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryParent {
    /// 根列表。
    Root,
    /// 某个 group 条目。
    Group(String),
}

/// 一次运行时改动的逐键变化：`Some(value)` 写键，`None` 删键（上游 `undefined` 删键的
/// Rust 表达；`ConfigValue::Null` 是合法配置值，不能拿来当哨兵）。
pub type JournalChanges = Vec<(String, Option<ConfigValue>)>;

/// 一条还没落到文件上的树侧改动的记录（上游 `journal.ts` 的 `JournalRecord` 最小形状）。
///
/// 这个形状在 patch 模块里只有一份：Include 卡建 journal、[`route_journal`]、以及后续的文件
/// 赢对账都接它，不另写一份。
#[derive(Clone, Debug, PartialEq)]
pub enum JournalRecord {
    /// 条目被删除。
    Remove,
    /// 新增 / 修改 / 移动一条条目。
    Upsert {
        /// 树第一次报告它时这条条目还不存在（上游 `created`）。
        created: bool,
        /// 树把它放到的父组；`None` 表示「树没有搬它」（上游 `parent === undefined`）。
        parent: Option<EntryParent>,
        /// 在父组里的下标（与 `parent` 一起才有意义）。
        position: usize,
        /// 相对报告时选项的逐键变化（在报告时收集；实时树可能异步滞后于文件）。
        changes: JournalChanges,
    },
}

/// 待落盘的 tree 侧改动表（对齐上游 `Map<string, JournalRecord>`）：**同 id 只存一条**，
/// 遍历按首次插入序。
///
/// 内部是记录的有序列表，但唯一性由类型自身保证：[`Journal::insert`] 对已存在的 id
/// **原地替换内容、保留原位置**（像 `Map.set`），新 id 追加到末尾；[`Journal::iter`] 是
/// [`route_journal`] 的遍历顺序。合并规则（上游 `mergeRecords`：同 id 保原位、created 后
/// 即删不留痕、旧 remove + 新 upsert → created=false）**归 Include 卡**，本类型只兜住
/// 「同 id 不会出现两条」——`route_journal` 因此不会对同一条目处理两遍。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Journal {
    records: Vec<(String, JournalRecord)>,
}

impl Journal {
    /// 空 journal。
    pub fn new() -> Self {
        Self::default()
    }

    /// 写入一条记录：已存在的 id 原地替换内容并保留原位置（像 `Map.set`），否则追加到末尾。
    pub fn insert(&mut self, id: impl Into<String>, record: JournalRecord) {
        let id = id.into();
        if let Some((_, slot)) = self
            .records
            .iter_mut()
            .find(|(existing, _)| *existing == id)
        {
            *slot = record;
        } else {
            self.records.push((id, record));
        }
    }

    /// 按 id 读记录。
    pub fn get(&self, id: &str) -> Option<&JournalRecord> {
        self.records
            .iter()
            .find(|(existing, _)| existing == id)
            .map(|(_, record)| record)
    }

    /// 按 id 取可变记录（同 id 只有一条，所以直接改这条即可）。
    ///
    /// 文件赢对账（D-M2-22）要从 `record.changes` 删掉冲突键、合并记录要改 `parent` / `created`
    /// 时走这里，不必 `get` → clone 整条 → `insert` 回写。
    pub fn get_mut(&mut self, id: &str) -> Option<&mut JournalRecord> {
        self.records
            .iter_mut()
            .find(|(existing, _)| existing == id)
            .map(|(_, record)| record)
    }

    /// 按 id 删除记录并返回被删的那条；没有这条 id 返回 `None`。
    pub fn remove(&mut self, id: &str) -> Option<JournalRecord> {
        let position = self
            .records
            .iter()
            .position(|(existing, _)| existing == id)?;
        Some(self.records.remove(position).1)
    }

    /// 按首次插入序遍历 `(id, 记录)`（`route_journal` 用同一个顺序）。
    pub fn iter(&self) -> impl Iterator<Item = (&str, &JournalRecord)> + '_ {
        self.records
            .iter()
            .map(|(id, record)| (id.as_str(), record))
    }

    /// 记录条数（同 id 只算一条）。
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// 是否没有任何记录。
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

impl FromIterator<(String, JournalRecord)> for Journal {
    fn from_iter<T: IntoIterator<Item = (String, JournalRecord)>>(iter: T) -> Self {
        let mut journal = Self::new();
        for (id, record) in iter {
            journal.insert(id, record);
        }
        journal
    }
}

/// 给每个条目（含嵌套 group 子条目）原地分配 id（上游 `ensureIds`）。
///
/// 只给缺 id（`None` 或空串）的条目分配；已有显式 id 不动。`group: true` 且 `config` 是数组
/// 时递归子条目（父组先拿到 id 再下钻）。`used` 是外部占用判定（比如已挂载条目的 id 集合）；
/// 本轮已分配的 id 与列表里已有的显式 id 也会避开，保证结果互不冲突。id 是 8 位十六进制。
///
/// 种子混入进程内调用计数与本切片的地址（`fresh_seed`），两次独立调用不会从同一串 id
/// 起步（对齐上游 `Math.random()` 的效果）；同一次调用内仍是确定的伪随机序列。
pub fn ensure_ids(entries: &mut [EntryOptions], used: &dyn Fn(&str) -> bool) {
    let mut used_set = HashSet::new();
    collect_explicit_ids(entries, &mut used_set);
    let mut seed = fresh_seed(entries.as_ptr() as usize);
    let _ = ensure_ids_list(entries, used, &mut used_set, &mut seed);
}

/// 给每个 patch 的 `insert` 条目（含嵌套 group 子条目）原地分配 id（上游 `ensureInsertIds`）。
///
/// 运行时改动要按 id 路由回被插入的条目，所以每个 `insert` 条目都必须带 id。`used` 是外部
/// 占用判定（比如树的 store / 已存在条目）；跨 patch 的显式 id 与本轮分配的 id 也会避开。
/// 与 [`ensure_ids`] 一样，种子混入进程内调用计数与切片地址（`fresh_seed`），独立调用不会
/// 得到同一串 id。
pub fn ensure_insert_ids(patches: &mut [PatchOptions], used: &dyn Fn(&str) -> bool) {
    let mut used_set = HashSet::new();
    for patch in patches.iter() {
        if let Some(entries) = patch.insert() {
            collect_explicit_ids(&entries, &mut used_set);
        }
    }
    let mut seed = fresh_seed(patches.as_ptr() as usize);
    for patch in patches.iter_mut() {
        if let Some(mut entries) = patch.insert() {
            let changed = ensure_ids_list(&mut entries, used, &mut used_set, &mut seed);
            if changed {
                let values = entries.into_iter().map(EntryOptions::into_value).collect();
                patch.set_key("insert", ConfigValue::array(values));
            }
        }
    }
}

/// 把 `patches` 组合到 `data` 的深克隆上，并建立归属索引（设计 §6.5 / §8.5 的
/// `apply_patches(data, patches, warn)`；算法唯一一份实现）。
///
/// `data` 不被修改；`patches` 会被修改一处 —— `config` 覆盖时 `ensure_ids` 生成的 id 落在
/// patch 自身（上游的 `ensureIds(target.config, ...)` 写在 `patches[index].config` 上）。
/// 告警走 `warn`（结构化 message + 字段；默认空实现是 [`no_warn`]）。
///
/// 返回 [`PatchResult`] —— 组合后的 `data` 与 [`PatchIndex`] 是唯一产出；没命中的 patch
/// 不拥有任何条目。
pub fn apply_patches(
    data: &[EntryOptions],
    patches: &mut [PatchOptions],
    warn: &Warn,
) -> PatchResult {
    let mut combined = deep_clone_entries(data);
    let mut index = IndexState::default();
    index.mount(&combined, &[], 0, EntryOwner::File);

    for (patch_index, patch) in patches.iter_mut().enumerate() {
        if let Some(insert_entries) = patch.insert() {
            let target_id = patch.id().filter(|id| !id.is_empty());
            let target = target_id.and_then(|id| {
                index
                    .entries
                    .get(id)
                    .cloned()
                    .and_then(|path| entry_at(&combined, &path).map(|entry| (path, entry)))
            });
            if let Some(id) = target_id {
                if target.is_none() {
                    emit_warn(warn, "patch insert: entry %C not found", &[id]);
                    continue;
                }
            }
            if let Some((_, target_entry)) = &target {
                if !target_entry.group() {
                    emit_warn(
                        warn,
                        "patch insert: entry %C is not a group",
                        &[target_id.unwrap_or("")],
                    );
                    continue;
                }
            }
            let inserted = deep_clone_entries(&insert_entries);
            match target {
                Some((target_path, mut target_entry)) => {
                    let mut children = match target_entry.config() {
                        Some(ConfigValue::Array(_)) => group_children(target_entry.config()),
                        _ => Vec::new(),
                    };
                    let offset = children.len();
                    children.extend(inserted.iter().cloned());
                    let values = children.into_iter().map(EntryOptions::into_value).collect();
                    target_entry.set_key("config", ConfigValue::array(values));
                    let updated = replace_entry_at(&mut combined, &target_path, target_entry);
                    debug_assert!(updated);
                    index.mount(
                        &inserted,
                        &target_path,
                        offset,
                        EntryOwner::Embedded {
                            index: patch_index,
                            key: EmbeddedSlot::Insert,
                        },
                    );
                }
                None => {
                    let offset = combined.len();
                    combined.extend(inserted.iter().cloned());
                    index.mount(
                        &inserted,
                        &[],
                        offset,
                        EntryOwner::Embedded {
                            index: patch_index,
                            key: EmbeddedSlot::Insert,
                        },
                    );
                }
            }
            continue;
        }

        let Some(id) = patch.id().filter(|id| !id.is_empty()) else {
            emit_warn(warn, "patch: id is required for non-insert patches", &[]);
            continue;
        };
        let target = index
            .entries
            .get(id)
            .cloned()
            .and_then(|path| entry_at(&combined, &path).map(|entry| (path, entry)));
        let Some((target_path, mut target_entry)) = target else {
            emit_warn(warn, "patch: entry %C not found", &[id]);
            continue;
        };
        if let Some(name) = patch.name().filter(|name| !name.is_empty()) {
            if Some(name) != target_entry.name() {
                emit_warn(
                    warn,
                    "patch: name mismatch for %C (expected %C, got %C), skipping",
                    &[id, target_entry.name().unwrap_or("undefined"), name],
                );
                continue;
            }
        }

        let overrides: Vec<(String, ConfigValue)> = match patch.as_object() {
            Some(object) => object
                .iter()
                .filter(|(key, _)| !matches!(*key, "id" | "insert" | "name"))
                .map(|(key, value)| (key.to_owned(), value.clone()))
                .collect(),
            None => Vec::new(),
        };
        let has_config = overrides.iter().any(|(key, _)| key == "config");

        // 替换 group 的 config 前先 unmount 旧子项：被替换掉的组子条目不再能被后续 patch 命中。
        if has_config && target_entry.group() {
            if let Some(old_children) = children_of(&target_entry) {
                index.unmount(&old_children);
            }
        }
        for (key, value) in &overrides {
            target_entry.set_key(key, value.clone());
        }
        {
            let overridden = index.keys.entry(id.to_owned()).or_default();
            for (key, _) in &overrides {
                overridden.insert(key.clone(), patch_index);
            }
        }

        if has_config
            && target_entry.group()
            && matches!(target_entry.config(), Some(ConfigValue::Array(_)))
        {
            let mut children = group_children(target_entry.config());
            // ids go on the patch itself, before the tree takes its own copy
            ensure_ids(&mut children, &|candidate| {
                index.entries.contains_key(candidate)
            });
            let patch_values: Vec<ConfigValue> = children
                .iter()
                .cloned()
                .map(EntryOptions::into_value)
                .collect();
            patch.set_key("config", ConfigValue::array(patch_values));
            let cloned_children = deep_clone_entries(&children);
            let target_values: Vec<ConfigValue> = cloned_children
                .iter()
                .cloned()
                .map(EntryOptions::into_value)
                .collect();
            target_entry.set_key("config", ConfigValue::array(target_values));
            let updated = replace_entry_at(&mut combined, &target_path, target_entry);
            debug_assert!(updated);
            index.mount(
                &cloned_children,
                &target_path,
                0,
                EntryOwner::Embedded {
                    index: patch_index,
                    key: EmbeddedSlot::Config,
                },
            );
        } else {
            let updated = replace_entry_at(&mut combined, &target_path, target_entry);
            debug_assert!(updated);
        }
    }

    PatchResult {
        data: combined,
        index: index.into_index(),
    }
}

/// L13 的组合导出：[`apply_patches`] 的再导出（同一份实现，不写第二份；D-M2-21）。
pub use apply_patches as apply_entry_patches;

/// 把 journal 的记录按归属分流（设计 §6.5 的 `route_journal` / S-PATCH-04）。
///
/// file 归属的记录改 `data`、patch 归属的记录改 `patches`（两者都就地改）。返回「是否改了
/// patch」。记录按 [`Journal`] 的首次插入序逐条处理（同 id 只有一条，见 [`Journal::insert`]）。
/// **只有拓扑变化会重算内部索引**：`Remove`、新增条目、以及记录带 `parent` 的搬迁；同位置的
/// 逐键改动不改条目位置 / 归属拓扑，不重算。
///
/// 内部在开头与每次重算时调用 [`apply_patches`]（告警传 [`no_warn`]，不重复输出 patch 告警）；
/// 与 `apply_patches` 一样，`config` 覆盖触发的 `ensure_ids` 会把生成的 id **顺带写进调用方的
/// `patches`**。**函数返回后调用方还要重新 [`apply_patches`] 重建对外的索引**（内部索引不回传，
/// 调用方原来那份已经过期）。`warn` 只用于搬运时找不到父组的告警。
pub fn route_journal(
    journal: &Journal,
    data: &mut Vec<EntryOptions>,
    patches: &mut [PatchOptions],
    warn: &Warn,
) -> bool {
    let initial_index = apply_patches(data, patches, &no_warn()).index;
    let mut state = RoutingState {
        data: data.clone(),
        patches: patches.to_vec(),
        index: initial_index,
    };
    let mut patched = false;

    for (id, record) in journal.iter() {
        match record {
            JournalRecord::Remove => {
                let owner = state.index.entry(id);
                let embedded = matches!(owner, EntryOwner::Embedded { .. });
                match owner {
                    EntryOwner::Embedded { index, key: slot } => {
                        let list = state
                            .patches
                            .get(index)
                            .and_then(|patch| read_patch_slot(patch, slot));
                        if let Some(mut list) = list {
                            if let Some(meta) = flatten_meta(&list).remove(id) {
                                detach_entry_at(&mut list, &meta.path);
                                if let Some(patch) = state.patches.get_mut(index) {
                                    write_patch_slot(patch, slot, list);
                                }
                            }
                        }
                    }
                    _ => {
                        if let Some(meta) = flatten_meta(&state.data).remove(id) {
                            detach_entry_at(&mut state.data, &meta.path);
                        }
                    }
                }
                if embedded {
                    patched = true;
                }
                state.reindex();
            }
            JournalRecord::Upsert {
                parent,
                position,
                changes,
                ..
            } => {
                let owner = state.index.entry(id);
                let embedded = matches!(owner, EntryOwner::Embedded { .. });
                let base = match owner {
                    EntryOwner::Embedded { index, .. } => state
                        .patches
                        .get(index)
                        .and_then(|patch| patch.id().map(str::to_owned)),
                    _ => None,
                };
                let current = match owner {
                    EntryOwner::Embedded { index, key: slot } => state
                        .patches
                        .get(index)
                        .and_then(|patch| read_patch_slot(patch, slot))
                        .and_then(|list| flatten_meta(&list).remove(id)),
                    _ => flatten_meta(&state.data).remove(id),
                };

                match current {
                    Some(meta) => {
                        let effective_parent = meta.parent.clone().or_else(|| base.clone());
                        let relocated = match parent {
                            Some(target) => !parent_matches(target, effective_parent.as_deref()),
                            None => false,
                        };
                        if relocated {
                            let mut options = match owner {
                                EntryOwner::Embedded { index, key: slot } => {
                                    match state
                                        .patches
                                        .get(index)
                                        .and_then(|patch| read_patch_slot(patch, slot))
                                    {
                                        Some(mut list) => {
                                            let removed = detach_entry_at(&mut list, &meta.path);
                                            if let Some(patch) = state.patches.get_mut(index) {
                                                write_patch_slot(patch, slot, list);
                                            }
                                            removed.unwrap_or(meta.options)
                                        }
                                        None => meta.options,
                                    }
                                }
                                _ => detach_entry_at(&mut state.data, &meta.path)
                                    .unwrap_or(meta.options),
                            };
                            apply_changes_to_entry(&mut options, changes);
                            let target_parent = match parent {
                                Some(EntryParent::Group(group)) => Some(group.as_str()),
                                _ => None,
                            };
                            if state.place_at(options, target_parent, *position, warn) {
                                patched = true;
                            }
                            if embedded {
                                patched = true;
                            }
                            state.reindex();
                        } else {
                            let mut current_options = meta.options;
                            let mut patch_changes: BTreeMap<usize, JournalChanges> =
                                BTreeMap::new();
                            for (key, change) in changes {
                                match state.index.key(id, key) {
                                    EntryOwner::Patch { index } => {
                                        patch_changes
                                            .entry(index)
                                            .or_default()
                                            .push((key.clone(), change.clone()));
                                    }
                                    _ => match change {
                                        Some(value) => {
                                            current_options.set_key(key, value.clone());
                                        }
                                        None => current_options.remove_key(key),
                                    },
                                }
                            }
                            match owner {
                                EntryOwner::Embedded { index, key: slot } => {
                                    let list = state
                                        .patches
                                        .get(index)
                                        .and_then(|patch| read_patch_slot(patch, slot));
                                    if let Some(mut list) = list {
                                        replace_entry_at(&mut list, &meta.path, current_options);
                                        if let Some(patch) = state.patches.get_mut(index) {
                                            write_patch_slot(patch, slot, list);
                                        }
                                    }
                                    patched = true;
                                }
                                _ => {
                                    replace_entry_at(&mut state.data, &meta.path, current_options);
                                }
                            }
                            if embedded {
                                patched = true;
                            }
                            for (patch_index, changes) in patch_changes {
                                if let Some(patch) = state.patches.get_mut(patch_index) {
                                    apply_changes_to_patch(patch, &changes);
                                    patched = true;
                                }
                            }
                        }
                    }
                    None => {
                        let mut options = EntryOptions::empty();
                        options.set_id(id);
                        apply_changes_to_entry(&mut options, changes);
                        let target_parent = match parent {
                            Some(EntryParent::Group(group)) => Some(group.as_str()),
                            _ => None,
                        };
                        if state.place_at(options, target_parent, *position, warn) {
                            patched = true;
                        }
                        state.reindex();
                    }
                }
            }
        }
    }

    let RoutingState {
        data: data_out,
        patches: patches_out,
        ..
    } = state;
    *data = data_out;
    for (target, source) in patches.iter_mut().zip(patches_out) {
        *target = source;
    }
    patched
}

const SEED_BASE: u64 = 0x9E37_79B9_7F4A_7C15;

/// 进程内递增的种子计数：让 `ensure_ids` / `ensure_insert_ids` 的独立调用（哪怕切片地址相同）
/// 也从不同起点开始，不出现两串一模一样的匿名 id。
static SEED_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 把调用上下文混进随机种子：常量底 × 进程内调用计数 × 切片地址（都是公开可得的上下文，不碰
/// 外部熵源）。
fn fresh_seed(context: usize) -> u64 {
    let turn = SEED_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mixed =
        SEED_BASE ^ turn.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (context as u64).rotate_left(17);
    if mixed == 0 {
        SEED_BASE
    } else {
        mixed
    }
}

fn emit_warn(warn: &Warn, message: &str, fields: &[&str]) {
    (warn)(message, fields);
}

pub(crate) fn parent_matches(target: &EntryParent, effective: Option<&str>) -> bool {
    match target {
        EntryParent::Root => effective.is_none(),
        EntryParent::Group(group) => effective == Some(group.as_str()),
    }
}

/// 深克隆一份 entry 列表（`ConfigValue` 的 `Rc` 共享节点在克隆内部保持共享，与输入脱钩）。
fn deep_clone_entries(entries: &[EntryOptions]) -> Vec<EntryOptions> {
    let mut memo = HashMap::new();
    entries
        .iter()
        .map(|entry| EntryOptions::from_value(deep_clone_value(entry.value(), &mut memo)))
        .collect()
}

fn deep_clone_value(value: &ConfigValue, memo: &mut HashMap<usize, ConfigValue>) -> ConfigValue {
    match value {
        ConfigValue::Array(items) => {
            if let Some(id) = value.identity() {
                if let Some(existing) = memo.get(&id) {
                    return existing.clone();
                }
            }
            let cloned = ConfigValue::array(
                items
                    .iter()
                    .map(|item| deep_clone_value(item, memo))
                    .collect(),
            );
            if let Some(id) = value.identity() {
                memo.insert(id, cloned.clone());
            }
            cloned
        }
        ConfigValue::Object(object) => {
            if let Some(id) = value.identity() {
                if let Some(existing) = memo.get(&id) {
                    return existing.clone();
                }
            }
            let mut cloned_object = ConfigObject::new();
            for (key, item) in object.iter() {
                cloned_object.insert(key, deep_clone_value(item, memo));
            }
            let cloned = ConfigValue::object(cloned_object);
            if let Some(id) = value.identity() {
                memo.insert(id, cloned.clone());
            }
            cloned
        }
        _ => value.clone(),
    }
}

/// `group: true` 且 `config` 是数组时给出子条目列表（mount 的向下递归条件；
/// 与上游 `options.group && Array.isArray(options.config)` 一致）。
fn children_of(options: &EntryOptions) -> Option<Vec<EntryOptions>> {
    if !options.group() {
        return None;
    }
    match options.config() {
        Some(ConfigValue::Array(_)) => Some(group_children(options.config())),
        _ => None,
    }
}

fn set_children(options: &mut EntryOptions, children: Vec<EntryOptions>) {
    let values = children.into_iter().map(EntryOptions::into_value).collect();
    options.set_key("config", ConfigValue::array(values));
}

fn entry_at(entries: &[EntryOptions], path: &[usize]) -> Option<EntryOptions> {
    let (&first, rest) = path.split_first()?;
    let entry = entries.get(first)?;
    if rest.is_empty() {
        return Some(entry.clone());
    }
    let children = children_of(entry)?;
    entry_at(&children, rest)
}

pub(crate) fn replace_entry_at(
    entries: &mut [EntryOptions],
    path: &[usize],
    value: EntryOptions,
) -> bool {
    let Some((&first, rest)) = path.split_first() else {
        return false;
    };
    let Some(entry) = entries.get_mut(first) else {
        return false;
    };
    if rest.is_empty() {
        *entry = value;
        return true;
    }
    let Some(mut children) = children_of(entry) else {
        return false;
    };
    if !replace_entry_at(&mut children, rest, value) {
        return false;
    }
    set_children(entry, children);
    true
}

pub(crate) fn detach_entry_at(
    entries: &mut Vec<EntryOptions>,
    path: &[usize],
) -> Option<EntryOptions> {
    let (&first, rest) = path.split_first()?;
    if rest.is_empty() {
        if first >= entries.len() {
            return None;
        }
        return Some(entries.remove(first));
    }
    let entry = entries.get_mut(first)?;
    let mut children = children_of(entry)?;
    let removed = detach_entry_at(&mut children, rest)?;
    set_children(entry, children);
    Some(removed)
}

fn find_entry_path(entries: &[EntryOptions], id: &str) -> Option<Vec<usize>> {
    for (position, entry) in entries.iter().enumerate() {
        if entry.id() == Some(id) {
            return Some(vec![position]);
        }
        if let Some(children) = children_of(entry) {
            if let Some(rest) = find_entry_path(&children, id) {
                let mut path = vec![position];
                path.extend(rest);
                return Some(path);
            }
        }
    }
    None
}

/// 打平一条 entry 的归属 / 位置（上游 `journal.ts` 的 `flatten` / `FlatEntry` 等价物，S-FS-02 的
/// record / merge / reconcile 接同一份形状）。
///
/// 这是某一刻列表的快照：
/// - `path` 里的下标在列表增删后失效（用完即弃，见字段说明）；
/// - `options` 是克隆，不随后续改动回写（需要改条目时拿 id 重新定位）。
///
/// - `parent`：条目所在组的 id；顶层条目为 `None`（对齐上游 `flatten(list, null)`）。
/// - `options`：该条目当前的选项克隆（`ConfigValue` 仍共享节点）。
/// - `path`：从容器列表根到该条目的下标路径；最后一段就是它在所属列表里的位置
///   （`position`），前面几段是外层 group 的下标。
#[derive(Clone, Debug)]
pub struct FlatMeta {
    /// 条目所在组的 id（顶层为 `None`）。
    pub parent: Option<String>,
    /// 该条目当前的选项克隆。
    pub options: EntryOptions,
    /// 从容器列表根到该条目的下标路径（最后一段是所属列表里的位置）。
    ///
    /// 这是**打平那一刻的下标快照**：列表一旦增删（`route_journal` 的 detach / place / 新增），
    /// 后面的下标就会失效，只能当次操作内**用完即弃**，不要跨记录或跨轮缓存。
    pub(crate) path: Vec<usize>,
}

/// 把一份 entry 列表（含 `group: true` 且 `config` 是数组的嵌套子项）按 id 打平（上游
/// `journal.ts` 的 `flatten`）。
///
/// 只收有非空显式 id 的条目（对齐上游 `if (options.id)`）；同 id 出现多次时后遍历到的覆盖先
/// 遍历到的（上游也按 Map.set 覆盖）。Include 卡的 record / merge / reconcile 应复用这里的
/// 形状与遍历口径，不另写一份。
pub fn flatten_meta(entries: &[EntryOptions]) -> HashMap<String, FlatMeta> {
    let mut result = HashMap::new();
    let mut path = Vec::new();
    flatten_meta_into(entries, None, &mut path, &mut result);
    result
}

fn flatten_meta_into(
    entries: &[EntryOptions],
    parent: Option<&str>,
    path: &mut Vec<usize>,
    result: &mut HashMap<String, FlatMeta>,
) {
    for (position, options) in entries.iter().enumerate() {
        path.push(position);
        if let Some(id) = options.id().filter(|id| !id.is_empty()) {
            result.insert(
                id.to_owned(),
                FlatMeta {
                    parent: parent.map(str::to_owned),
                    options: options.clone(),
                    path: path.clone(),
                },
            );
        }
        if let Some(children) = children_of(options) {
            let group_id = options.id().filter(|id| !id.is_empty());
            flatten_meta_into(&children, group_id, path, result);
        }
        path.pop();
    }
}

fn insert_into_entry_children(
    entries: &mut [EntryOptions],
    parent_id: &str,
    position: usize,
    options: EntryOptions,
    require_group: bool,
) -> bool {
    let Some(path) = find_entry_path(entries, parent_id) else {
        return false;
    };
    let Some(entry) = entry_at(entries, &path) else {
        return false;
    };
    if require_group && !entry.group() {
        return false;
    }
    match entry.config() {
        None | Some(ConfigValue::Null) | Some(ConfigValue::Array(_)) => {}
        Some(_) => return false,
    }
    insert_at_entry_children(entries, &path, position, options)
}

fn insert_at_entry_children(
    entries: &mut [EntryOptions],
    path: &[usize],
    position: usize,
    options: EntryOptions,
) -> bool {
    let Some((&first, rest)) = path.split_first() else {
        return false;
    };
    let Some(entry) = entries.get_mut(first) else {
        return false;
    };
    if rest.is_empty() {
        let mut children = match entry.config() {
            None | Some(ConfigValue::Null) => Vec::new(),
            Some(ConfigValue::Array(_)) => group_children(entry.config()),
            Some(_) => return false,
        };
        let position = position.min(children.len());
        children.insert(position, options);
        set_children(entry, children);
        return true;
    }
    let Some(mut children) = children_of(entry) else {
        return false;
    };
    if !insert_at_entry_children(&mut children, rest, position, options) {
        return false;
    }
    set_children(entry, children);
    true
}

pub(crate) fn place_in_data(
    data: &mut Vec<EntryOptions>,
    options: EntryOptions,
    parent: Option<&str>,
    position: usize,
) -> bool {
    match parent {
        None => {
            let position = position.min(data.len());
            data.insert(position, options);
            true
        }
        Some(parent_id) => insert_into_entry_children(data, parent_id, position, options, true),
    }
}

fn place_in_patch_children(
    patches: &mut [PatchOptions],
    index: &PatchIndex,
    parent_id: &str,
    options: &EntryOptions,
    position: usize,
) -> bool {
    match index.key(parent_id, "config") {
        EntryOwner::File => false,
        EntryOwner::Patch { index: patch_index } => {
            let Some(patch) = patches.get_mut(patch_index) else {
                return false;
            };
            let Some(mut list) = read_patch_slot(patch, EmbeddedSlot::Config) else {
                return false;
            };
            let position = position.min(list.len());
            list.insert(position, options.clone());
            write_patch_slot(patch, EmbeddedSlot::Config, list);
            true
        }
        EntryOwner::Embedded {
            index: patch_index,
            key: slot,
        } => {
            let Some(patch) = patches.get_mut(patch_index) else {
                return false;
            };
            let Some(mut list) = read_patch_slot(patch, slot) else {
                return false;
            };
            if !insert_into_entry_children(&mut list, parent_id, position, options.clone(), false) {
                return false;
            }
            write_patch_slot(patch, slot, list);
            true
        }
    }
}

fn read_patch_slot(patch: &PatchOptions, slot: EmbeddedSlot) -> Option<Vec<EntryOptions>> {
    match patch.get(slot.key_name()) {
        Some(ConfigValue::Array(items)) => Some(
            items
                .iter()
                .cloned()
                .map(EntryOptions::from_value)
                .collect(),
        ),
        _ => None,
    }
}

fn write_patch_slot(patch: &mut PatchOptions, slot: EmbeddedSlot, list: Vec<EntryOptions>) {
    let values = list.into_iter().map(EntryOptions::into_value).collect();
    patch.set_key(slot.key_name(), ConfigValue::array(values));
}

pub(crate) fn apply_changes_to_entry(options: &mut EntryOptions, changes: &JournalChanges) {
    for (key, change) in changes {
        match change {
            Some(value) => options.set_key(key, value.clone()),
            None => options.remove_key(key),
        }
    }
}

fn apply_changes_to_patch(patch: &mut PatchOptions, changes: &JournalChanges) {
    for (key, change) in changes {
        match change {
            Some(value) => patch.set_key(key, value.clone()),
            None => patch.remove_key(key),
        }
    }
}

fn collect_explicit_ids(entries: &[EntryOptions], used: &mut HashSet<String>) {
    for entry in entries {
        if let Some(id) = entry.id().filter(|id| !id.is_empty()) {
            used.insert(id.to_owned());
        }
        if let Some(children) = children_of(entry) {
            collect_explicit_ids(&children, used);
        }
    }
}

fn ensure_ids_list(
    entries: &mut [EntryOptions],
    used: &dyn Fn(&str) -> bool,
    used_set: &mut HashSet<String>,
    seed: &mut u64,
) -> bool {
    let mut changed = false;
    for entry in entries.iter_mut() {
        if entry.id().is_none_or(|id| id.is_empty()) {
            let id = loop {
                let candidate = format!("{:08x}", next_random(seed));
                if !used_set.contains(&candidate) && !used(&candidate) {
                    used_set.insert(candidate.clone());
                    break candidate;
                }
            };
            entry.set_id(&id);
            changed = true;
        }
        if entry.group() {
            if let Some(mut children) = children_of(entry) {
                if ensure_ids_list(&mut children, used, used_set, seed) {
                    set_children(entry, children);
                    changed = true;
                }
            }
        }
    }
    changed
}

#[derive(Default)]
struct IndexState {
    entries: HashMap<String, Vec<usize>>,
    owners: HashMap<String, EntryOwner>,
    keys: HashMap<String, HashMap<String, usize>>,
}

impl IndexState {
    fn mount(&mut self, list: &[EntryOptions], base: &[usize], offset: usize, owner: EntryOwner) {
        for (position, options) in list.iter().enumerate() {
            let mut path = base.to_vec();
            path.push(offset + position);
            if let Some(id) = options.id().filter(|id| !id.is_empty()) {
                self.entries.insert(id.to_owned(), path.clone());
                self.owners.insert(id.to_owned(), owner);
                // earlier overrides were aimed at the entry this one replaces
                self.keys.remove(id);
            }
            if let Some(children) = children_of(options) {
                self.mount(&children, &path, 0, owner);
            }
        }
    }

    fn unmount(&mut self, list: &[EntryOptions]) {
        for options in list {
            if let Some(id) = options.id().filter(|id| !id.is_empty()) {
                self.entries.remove(id);
                self.owners.remove(id);
                self.keys.remove(id);
            }
            if let Some(children) = children_of(options) {
                self.unmount(&children);
            }
        }
    }

    fn into_index(self) -> PatchIndex {
        PatchIndex {
            owners: self.owners,
            keys: self.keys,
        }
    }
}

struct RoutingState {
    data: Vec<EntryOptions>,
    patches: Vec<PatchOptions>,
    index: PatchIndex,
}

impl RoutingState {
    fn reindex(&mut self) {
        let Self {
            data,
            patches,
            index,
        } = self;
        *index = apply_patches(data, patches, &no_warn()).index;
    }

    /// 上游 `placeAt`：父组由 patch 供给就改 patch 里的列表（返回 `true`，表示改了 patch），
    /// 否则落进 `data`（返回 `false`）；父组找不到就告警。
    fn place_at(
        &mut self,
        options: EntryOptions,
        parent: Option<&str>,
        position: usize,
        warn: &Warn,
    ) -> bool {
        let option_id = options.id().unwrap_or("").to_owned();
        if let Some(parent_id) = parent {
            if place_in_patch_children(
                &mut self.patches,
                &self.index,
                parent_id,
                &options,
                position,
            ) {
                return true;
            }
        }
        if place_in_data(&mut self.data, options, parent, position) {
            return false;
        }
        let parent_field = parent.unwrap_or("null");
        emit_warn(
            warn,
            "cannot place entry %C: group %C not found",
            &[option_id.as_str(), parent_field],
        );
        false
    }
}
