//! `cordis:include` 载体与文件树（L6 / L3；设计 §8.3 / §8.4 / §9.3；API-15；D-M2-26）。
//!
//! **本段落地的范围**（第 1 / 3 段）：文件读链 —— `path` 相对 `base_url` 解析成 `filename`
//! （扩展名只认 `.json` / `.yaml` / `.yml`，其它在构造时报错）、`base_url` 换成 include 文件
//! 自身、`ensure_insert_ids`（patch 的 `insert` 条目必须带 id）、读文件 → 解析（`.json` 与 YAML
//! 走同一条 [`parse_entry_yaml`]）→ 形状校验（顶层数组 / 条目对象，错误带位置，`!!js` 报
//! `config.expression_unsupported`）、缺文件时用 `initial` 写盘再读、匿名 id 分配与「形状相同 +
//! 同父」的复用（[`crate::tree::AnonymousIds`]）、每次切树都 `apply_patches` 重放、
//! `root.update(tree)` 的最小化重挂，以及 [`Include::refresh`]（只到「读 → 应用」这一步）。
//!
//! **第 2 段落在这里**：[`journal`] 子模块 —— journal 的记录 / 合并 / 恢复（`record` /
//! `merge_records` / `merge` / `restore`）、三向对账 `reconcile`（**文件赢**、冲突回报）与
//! `apply_journal`（按 `EntryParent` 把 journal 叠到 entry 列表上）；记录形状 `JournalRecord` /
//! `JournalChanges` / `EntryParent` / `Journal` 复用 [`crate::patch`] 那一份。
//!
//! **不在本段**：写回路径 / drain 单飞循环 / `flush` / `stop` / 持久化错误（第 3 段）；文件监听
//! （M3）；表达式（D9）。
//!
//! ## 读链（§8.3 的 `_read`）
//!
//! 1. `FileStore::read(filename)`；读失败 → [`ConfigFileError`] `stage = read`。内容与 cache 相同
//!    → 直接返回（no-op）。
//! 2. 解析走 [`parse_entry_yaml`]（`.json` 同一条）：第一条 error / warning / 未解析 alias 即
//!    `stage = parse`（带位置）；`!!js` 是 `config.expression_unsupported`（带位置）。
//! 3. 形状校验：顶层必须是数组、条目（含 `group: true` 的 `config` 里的子条目）必须是对象；否则
//!    `stage = validate`，逐条带位置（空文件 / 截断文件按「不是数组」落这一支）。
//! 4. 匿名 id：`AnonymousIds` 记着上一轮分配过的匿名条目；形状相同 + 同父时复用旧 id（改邻居不
//!    重挂），其余新分配；新 id 只在内存（写盘归第 2 段）。
//! 5. 每次切树都 `apply_patches(cache.data, patches)` 重放（不是只在初始加载），然后
//!    `root.update(tree)` 按 id 做增 / 改 / 删 —— 只有选项真的变了的条目才会重挂
//!    （`Entry::update` 的 `changes` 与 `volatile_only`，§8.2）。
//!
//! 初始装载（载体 `apply`）在读失败且是 `FileError::NotFound` 时用 `initial`：`ensure_ids` →
//! `dump(initial)` → `FileStore::write(expected = None)` → 再读一次；没有 `initial` 就报
//! `config file not found` 拒绝启动。文件存在时**不**写 `initial`。
//!
//! ## 错误形状
//!
//! [`ConfigFileError`] = `{ stage, path, issues }`（设计 §7.3 的 `loader.config_file`）：`stage` 是
//! `read` / `parse` / `validate`，`issues` 是 `{ message, location }`（1 基行 / UTF-16 列，文件名
//! 就是 `filename`）。`!!js` 走 `config.expression_unsupported`。转成 `CordisError` 时 `details`
//! 带 `stage=…` / `path=…` / 每条 issue 的 `message (at file:line:col)`；[`Include::refresh`] 里的
//! 读 / 解析 / 形状失败只 warn（保留上一份好树），`initial` 装载失败把错误交给 fiber（载体
//! `apply` 失败）。
//!
//! ## 接缝与边界
//!
//! - **载体**：[`IncludeCarrier`] 是 `cordis:include` 的内置载体（`inject: ["loader"]`，文件访问
//!   走 `Loader::store`）。它不默认登记在每一棵树上：需要在 Loader 的树上（[`crate::loader`]
//!   装上时登记）或 include 子树上（本模块登记）才解析得到 —— 只建树不装 Loader 的调用方没有
//!   `loader` 服务，也没有 `FileStore` 可注入。
//! - **宿主持有 Include**：树侧只存弱引用（`Context` 注解 `INCLUDE_KEY`）；[`Include::from_tree`]
//!   从 include 子树（`entry.subtree()`）取回 `Rc<Include>` —— 对应上游「`entry.subtree as Include`」。
//! - **不直接碰文件系统**（不变式 6）：读 / 写都走注入的 [`FileStore`]。
//! - **不监听文件**：`refresh()` 是唯一外部触发（M2 拉取式）。
//! - 初始写盘用 `dump(initial)`：YAML 走 `emit::dump_include`（保留共享的 alias 策略，D-M2-19），
//!   `.json` 走 `serde_json` 的缩进输出（键序按字母序，是 `ConfigValue::to_json` 的既有边界口径）。

