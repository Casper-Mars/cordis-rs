//! entry 选项、选项校验与 entry 节点（设计 §6.3 / §8.1 / §8.2、API-15；账本 L1、L2、P11）。
//!
//! 本模块分两层：
//!
//! - **选项与校验**：[`EntryOptions`] 是「从文件 / patch 来的一行 entry 选项」的**原始对象形状**
//!   （[`ConfigValue`] 的插入序对象：字段按访问器读，未知字段原样保留）。它刻意不做强类型字段
//!   ——文件里的选项未类型化，非法值（`disabled: 'yes'`、`isolate: {svc: 1}`）必须在进树前就能被
//!   表示出来，再由 [`validate_options`] 逐条拒绝（失败由 [`EntryValidationError`] 报告，
//!   形状对齐 dsh 的 `formatIssues` / `Locate`，与值校验的 `ValidationError` 不合并，S18）。
//! - **entry 节点**：[`Entry`] 持有自己的上下文（带 [`ENTRY_KEY`] 注解，父链由 `ScopeCell` 的父
//!   覆盖指到所在 [`EntryGroup`] 的上下文）、选项、fiber 与嵌套部件（`subgroup` / `subtree`）。
//!   `disabled` 沿父链判定（`group` 自身恒不 disabled）；`inject` 由 entry 的插件 fiber 依赖表
//!   合并（见 [`crate::tree`] 的 `internal/plugin` 接缝）；停用 / 移除时的 fiber 收尾在
//!   `Entry::dispose_fiber`（先反注册由所属组做，见 [`crate::tree`]）。
//! - **isolate / intercept 的 entry 级接线**（L4、S-LD-09；[`crate::isolation`]）：`update` 时按选项
//!   换 [`ScopeCell`] 上的两张表（`isolate: true` 是 entry 私有 realm、字符串是共享 label，
//!   `intercept` 是一层按服务名给的配置值）；换表后已存在的子上下文 / fiber 立刻看见新表；
//!   **标签变了且旧标签上确有实现（当前实现搬不走）** 时记一条 `expected service <name> to be
//!   implemented` 的 warn（对上游 `isolate.ts:110-117` 的 M2 近似；没人 provide 过就不告警）。
//!   entry 被移除时释放 realm 引用（共享 realm 没人引用就回收）；跨树移动时归属一起转移到目标树。
//! - **group 子树**（L5；[`crate::group`]）：`update` 对 `group: true` 的 entry 按新选项重排子项
//!   （父组 disabled → 子项一起停），组自己的 fiber 不重启。
//! - **错误码**（设计 §7.3）：选项校验失败→`loader.entry_invalid`（[`EntryValidationError::to_cordis_error`]），
//!   `name` 解析不到→`loader.module_not_found`（[`Entry::last_error`] / [`Entry::error_code`]）。
//!
//! - **更新判定**（§8.2 的第 1–7 步，[`Entry::update`]）：没变就返回；`disabled` 沿父链 → 停 fiber；
//!   只差 volatile 字段（changes 恰为 `["config"]`、fiber `Active`、ctx 父指针没换过、
//!   `equal_except_volatile` 成立）→ 只落 raw、`Entry::commit_volatile` 提交引用（K11 三条硬
//!   规则）不重挂；其余走 `loader/partial-dispose` + `loader/patch-context`（换父指针 / 换覆盖表 /
//!   按需刷依赖）再 `fiber.update(config, no_save)`；没有 fiber 走 `init`。
//! - **重装入口**（API-26；D-M3-07 / D-M3-17）：`Entry::reload` 用当前选项把一条 entry 重挂一次
//!   （`EntryTree::reload_entry` / `reload_entry_with` 转发到它）：取产物 → 发
//!   `loader/partial-dispose`（`active = true`）→ 摘根 fiber 句柄再停掉旧实例 → 走 [`Entry::update`]
//!   第 7 步那同一个 `Entry::init`（把这个工厂传进去）→ 等新实例收敛；[`Entry::current_factory`]
//!   读回当前实例用的那个工厂。
//! - **配置值校验错误的源位置**（[`Entry::trace_validation`]）：`invalid config:` 标题 + 点分路径 +
//!   `file:line:col`（位置经 `set_entry_source` 接缝）；没有源位置时原样返回。
//!
//! 边界：本模块不做配置值校验本身（那是 `cordis_core::schema` 的 `ValidationError`），也不做
//! `internal/commit` 的回写与 `internal/update` 的 reload 日志（那两件挂在 Loader 侧，
//! [`crate::loader`]）；8 分支自 dispose 与 `unload` 日志在 [`crate::tree`] 的 `internal/plugin`
//! teardown 监听里（`register_entry_plugin_hook` / `self_dispose`）。

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use cordis_core::schema::{equal_except_volatile, PathSeg as ValuePathSeg, ValidationError};
use cordis_core::{
    ConfigPath, Context, ContextKey, CordisError, ErrorCode, EventScope, Fiber, FiberState, Label,
    ScopeCell, ServiceName,
};
use serde_json::Value;

use crate::events;
use crate::group::group_children;
use crate::isolation::{self, RealmSlot, Realms};
use crate::locate::Locate;
use crate::observer::EntryPhase;
use crate::resolve::{PluginFactory, ResolveError};
use crate::tree::{EntryGroup, EntryTree, ReloadOutcome, TreeError};
use crate::value::{ConfigObject, ConfigValue};
use crate::yaml::{PathSeg, SourceLocation};

/// entry 上下文上的标记（D-M2-14）：存的是 [`Weak<Entry>`]，避免
/// `Entry → ctx → 注解 → Entry` 的强环。
///
/// 读法见 [`entry_of`]（沿父链最近的 entry）与 [`crate::tree`] 的内部「直接父上下文」判定。
pub static ENTRY_KEY: ContextKey<Weak<Entry>> = ContextKey::new();

/// 树 / entry 上下文上的 base 路径（`Rc<PathBuf>`；D-M2-14）。
///
/// 树在自己的上下文上写它；entry 的上下文沿父链继承（entry 跨树移动后随之变化）。
pub static BASE_URL_KEY: ContextKey<PathBuf> = ContextKey::new();

/// 取上下文上最近的 entry 注解（沿父链 / 父覆盖）。
pub fn entry_of(ctx: &Context) -> Option<Rc<Entry>> {
    ctx.annotation(ENTRY_KEY).and_then(|weak| (*weak).upgrade())
}

/// 取上下文上最近的 base 路径注解。
pub fn base_url_of(ctx: &Context) -> Option<Rc<PathBuf>> {
    ctx.annotation(BASE_URL_KEY)
}

/// 只认「这个上下文自己就是 entry 上下文」的 entry 注解（不把祖先上的注解算进来）。
///
/// 给 `internal/plugin` 的 inject 合并用：entry 的根 fiber 的父上下文正是 entry 自己的 ctx；
/// entry 的子插件 fiber 的父上下文只是沿父链继承了同一个注解，不能当成 entry 的根 fiber。
pub(crate) fn direct_entry_of(ctx: &Context) -> Option<Rc<Entry>> {
    let own = ctx.annotation(ENTRY_KEY)?;
    if let Some(parent) = ctx.parent() {
        if let Some(inherited) = parent.annotation(ENTRY_KEY) {
            if Rc::ptr_eq(&own, &inherited) {
                return None;
            }
        }
    }
    (*own).upgrade()
}

/// `EntryOptions` 的 `inject` 形状（设计 §6.3）：服务名数组或「服务名 → 拦截配置」对象。
///
/// M2 只把**服务名**合并进 fiber 的依赖表；对象里的配置（如 `{ loader: { await: true } }`）
/// 由后续 Loader 的 `await` 拦截消费（S-LD-08 的等待语义归后续实现）。
#[derive(Clone, Copy, Debug)]
pub enum InjectSpec<'a> {
    /// 服务名数组（元素是字符串）。
    List(&'a [ConfigValue]),
    /// 服务名 → 配置的对象。
    Map(&'a ConfigObject),
}

impl<'a> InjectSpec<'a> {
    /// 这份 inject 声明的全部服务名（数组元素只取字符串；对象的键就是服务名）。
    pub fn names(&self) -> Vec<&'a str> {
        match self {
            Self::List(items) => items
                .iter()
                .filter_map(|item| match item {
                    ConfigValue::Str(text) => Some(text.as_ref()),
                    _ => None,
                })
                .collect(),
            Self::Map(object) => object.keys().collect(),
        }
    }
}

/// 一行 entry 的选项（设计 §6.3）：与 dsh 的 `EntryOptions` 一一对应，未知字段原样保留。
///
/// Rust 映射：以原始对象形状承载（`id` / `name` / `config` / `group` / `disabled` / `inject` /
/// `isolate` / `intercept` 是已知键，其余键就是设计表里的 `extra`——保序、原样保留）。字段按
/// 访问器读；写入走 [`EntryOptions::set_key`] / [`EntryOptions::set_id`] / [`EntryOptions::merge`]
/// 这类保留未知键的操作。等值按对象键序无关比较。
#[derive(Clone, Debug, PartialEq)]
pub struct EntryOptions {
    value: ConfigValue,
}

