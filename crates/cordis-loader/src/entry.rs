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
//!   **标签变了且旧标签上确有实现（本卡搬不走）** 时记一条 `expected service <name> to be
//!   implemented` 的 warn（对上游 `isolate.ts:110-117` 的 M2 近似；没人 provide 过就不告警）。
//!   entry 被移除时释放 realm 引用（共享 realm 没人引用就回收）；跨树移动时归属一起转移到目标树。
//! - **group 子树**（L5；[`crate::group`]）：`update` 对 `group: true` 的 entry 按新选项重排子项
//!   （父组 disabled → 子项一起停），组自己的 fiber 不重启。
//! - **错误码**（设计 §7.3）：选项校验失败→`loader.entry_invalid`（[`EntryValidationError::to_cordis_error`]），
//!   `name` 解析不到→`loader.module_not_found`（[`Entry::last_error`] / [`Entry::error_code`]）。
//!
//! 边界：本模块不做配置值校验（那是 `cordis_core::schema` 的 `ValidationError`），不做
//! `loader/patch-context` / `loader/partial-dispose` 事件（后续 L11 卡），也不做配置重挂（§8.2 的
//! volatile 判定与最小重挂归后续 L3 卡）。

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use cordis_core::{
    ConfigPath, Context, ContextKey, CordisError, ErrorCode, EventScope, Fiber, Label, ScopeCell,
    ServiceName,
};
use serde_json::Value;