use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use cordis_core::{
    Context, ContextKey, CordisError, Disposer, ErrorCode, Inject, LocalBoxFuture, Plugin,
};
use serde_json::Value;

use crate::emit::{dump_include, StringifyOptions};
use crate::entry::{base_url_of, entry_of, EntryOptions};
use crate::fs::{FileError, FileStore};
use crate::group::group_children;
use crate::loader::LOADER_KEY;
use crate::patch::{apply_patches, ensure_ids, ensure_insert_ids, PatchOptions, Warn};
use crate::resolve::{
    plugin_factory, resolve_relative, BuiltinKind, PluginFactory, CORDIS_INCLUDE,
};
use crate::tree::{AnonymousIds, EntrySourceLocate, EntryTree};
use crate::value::ConfigValue;
use crate::yaml::{parse_entry_yaml, Document, PathSeg, SourceLocation, YamlError};

pub mod journal;

/// 树侧上下文上的 Include 句柄（弱引用；树 → 上下文 → 注解 → Include → 树 不能成强环）。
static INCLUDE_KEY: ContextKey<Weak<Include>> = ContextKey::new();

/// include 文件的类型（构造时按扩展名定下；读解析对两者是同一条，只有写回形态不同）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileKind {
    /// `.json`。
    Json,
    /// `.yaml` / `.yml`。
    Yaml,
}

impl FileKind {
    /// 按扩展名认类型：只认 `.json` / `.yaml` / `.yml`，其它（含没有扩展名）报错。
    fn from_path(path: &Path) -> Result<Self, CordisError> {
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| format!(".{extension}"))
            .unwrap_or_default();
        match extension.as_str() {
            ".json" => Ok(Self::Json),
            ".yaml" | ".yml" => Ok(Self::Yaml),
            _ => Err(CordisError::new(
                ErrorCode::ConfigInvalid,
                format!("extension \"{extension}\" not supported"),
            )
            .with_detail(format!("path={}", path.display()))),
        }
    }
}

/// Include 的配置（设计 §9.3）：`path` 必填；`initial` / `patches` / `enable_logs` 可缺省。
#[derive(Clone, Debug)]
struct IncludeConfig {
    /// 相对 `base_url` 解析的文件路径。
    path: String,
    /// 只在文件缺失时用的初始 entry 列表。
    initial: Option<Vec<EntryOptions>>,
    /// 叠在文件上的 patch 列表（构造时 `ensure_insert_ids`，每次切树都重放）。
    patches: Vec<PatchOptions>,
    /// 子树日志开关（缺省继承父树）。
    enable_logs: Option<bool>,
}