impl EntryOptions {
    /// 一条空选项对象（`{}`）。
    pub fn empty() -> Self {
        Self {
            value: ConfigValue::object(ConfigObject::new()),
        }
    }

    /// 从一个任意配置值造选项（可能是非对象；校验时由 [`validate_options`] 报
    /// `entry must be an object`）。
    pub fn from_value(value: ConfigValue) -> Self {
        Self { value }
    }

    /// 从 `serde_json::Value` 造选项（边界转换显式，`ConfigValue::from_json`）。
    pub fn from_json(value: &Value) -> Self {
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

    /// 选项对象本身；非对象返回 `None`。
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

    /// 写 `id`：放到对象最前（对齐 dsh `ensureId` 的 `{ id, ...rest }`），其余键保序。
    pub fn set_id(&mut self, id: &str) {
        let ConfigValue::Object(object) = &self.value else {
            return;
        };
        let mut next = ConfigObject::new();
        next.insert("id", ConfigValue::str(id));
        for (name, value) in object.iter() {
            if name != "id" {
                next.insert(name, value.clone());
            }
        }
        self.value = ConfigValue::object(next);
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

    /// `group` 是否为 `true`（非布尔按 `false`；校验会拒绝非布尔）。
    pub fn group(&self) -> bool {
        matches!(self.get("group"), Some(ConfigValue::Bool(true)))
    }

    /// `disabled` 是否为 `true`（只认布尔；校验会拒绝非布尔）。
    pub fn disabled(&self) -> bool {
        matches!(self.get("disabled"), Some(ConfigValue::Bool(true)))
    }

    /// `inject` 的形状（数组或对象；其它形状返回 `None`）。
    pub fn inject(&self) -> Option<InjectSpec<'_>> {
        match self.get("inject") {
            Some(ConfigValue::Array(items)) => Some(InjectSpec::List(items)),
            Some(ConfigValue::Object(object)) => Some(InjectSpec::Map(object)),
            _ => None,
        }
    }

    /// `inject` 的服务名列表（数组元素字符串 / 对象键；非法形状给空）。
    pub fn inject_names(&self) -> Vec<&str> {
        self.inject().map(|spec| spec.names()).unwrap_or_default()
    }

    /// `isolate` 表（对象；值只允许 `true` 或字符串，由校验保证）。
    pub fn isolate(&self) -> Option<&ConfigObject> {
        match self.get("isolate") {
            Some(ConfigValue::Object(object)) => Some(object),
            _ => None,
        }
    }

    /// `intercept` 表（对象）。
    pub fn intercept(&self) -> Option<&ConfigObject> {
        match self.get("intercept") {
            Some(ConfigValue::Object(object)) => Some(object),
            _ => None,
        }
    }

    /// 未知字段（设计表的 `extra`）：已知键以外、保序保留的那些键。
    pub fn extra(&self) -> ConfigObject {
        let mut extra = ConfigObject::new();
        let Some(object) = self.as_object() else {
            return extra;
        };
        for (key, value) in object.iter() {
            if !is_known_key(key) {
                extra.insert(key, value.clone());
            }
        }
        extra
    }

    /// 合并一份局部选项：`null` 删键，其余覆盖（对齐 dsh 的 `Entry.merge`）。
    ///
    /// 目标不是对象时不做（上游的 target 恒为对象；非对象选项在进树前就会被校验拒绝）。
    pub fn merge(&mut self, patch: &EntryOptions) {
        let merged = {
            let (Some(current), Some(patch)) = (self.as_object(), patch.as_object()) else {
                return;
            };
            let mut merged = ConfigObject::new();
            for (key, value) in current.iter() {
                match patch.get(key) {
                    Some(ConfigValue::Null) => {}
                    Some(replacement) => {
                        merged.insert(key, replacement.clone());
                    }
                    None => {
                        merged.insert(key, value.clone());
                    }
                }
            }
            for (key, value) in patch.iter() {
                if current.contains_key(key) || matches!(value, ConfigValue::Null) {
                    continue;
                }
                merged.insert(key, value.clone());
            }
            merged
        };
        self.value = ConfigValue::object(merged);
    }

    /// 去掉指定键（`update` 的局部选项不允许改 `id` / `name`，对齐 dsh 的
    /// `Omit<EntryOptions, 'id' | 'name'>`）。
    pub fn strip_keys(&mut self, keys: &[&str]) {
        let ConfigValue::Object(object) = &self.value else {
            return;
        };
        let mut next = ConfigObject::new();
        for (name, value) in object.iter() {
            if !keys.contains(&name) {
                next.insert(name, value.clone());
            }
        }
        self.value = ConfigValue::object(next);
    }

    /// 按写回顺序重排顶层键：`id`、`name` 在前，其余按字典序，`config` 最后（dsh `sortKeys`）。
    pub fn sort_keys(&mut self) {
        let sorted = {
            let Some(object) = self.as_object() else {
                return;
            };
            let mut next = ConfigObject::new();
            for key in ["id", "name"] {
                if let Some(value) = object.get(key) {
                    next.insert(key, value.clone());
                }
            }
            let mut rest: Vec<(&str, &ConfigValue)> = object
                .iter()
                .filter(|(key, _)| !matches!(*key, "id" | "name" | "config"))
                .collect();
            rest.sort_by_key(|(left, _)| *left);
            for (key, value) in rest {
                next.insert(key, value.clone());
            }
            if let Some(value) = object.get("config") {
                next.insert("config", value.clone());
            }
            next
        };
        self.value = ConfigValue::object(sorted);
    }
}

impl From<ConfigValue> for EntryOptions {
    fn from(value: ConfigValue) -> Self {
        Self::from_value(value)
    }
}

/// 已知的选项键（[`EntryOptions::extra`] 与排键用）。
fn is_known_key(key: &str) -> bool {
    matches!(
        key,
        "id" | "name" | "config" | "group" | "disabled" | "inject" | "isolate" | "intercept"
    )
}

/// 一条被拒绝的 entry 选项（设计 §7.3 / 账本 L1）：消息主体 + 选项路径。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    /// 消息主体（沿用 dsh 的英文原文）。
    pub message: String,
    /// 从 entry 选项根到被拒值的路径；根自身为空。
    pub path: Vec<PathSeg>,
}

/// 选项校验失败（`EntryValidationError`，设计 §7.3）；`issues` 列出每一条被拒的选项。
///
/// 与配置**值**校验的 `cordis_core::schema::ValidationError` 是两套形状，**不合并**（S18）：
/// 这里管「配置行的选项不合法」（校验先于树变更、树不变），那边管「配置值不合法」。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryValidationError {
    /// 失败列表（至少一条）。
    pub issues: Vec<Issue>,
}

impl EntryValidationError {
    /// 用失败列表造一个错误。
    pub fn new(issues: Vec<Issue>) -> Self {
        Self { issues }
    }

    /// 带 `Locate` 的格式化文本（`invalid entry options:` 标题；位置由调用方按路径查）。
    pub fn format(&self, locate: Option<&Locate<'_>>) -> String {
        format_issues("invalid entry options", &self.issues, locate)
    }

    /// 转成统一的 `CordisError`：码是 `loader.entry_invalid`（设计 §7.3），`message` 是带标题的
    /// issue 列表，`details` 逐条给「消息 + 选项路径 +（有 `Locate` 时）源位置」。
    ///
    /// 校验失败**先于**任何树变更（L1 的边界），所以拿到这个错误时树还是原样。
    pub fn to_cordis_error(&self, locate: Option<&Locate<'_>>) -> CordisError {
        let mut error = CordisError::new(ErrorCode::LoaderEntryInvalid, self.format(locate));
        for issue in &self.issues {
            let path = format_option_path(&issue.path);
            let location = locate.and_then(|locate| locate(&issue.path));
            error = error.with_detail(format_issue(
                &issue.message,
                location.as_ref(),
                if path.is_empty() { None } else { Some(&path) },
            ));
        }
        error
    }
}

impl From<EntryValidationError> for CordisError {
    fn from(value: EntryValidationError) -> Self {
        // 没有 Locate 时只带选项路径（位置归调用方用 `to_cordis_error` 补）。
        value.to_cordis_error(None)
    }
}

impl fmt::Display for EntryValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.format(None))
    }
}

impl std::error::Error for EntryValidationError {}