use crate::events;
use crate::group::group_children;
use crate::isolation::{self, RealmSlot, Realms};
use crate::locate::Locate;
use crate::resolve::ResolveError;
use crate::tree::{EntryGroup, EntryTree, TreeError};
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
/// 由后续 Loader 卡的 `await` 拦截消费（S-LD-08 的等待语义归后续卡）。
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
/// `realm_slots` 是这条 entry 自己的 realm 归属。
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
            }
        });
        // `loader/entry-init`（§7.2）：Entry 构造、fiber 未建时 emit（全上下文）。
        events::emit_entry_init(&entry.ctx(), entry.clone());
        entry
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

    /// 最近一次失败的错误码（没失败过 / 已经恢复就是 `None`）。
    pub fn error_code(&self) -> Option<ErrorCode> {
        self.error.borrow().as_ref().map(|error| error.code)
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

    /// 合并新选项并按需启动 / 停用（§8.1 第 4–7 步；§8.2 的 volatile 判定与最小重挂归后续卡）。
    ///
    /// `create = true` 时整份替换（`options` 就是完整选项），否则把 `options` 当局部补丁合并
    /// （`null` 删键、顶层键重排）。调用方**必须先校验**（[`validate_options`]）；本方法不校验
    /// 选项形状。`disabled`（沿父链）命中时停掉已有 fiber 并返回；否则：
    ///
    /// 1. 把父指针指到所在组（[`ScopeCell::replace_parent`]；放在 `disabled` 判定之前 —— 跨组 /
    ///    跨树移动同时 disabled 时，entry ctx 的父覆盖也要指到新组，期间祖先解析不读旧树；它不改
    ///    fiber）；
    /// 2. 按新选项换 isolate / intercept 两张表（private 的 `apply_scope_tables`；A 段的 ScopeCell
    ///    让已存在的子上下文 / fiber 立刻看见新表）；
    /// 3. 有存活 fiber 时：group 载体按新配置重排子项（private 的 `reconcile_children`，也就是
    ///    「父组停用时子项一起停」的落点），**不重挂**配置（`loader/patch-context`、volatile、
    ///    最小重挂归后续 L3 卡）；没有 fiber 时走 private 的 `init`。
    ///
    /// **`_force` 本卡忽略**（对齐 dsh `update(.., force)` 的入参形状，但这里即使 `force = true`
    /// 也不会在没有选项变化时重跑任何步骤）：`force` 的语义（dsh 的 `_patchContext([])`）归
    /// 后续 L3 卡。调用方别以为传 `true` 能触发重挂。
    pub async fn update(
        self: &Rc<Self>,
        options: EntryOptions,
        create: bool,
        _force: bool,
    ) -> Result<(), TreeError> {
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
        // 父链指向新的组（entry 换组 / 跨树移动时生效；ScopeCell 的父覆盖是唯一可变接缝）。
        // 放在 `disabled` 判定之前：移动 + 同时 disabled 的 entry 也要让 ctx 的父覆盖指到新组
        // （期间 `base_url_of` / 祖先解析不该读旧树），这一步不改 fiber。
        self.scope_cell.replace_parent(Some(parent.ctx()));
        if self.disabled() {
            self.dispose_fiber().await;
            return Ok(());
        }
        let alive = self
            .fiber
            .borrow()
            .as_ref()
            .is_some_and(|fiber| fiber.uid().is_some());
        if alive {
            // 重挂前：`loader/partial-dispose(entry, legacy, active = true)` → `loader/patch-context`
            // waterfall 包住「换覆盖表（+ L3 卡接上来的 fiber.update）」（§8.2 第 6 步；dsh 的顺序：
            // 先 emit 再 waterfall）。
            events::emit_partial_dispose(&self.ctx(), self.clone(), legacy, true);
            self.patch_context(&next, true)?;
            if next.group() {
                // group 的选项变了就按新配置重排 children（dsh 把这一步挂在 `internal/update` 上；
                // M1 的 hook 链是同步的，这里直接调）。父组 disabled 时子项在这一步一起停。
                self.reconcile_children().await;
            }
            // 存活 fiber 的配置 / volatile 重挂是后续 L3 卡。
            return Ok(());
        }
        // 还没有 fiber（init 在飞）：`_patch_context([])` 包住换覆盖表，然后启动插件（§8.1 第 6 步）。
        self.patch_context(&next, false)?;
        self.init()
    }

    /// `loader/patch-context` 的 waterfall（§7.2）：包住「换覆盖表（+ 需要时 `fiber.update`）」。
    ///
    /// 默认终端就是「按新选项换 [`ScopeCell`] 的两张表」（[`Entry::apply_scope_tables`]）；hook 不调
    /// `next` 即否决这一步，hook 报错按 waterfall 的语义上抛为 [`TreeError::Plugin`]。
    fn patch_context(
        self: &Rc<Self>,
        options: &EntryOptions,
        alive: bool,
    ) -> Result<(), TreeError> {
        let entry = self.clone();
        let options = options.clone();
        let event = events::PatchContextEvent::new(self.clone());
        self.ctx().waterfall(
            &events::patch_context(),
            event,
            EventScope::Unfiltered,
            move || {
                entry.apply_scope_tables(&options, alive);
            },
        )?;
        Ok(())
    }

    /// 发 `loader/volatile-update(paths)`（K11 三条硬规则；§7.2）：**只投所属 fiber**
    /// （`EventScope::Filtered`），监听者抛错只 warn 不上抛；路径为空不发。
    ///
    /// **调用方先把所有引用提交完再调**（规则 ①：监听者读到的是新值）。第 2 段的 volatile 提交
    /// 路径（`_commit_volatile`）调它；没有 fiber 时是 no-op。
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
    /// 本卡搬不走。**没人 provide 过的服务不告警**（上游在 `!impl` 时直接 `continue`）；首次建表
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

    /// 停掉已有 fiber（已 dispose 的句柄保留在 `fiber` 上，状态可查）。
    pub(crate) async fn dispose_fiber(&self) {
        let fiber = self.fiber.borrow().clone();
        if let Some(fiber) = fiber {
            if fiber.uid().is_some() {
                fiber.dispose().await;
            }
        }
    }

    /// 把父引用换成新组（跨组移动 / 跨树移动时由树改）。
    pub(crate) fn set_parent(&self, group: EntryGroup) {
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

    /// 启动插件：按 `resolve_name` 的优先级解析 `name` → [`PluginFactory::spawn`] 建 fiber。
    ///
    /// 导入失败（`name` 解析不到 / 内置载体未注册）记错误 + `loader` 日志，entry 保持无 fiber
    /// （其余 entry 继续）；`name` 解析不到是设计 §7.3 的 `loader.module_not_found`（报在
    /// `name` 位置：`details` 带 `specifier` 与 `at name`；源位置归 `Entry::get_location` 接线）。
    /// `PluginFactory::spawn` 失败原样上抛并记错。
    fn init(self: &Rc<Self>) -> Result<(), TreeError> {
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
        let Some(name) = options.name().map(str::to_owned) else {
            self.record_error(&CordisError::new(
                ErrorCode::LoaderEntryInvalid,
                "entry has no name",
            ));
            return Ok(());
        };
        let Some(tree) = self.tree() else {
            return Err(TreeError::Detached);
        };
        let factory = match tree.import(&name) {
            Ok(factory) => factory,
            Err(error) => {
                self.record_error(&import_failure(&name, &error));
                return Ok(());
            }
        };
        let config = options
            .config()
            .map(ConfigValue::to_json)
            .unwrap_or(Value::Null);
        match factory.spawn(&self.ctx, config) {
            Ok(fiber) => {
                *self.fiber.borrow_mut() = Some(fiber);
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