impl IncludeConfig {
    /// 从载体配置值解析（`path` 字符串、`initial` 数组、`patches` 数组、`enable_logs` 布尔）。
    ///
    /// `enable_logs` 缺省时认上游的 camelCase 写法 `enableLogs`（同一含义的别名）。
    fn validate(raw: &Value) -> Result<Self, CordisError> {
        let Value::Object(object) = raw else {
            return Err(CordisError::new(
                ErrorCode::ConfigInvalid,
                "include config must be an object",
            ));
        };
        let path = match object.get("path") {
            Some(Value::String(path)) => path.clone(),
            _ => {
                return Err(CordisError::new(
                    ErrorCode::ConfigInvalid,
                    "include config: path is required and must be a string",
                ));
            }
        };
        let initial = match object.get("initial") {
            None | Some(Value::Null) => None,
            Some(Value::Array(items)) => Some(items.iter().map(EntryOptions::from_json).collect()),
            Some(_) => {
                return Err(CordisError::new(
                    ErrorCode::ConfigInvalid,
                    "include config: initial must be an array",
                ));
            }
        };
        let patches = match object.get("patches") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items.iter().map(PatchOptions::from_json).collect(),
            Some(_) => {
                return Err(CordisError::new(
                    ErrorCode::ConfigInvalid,
                    "include config: patches must be an array",
                ));
            }
        };
        let enable_logs = match object
            .get("enable_logs")
            .or_else(|| object.get("enableLogs"))
        {
            None | Some(Value::Null) => None,
            Some(Value::Bool(flag)) => Some(*flag),
            Some(_) => {
                return Err(CordisError::new(
                    ErrorCode::ConfigInvalid,
                    "include config: enable_logs must be a boolean",
                ));
            }
        };
        Ok(Self {
            path,
            initial,
            patches,
            enable_logs,
        })
    }
}

/// 配置文件的失败阶段（设计 §7.3 的 `loader.config_file` 的 `stage`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConfigStage {
    /// 读失败（`FileStore::read` 的任意错误、缺文件且没有 `initial`）。
    Read,
    /// 解析失败（语法错 / 未知 tag / 未解析 alias / 别名在锚点前 / `!!js`）。
    Parse,
    /// 形状校验失败（顶层不是数组 / 条目不是对象）。
    Validate,
}

impl ConfigStage {
    /// 稳定的小写名字（`read` / `parse` / `validate`；进 `CordisError` 的 `stage=…` 细节）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Parse => "parse",
            Self::Validate => "validate",
        }
    }
}

impl fmt::Display for ConfigStage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 一条配置文件 issue：消息主体 + 源位置（设计 §7.3 的 `issues: Vec<{message, location}>`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigIssue {
    /// 消息主体（英文句式，沿用 dsh）。
    pub message: String,
    /// 出错位置（1 基行 / UTF-16 列；文件名是 include 的 `filename`）。
    pub location: SourceLocation,
}

/// 配置文件读 / 解析 / 形状失败（设计 §7.3 的 `ConfigFileError`，错误码 `loader.config_file`；
/// `!!js` 那一支的错误码是 `config.expression_unsupported`）。
///
/// `stage` 分三档（[`ConfigStage`]）：读 / 解析 / 形状校验；`issues` 是带位置的逐条 issue；
/// `cause` 记读失败的内因（例如 `file not found`、`config file not found`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigFileError {
    stage: ConfigStage,
    path: String,
    issues: Vec<ConfigIssue>,
    cause: Option<String>,
    code: ErrorCode,
}

impl ConfigFileError {
    /// 读失败（`FileStore` 的错误；没有源位置，issues 为空）。
    fn read(path: &Path, cause: Option<String>) -> Self {
        Self {
            stage: ConfigStage::Read,
            path: path.display().to_string(),
            issues: Vec::new(),
            cause,
            code: ErrorCode::LoaderConfigFile,
        }
    }

    /// 缺文件且没有 `initial`：明确报 `config file not found` 拒绝启动（设计 §8.6）。
    fn missing(path: &Path) -> Self {
        Self::read(path, Some("config file not found".to_owned()))
    }

    /// 解析失败（`YamlError` 的分类定错误码：`!!js` 是 `config.expression_unsupported`）。
    fn parse(filename: &str, error: &YamlError) -> Self {
        Self {
            stage: ConfigStage::Parse,
            path: filename.to_owned(),
            issues: vec![ConfigIssue {
                message: error.message().to_owned(),
                location: error.location().clone(),
            }],
            cause: None,
            code: error.error_code(),
        }
    }

    /// 形状校验失败（顶层不是数组 / 条目不是对象；每条都带位置）。
    fn validate(filename: &str, issues: Vec<ConfigIssue>) -> Self {
        Self {
            stage: ConfigStage::Validate,
            path: filename.to_owned(),
            issues,
            cause: None,
            code: ErrorCode::LoaderConfigFile,
        }
    }

