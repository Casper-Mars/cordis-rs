//! 托管 entry 树 `plugins.yaml`（M5 方案 §6.2 / D-M5-05）。
//!
//! 顶层是 entry 数组，与 `cordis.yaml` 同格式（loader 直接能吃）；每行 `id` = 插件名、`name` = 插件名
//! （裸名）。CLI 独占写：写回时**只改 `disabled`**，其余键（`config` / `group` / `isolate` / `inject` /
//! `intercept` / 未知键）原样保留；解析不了 / 有 loader 拒绝的值（`!!js`、类型不对）时不改任何东西，
//! 给 `plugin.entries_broken`。
//!
//! 解析与写回**复用 loader 的同一份实现**：读走 [`cordis_loader::yaml::parse_entry_yaml`]（YAML 1.2 core +
//! 1 基行列 + `!!js` 拒收）、选项校验走 [`cordis_loader::entry::validate_options`]、写走
//! [`cordis_loader::emit::stringify_entries`]（不输出 alias）。

use std::path::Path;

use cordis_loader::emit::{stringify_entries, StringifyOptions};
use cordis_loader::entry::{format_option_path, validate_options, EntryOptions};
use cordis_loader::value::{ConfigObject, ConfigValue};
use cordis_loader::yaml::parse_entry_yaml;

use crate::error::{StoreError, ENTRIES_BROKEN};
use crate::storage::write_atomic;

/// 托管 entry 树的文件名（`<home>/plugins.yaml`）。
pub const MANAGED_ENTRIES_FILE: &str = "plugins.yaml";

/// 托管 entry 树（`plugins.yaml`）的内存形态：原始行（已过 loader 的选项校验，原样保留所有键）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Entries {
    rows: Vec<ConfigValue>,
}

impl Entries {
    /// 空表（缺文件 / 空文件 = 合法空表）。
    pub fn empty() -> Self {
        Self { rows: Vec::new() }
    }