/// 把一条路径按 dsh 的 `path.map(String).join('.')` 打成点分文本。
pub fn format_option_path(path: &[PathSeg]) -> String {
    path.iter()
        .map(|segment| match segment {
            PathSeg::Key(key) => key.to_string(),
            PathSeg::Index(index) => index.to_string(),
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// 一条 issue 的列表项（对齐 dsh 的 `formatIssue`）：`  - message (at path, file:line:col)`。
pub fn format_issue(
    message: &str,
    location: Option<&SourceLocation>,
    path: Option<&str>,
) -> String {
    let path_text = path.filter(|text| !text.is_empty());
    let location_text = location.map(|location| location.to_string());
    let where_text = [path_text.map(str::to_owned), location_text]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
    if where_text.is_empty() {
        format!("  - {message}")
    } else {
        format!("  - {message} (at {where_text})")
    }
}

/// 带标题的 issue 列表（对齐 dsh 的 `formatIssues`）：`title:\n  - ...`。
///
/// `locate` 是 [`crate::locate::Locate`] 的形状：把选项路径映射到源位置；`None` 时只打路径。
pub fn format_issues(title: &str, issues: &[Issue], locate: Option<&Locate<'_>>) -> String {
    let lines = issues
        .iter()
        .map(|issue| {
            let path = format_option_path(&issue.path);
            let location = locate.and_then(|locate| locate(&issue.path));
            format_issue(
                &issue.message,
                location.as_ref(),
                if path.is_empty() { None } else { Some(&path) },
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{title}:\n{lines}")
}

/// 校验 entry 选项（设计 §6.3 / L1；行为断言 S-LD-01）。
///
/// 返回 `Vec<Issue>`（**不抛错**）：空表示合法。约束逐条对齐 dsh 的 `validateOptions`：
///
/// - `id`：给了就必须是字符串（显式 `id` 可含 `:`，P11；空串由 `ensure_id` 当缺省处理）；
/// - `name`：**必填**字符串；
/// - `group`：布尔；`true` 时 `config` 必填且必须是数组（组员的 entry 列表）；
/// - `disabled`：只认布尔（`!!js` 在 YAML 层就拒绝，D9 / L8，不进这里）；
/// - `inject`：数组（元素必须是字符串）或对象；
/// - `isolate`：对象；每个值只能是 `true` 或字符串；
/// - `intercept`：对象；
/// - `deep` 时递归校验 `group: true` 的 `config` 子条目，路径前缀 `config, <i>`。
///
/// **调用方必须先校验再改树**：本函数不碰任何树状态，失败时树保持原样（L1 的边界）。
pub fn validate_options(options: &EntryOptions, deep: bool) -> Vec<Issue> {
    if options.as_object().is_none() {
        return vec![Issue {
            message: "entry must be an object".to_owned(),
            path: Vec::new(),
        }];
    }
    let mut issues = Vec::new();
    check_field(options, "id", "a string", is_string, false, &mut issues);
    check_field(options, "name", "a string", is_string, true, &mut issues);
    check_field(
        options,
        "group",
        "a boolean",
        is_boolean,
        false,
        &mut issues,
    );
    check_field(
        options,
        "disabled",
        "a boolean",
        is_boolean,
        false,
        &mut issues,
    );
    if options.group() {
        check_field(options, "config", "an array", is_array, true, &mut issues);
    }
    check_field(
        options,
        "inject",
        "an array or an object",
        |value| matches!(value, ConfigValue::Array(_) | ConfigValue::Object(_)),
        false,
        &mut issues,
    );
    if let Some(ConfigValue::Array(items)) = options.get("inject") {
        for (index, item) in items.iter().enumerate() {
            if !is_string(item) {
                issues.push(Issue {
                    message: format!("inject.{index} must be a string"),
                    path: vec![PathSeg::Key(Rc::from("inject")), PathSeg::Index(index)],
                });
            }
        }
    }
    check_field(
        options,
        "intercept",
        "an object",
        |value| matches!(value, ConfigValue::Object(_)),
        false,
        &mut issues,
    );
    check_field(
        options,
        "isolate",
        "an object",
        |value| matches!(value, ConfigValue::Object(_)),
        false,
        &mut issues,
    );
    if let Some(ConfigValue::Object(labels)) = options.get("isolate") {
        for (name, label) in labels.iter() {
            let valid =
                matches!(label, ConfigValue::Bool(true)) || matches!(label, ConfigValue::Str(_));
            if !valid {
                issues.push(Issue {
                    message: format!("isolate.{name} must be true or a string"),
                    path: vec![
                        PathSeg::Key(Rc::from("isolate")),
                        PathSeg::Key(Rc::from(name)),
                    ],
                });
            }
        }
    }
    if deep && options.group() {
        if let Some(ConfigValue::Array(items)) = options.get("config") {
            for (index, item) in items.iter().enumerate() {
                let child = EntryOptions::from_value(item.clone());
                for issue in validate_options(&child, true) {
                    let mut path = vec![PathSeg::Key(Rc::from("config")), PathSeg::Index(index)];
                    path.extend(issue.path);
                    issues.push(Issue {
                        message: issue.message,
                        path,
                    });
                }
            }
        }
    }
    issues
}

fn is_string(value: &ConfigValue) -> bool {
    matches!(value, ConfigValue::Str(_))
}

fn is_boolean(value: &ConfigValue) -> bool {
    matches!(value, ConfigValue::Bool(_))
}

fn is_array(value: &ConfigValue) -> bool {
    matches!(value, ConfigValue::Array(_))
}

fn check_field(
    options: &EntryOptions,
    key: &str,
    expected: &str,
    valid: impl Fn(&ConfigValue) -> bool,
    required: bool,
    issues: &mut Vec<Issue>,
) {
    match options.get(key) {
        None | Some(ConfigValue::Null) => {
            if required {
                issues.push(Issue {
                    message: format!("{key} is required"),
                    path: vec![PathSeg::Key(Rc::from(key))],
                });
            }
        }
        Some(value) if !valid(value) => issues.push(Issue {
            message: format!("{key} must be {expected}"),
            path: vec![PathSeg::Key(Rc::from(key))],
        }),
        Some(_) => {}
    }
}

/// 一个配置好的插件 entry（设计 §6.3 / L2）：树上的一个节点。
///
/// 字段按用途分组：`options` 是当前选项（与所属组的 `data` 同步）；`parent` 是所在组；
/// `fiber` 是插件 fiber（停用 / 移除后保留已 dispose 的句柄，状态可查）；`subgroup` 是 group
/// 载体的子组（同树；由 `EntryGroup::new` 回填）；`subtree` 是子树载体（跨树边界；由
/// `EntryTree::new` 回填）；`ctx` 是带 [`ENTRY_KEY`] 注解的 entry 上下文；`scope_cell` 是
/// 挂在该节点上的覆盖板（isolate / intercept 两张表 + 父覆盖，API-20）；`realms` 是当前所在树的
/// 共享 realm 登记表（`GlobalRealm` 的引用与回收；跨树移动时由 `transfer_realms` 换到目标树的），
/// `realm_slots` 是这条 entry 自己的 realm 归属；`factory` 是「上次 spawn 出实例用的那个工厂」
/// （API-26 / D-M3-17 的那一份额外引用，[`Entry::current_factory`] 读它）。
pub struct Entry {
    ctx: Context,
    options: RefCell<EntryOptions>,
    parent: RefCell<EntryGroup>,
    fiber: RefCell<Option<Fiber>>,
    subgroup: RefCell<Option<EntryGroup>>,
    subtree: RefCell<Option<EntryTree>>,
    scope_cell: ScopeCell,
    realms: RefCell<Rc<Realms>>,
    realm_slots: RefCell<BTreeMap<String, RealmSlot>>,
    error: RefCell<Option<CordisError>>,
    factory: RefCell<Option<Rc<dyn PluginFactory>>>,
}

impl fmt::Debug for Entry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Entry")
            .field("id", &self.id())
            .field("group", &self.options().group())
            .field("disabled", &self.disabled())
            .field("fiber", &self.fiber.borrow().as_ref().map(Fiber::state))
            .finish()
    }
}

impl Entry {
    /// 在 `parent` 组下造一个节点（未登记 store；由 [`EntryGroup::create`] 负责登记与更新）。
    /// `realms` 是所属树的共享 realm 登记表（`EntryTree::realms`）。
    pub(crate) fn new(parent: &EntryGroup, realms: &Rc<Realms>) -> Rc<Entry> {
        let cell = ScopeCell::new();
        let realms = realms.clone();
        // `annotate` 自己造一个挂在组上下文下的新节点；不用再 extend 一层（父就是组的上下文）。
        let base_ctx = parent.ctx();
        let parent_slot = parent.clone();
        let entry = Rc::new_cyclic(move |weak| {
            // 板子挂在带注解的那个节点上（入口节点）：`ctx.parent()` 与父覆盖都从这个节点算。
            let ctx = base_ctx
                .annotate(ENTRY_KEY, Rc::new(weak.clone()))
                .with_scope_cell(cell.clone());
            Entry {
                ctx,
                options: RefCell::new(EntryOptions::empty()),
                parent: RefCell::new(parent_slot),
                fiber: RefCell::new(None),
                subgroup: RefCell::new(None),
                subtree: RefCell::new(None),
                scope_cell: cell,
                realms: RefCell::new(realms),
                realm_slots: RefCell::new(BTreeMap::new()),
                error: RefCell::new(None),
                factory: RefCell::new(None),
            }
        });
        // `loader/entry-init`（§7.2）：Entry 构造、fiber 未建时 emit（全上下文）。
        events::emit_entry_init(&entry.ctx(), entry.clone());
        entry
    }

    /// entry ctx 的有效父节点是不是**当前**父组的上下文（dsh 的
    /// `Object.getPrototypeOf(ctx) === parent.ctx`；§8.2 第 3 步的 volatile-only 判据之一）。
    ///
    /// 直接比 [`Context::parent`]（**覆盖感知**：`ScopeCell::replace_parent` 之后走新父节点）与
    /// `EntryGroup::ctx()` 的节点 id，不另存一份「是否同步」的标记：
    /// - 构造时相等（entry ctx 就是挂在组 ctx 下的子节点）；
    /// - 换组（[`Entry::set_parent`]）之后不等 —— ctx 的有效父还是旧组，直到
    ///   `loader/patch-context` 的默认终端 `replace_parent(Some(parent.ctx()))` 指过去；
    /// - 同一组再来一次自然还是相等（组内重排 / 对账不会被当成「换过父」）；
    /// - 父 `Context` 已被释放（`replace_parent` 只弱持父节点）时 `parent()` 给 `None` →
    ///   **按「不同步」处理**：让这次更新走普通重挂，不去赌一个读不到的父。
    fn ctx_parent_synced(&self) -> bool {
        self.ctx().parent().map(|parent| parent.id()) == Some(self.parent().ctx().id())
    }

    /// entry 自己的上下文（带 [`ENTRY_KEY`] 注解；父链沿 [`ScopeCell`] 的父覆盖走）。
    pub fn ctx(&self) -> Context {
        self.ctx.clone()
    }

    /// 当前选项的快照（与所属组 `data` 的对应行一致）。
    pub fn options(&self) -> EntryOptions {
        self.options.borrow().clone()
    }

    /// 直接换掉选项快照（只给所属组的 `options.config` 镜像用：不走 `update`、不碰 fiber）。
    pub(crate) fn set_options(&self, options: EntryOptions) {
        *self.options.borrow_mut() = options;
    }

    /// 所属组。
    pub fn parent(&self) -> EntryGroup {
        self.parent.borrow().clone()
    }

    /// 所属树（经所属组的树弱引用；树已释放时为 `None`）。
    pub fn tree(&self) -> Option<EntryTree> {
        self.parent().tree()
    }

    /// 插件 fiber 句柄（尚未启动 / 启动失败时为 `None`；停用 / 移除后保留已 dispose 的句柄）。
    pub fn fiber(&self) -> Option<Fiber> {
        self.fiber.borrow().clone()
    }

    /// group 载体的子组（同树；未挂 group 载体时为 `None`）。
    pub fn subgroup(&self) -> Option<EntryGroup> {
        self.subgroup.borrow().clone()
    }

    /// 子树载体（跨树边界，Include 用；没有时为 `None`）。
    pub fn subtree(&self) -> Option<EntryTree> {
        self.subtree.borrow().clone()
    }

    /// 最近一次导入 / 启动失败的原因（成功启动后清空）：`CordisError` 的 `Display`（`<code>: <message>`）。
    pub fn error(&self) -> Option<String> {
        self.error.borrow().as_ref().map(ToString::to_string)
    }

    /// 最近一次导入 / 启动失败的完整错误（带 `code` 与 `details`；成功启动后清空）。
    ///
    /// 码是设计 §7.3 的 loader 族码：`name` 解析不到是 `loader.module_not_found`。
    pub fn last_error(&self) -> Option<CordisError> {
        self.error.borrow().clone()
    }

    /// 重装前这条 entry 的失败原因（观察面 `EntrySnapshot.error` 的 `CordisError` 形态）：entry 侧
    /// 的导入 / 启动失败优先，其次 fiber 的最后一次失败（`Entry::last_error` 不抹旧值直到成功）。
    fn last_failure(&self) -> Option<CordisError> {
        self.last_error()
            .or_else(|| self.fiber().and_then(|fiber| fiber.error()))
    }

    /// 最近一次失败的错误码（没失败过 / 已经恢复就是 `None`）。
    pub fn error_code(&self) -> Option<ErrorCode> {
        self.error.borrow().as_ref().map(|error| error.code)
    }

    /// 这条 entry **当前实例** spawn 时用的那个工厂（API-26 / D-M3-17）：回滚要装回旧插件时拿的
    /// 就是它（取到之后交给 [`EntryTree::reload_entry_with`] 装回去）。
    ///
    /// 取数口径：最近一次** spawn 出 fiber** 的那个工厂 —— 不管那条实例后来是 `Active` 还是
    /// `Failed`，也不因 fiber 释放（停用 / 移除）而清（仍读得回上次装的那一个）；`spawn` 自己失败
    /// 就不更新。还没装上过时是 `None`。**回滚要在重装前先取它**（方案 §8.4 路径 B：换了产物之后
    /// 这个口子跟着换到新产物上了）。
    pub fn current_factory(&self) -> Option<Rc<dyn PluginFactory>> {
        self.factory.borrow().clone()
    }

    /// 完整 entry id：`父树路径 + ':' + 局部 id`（局部 id 是树内 `store` 的键）。
    ///
    /// 只有树自己挂在某个 entry 下（Include 的子树）时才加前缀；group 的子项与父项同一棵树，
    /// 不加 group 路径（对齐 dsh 的 `Entry.id`）。
    pub fn id(&self) -> String {
        let local = self.options().id().unwrap_or_default().to_owned();
        match self.tree().and_then(|tree| tree.owner_entry()) {
            Some(owner) => format!("{}{}{}", owner.id(), EntryTree::SEP, local),
            None => local,
        }
    }

    /// `disabled` 沿父链向上判定（S-LD-07）：**group 自身恒不 disabled**（`group: true` 直接
    /// 返回 `false`），但父链上任何 entry 的 `disabled: true` 都让非 group 的子项 disabled。
    pub fn disabled(&self) -> bool {
        let options = self.options();
        if options.group() {
            return false;
        }
        if options.disabled() {
            return true;
        }
        let mut group = self.parent();
        loop {
            let Some(owner) = group.owner_entry() else {
                return false;
            };
            if owner.options().disabled() {
                return true;
            }
            group = owner.parent();
        }
    }

    /// 合并新选项并按需启动 / 停用 / 重挂（§8.2 的判定顺序 1–7；**顺序即行为，不能重排**）。
    ///
    /// `create = true` 时整份替换（`options` 就是完整选项），否则把 `options` 当局部补丁合并
    /// （`null` 删键、顶层键重排）。调用方**必须先校验**（[`validate_options`]）；本方法不校验
    /// 选项形状。`force` 为真时即使没有 pending 也走第 6 步（重挂钩子 + 重排子项）。
    ///
    /// 1. 记 `legacy` 快照，合并选项（`create` 整份替换），排序键；写进 entry 与父组 `data` 的
    ///    对应行（**同步 commit 看得到新值**）；
    /// 2. `disabled`（沿父链）→ `fiber.dispose()` 并返回（不碰覆盖表、不发 `partial-dispose`）；
    /// 3. 有存活 fiber（uid 在）时算 `changes`（键集合里值变了的那些：`config` 严格比较、其余键
    ///    按 nullish 等价）与 `volatile_only`（`changes` 恰为 `["config"]`、fiber 状态 `Active`、
    ///    entry ctx 的有效父节点仍是当前父组（`Entry::ctx_parent_synced`）、
    ///    `equal_except_volatile(legacy.config, next.config, schema)`）；
    /// 4. `volatile_only` → 只落 `fiber.raw_config`（**不动 effective**），
    ///    `Entry::commit_volatile` 提交引用；没有 fiber 走第 7 步；
    /// 5. `pending = volatile_only && 提交成功 ? [] : changes`；`pending` 空且 `!force` → 直接返回；
    /// 6. 否则 `loader/partial-dispose(entry, legacy, active = true)` → `loader/patch-context`
    ///    waterfall（默认终端：换父指针 + 换 [`ScopeCell`] 的 isolate / intercept + 按需刷依赖）；
    ///    waterfall 没被否决时再按需重挂 fiber（`fiber.update(config, no_save)`：`config` 在
    ///    pending 里且不是 group entry），group entry 重排子项；
    /// 7. 没有存活 fiber → `Entry::init`：**import 成功之后**才 `loader/patch-context`（换父指针 +
    ///    换覆盖表，`alive = false`）、打 `apply` 日志、建 fiber；import 失败直接返回
    ///    （不发事件、不换表；设计 §8.1 第 6 步）。
    pub async fn update(
        self: &Rc<Self>,
        options: EntryOptions,
        create: bool,
        force: bool,
    ) -> Result<(), TreeError> {
        // 1. 选项：整份替换或合并 + 排序键；同步给父组 data 的对应行（同步 commit 看到新值）。
        let legacy = self.options();
        let mut next = if create {
            options
        } else {
            let mut merged = legacy.clone();
            merged.merge(&options);
            merged
        };
        next.sort_keys();
        *self.options.borrow_mut() = next.clone();
        let parent = self.parent();
        if let Some(local_id) = next.id().filter(|id| !id.is_empty()) {
            parent.replace_options(local_id, &next);
        }
        // 2. disabled：停掉已有 fiber 并返回。
        if self.disabled() {
            self.dispose_fiber().await;
            return Ok(());
        }
        // 3. 有存活 fiber（uid 在）：算 changes 与 volatile_only。
        if let Some(fiber) = self.alive_fiber() {
            let changes = changed_keys(&legacy, &next);
            let ops = fiber.config_ops();
            let schema = ops.as_ref().map(|ops| ops.schema());
            let volatile_only = changes == ["config"]
                && fiber.state() == FiberState::Active
                && self.ctx_parent_synced()
                && equal_except_volatile(&config_json(&legacy), &config_json(&next), schema);
            // 4. volatile-only：只落 raw（不动 effective），尝试把引用提交给运行中的 fiber。
            let committed = volatile_only && {
                fiber.set_config_raw(config_json(&next));
                self.commit_volatile(&fiber)
            };
            // 5. pending：提交成功就没有待处理项；否则走普通重挂路径。
            let pending: Vec<String> = if committed { Vec::new() } else { changes };
            if pending.is_empty() && !force {
                return Ok(());
            }
            // 6. 重挂：先 emit 再 waterfall（dsh 的顺序），waterfall 没被否决才重挂 fiber。
            events::emit_partial_dispose(&self.ctx(), self.clone(), legacy, true);
            let continue_path = self.patch_context(&next, true, &pending)?;
            if continue_path && pending.iter().any(|key| key == "config") && !next.group() {
                let config = config_json(&next);
                if let Some(fiber) = self.alive_fiber() {
                    if let Err(error) = fiber.update_no_save(config.clone()).await {
                        return Err(TreeError::Plugin(
                            self.trace_update_error(&fiber, &config, error),
                        ));
                    }
                }
            }
            if next.group() {
                // group 的选项变了就按新配置重排 children（dsh 把这一步挂在 `internal/update` 上；
                // M1 的 hook 链是同步的，这里直接调）。父组 disabled 时子项在这一步一起停。
                self.reconcile_children().await;
            }
            return Ok(());
        }
        // 7. 没有存活 fiber（还没启动 / 已停用）：`init` 的 **import 成功之后**才跑
        //    `loader/patch-context`（换父指针 + 换覆盖表）、打 `apply` 日志、建 fiber。
        //    import 失败直接返回：不发事件、不换表（设计 §8.1 第 6 步；上游 `_init` 同序）。
        //    这条路按 `name` 解析工厂；重装（[`Entry::reload`]）指定工厂时直接调同一个 `init`。
        self.init(None)
    }

    /// 用**当前选项**把这条 entry 重挂一次（API-26 的落地；[`EntryTree::reload_entry`] /
    /// [`EntryTree::reload_entry_with`] 转发到这里）。
    ///
    /// `factory` 是这次要装的工厂：`Some` 用**显式指定的**那一个（回滚装回旧产物走这条，
    /// D-M3-17），`None` 按 entry 的 `name` 重新解析（`reload_entry` 拿到解析器的新结果）。
    /// **只动这一条**：不碰别的 entry、不改选项、不发 `EntryChange`（选项没变就不是配置变更）。
    ///
    /// 顺序即行为（重挂走的是既有的那几条路径，不另写卸载 / 装载）：
    ///
    /// 1. 记 `from`（重装前的观察态）与 `previous`（重装前这条 entry 的失败原因）；
    /// 2. **停用的行**（`disabled` 沿父链）→ 什么都不做：不解析、不卸 fiber、不 spawn、不发事件，
    ///    `to` 与 `from` 同为 `Disabled`（不是错误）；
    /// 3. **取产物**（方案 §8.4 路径 A 的 loader 面）：只有 `factory` 缺席时才解析 `name`；
    ///    解析不到（或没有 `name`）→ **一个字段都不改**（旧实例继续跑、不记错、不换工厂、不发
    ///    事件），错误填进 `current`；
    /// 4. **重挂前的部分释放**：`loader/partial-dispose`（`active = true`，载荷与 [`Entry::update`]
    ///    第 6 步同一个发点、同一份口径）—— 宿主 / 插件在它上面做的重挂前动作（落盘、清缓存、还
    ///    句柄）重装时一样收得到；emit-only，没有否决面。**只在重装前真有存活 fiber 时发**（与
    ///    `Entry::update` 第 6 步同条件：`active = true` 的语义是「fiber 还在」，见
    ///    [`crate::events::PartialDisposeEvent`]）；重装前就无存活 fiber 的行（从没装上过 / 上次就
    ///    失败）什么都没卸，不发；
    /// 5. **卸旧实例**：先把 entry 记的根 fiber 句柄摘下来（换实例期间旧 fiber 已经不是这条 entry 的
    ///    根 fiber，teardown 视图不把它当成「用户手动 dispose」写 `disabled = true`），再用既有的
    ///    dispose 停掉它（[`Entry::dispose_handle`]）；
    /// 6. **装新实例**：走 [`Entry::update`] 第 7 步那**同一个** [`Entry::init`]（`loader/patch-context`
    ///    的 `alive = false` 终端 + `apply` 日志 + `PluginFactory::spawn`），这次要装的工厂作为参数
    ///    直接传进去 —— 选项一个字都没变也照样走完这一趟（不走 `Entry::update` 的判定链：没有存活
    ///    fiber 时它第 3 步不成立、只会落到第 7 步同一个 `init`，方案里那个 `force = true` 在本路径
    ///    上不产生行为差异，这里如实按「卸 → 第 7 步 init」落地）；
    /// 7. **等新 fiber 这一轮收敛**（方案 §8.4 路径 B）：新实例 `apply` 失败停在 `Failed`，终态写
    ///    进 `to`、激活失败的错误写进 `current`。一趟只有「新 → 旧」一级，不重试。
    ///
    /// 半卸载状态的口径：**重装前有 fiber** ⇒ 装不上时把旧句柄放回原处（entry 仍有 fiber，状态
    /// `Disposed`）；**重装前就无 fiber** 的 entry（从没装上过 / 上一次就失败）保持无 fiber +
    /// `to = Failed` —— 与 M2 的 `Entry::init` 失败同一形状，不是重装新造的状态。
    ///
    /// 插件装不上**不是** `Err`：错误在 [`ReloadOutcome::current`] 里；`Err` 只给「这条 entry 在树
    /// 上就已经做不了」（树已释放 → [`TreeError::Detached`]）。
    pub(crate) async fn reload(
        self: &Rc<Self>,
        factory: Option<Rc<dyn PluginFactory>>,
    ) -> Result<ReloadOutcome, TreeError> {
        let from = self.phase();
        let previous = self.last_failure();
        // 2. 停用的行不重挂（`to = Disabled`，不是错误）：连产物都不取、旧 fiber 都不碰。
        if self.disabled() {
            return Ok(self.reload_outcome(from, previous, None));
        }
        // 3. 取产物：失败就一个字段都不改（旧实例继续跑），错误进 `current`。
        let factory = match factory {
            Some(factory) => factory,
            None => match self.resolve_factory() {
                Ok(factory) => factory,
                Err(TreeError::Plugin(error)) => {
                    return Ok(self.reload_outcome(from, previous, Some(error)));
                }
                Err(other) => return Err(other),
            },
        };
        // 4. 重挂前的部分释放：与 `Entry::update` 第 6 步**同一个发点、同一个条件、同一份载荷**
        //    （`active = true` 的语义是「fiber 还在」）。所以只在重装前真有存活 fiber 时发：取产物
        //    失败那条路什么都没卸（上面那条 return 就返回了），而「重装前就没有存活 fiber」的行
        //    （从没装上过 / 上次就失败）也什么都没卸 —— 那种行不能通知宿主「部分释放」。
        if self.alive_fiber().is_some() {
            events::emit_partial_dispose(&self.ctx(), self.clone(), self.options(), true);
        }
        // 5. 卸旧实例：先摘根 fiber 句柄（换实例期间它已经不是这条 entry 的根 fiber，teardown 视图
        //    不把它当成「用户手动 dispose」写 disabled、也不打 unload 日志），再用既有的 dispose 停掉。
        //    句柄先取出来再停（`RefMut` 不能跨 await：teardown 视图会回头读 `entry.fiber()`）。
        let taken = self.fiber.borrow_mut().take();
        let previous_fiber = Self::dispose_handle(taken).await;
        // 6. 装新实例：`Entry::update` 第 7 步那同一个 `init`，要装的工厂直接传进去（不经 `update`：
        //    没有存活 fiber 时它只会落到这同一个 `init`，见方法文档）。
        let result = self.init(Some(factory));
        // 重装前有 fiber 才有旧句柄可放回：装不上时放回原处（entry 仍有 fiber，状态 `Disposed`）；
        // 重装前就无 fiber 的 entry 保持无 fiber + `to = Failed`（与 M2 的 `init` 失败同一形状）。
        if self.fiber.borrow().is_none() {
            *self.fiber.borrow_mut() = previous_fiber;
        }
        match result {
            Ok(()) => {}
            Err(TreeError::Plugin(error)) => {
                return Ok(self.reload_outcome(from, previous, Some(error)));
            }
            Err(other) => return Err(other),
        }
        // 7. 等新实例收敛：`to` 才是终态，激活失败也在这里收口（`Failed` + `current`）。
        if let Some(fiber) = self.alive_fiber() {
            if let Err(error) = fiber.await_settled().await {
                return Ok(self.reload_outcome(from, previous, Some(error)));
            }
        }
        Ok(self.reload_outcome(from, previous, None))
    }

    /// 拍一份 [`ReloadOutcome`]（`to` 取**调用这一刻**的观察态：失败已经落在 entry / fiber 上了）。
    fn reload_outcome(
        &self,
        from: EntryPhase,
        previous: Option<CordisError>,
        current: Option<CordisError>,
    ) -> ReloadOutcome {
        ReloadOutcome {
            id: self.id(),
            from,
            to: self.phase(),
            previous,
            current,
        }
    }

    /// 当前存活的 fiber（uid 在；已 dispose 的句柄不算）。
    fn alive_fiber(&self) -> Option<Fiber> {
        self.fiber
            .borrow()
            .as_ref()
            .filter(|fiber| fiber.uid().is_some())
            .cloned()
    }

    /// `loader/patch-context` 的 waterfall（§7.2 / §8.2 第 6 步）：包住「换父指针 + 换覆盖表 + 按需刷依赖」。
    ///
    /// 默认终端见 [`Entry::apply_patch_context`]。返回 `Ok(true)` 表示默认终端跑了（hook 调了
    /// `next`）；hook 不调 `next` 即否决这一步 → `Ok(false)`，调用方据此跳过「重挂 fiber」那一步
    /// （dsh 里 `_patchContext` 的 `await fiber.update` 也在 `next()` 之后、被否决时不跑）。hook
    /// 报错按 waterfall 的语义上抛为 [`TreeError::Plugin`]。
    fn patch_context(
        self: &Rc<Self>,
        options: &EntryOptions,
        alive: bool,
        pending: &[String],
    ) -> Result<bool, TreeError> {
        let entry = self.clone();
        let options = options.clone();
        let pending: Vec<String> = pending.to_vec();
        let event = events::PatchContextEvent::new(self.clone());
        let ran = Rc::new(Cell::new(false));
        let ran_in = ran.clone();
        self.ctx().waterfall(
            &events::patch_context(),
            event,
            EventScope::Unfiltered,
            move || {
                ran_in.set(true);
                entry.apply_patch_context(&options, alive, &pending);
            },
        )?;
        Ok(ran.get())
    }

    /// `loader/patch-context` 的默认终端（§8.2 第 6 步）：把 entry ctx 的父指针指到当前父组
    /// （[`ScopeCell::replace_parent`]）→ 换 isolate / intercept 两张表
    /// （[`Entry::apply_scope_tables`]）→ 存活 fiber 且 `config` 在 pending 里（或 group entry）时
    /// 刷依赖（[`Fiber::refresh_dependencies`]；dsh 的 `_checkImpl`，P10）。
    ///
    /// `fiber.update(config, no_save)` 不在终端里：内核的 waterfall 终端是同步的、拿不到 await，
    /// 它在 waterfall 没被否决之后紧接着跑（[`Entry::update`] 第 6 步）。
    fn apply_patch_context(
        self: &Rc<Self>,
        options: &EntryOptions,
        alive: bool,
        pending: &[String],
    ) {
        let parent = self.parent();
        self.scope_cell.replace_parent(Some(parent.ctx()));
        self.apply_scope_tables(options, alive);
        if !alive {
            return;
        }
        let Some(fiber) = self.alive_fiber() else {
            return;
        };
        if pending.iter().any(|key| key == "config") || options.group() {
            fiber.refresh_dependencies();
        }
    }

    /// `_commit_volatile`（§8.2 第 4 步 / K11 的三条硬规则）：把候选解析出的 volatile 新值提交给
    /// 运行中的引用。**返回 `true` 表示这次更新已处理完**（调用方不再走普通重挂）。
    ///
    /// 顺序（对齐 dsh 的 `Entry._commitVolatile`）：
    /// 1. 没有引用 → 已处理（没有东西要提交）；
    /// 2. `fiber.resolve_config(raw)` 失败 → 两条 warn（`volatile config update failed for <id>` +
    ///    错误本身；有源位置时错误带 `file:line:col`）→ **保留旧引用**，返回「已处理」（raw 已
    ///    留下来等下次激活；其它 entry 不受影响）；
    /// 3. 候选的普通值指纹与运行中的不等 → 记一条 debug 日志、返回 `false`（普通有效值变了，
    ///    调用方走普通重挂）；
    /// 4. 逐条按 path 找候选引用：内容相等跳过（规则 ②：值没变不通知），不等则
    ///    `handle.assign(candidate)` 并记 path；
    /// 5. 路径非空 → 发**一次** `loader/volatile-update(paths)`（规则 ①：所有引用先提交、再发一次；
    ///    只投所属 fiber；规则 ③：监听者抛错只 warn，值已经提交）。
    fn commit_volatile(&self, fiber: &Fiber) -> bool {
        let refs = fiber.config_refs();
        if refs.is_empty() {
            return true;
        }
        let id = self.options().id().unwrap_or_default().to_owned();
        let raw = config_json(&self.options());
        let candidate = match fiber.resolve_config(&raw) {
            Ok(candidate) => candidate,
            Err(error) => {
                self.ctx()
                    .logger("loader")
                    .warn(format!("volatile config update failed for {id}"));
                let traced = self.trace_validation(&error);
                self.ctx().logger("loader").warn(traced.to_string());
                return true;
            }
        };
        let live_ordinary = fiber.config_ordinary();
        if live_ordinary.as_ref() != Some(candidate.ordinary()) {
            self.ctx().logger("loader").debug(format!(
                "ordinary config values of {id} changed with its volatile values; applying the ordinary update"
            ));
            return false;
        }
        let mut paths = Vec::new();
        for (path, live) in &refs {
            let Some((_, source)) = candidate
                .refs()
                .iter()
                .find(|(candidate_path, _)| candidate_path == path)
            else {
                continue;
            };
            if live.same_value(source) {
                continue;
            }
            if live.assign(source) {
                paths.push(path.clone());
            }
        }
        if paths.is_empty() {
            return true;
        }
        self.notify_volatile_update(paths);
        true
    }

    /// 重挂路径上 `fiber.update(config, no_save)` 的失败收口：配置值校验失败（`config.invalid`）且
    /// 这条 entry 有源位置时，用候选重新解析出结构化 `ValidationError`、经
    /// [`Entry::trace_validation`] 补上位置再变成错误（对齐 dsh 里 `internal/config` 的 trace 钩子：
    /// entry 驱动的候选就是 `entry.options.config`，能指回源文件）。
    ///
    /// 只在失败路径上再解析一次：成功路径不多调 `internal/config` 的 hook（T-LV-12 的「一次」）。
    fn trace_update_error(&self, fiber: &Fiber, config: &Value, error: CordisError) -> CordisError {
        if error.code != ErrorCode::ConfigInvalid || self.source().is_none() {
            return error;
        }
        match fiber.resolve_config(config) {
            Err(validation) => CordisError::from(self.trace_validation(&validation)),
            Ok(_) => error,
        }
    }

    /// 把配置值校验错误改写成带源位置的形态（对齐 dsh 的 `Entry.traceValidation`；设计 §7.3 / §8.1）。
    ///
    /// 位置经 entry 的 `Locate`（树的 [`EntryTree::set_entry_source`] 接缝 → [`Entry::source`]）补上；
    /// **没有源位置时原样返回**（运行时改过、还没写盘的值没有位置）。
    ///
    /// 形状对齐 dsh 的 `formatIssues('invalid config', issues, locate)`：标题 `invalid config:`，每条
    /// `  - <消息> (at <点分路径>, <file:line:col>)`（根路径不带路径；位置都没有时只有消息）。改写后
    /// 的 issue 路径清空、路径与位置并进消息（`ValidationError::Display` 打出来就是这份文本）。
    ///
    /// 位置粒度：`set_entry_source` 今天只给「这一行 entry 在文件里的位置」（id → 位置），所以每个
    /// issue 的 locate 都落到那一行 —— 等价于 dsh `seek` 在路径不存在时退回最深的已存在祖先。
    pub fn trace_validation(&self, error: &ValidationError) -> ValidationError {
        let Some(location) = self.source() else {
            return error.clone();
        };
        let location_text = location.to_string();
        let issues = error
            .issues
            .iter()
            .map(|issue| {
                let path = format_value_path(&issue.path);
                let where_text = [path.as_str(), location_text.as_str()]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ");
                let message = if where_text.is_empty() {
                    issue.message.clone()
                } else {
                    format!("{} (at {where_text})", issue.message)
                };
                cordis_core::Issue {
                    message,
                    path: ConfigPath::new(),
                }
            })
            .collect();
        ValidationError { issues }
    }

    /// 发 `loader/volatile-update(paths)`（K11 三条硬规则；§7.2）：**只投所属 fiber**
    /// （`EventScope::Filtered`），监听者抛错只 warn 不上抛；路径为空不发。
    ///
    /// **调用方先把所有引用提交完再调**（规则 ①：监听者读到的是新值）：
    /// `Entry::commit_volatile` 在 `handle.assign` 全做完之后调它；没有 fiber 时是 no-op。
    pub fn notify_volatile_update(&self, paths: Vec<ConfigPath>) {
        let Some(fiber) = self.fiber() else {
            return;
        };
        events::emit_volatile_update(&self.ctx(), &fiber, paths);
    }

    /// 按 `options` 换 isolate / intercept 两张表（S-LD-09；[`crate::isolation`] 的换表）。
    ///
    /// 搬运判定（对上游 `isolate.ts:110-117` 的 M2 近似）：一条 entry 换表前在**某个覆盖标签**上
    /// 有实现（`ctx.service(name)` 解析得到）、换表后这个名字的有效标签变了，就记一条
    /// `expected service <name> to be implemented` 的 warn —— 那份实现被钉在旧标签上（K2），
    /// 当前实现搬不走。**没人 provide 过的服务不告警**（上游在 `!impl` 时直接 `continue`）；首次建表
    /// （`alive = false`）也不告警：entry 自己的插件紧接着在 `init` 里启动，会在新标签上注册实现。
    fn apply_scope_tables(self: &Rc<Self>, options: &EntryOptions, alive: bool) {
        let ctx = self.ctx();
        let previous = self.realm_slots.borrow().clone();
        let realms = self.realms();
        let swap = isolation::compute_swap(&ctx, options, &previous, &realms);
        self.scope_cell.replace_isolate(swap.isolate);
        self.scope_cell.replace_intercept(swap.intercept);
        *self.realm_slots.borrow_mut() = swap.slots;
        if !alive {
            return;
        }
        for before in swap.before {
            // 覆盖标签都没变（或本来就没有覆盖）→ 没有搬运判定这回事。
            if before.label.is_none() || ctx.scope_label(&before.name) == before.label {
                continue;
            }
            // 旧标签上压根没有实现 → 没人 provide 过，不告警。
            if !before.implemented {
                continue;
            }
            ctx.logger("loader").warn(format!(
                "expected service {} to be implemented",
                before.name
            ));
        }
    }

    /// 按当前选项重排 group 的子项（`subgroup` 由 [`crate::group::GroupCarrier`] 的 `apply` 建）。
    async fn reconcile_children(self: &Rc<Self>) {
        let Some(subgroup) = self.subgroup() else {
            return;
        };
        let options = self.options();
        let children = group_children(options.config());
        // 组可以嵌套（子项里还有 group）：`update → create → entry.update → reconcile` 这条链
        // 递归，这里 `Box::pin` 提供间接层，免得 future 类型无限大。
        Box::pin(subgroup.update(children)).await;
    }

    /// 当前所在树的共享 realm 登记表（跨树移动时由 [`Entry::transfer_realms`] 换到目标树的）。
    fn realms(&self) -> Rc<Realms> {
        self.realms.borrow().clone()
    }

    /// 放掉这条 entry 的 realm 归属：共享 realm 的引用减一（归零就回收），并把两张表清空。
    ///
    /// entry 被移除时由所属组调（先反注册再 dispose 之后）；私有 realm 随 entry 一起丢，没有引用
    /// 要还。
    pub(crate) fn release_realms(&self) {
        let realms = self.realms();
        let slots = std::mem::take(&mut *self.realm_slots.borrow_mut());
        for (name, slot) in &slots {
            if let isolation::RealmKind::Shared(text) = &slot.kind {
                realms.release(text, name);
            }
        }
        self.scope_cell.replace_isolate(HashMap::new());
        self.scope_cell.replace_intercept(HashMap::new());
    }

    /// 跨树移动时把 realm 归属交到目标树的登记表 `target`（`EntryTree::update` 的成员循环调）：
    /// 共享格先在目标表拿同一 `(label 文本, 服务名)` 的标签（目标表已有这一格就沿用那枚、没有就
    /// 铸造），再放掉本表的引用；标签变了就把 `ScopeCell` 的 isolate 表重写一遍（已经注册的实现
    /// 还是钉在旧标签上）。私有格不登记在任何表里，跟着 entry 走。
    ///
    /// **这里不做搬运判定、也不告警**：搬运判定与 `expected service <name> to be implemented` 的
    /// warn 是 `apply_scope_tables` 那一步的事（换 isolate 选项时）；跨表搬迁本身是「同一个 label
    /// 文本在另一张登记表里找对应标签」，不是作用域语义的变更。
    ///
    /// 子树从父树继承同一张登记表 ⇒ 经子树边界的跨树移动里 `target` 与当前表是同一个 `Rc`
    /// （这里直接返回，今天不可观测）；两棵独立构造的树之间没有移动路径，这里把归属做实，免得
    /// 将来多根树时漏引用。
    pub(crate) fn transfer_realms(&self, target: &Rc<Realms>) {
        let source = self.realms();
        if Rc::ptr_eq(&source, target) {
            return;
        }
        let ctx = self.ctx();
        let mut changed = false;
        {
            let mut slots = self.realm_slots.borrow_mut();
            for (name, slot) in slots.iter_mut() {
                if let isolation::RealmKind::Shared(text) = &slot.kind {
                    let next = target.acquire(text, name, || ctx.mint_label());
                    source.release(text, name);
                    if next != slot.label {
                        slot.label = next;
                        changed = true;
                    }
                }
            }
        }
        if changed {
            let table: HashMap<ServiceName, Label> = self
                .realm_slots
                .borrow()
                .iter()
                .map(|(name, slot)| (Rc::from(name.as_str()), slot.label))
                .collect();
            self.scope_cell.replace_isolate(table);
        }
        *self.realms.borrow_mut() = target.clone();
    }

    /// 停掉一条 fiber 句柄（「停 fiber」只有这一份实现）：重装与停用都走它，返回同一个句柄。
    ///
    /// 句柄的去留由调用方定：[`Entry::dispose_fiber`] 留它在 `fiber` 上（已 dispose 的状态可查）；
    /// [`Entry::reload`] 先把它从 `fiber` 上摘下来再交进来 —— `internal/plugin` 的 teardown 视图按
    /// 「这条 fiber 还是不是 entry 记的根 fiber」认身份（`crate::tree::self_dispose` 第 3 条），换实
    /// 例期间旧 fiber 已经不是那条根 fiber，于是这次 dispose 不会被当成「用户手动 dispose」写成
    /// `disabled = true` 并上报一条变更（重装是 loader 行为，不改选项、不发 `EntryChange`）。
    async fn dispose_handle(fiber: Option<Fiber>) -> Option<Fiber> {
        if let Some(fiber) = &fiber {
            if fiber.uid().is_some() {
                fiber.dispose().await;
            }
        }
        fiber
    }

    /// 停掉已有 fiber（已 dispose 的句柄保留在 `fiber` 上，状态可查；停用 / 移除走这条）。
    pub(crate) async fn dispose_fiber(&self) {
        // 借用在拿句柄那一句就结束（`Ref` 不能跨 await：teardown 视图会回头读 entry 的 fiber）。
        let fiber = self.fiber.borrow().clone();
        let _ = Self::dispose_handle(fiber).await;
    }

    /// 把父引用换成新组（跨组移动 / 跨树移动时由树改）。
    ///
    /// 这里**只换 `parent` 这一格**：entry ctx 的父覆盖还指着旧组，下一次
    /// `loader/patch-context` 的默认终端才 `replace_parent` 过去。于是换组之后、patch-context
    /// 之前，`Entry::ctx_parent_synced()` 判出来是「不同步」——volatile-only 判定不能成立
    /// （对齐 dsh 的 `Object.getPrototypeOf(ctx) === parent.ctx`，§8.2 第 3 步）。
    ///
    /// 同一组再来一次是空操作：判据比的是「ctx 的有效父节点」与「父组的 ctx」，组没换就是同一个
    /// 节点（组内重排 / 对账不会把子项当成「换过父」）。
    pub(crate) fn set_parent(&self, group: EntryGroup) {
        if *self.parent.borrow() == group {
            return;
        }
        *self.parent.borrow_mut() = group;
    }

    /// 回填 group 载体的子组（由 `EntryGroup::new` 调）。
    pub(crate) fn install_subgroup(&self, group: EntryGroup) {
        *self.subgroup.borrow_mut() = Some(group);
    }

    /// 回填子树载体（由 `EntryTree::new` 调；Include 的跨树边界）。
    pub(crate) fn install_subtree(&self, tree: EntryTree) {
        *self.subtree.borrow_mut() = Some(tree);
    }

    /// `name` → 工厂（[`Entry::init`] 与重挂共用这一份，不另写第二条解析路径）。
    ///
    /// 缺 `name` 与解析不到都收成 [`TreeError::Plugin`]（init 记错后照旧返回 `Ok(())`；重挂把那条
    /// 错误填进 [`ReloadOutcome::current`]），树已释放仍是 [`TreeError::Detached`]。顺序与 init 原先
    /// 一致：先看 `name`、再看树、最后 `import`。
    fn resolve_factory(&self) -> Result<Rc<dyn PluginFactory>, TreeError> {
        let options = self.options();
        let Some(name) = options.name().map(str::to_owned) else {
            return Err(TreeError::Plugin(CordisError::new(
                ErrorCode::LoaderEntryInvalid,
                "entry has no name",
            )));
        };
        let Some(tree) = self.tree() else {
            return Err(TreeError::Detached);
        };
        tree.import(&name)
            .map_err(|error| TreeError::Plugin(import_failure(&name, &error)))
    }

    /// 启动插件：按 `resolve_name` 的优先级解析 `name` → [`PluginFactory::spawn`] 建 fiber。
    ///
    /// 顺序照设计 §8.1 第 6 步与上游 `entry.ts` 的 `_init`（**顺序即行为**）：
    /// 1. `import(name)` —— 失败就 `_report_import`（记错误 + `loader` 日志）后**直接返回**：
    ///    不发 `loader/patch-context`、不换覆盖表、不打 `apply` 日志、entry 保持无 fiber
    ///    （其余 entry 继续）；`name` 解析不到是设计 §7.3 的 `loader.module_not_found`（报在
    ///    `name` 位置：`details` 带 `specifier` 与 `at name`；源位置归 `Entry::get_location` 接线）；
    /// 2. import 成功后才 `loader/patch-context`（[`Entry::patch_context`]，`alive = false`：
    ///    默认终端换父指针 + 换 isolate / intercept 两张表）；
    /// 3. `show_log("apply")`；
    /// 4. `PluginFactory::spawn` 建 fiber —— 失败原样上抛并记错。
    ///
    /// **`factory` 为 `Some` 时跳过第 1 步**（不解析 `name`、不 `import`），直接用给定的工厂走第 2–4 步
    /// —— 重装（[`Entry::reload`]）与回滚装回旧产物走这条；`None` 是 [`Entry::update`] 第 7 步的常规
    /// 路径（按 `name` 解析）。
    fn init(self: &Rc<Self>, factory: Option<Rc<dyn PluginFactory>>) -> Result<(), TreeError> {
        if self
            .fiber
            .borrow()
            .as_ref()
            .is_some_and(|fiber| fiber.uid().is_some())
        {
            return Ok(());
        }
        if self.disabled() {
            return Ok(());
        }
        let options = self.options();
        // `factory` 是调用方指定的要装的工厂：`Some` 就用它（重装 / 回滚装回旧产物走这条，
        // [`Entry::reload`] 直接传进来）；`None` 按 `name` 解析（[`Entry::update`] 第 7 步的常规路径）。
        let factory = match factory {
            Some(factory) => factory,
            // 取产物失败 / 没有 name：记错后直接返回（不发 patch-context、不换表、不 spawn）。
            None => match self.resolve_factory() {
                Ok(factory) => factory,
                Err(TreeError::Plugin(error)) => {
                    self.record_error(&error);
                    return Ok(());
                }
                Err(other) => return Err(other),
            },
        };
        // import 成功之后才跑 patch-context（上游 `_init`：`await this._patchContext([])` 在
        // `this.parent.tree.import(...)` 之后、`registry.plugin(...)` 之前）。
        self.patch_context(&options, false, &[])?;
        let config = config_json(&options);
        show_log(self, "apply");
        match factory.spawn(&self.ctx, config) {
            Ok(fiber) => {
                *self.fiber.borrow_mut() = Some(fiber);
                // 这一份就是「当前实例用的工厂」（API-26 / D-M3-17）：回滚在重装前读它、装回旧产物。
                *self.factory.borrow_mut() = Some(factory);
                *self.error.borrow_mut() = None;
                Ok(())
            }
            Err(error) => {
                self.record_error(&error);
                Err(TreeError::Plugin(error))
            }
        }
    }

    /// 记一条失败原因并写 `loader` 日志（`error()` / `last_error()` / `error_code()` 读它）。
    fn record_error(&self, error: &CordisError) {
        self.ctx.logger("loader").error(error.to_string());
        *self.error.borrow_mut() = Some(error.clone());
    }
}

/// `show_log`（§8.9；对齐 dsh `Loader.showLog`）：**只在 `entry.options.group == false` 且所属树的
/// `enable_logs` 为真时**记一条 `<kind> plugin <name>` 的 info 日志（走 `loader` 门面）。
///
/// 发点：`apply`（`Entry::init` 导入成功、建 fiber 之前）、`reload`（`internal/update` 的 entry
/// 根 fiber，见 [`crate::loader`]）、`unload`（`internal/plugin` 的 teardown 监听：第 5 条「树在
/// 销毁」之后、第 6 / 7 / 8 条之前，见 [`crate::tree`] 的 `self_dispose`）。
pub fn show_log(entry: &Entry, kind: &str) {
    if entry.options().group() {
        return;
    }
    let Some(tree) = entry.parent().tree() else {
        return;
    };
    if !tree.enable_logs() {
        return;
    }
    let name = entry.options().name().unwrap_or_default().to_owned();
    entry
        .ctx()
        .logger("loader")
        .info(format!("{kind} plugin {name}"));
}

/// 选项的 `config` 值转成 JSON（缺键按 `null`，对齐 dsh 的 `config ?? undefined` 口径）。
fn config_json(options: &EntryOptions) -> Value {
    options
        .config()
        .map(ConfigValue::to_json)
        .unwrap_or(Value::Null)
}

/// 两份选项之间值变了的键（dsh 的 `Object.keys({...next, ...legacy}).filter(deepEqual)`）：键集合是
/// 两边的并集（含未知字段），`config` 用严格比较、其余键按 nullish 等价（缺键 == `null`）；结果有序。
fn changed_keys(legacy: &EntryOptions, next: &EntryOptions) -> Vec<String> {
    let mut keys: BTreeMap<String, ()> = BTreeMap::new();
    for key in option_keys(legacy).into_iter().chain(option_keys(next)) {
        keys.insert(key, ());
    }
    keys.into_keys()
        .filter(|key| !deep_equal_options(next.get(key), legacy.get(key), key == "config"))
        .collect()
}

fn option_keys(options: &EntryOptions) -> Vec<String> {
    options
        .as_object()
        .map(|object| object.keys().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// 一个键两边的值是否相等：`strict`（`config`）下缺键与 `null` 不等；非 strict（其余键）下 nullish
/// 等价（`null` == 缺键 —— 对齐 dsh `deepEqual(a, b, strict)` 的 `isNullable` 口径）。
fn deep_equal_options(
    left: Option<&ConfigValue>,
    right: Option<&ConfigValue>,
    strict: bool,
) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(ConfigValue::Null), Some(ConfigValue::Null)) => true,
        (None, Some(ConfigValue::Null)) | (Some(ConfigValue::Null), None) => !strict,
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

/// 值路径（`cordis_core` 的 [`ConfigPath`]）按 dsh 的 `path.map(String).join('.')` 打成点分文本。
fn format_value_path(path: &ConfigPath) -> String {
    path.segments()
        .iter()
        .map(|segment| match segment {
            ValuePathSeg::Key(key) => key.clone(),
            ValuePathSeg::Index(index) => index.to_string(),
            ValuePathSeg::DictKey => "<key>".to_owned(),
            ValuePathSeg::Wildcard => "*".to_owned(),
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// 把一次导入失败包成 `CordisError`（设计 §7.3 / §8.8 第 4 条）。
///
/// 只有「这个 `name` 本身找不到」（[`ResolveError::ModuleNotFound`]）才是
/// `loader.module_not_found`，`details` 带 `specifier` 与 `at name`（报在 entry 的 `name`
/// 位置）；其余（内置名认识但载体没登记、解析器内部错）不算找不到，走 `internal`。
fn import_failure(name: &str, error: &ResolveError) -> CordisError {
    match error {
        ResolveError::ModuleNotFound { name: specifier } => CordisError::new(
            ErrorCode::LoaderModuleNotFound,
            format!("failed to import plugin module {name}: {error}"),
        )
        .with_detail(format!("specifier: {specifier}"))
        .with_detail("at name"),
        ResolveError::Other(reason) => CordisError::new(
            ErrorCode::Internal,
            format!("failed to import plugin module {name}: {reason}"),
        ),
    }
}