    /// 失败阶段（`read` / `parse` / `validate`）。
    pub fn stage(&self) -> ConfigStage {
        self.stage
    }

    /// 出错的文件路径（`filename` 的字符串形态）。
    pub fn path(&self) -> &str {
        &self.path
    }

    /// 带位置的 issue 列表（读失败时为空）。
    pub fn issues(&self) -> &[ConfigIssue] {
        &self.issues
    }

    /// 稳定错误码（`loader.config_file`；`!!js` 是 `config.expression_unsupported`）。
    pub fn error_code(&self) -> ErrorCode {
        self.code
    }

    /// 转成内核统一错误：`message` 是完整文案（含逐条 issue 的 `file:line:col`），`details` 带
    /// `stage=…` / `path=…` / 每条 issue / `cause=…`。
    pub fn to_cordis_error(&self) -> CordisError {
        let mut error = CordisError::new(self.code, self.to_string());
        error = error.with_detail(format!("stage={}", self.stage.as_str()));
        error = error.with_detail(format!("path={}", self.path));
        for issue in &self.issues {
            error = error.with_detail(format!("{} (at {})", issue.message, issue.location));
        }
        if let Some(cause) = &self.cause {
            error = error.with_detail(format!("cause={cause}"));
        }
        error
    }
}

impl fmt::Display for ConfigFileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "failed to {} config file {}",
            self.stage.as_str(),
            self.path
        )?;
        if let Some(cause) = &self.cause {
            write!(formatter, ": {cause}")?;
        }
        for issue in &self.issues {
            write!(
                formatter,
                "\\n  - {} (at {})",
                issue.message, issue.location
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigFileError {}

impl From<ConfigFileError> for CordisError {
    fn from(error: ConfigFileError) -> Self {
        error.to_cordis_error()
    }
}

/// 一份已读入的文件快照（设计 §8.3 的 `Snapshot`）：内容、分配过 id 的文件行、解析文档（位置）。
#[derive(Debug)]
struct Snapshot {
    /// 读入的原文（判断「内容没变 → no-op」与第 2 段的 `expected`）。
    content: String,
    /// 文件行（`_assign_ids` 之后、`apply_patches` 之前；patch 不烘进来）。
    data: Vec<EntryOptions>,
    /// 解析文档（位置查询；读 / 形状校验时已经用过一次，这里存下来给 entry 源位置）。
    syntax: Option<Document>,
}

/// `cordis:include` 的文件树句柄（`EntryTree` 的插件壳；API-15 的 `Include::{refresh}`）。
///
/// 由载体 `apply` 建出来，经 include 子树的上下文注解弱引用持有；宿主用
/// [`Include::from_tree`]（`entry.subtree()` → 本类型）拿 `Rc<Include>` 来调 [`Include::refresh`]。
/// `flush` / `stop` 归第 2 / 3 段。
pub struct Include {
    /// 带上 `INCLUDE_KEY` 弱引用的上下文（子树根上下文的父；`EntryTree::new` 回填 `entry.subtree`）。
    ctx: Context,
    /// include 文件的完整路径（`path` 按父树的 `base_url` 解析后的结果）。
    filename: PathBuf,
    /// 文件类型（按扩展名定；只影响初始写盘的 dump 形态）。
    kind: FileKind,
    /// 文件访问接缝（来自 Loader 的 store）。
    store: Rc<dyn FileStore>,
    /// 当前配置（`patches` 会被 `apply_patches` 的就地写入改到，id 要跨轮稳定）。
    config: RefCell<IncludeConfig>,
    /// include 子树（`EntryTree::new` 建在 `ctx` 下，自动回填到 include entry 的 `subtree`）。
    tree: RefCell<Option<EntryTree>>,
    /// 最近一次好文件快照（`None` = 还没读过；失败不改它，保住上一份好树）。
    cache: RefCell<Option<Snapshot>>,
    /// 匿名条目的 id 分配器（`_assignIds`；跨轮保留「形状相同 + 同父 → 复用旧 id」）。
    anonymous: RefCell<AnonymousIds>,
    /// patch 告警回调（走 `loader` 门面的 warn）。
    warn: Warn,
}

impl fmt::Debug for Include {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Include")
            .field("filename", &self.filename)
            .field("kind", &self.kind)
            .field("cached", &self.cache.borrow().is_some())
            .field("patches", &self.config.borrow().patches.len())
            .finish()
    }
}

impl Include {
    /// 从 include 子树（`entry.subtree()`）取回 `Rc<Include>`（上游的 `entry.subtree as Include`）。
    ///
    /// 不是 include 子树（没有注解 / 载体实例已经释放）时返回 `None`。
    pub fn from_tree(tree: &EntryTree) -> Option<Rc<Include>> {
        tree.ctx()
            .annotation(INCLUDE_KEY)
            .and_then(|weak| weak.upgrade())
    }

    /// include 文件的完整路径（`path` 按父树的 `base_url` 解析后的结果）。
    pub fn filename(&self) -> &Path {
        &self.filename
    }

    /// include 子树（`EntryTree` 的「子类」在 Rust 侧是独立对象，由本方法取；建好前是 `None`）。
    pub fn tree(&self) -> Option<EntryTree> {
        self.tree.borrow().clone()
    }

    /// 重新读文件并应用（`refresh()` = 读 → 应用；本段不含对账 / 写回的 drain）。
    ///
    /// - 内容与 cache 相同 → no-op（不解析、不切树）；
    /// - 读 / 解析 / 形状失败 → 记一条 `loader` warn，**保留上一份好树**，返回 `Ok`（对齐上游
    ///   `refresh()` 不抛、只 warn；`flush()` 的持久化错误归第 2 / 3 段）；
    /// - 成功 → `apply_patches` 重放 → `root.update(tree)` 最小化重挂。
    ///
    /// `refresh()` 是 M2 的**唯一外部触发**（不做文件监听；M3 的 hmr 在文件变更时调它）。
    ///
    /// # Errors
    ///
    /// 本段恒 `Ok`（读 / 解析失败只 warn）；签名留出第 2 / 3 段 `flush()` 的持久化错误。
    pub async fn refresh(&self) -> Result<(), CordisError> {
        match self.read_and_apply(false).await {
            Ok(()) => Ok(()),
            Err(error) => {
                self.ctx.logger("loader").warn(error.to_string());
                Ok(())
            }
        }
    }

    /// 读 → 解析 → 形状校验 → 分配 id → 缓存 → 应用（§8.3 的 `_read` + `_schedule_apply`）。
    ///
    /// `allow_initial` 只在初始装载（载体的 `apply`）为真：文件不存在时先写 `initial` 再读。
    async fn read_and_apply(&self, allow_initial: bool) -> Result<(), ConfigFileError> {
        let content = self.read_content(allow_initial)?;
        if self
            .cache
            .borrow()
            .as_ref()
            .is_some_and(|snapshot| snapshot.content == content)
        {
            return Ok(());
        }
        let filename = self.filename.display().to_string();
        let (mut data, document) = self.parse_content(&filename, &content)?;
        self.assign_ids(&mut data);
        *self.cache.borrow_mut() = Some(Snapshot {
            content,
            data,
            syntax: Some(document),
        });
        self.apply_tree().await;
        Ok(())
    }

    /// 读文件（初始装载时按 `initial` 兜底，§8.4）：只在 `FileError::NotFound` 时用 `initial`。
    fn read_content(&self, allow_initial: bool) -> Result<String, ConfigFileError> {
        match self.store.read(&self.filename) {
            Ok(content) => Ok(content),
            Err(FileError::NotFound) if allow_initial => {
                let Some(mut initial) = self.config.borrow().initial.clone() else {
                    return Err(ConfigFileError::missing(&self.filename));
                };
                ensure_ids(&mut initial, &|id| self.tree_contains(id));
                let text = self.dump(&initial);
                self.store
                    .write(&self.filename, &text, None)
                    .map_err(|error| {
                        ConfigFileError::read(
                            &self.filename,
                            Some(format!("failed to write initial config file: {error}")),
                        )
                    })?;
                self.store
                    .read(&self.filename)
                    .map_err(|error| ConfigFileError::read(&self.filename, Some(error.to_string())))
            }
            Err(error) => Err(ConfigFileError::read(
                &self.filename,
                Some(error.to_string()),
            )),
        }
    }

    /// 解析 + 形状校验（§8.3 的 `_read` 第 2 / 3 步）：顶层数组、条目对象（含 group 子条目）。
    fn parse_content(
        &self,
        filename: &str,
        content: &str,
    ) -> Result<(Vec<EntryOptions>, Document), ConfigFileError> {
        let document = match parse_entry_yaml(filename, content) {
            Ok(Some(document)) => document,
            Ok(None) => {
                return Err(ConfigFileError::validate(
                    filename,
                    vec![ConfigIssue {
                        message: "config file must be a top-level array".to_owned(),
                        location: at(filename, 1, 1),
                    }],
                ));
            }
            Err(error) => return Err(ConfigFileError::parse(filename, &error)),
        };
        let ConfigValue::Array(items) = document.value() else {
            let location = document.locate(&[]).unwrap_or_else(|| at(filename, 1, 1));
            return Err(ConfigFileError::validate(
                filename,
                vec![ConfigIssue {
                    message: "config file must be a top-level array".to_owned(),
                    location,
                }],
            ));
        };
        let mut invalid = Vec::new();
        find_invalid_entries(items, &mut Vec::new(), &mut invalid);
        if !invalid.is_empty() {
            let issues = invalid
                .into_iter()
                .map(|path| {
                    let location = document.locate(&path).unwrap_or_else(|| at(filename, 1, 1));
                    ConfigIssue {
                        message: "entry must be an object".to_owned(),
                        location,
                    }
                })
                .collect();
            return Err(ConfigFileError::validate(filename, issues));
        }
        let data = items
            .iter()
            .cloned()
            .map(EntryOptions::from_value)
            .collect();
        Ok((data, document))
    }

    /// 给匿名条目分配 id（`_assignIds`）：显式 id（文件行 + patch 的 `insert`）与已挂载的 entry
    /// 都避开；**形状相同 + 同父**的匿名条目复用上一轮的 id（改邻居不会把它重挂）。
    fn assign_ids(&self, data: &mut [EntryOptions]) {
        let mut blocked = HashSet::new();
        for patch in &self.config.borrow().patches {
            if let Some(insert) = patch.insert() {
                collect_explicit_ids(&insert, &mut blocked);
            }
        }
        let reserved = |id: &str| self.tree_contains(id);
        let used = |id: &str| blocked.contains(id);
        self.anonymous
            .borrow_mut()
            .assign_avoiding(data, None, &used, &reserved);
    }

    /// 应用（§8.3 的 `_schedule_apply`）：`apply_patches` 重放 → `root.update(tree)`。
    ///
    /// `apply_patches` 会把 `config` 覆盖里新分配的 id 写回 `patches`，所以它改的是本 Include 的
    /// `config.patches`（同一份跨轮保留）；`root.update` 按 id 对账，选项没变的 entry 不重挂。
    async fn apply_tree(&self) {
        let data = self
            .cache
            .borrow()
            .as_ref()
            .map(|snapshot| snapshot.data.clone());
        let Some(data) = data else {
            return;
        };
        let combined = {
            let mut config = self.config.borrow_mut();
            let result = apply_patches(&data, &mut config.patches, &self.warn);
            result.data
        };
        let tree = self.tree.borrow().clone();
        if let Some(tree) = tree {
            tree.root().update(combined).await;
        }
    }

    /// 初始 `ensure_insert_ids`（§8.4）：patch 的 `insert` 条目必须带 id，运行时改动才能按 id
    /// 路由回报；id 只写进本 Include 的 `config.patches`（写盘归第 2 段）。
    fn ensure_insert_ids(&self) {
        let mut config = self.config.borrow_mut();
        let used = |id: &str| self.tree_contains(id);
        ensure_insert_ids(&mut config.patches, &used);
    }

    /// 子树 `store` 里有没有这个局部 id（生成的 id 避开已挂载的 entry）。
    fn tree_contains(&self, id: &str) -> bool {
        self.tree
            .borrow()
            .as_ref()
            .is_some_and(|tree| tree.resolve(id).is_ok())
    }

    /// 初始写盘的 dump（`initial` 用）：YAML 走 `dump_include`（保留共享），`.json` 走缩进输出。
    fn dump(&self, entries: &[EntryOptions]) -> String {
        let value = ConfigValue::array(
            entries
                .iter()
                .cloned()
                .map(EntryOptions::into_value)
                .collect(),
        );
        match self.kind {
            FileKind::Yaml => dump_include(&value, &StringifyOptions::default()),
            FileKind::Json => {
                let json = value.to_json();
                serde_json::to_string_pretty(&json).unwrap_or_else(|_| json.to_string())
            }
        }
    }

    /// entry 的源位置（`EntryTree::set_entry_source` 接缝）：文件行里按 id 找到值路径，再映射到
    /// 解析文档的位置（`Document::locate`）。patch 内嵌 / 覆盖的条目不在文件行里 → `None`。
    fn locate_entry(&self, id: &str) -> Option<SourceLocation> {
        let cache = self.cache.borrow();
        let snapshot = cache.as_ref()?;
        let document = snapshot.syntax.as_ref()?;
        let path = find_entry_path(&snapshot.data, id)?;
        document.locate(&path)
    }
}

/// `cordis:include` 载体（内置名：[`CORDIS_INCLUDE`]；设计 §8.4 / D-M2-26）。
///
/// `inject: ["loader"]`：文件访问接缝从 `Loader::store` 取（没有 loader 服务时 fiber 停在
/// `Pending`）。`apply` 里建 `Include` 与子树（`base_url` 换成 include 文件自身），登记载体与
/// 源位置，做初始装载（缺文件 → `initial`）；失败原样上抛（fiber 记错 / 快照 `Failed`）。
#[derive(Clone, Copy, Debug, Default)]
pub struct IncludeCarrier;

impl Plugin for IncludeCarrier {
    type Config = Value;

    fn name(&self) -> &str {
        CORDIS_INCLUDE
    }

    fn inject(&self) -> Inject {
        Inject::of(&["loader"])
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let entry = entry_of(&ctx).ok_or_else(|| {
                CordisError::new(
                    ErrorCode::Internal,
                    "cordis:include must be mounted under an entry",
                )
            })?;
            let loader = ctx.get(&LOADER_KEY).ok_or_else(|| {
                CordisError::new(
                    ErrorCode::Internal,
                    "cordis:include requires the loader service",
                )
            })?;
            let tree = entry.tree().ok_or_else(|| {
                CordisError::new(ErrorCode::Internal, "entry tree is no longer alive")
            })?;
            // `path` 相对父树的 base_url（= 父配置文件路径）解析；include 自己的 base_url 换成它的文件。
            let base = base_url_of(&ctx)
                .map(|base| (*base).clone())
                .unwrap_or_else(|| PathBuf::from("."));
            let config = IncludeConfig::validate(&config)?;
            let filename = resolve_relative(&base, &config.path);
            let kind = FileKind::from_path(&filename)?;
            let enable_logs = config.enable_logs.unwrap_or_else(|| tree.enable_logs());
            let store = loader.store().clone();
            let include: Rc<Include> = Rc::new_cyclic(|weak| Include {
                ctx: ctx.annotate(INCLUDE_KEY, Rc::new(weak.clone())),
                filename: filename.clone(),
                kind,
                store,
                config: RefCell::new(config),
                tree: RefCell::new(None),
                cache: RefCell::new(None),
                anonymous: RefCell::new(AnonymousIds::new()),
                warn: loader_warn(&ctx),
            });
            let subtree = EntryTree::new(include.ctx.clone(), tree.deps_with_base(filename))?;
            subtree.set_enable_logs(enable_logs);
            // 嵌套的 include 行也要解析到本载体（子树不是由 Loader 插件直接建的）。
            let _ = subtree.register_builtin(BuiltinKind::Include, include_factory());
            // entry 源位置接缝：文件行 → 解析文档的位置（entry 被移走 / cache 未被读时为 None）。
            let locate = Rc::downgrade(&include);
            let locate: EntrySourceLocate = Rc::new(move |id: &str| {
                locate
                    .upgrade()
                    .and_then(|include| include.locate_entry(id))
            });
            subtree.set_entry_source(Some(locate));
            *include.tree.borrow_mut() = Some(subtree);
            include.ensure_insert_ids();
            // 把句柄挂在 fiber 的 effect 上：fiber 卸载时随 effect 一起放掉（不留强环）。
            let kept = include.clone();
            ctx.effect("cordis:include/handle", move |_scope| {
                Ok(Disposer::from_fn(move || {
                    drop(kept);
                }))
            })?;
            include
                .read_and_apply(true)
                .await
                .map_err(CordisError::from)?;
            Ok(())
        })
    }
}