    /// 解析一份 `plugins.yaml` 源文；`path` 只进错误消息（不读文件）。
    ///
    /// 空文件 / 只有注释 = 空表；顶层不是数组、条目不是对象、loader 不接受的值（`!!js`、类型不对、
    /// group 的 `config` 不是数组……）都归 `plugin.entries_broken`。
    pub fn parse(source: &str, path: &str) -> Result<Self, StoreError> {
        let document = match parse_entry_yaml(path, source) {
            Ok(Some(document)) => document,
            Ok(None) => return Ok(Self::empty()),
            Err(error) => {
                return Err(entries_error(
                    path,
                    format!(
                        "invalid yaml: {} (at {})",
                        error.message(),
                        error.location()
                    ),
                ));
            }
        };
        let ConfigValue::Array(items) = document.value() else {
            return Err(entries_error(
                path,
                format!(
                    "plugins.yaml must be a top-level array of entries, got {}",
                    value_kind(document.value())
                ),
            ));
        };
        let mut rows = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            if !matches!(item, ConfigValue::Object(_)) {
                return Err(entries_error(
                    path,
                    format!(
                        "entry[{index}]: expected a mapping, got {}",
                        value_kind(item)
                    ),
                ));
            }
            let options = EntryOptions::from_value(item.clone());
            let issues = validate_options(&options, true);
            if let Some(issue) = issues.first() {
                let option_path = format_option_path(&issue.path);
                let where_text = if option_path.is_empty() {
                    format!("entry[{index}]")
                } else {
                    format!("entry[{index}].{option_path}")
                };
                return Err(entries_error(
                    path,
                    format!("{where_text}: {}", issue.message),
                ));
            }
            rows.push(item.clone());
        }
        Ok(Self { rows })
    }

    /// 从文件读托管 entry 树：缺文件 / 空文件 = 空表；读不了 / 解析不了 → `plugin.entries_broken`。
    pub fn load(path: &Path) -> Result<Self, StoreError> {
        let label = path.display().to_string();
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text, &label),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::empty()),
            Err(error) => Err(entries_error(
                &label,
                format!("cannot read plugins.yaml: {error}"),
            )),
        }
    }

    /// 原始行（保序；每行是校验过的 entry 对象，所有键原样）。
    pub fn rows(&self) -> &[ConfigValue] {
        &self.rows
    }

    /// 行数。
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// 是否空表。
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// 按 id 找一行（`id` 缺省时退回 `name`；托管行两者都是插件名）。
    pub fn row(&self, id: &str) -> Option<&ConfigValue> {
        self.rows.iter().find(|row| row_key(row) == Some(id))
    }

    /// 该行的 `disabled`：行不存在 → `None`；`disabled` 缺省 = `false`。
    pub fn disabled(&self, id: &str) -> Option<bool> {
        let row = self.row(id)?;
        Some(matches!(row.get("disabled"), Some(ConfigValue::Bool(true))))
    }

    /// 只改一行的 `disabled`（其余键原样保留）；返回是否找到这一行。
    ///
    /// 已存在 `disabled` 原位替换（保键序）；没有就追加在行尾。别的键一棵不动（同一个共享节点）。
    pub fn set_disabled(&mut self, id: &str, disabled: bool) -> bool {
        let Some(index) = self.rows.iter().position(|row| row_key(row) == Some(id)) else {
            return false;
        };
        self.rows[index] = with_disabled(&self.rows[index], disabled);
        true
    }

    /// 确保有一行（`id` / `name` = 插件名，`disabled` = 给定值）；返回是否**新增**了行（T4 的 `add` / `disable`）。
    ///
    /// 已存在（按 `id` 优先、缺省 `name` 认）→ 只改 `disabled`，其余键原样保留，返回 `false`；
    /// 不存在 → 在末尾追加一行 `{ id, name, disabled }`（键序与 §6.2 的样例一致），返回 `true`。
    pub fn ensure_row(&mut self, id: &str, name: &str, disabled: bool) -> bool {
        if self.set_disabled(id, disabled) {
            return false;
        }
        let mut row = ConfigObject::new();
        row.insert("id", ConfigValue::str(id));
        row.insert("name", ConfigValue::str(name));
        row.insert("disabled", ConfigValue::Bool(disabled));
        self.rows.push(ConfigValue::object(row));
        true
    }

    /// 删掉一行（按 `id` 优先、缺省 `name` 认）；返回是否真删掉了（T4 的 `remove`）。
    pub fn remove_row(&mut self, id: &str) -> bool {
        let Some(index) = self.rows.iter().position(|row| row_key(row) == Some(id)) else {
            return false;
        };
        self.rows.remove(index);
        true
    }

    /// 序列化整份托管 entry 树（顶层数组；走 loader 的 emitter，不输出 alias）。
    pub fn to_yaml(&self) -> String {
        stringify_entries(
            &ConfigValue::array(self.rows.clone()),
            &StringifyOptions::default(),
        )
    }

    /// 整文件写回（原子写：临时文件 + fsync + rename；父目录缺就建）。
    pub fn write(&self, path: &Path) -> Result<(), StoreError> {
        write_atomic(path, self.to_yaml().as_bytes())
    }

    /// 文件级「只改一行的 `disabled`」：读 → 校验 → 改 → 原子写回。
    ///
    /// - 文件解析不了 / 有 loader 拒绝的值 → `plugin.entries_broken`，**不改任何东西**（不写文件）；
    /// - 找不到这一行 → `Ok(false)`，不写文件（也不建文件）；
    /// - 该行已经是这个 `disabled` → `Ok(true)`，不写文件（幂等）；
    /// - 否则写回并 `Ok(true)`。
    pub fn set_disabled_in_file(path: &Path, id: &str, disabled: bool) -> Result<bool, StoreError> {
        let mut entries = Self::load(path)?;
        let was = entries.disabled(id);
        if !entries.set_disabled(id, disabled) {
            return Ok(false);
        }
        if was == Some(disabled) {
            return Ok(true);
        }
        entries.write(path)?;
        Ok(true)
    }
}

/// 一行的身份：`id` 优先，缺省用 `name`（托管行两者都是插件名）。
///
/// 公开给 CLI 层（`list` 的 entry id / 将来的 `doctor` / `info` 共用这一条规则）：不另写第二份
/// 「`id` 优先、缺省 `name`」的判定。
pub fn row_key(row: &ConfigValue) -> Option<&str> {
    match row.get("id") {
        Some(ConfigValue::Str(text)) => Some(text.as_ref()),
        _ => match row.get("name") {
            Some(ConfigValue::Str(text)) => Some(text.as_ref()),
            _ => None,
        },
    }
}

/// 只替换一行里的 `disabled`，其余键原样保留（键序不变；`disabled` 原有则原位替换）。
fn with_disabled(row: &ConfigValue, disabled: bool) -> ConfigValue {
    let ConfigValue::Object(object) = row else {
        return row.clone();
    };
    let mut next = (**object).clone();
    next.insert("disabled", ConfigValue::Bool(disabled));
    ConfigValue::object(next)
}

/// 值的类型名（错误消息里用）。
fn value_kind(value: &ConfigValue) -> &'static str {
    match value {
        ConfigValue::Null => "null",
        ConfigValue::Bool(_) => "bool",
        ConfigValue::Int(_) => "integer",
        ConfigValue::Float(_) => "float",
        ConfigValue::Str(_) => "string",
        ConfigValue::Array(_) => "array",
        ConfigValue::Object(_) => "mapping",
    }
}

/// 条目侧错误：`plugin.entries_broken`，消息带文件路径（§7.3）。
fn entries_error(path: &str, message: impl Into<String>) -> StoreError {
    StoreError::new(ENTRIES_BROKEN, format!("{path}: {}", message.into()))
}