/// `cordis:include` 载体的工厂（Loader 的树与 include 子树登记在 `BuiltinKind::Include` 上）。
pub fn include_factory() -> Rc<dyn PluginFactory> {
    plugin_factory(|| IncludeCarrier)
}

/// 给 patch 告警回调接上 `loader` 门面的 warn（结构化字段按占位顺序填）。
fn loader_warn(ctx: &Context) -> Warn {
    let ctx = ctx.clone();
    Rc::new(move |message: &str, fields: &[&str]| {
        ctx.logger("loader").warn(format_warn(message, fields));
    })
}

/// `Warn` 的 `%C` / `%s` / `%d` 占位按顺序填字段（dsh 的格式化文案沿用过来）。
fn format_warn(message: &str, fields: &[&str]) -> String {
    let mut out = String::with_capacity(message.len());
    let mut fields = fields.iter();
    let mut chars = message.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match chars.peek().copied() {
            Some('C') | Some('s') | Some('d') => {
                chars.next();
                if let Some(field) = fields.next() {
                    out.push_str(field);
                }
            }
            Some(other) => {
                chars.next();
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

/// 位置兜底（空文档 / 文档里查不到路径时用 1:1）。
fn at(filename: &str, line: u32, column: u32) -> SourceLocation {
    SourceLocation {
        filename: filename.to_owned(),
        line,
        column,
    }
}

/// 条目形状校验（§8.3 第 3 步）：非对象条目逐个进 `invalid`（路径带 group 的 `config` 前缀）。
///
/// 与上游 `findInvalidEntries` 同形：`group: true` 且 `config` 是数组的条目递归子条目；非对象
/// （含数组 / 标量 / null）就是非法条目。
fn find_invalid_entries(
    items: &[ConfigValue],
    prefix: &mut Vec<PathSeg>,
    invalid: &mut Vec<Vec<PathSeg>>,
) {
    for (index, item) in items.iter().enumerate() {
        prefix.push(PathSeg::Index(index));
        let options = EntryOptions::from_value(item.clone());
        if options.as_object().is_none() {
            invalid.push(prefix.clone());
            prefix.pop();
            continue;
        }
        if options.group() && matches!(options.config(), Some(ConfigValue::Array(_))) {
            let children = group_children(options.config());
            let child_values: Vec<ConfigValue> =
                children.into_iter().map(EntryOptions::into_value).collect();
            prefix.push(PathSeg::Key(Rc::from("config")));
            find_invalid_entries(&child_values, prefix, invalid);
            prefix.pop();
        }
        prefix.pop();
    }
}

/// 在文件行（含 group 子行）里按 id 找值路径（上游的 `findEntry`）：解析文档的 `locate` 用。
fn find_entry_path(entries: &[EntryOptions], id: &str) -> Option<Vec<PathSeg>> {
    let mut prefix = Vec::new();
    walk_entries(entries, id, &mut prefix)
}

fn walk_entries(
    entries: &[EntryOptions],
    id: &str,
    prefix: &mut Vec<PathSeg>,
) -> Option<Vec<PathSeg>> {
    for (index, options) in entries.iter().enumerate() {
        prefix.push(PathSeg::Index(index));
        if options.id() == Some(id) {
            return Some(prefix.clone());
        }
        if options.group() && matches!(options.config(), Some(ConfigValue::Array(_))) {
            let children = group_children(options.config());
            prefix.push(PathSeg::Key(Rc::from("config")));
            if let Some(found) = walk_entries(&children, id, prefix) {
                return Some(found);
            }
            prefix.pop();
        }
        prefix.pop();
    }
    None
}

/// 收集条目（含 group 子条目）里的显式 id（patch 的 `insert` 占用）。
fn collect_explicit_ids(entries: &[EntryOptions], used: &mut HashSet<String>) {
    for options in entries {
        if let Some(id) = options.id().filter(|id| !id.is_empty()) {
            used.insert(id.to_owned());
        }
        if options.group() && matches!(options.config(), Some(ConfigValue::Array(_))) {
            let children = group_children(options.config());
            collect_explicit_ids(&children, used);
        }
    }
}
