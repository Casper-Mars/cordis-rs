//! `cordis:include` 载体与文件树（L6 / L3；设计 §8.3 / §8.4 / §9.3；API-15 / API-16；D-M2-22 / D-M2-23）。
//!
//! 本模块是 Include 的完整接线：读 → 对账 → 应用 → 写回，以及 drain 循环与 [`Include::refresh`] /
//! [`Include::flush`] / [`Include::stop`] 三个外部入口。文件读 / 写只走注入的 [`FileStore`]
//! （不变式 6）；记录 / 合并 / 对账 / 应用的规则在 [`journal`] 子模块，记录形状 `JournalRecord` /
//! `JournalChanges` / `EntryParent` / `Journal` 复用 [`crate::patch`] 那一份。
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
//!    重挂），其余新分配；新 id 只在内存。
//! 5. 与 cache 对账：`apply_patches` 拿索引 → `reconcile`（**冲突一律文件赢**：冲突项从 journal
//!    删掉，记 `config conflict in <file>: entry <id> …; file wins` 的 error 日志）。
//! 6. `cache = Snapshot{content, data, syntax}` → `Include::schedule_apply` → journal 非空则置
//!    `dirty_write`（文件改了而内存还有未落盘的改动 → 要写合并后的结果）。
//!
//! 应用（`schedule_apply` → 最小化重挂）：`apply_patches(cache.data, patches)` →
//! `apply_journal(data, journal)` → `root.update(tree)`。**只保留最新一份 pending tree**（旧的跳过）。
//! `EntryGroup::update` 按 id 做增 / 改 / 删；只有 id 与选项真的变了的条目才会重挂。
//!
//! ## 写回（§8.3 的 `_write`）
//!
//! 1. 没有 cache 或 journal 空 → no-op。
//! 2. 先读一次当前文件：缺失 → warn 保留 journal；内容与 `cache.content` 不同 → **别人改了文件**：
//!    置 `dirty_read` + `dirty_write` 重来一轮（下一轮先对账，S-FS-03）。
//! 3. 取批（`batch = journal`，置空；之后的新改动归下一轮）；写失败时 `restore` 把批合回 journal。
//! 4. 克隆 `cache.data` 与 `patches` → `route_journal(batch, data, patches, warn)`：返回 true 表示
//!    patch 被改了 → 更新本 include 的 `config.patches` 并通过父 entry 的 `fiber.update` 持久化
//!    （不 await；drain 循环不等 fiber）；没有父 entry → warn「运行时改了 patch 但无法持久化」。
//! 5. 文件内容没变（只有 patch 变了 / 只补了匿名 id）→ `Include::schedule_apply` 返回。
//! 6. `dump(data)`（YAML 走 `emit::dump_include` 保留共享 alias / `.json` 走 serde_json）→
//!    `FileStore::write(path, text, expected = cache.content)`：`Stale` → 置 `dirty_read` +
//!    `dirty_write` 重试；`PermissionDenied` → `restore` + warn 保留 journal；其它失败 →
//!    `restore` + 上抛（drain 记 `persistence_error`）。
//! 7. 成功 → `cache = Snapshot{content: text, data}` → `Include::schedule_apply`。
//!
//! ## drain 单飞、flush 与 stop
//!
//! `dirty_read` / `dirty_write` 两个标志由一个循环消费（`drain_loop`）；读失败只 warn
//! （半写文件是常态，留下 `persistence_error` 并保留 `dirty_write` 给下一次触发），写失败保留
//! `persistence_error` 并 `restore`。[`Include::flush`] 等 drain 与 apply 都空，journal 非空 →
//! 抛 `persistence_error` 或 `config file <f> has <n> unsaved change(s)`（`loader.persistence`），
//! 成功后清 `persistence_error`。[`Include::stop`]：置 `disposed` → journal 非空则最后一次
//! flush → `root.stop()`（停子树，逐个 `remove(..., is_dispose=true)`）；fiber 释放时经 effect 的
//! 异步清理调它。`disposed` 后 `refresh()` 是 no-op（S-FS-04）。
//!
//! ## 初始装载与错误形状
//!
//! 初始装载（载体 `apply`）在读失败且是 `FileError::NotFound` 时用 `initial`：`ensure_ids` →
//! `dump(initial)` → `FileStore::write(expected = None)` → 再读一次；没有 `initial` 就报
//! `config file not found` 拒绝启动。文件存在时**不**写 `initial`。
//!
//! [`ConfigFileError`] = `{ stage, path, issues }`（设计 §7.3 的 `loader.config_file`）：`stage` 是
//! `read` / `parse` / `validate`，`issues` 是 `{ message, location }`（1 基行 / UTF-16 列，文件名
//! 就是 `filename`）。`!!js` 走 `config.expression_unsupported`。转成 `CordisError` 时 `details`
//! 带 `stage=…` / `path=…` / 每条 issue 的 `message (at file:line:col)`；drain 里的读 / 解析 /
//! 形状失败只 warn（保留上一份好树），`initial` 装载失败把错误交给 fiber（载体 `apply` 失败）。
//!
//! ## 接缝与边界
//!
//! - **载体**：[`IncludeCarrier`] 是 `cordis:include` 的内置载体（`inject: ["loader"]`，文件访问
//!   走 `Loader::store`）。它不默认登记在每一棵树上：需要在 Loader 的树上（[`crate::loader`]
//!   装上时登记）或 include 子树上（本模块登记）才解析得到 —— 只建树不装 Loader 的调用方没有
//!   `loader` 服务，也没有 `FileStore` 可注入。
//! - **宿主持有 Include**：树侧只存弱引用（`Context` 注解 `INCLUDE_KEY`）；[`Include::from_tree`]
//!   从 include 子树（`entry.subtree()`）取回 `Rc<Include>` —— 对应上游「`entry.subtree as Include`」。
//! - **树侧变更 → journal**：include 子树用 [`EntryTree::with_commit`] 构造 —— 带接收方的树在进入
//!   接收方（journal）之前发 `loader/config-update`；接收方记 `journal::record` 并置 `dirty_write`。
//! - **Include 自己的配置更新**：载体 fiber 上挂一条 `internal/update` waterfall hook —— `path`
//!   不变就换配置、`ensure_insert_ids`、`schedule_apply` 并返回 `Retain`（不重启 Include，保住
//!   journal / cache / 匿名 id）；`path` 变了走 `next`（重挂插件）。写回路径改 patch 后同样经
//!   fiber 的 `update` 让父 entry 持久化（Loader 的 `internal/commit` 回写）。
//! - **不直接碰文件系统**（不变式 6）：读 / 写都走注入的 [`FileStore`]。
//! - **不监听文件**：`refresh()` 是唯一外部触发（M2 拉取式；M3 的 hmr 在文件变更时调它）。

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::rc::{Rc, Weak};
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::internal::{self, UpdateDecision, UpdateEvent};
use cordis_core::{
    Context, ContextKey, CordisError, Disposer, ErrorCode, Hook, Inject, LocalBoxFuture, Next,
    Plugin,
};
use serde_json::Value;

use crate::emit::{dump_include, StringifyOptions};
use crate::entry::{base_url_of, entry_of, EntryOptions};
use crate::fs::{FileError, FileStore, WriteOutcome};
use crate::group::group_children;
use crate::loader::LOADER_KEY;
use crate::patch::{
    apply_patches, ensure_ids, ensure_insert_ids, flatten_meta, route_journal, EntryParent,
    Journal, PatchOptions, Warn,
};
use crate::resolve::{
    plugin_factory, resolve_relative, BuiltinKind, PluginFactory, CORDIS_INCLUDE,
};
use crate::tree::{AnonymousIds, EntryChange, EntryCommit, EntrySourceLocate, EntryTree};
use crate::util::collect_explicit_ids;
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
///
/// `pub(crate)` 只给组合导出（[`crate::compose`]）用：它跟 `cordis:include` 行时读的就是这
/// 一份解析结果（`path` 与 `patches`），不另写一份「include 配置长什么样」。
#[derive(Clone, Debug)]
pub(crate) struct IncludeConfig {
    /// 相对 `base_url` 解析的文件路径。
    pub(crate) path: String,
    /// 只在文件缺失时用的初始 entry 列表（组合导出不读：缺文件不写盘）。
    pub(crate) initial: Option<Vec<EntryOptions>>,
    /// 叠在文件上的 patch 列表（构造时 `ensure_insert_ids`，每次切树都重放）。
    pub(crate) patches: Vec<PatchOptions>,
    /// 子树日志开关（缺省继承父树）。
    pub(crate) enable_logs: Option<bool>,
}

impl IncludeConfig {
    /// 从载体配置值解析（`path` 字符串、`initial` 数组、`patches` 数组、`enable_logs` 布尔）。
    ///
    /// `enable_logs` 缺省时认上游的 camelCase 写法 `enableLogs`（同一含义的别名）。
    pub(crate) fn validate(raw: &Value) -> Result<Self, CordisError> {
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
    ///
    /// `pub(crate)`：组合导出（[`crate::compose`]）的读链复用同一条构造，读失败的形状与
    /// include 插件完全一致。
    pub(crate) fn read(path: &Path, cause: Option<String>) -> Self {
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
            write!(formatter, "\n  - {} (at {})", issue.message, issue.location)?;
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
    /// 读入 / 写出的原文（判断「内容没变 → no-op」与写回的 `expected`）。
    content: String,
    /// 文件行（`_assign_ids` 之后、`apply_patches` 之前；patch 不烘进来）。
    data: Vec<EntryOptions>,
    /// 解析文档（位置查询；写盘后的新内容没有解析过，取位置时再解析一次）。
    syntax: Option<Document>,
}

/// 单飞闸门：一个异步任务在跑时，后来的调用者挂 waker 等它结束（`flush` / `refresh` 的
/// 先到先跑、后到等待；语义同上游的 `_draining` / `_applyTask` 判空循环）。
#[derive(Default)]
struct Gate {
    /// 当前有没有在跑的那一份。
    running: Cell<bool>,
    /// 等它结束的 waker（结束时全唤醒）。
    wakers: RefCell<Vec<Waker>>,
}

impl Gate {
    /// 有没有在跑的那一份。
    fn running(&self) -> bool {
        self.running.get()
    }

    /// 抢占：抢到返回 true（调用方必须配对调 `finish`）；已经在跑返回 false。
    fn start(&self) -> bool {
        if self.running.get() {
            return false;
        }
        self.running.set(true);
        true
    }

    /// 收工并唤醒所有等待者。
    fn finish(&self) {
        self.running.set(false);
        for waker in self.wakers.borrow_mut().drain(..) {
            waker.wake();
        }
    }

    /// 等在跑的那一份结束（没有在跑的直接就绪）。
    async fn wait(&self) {
        std::future::poll_fn(|cx| {
            if !self.running.get() {
                return Poll::Ready(());
            }
            self.wakers.borrow_mut().push(cx.waker().clone());
            if self.running.get() {
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })
        .await
    }
}

/// `cordis:include` 的文件树句柄（`EntryTree` 的插件壳；API-15 的 `Include::{refresh, flush, stop}`）。
///
/// 由载体 `apply` 建出来，经 include 子树的上下文注解弱引用持有；宿主用
/// [`Include::from_tree`]（`entry.subtree()` → 本类型）拿 `Rc<Include>` 来调 [`Include::refresh`] /
/// [`Include::flush`] / [`Include::stop`]。
pub struct Include {
    /// 带上 `INCLUDE_KEY` 弱引用的上下文（子树根上下文的父；`EntryTree::new` 回填 `entry.subtree`）。
    ctx: Context,
    /// include 文件的完整路径（`path` 按父树的 `base_url` 解析后的结果）。
    filename: PathBuf,
    /// 文件类型（按扩展名定；只影响写回的 dump 形态）。
    kind: FileKind,
    /// 文件访问接缝（来自 Loader 的 store）。
    store: Rc<dyn FileStore>,
    /// 当前配置（`patches` 会被 `apply_patches` / `route_journal` 就地改，id 要跨轮稳定）。
    config: RefCell<IncludeConfig>,
    /// 配置的原始对象形状（带 `patches` 的最新值；`fiber.update` 持久化 patch 改动与回写用）。
    raw_config: RefCell<Value>,
    /// include 子树（`EntryTree::with_commit` 建在 `ctx` 下，自动回填到 include entry 的 `subtree`）。
    tree: RefCell<Option<EntryTree>>,
    /// 最近一次好文件快照（`None` = 还没读过；失败不改它，保住上一份好树）。
    cache: RefCell<Option<Snapshot>>,
    /// 匿名条目的 id 分配器（`_assignIds`；跨轮保留「形状相同 + 同父 → 复用旧 id」）。
    anonymous: RefCell<AnonymousIds>,
    /// patch 告警回调（走 `loader` 门面的 warn）。
    warn: Warn,
    /// 还没落到文件上的树侧改动（同 id 一条；`record` / `merge` / `restore` 见 [`journal`]）。
    journal: RefCell<Journal>,
    /// 下一次 drain 要不要重读文件（`refresh` / 写前发现外部改动）。
    dirty_read: Cell<bool>,
    /// 下一次 drain 要不要写回（树侧变更 / 读后仍有 journal）。
    dirty_write: Cell<bool>,
    /// `stop()` 置位：之后 `refresh()` 是 no-op、`schedule_apply` 不排树（S-FS-04）。
    disposed: Cell<bool>,
    /// 最近一次读 / 写失败的原因（`flush()` 在 journal 非空时优先抛它；成功后清）。
    persistence_error: RefCell<Option<CordisError>>,
    /// 只保留最新一份待应用的树（旧的跳过；`schedule_apply` 覆盖它）。
    pending_tree: RefCell<Option<Vec<EntryOptions>>>,
    /// 写回循环的单飞标志（`drain` 与 `apply` 两把，语义同上游的 `_draining` / `_applyTask`）。
    draining: Cell<bool>,
    /// 应用待应用树的单飞闸门（等 `root.update` 收尾）。
    applying: Gate,
}

impl fmt::Debug for Include {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Include")
            .field("filename", &self.filename)
            .field("kind", &self.kind)
            .field("cached", &self.cache.borrow().is_some())
            .field("patches", &self.config.borrow().patches.len())
            .field("pending", &self.journal.borrow().len())
            .field("disposed", &self.disposed.get())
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

    /// 重新读文件并应用，返回 [`Include::flush`] 的结果（`refresh() = dirty_read + flush()`）。
    ///
    /// - `disposed`（`stop()` 之后）→ no-op（S-FS-04）；
    /// - 读失败只 warn（半写文件是常态），journal 非空时 `flush()` 把那次失败抛回来；
    /// - 内容与 cache 相同 → no-op（不解析、不切树）；
    /// - 成功 → 对账（文件赢）→ 应用 → journal 非空则写回合并结果。
    ///
    /// `refresh()` 是 M2 的**唯一外部触发**（不做文件监听；M3 的 hmr 在文件变更时调它）。
    ///
    /// # Errors
    ///
    /// journal 还有没落盘的改动时抛持久化错误：读 / 解析失败保留的那一条，或
    /// `config file <f> has <n> unsaved change(s)`（`loader.persistence`）。
    pub async fn refresh(&self) -> Result<(), CordisError> {
        if self.disposed.get() {
            return Ok(());
        }
        self.dirty_read.set(true);
        let _ = self.drive_drain();
        self.flush_inner(false).await
    }

    /// 等 drain 与 apply 都空；journal 非空就抛持久化错误（`loader.persistence` 或上一次读 / 写失败
    /// 的原因），成功后清 `persistence_error`。
    ///
    /// 有没落盘的改动而当前没有 drain 在跑时，先置 `dirty_write` 重试一次（`flush()` 重试未完成
    /// 写入，对齐上游 `Include.flush`）。
    ///
    /// # Errors
    ///
    /// journal 非空时：上一次失败的原因（读 / 解析失败是 `loader.config_file` 或
    /// `config.expression_unsupported`，写失败是 `loader.persistence`），否则
    /// `config file <f> has <n> unsaved change(s)`（`loader.persistence`）。
    pub async fn flush(&self) -> Result<(), CordisError> {
        self.flush_inner(true).await
    }

    /// 关停：置 `disposed` → journal 非空则最后一次 flush → `root.stop()`（停子树，逐个
    /// `remove(..., is_dispose = true)`）。fiber 释放时由 effect 的异步清理调它。
    ///
    /// flush 的失败不阻止子树停掉（`finally` 语义），错误记一条 `loader` error 日志；
    /// 未落盘的改动留在 journal 里（M2 不承诺退出时还没落盘的改动）。`disposed` 之后
    /// `refresh()` 是 no-op。
    pub async fn stop(&self) {
        self.disposed.set(true);
        *self.pending_tree.borrow_mut() = None;
        if !self.journal.borrow().is_empty() {
            self.dirty_write.set(true);
            let _ = self.drive_drain();
        }
        if let Err(error) = self.flush_inner(false).await {
            self.ctx.logger("loader").error(error.to_string());
        }
        let tree = self.tree.borrow().clone();
        if let Some(tree) = tree {
            tree.root().stop().await;
        }
    }

    /// `flush()` 的正文：`kick` 为真时把 journal 非空的写回重试排上（`refresh()` 自己已经跑过
    /// drain，不再重排）；等 drain 与 apply 都空，然后按 journal 是否为空决定上抛还是清错。
    async fn flush_inner(&self, kick: bool) -> Result<(), CordisError> {
        if kick && !self.journal.borrow().is_empty() && !self.draining.get() {
            self.dirty_write.set(true);
        }
        loop {
            if self.applying.running() {
                self.applying.wait().await;
                continue;
            }
            if self.pending_tree.borrow().is_some() {
                self.drive_apply().await;
                continue;
            }
            if kick && (self.dirty_read.get() || self.dirty_write.get()) {
                let quiescent = self.drive_drain();
                if !quiescent {
                    // 读失败：文件状态未知，不在这轮里写（`dirty_write` 留给下一次触发）。
                    break;
                }
                continue;
            }
            break;
        }
        // 就算 drain 因读失败提前停了，之前排上的 apply 仍要跑完（`flush` 等 apply 空）。
        self.drive_apply().await;
        if !self.journal.borrow().is_empty() {
            let stored = self.persistence_error.borrow().clone();
            return Err(stored.unwrap_or_else(|| {
                CordisError::new(
                    ErrorCode::LoaderPersistence,
                    format!(
                        "config file {} has {} unsaved change(s)",
                        self.filename.display(),
                        self.journal.borrow().len()
                    ),
                )
                .with_detail(format!("path={}", self.filename.display()))
                .with_detail(format!("pending={}", self.journal.borrow().len()))
            }));
        }
        self.persistence_error.borrow_mut().take();
        Ok(())
    }

    /// 跑一轮 drain 循环（单飞：重入时直接返回）；返回是否走到了两个标志都清空。
    ///
    /// `false` 表示读失败提前停了：`dirty_write` 原样留着给下一次触发（设计 §8.3 的 `_loop`）。
    fn drive_drain(&self) -> bool {
        if self.draining.replace(true) {
            return true;
        }
        let quiescent = self.drain_loop();
        self.draining.set(false);
        quiescent
    }

    /// drain 循环：`dirty_read` → 读一次（失败只 warn 并留 `persistence_error`）、`dirty_write` →
    /// 写一次（失败留 `persistence_error` 并 `restore` 批），直到两个标志都清空。
    fn drain_loop(&self) -> bool {
        loop {
            if self.dirty_read.get() {
                self.dirty_read.set(false);
                if let Err(error) = self.read_once(false) {
                    let text = error.to_string();
                    *self.persistence_error.borrow_mut() = Some(CordisError::from(error.clone()));
                    self.ctx.logger("loader").warn(text);
                    if self.dirty_read.get() {
                        continue;
                    }
                    return false;
                }
            }
            if self.dirty_write.get() {
                self.dirty_write.set(false);
                if let Err(error) = self.write_once() {
                    self.ctx.logger("loader").error(error.to_string());
                    *self.persistence_error.borrow_mut() = Some(error);
                }
            }
            if !self.dirty_read.get() && !self.dirty_write.get() {
                return true;
            }
        }
    }

    /// 把最新一份待应用树交给 `root.update(tree)`（单飞；只保留最新一份 pending tree）。
    async fn drive_apply(&self) {
        loop {
            if !self.applying.start() {
                self.applying.wait().await;
                continue;
            }
            loop {
                let next = self.pending_tree.borrow_mut().take();
                let Some(tree) = next else {
                    break;
                };
                if self.disposed.get() {
                    break;
                }
                let handle = self.tree.borrow().clone();
                let Some(handle) = handle else {
                    break;
                };
                handle.root().update(tree).await;
            }
            self.applying.finish();
            if self.pending_tree.borrow().is_none() {
                return;
            }
        }
    }

    /// 读 → 解析 → 形状校验 → 分配 id → 对账（文件赢）→ 缓存 → 排应用（§8.3 的 `_read`）。
    ///
    /// `allow_initial` 只在初始装载（载体的 `apply`）为真：文件不存在时先写 `initial` 再读。
    fn read_once(&self, allow_initial: bool) -> Result<(), ConfigFileError> {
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
        let old_flat = self
            .cache
            .borrow()
            .as_ref()
            .map(|snapshot| flatten_meta(&snapshot.data));
        if let Some(old_flat) = old_flat {
            // `apply_patches` 拿索引（顺带把 `config` 覆盖里新分配的 id 写进本 Include 的 patches）。
            let index = {
                let mut config = self.config.borrow_mut();
                apply_patches(&data, &mut config.patches, &self.warn).index
            };
            let new_flat = flatten_meta(&data);
            let conflicts = {
                let mut journal = self.journal.borrow_mut();
                journal::reconcile(&mut journal, &old_flat, &new_flat, &|id, key| {
                    index.file_owned(id, key)
                })
            };
            journal::report_conflicts(&self.ctx, &filename, &conflicts);
        }
        *self.cache.borrow_mut() = Some(Snapshot {
            content,
            data,
            syntax: Some(document),
        });
        self.schedule_apply();
        // 文件改了而内存还有未落盘的改动：写回合并后的结果。
        if !self.journal.borrow().is_empty() {
            self.dirty_write.set(true);
        }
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
    ///
    /// 与组合导出（[`crate::compose`]，API-27）共用同一份外壳 [`parse_entry_file`]——「读一份
    /// 配置」这件事只有一份实现（L13-B1；方案 §1.3.2 允许两处外壳，这里直接共用）。
    fn parse_content(
        &self,
        filename: &str,
        content: &str,
    ) -> Result<(Vec<EntryOptions>, Document), ConfigFileError> {
        parse_entry_file(filename, content)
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

    /// 写回（§8.3 的 `_write`）：预读当前文件、取批、`route_journal` 分流、dump、带 `expected`
    /// 原子比较并写；失败按 Stale / 权限 / 其它三支处置。
    fn write_once(&self) -> Result<(), CordisError> {
        let Some((cache_content, cache_data)) = self
            .cache
            .borrow()
            .as_ref()
            .map(|snapshot| (snapshot.content.clone(), snapshot.data.clone()))
        else {
            return Ok(());
        };
        if self.journal.borrow().is_empty() {
            return Ok(());
        }
        // 2. 先读一次当前文件：缺失只 warn，内容变了（别人改了文件）退回对账。
        match self.store.read(&self.filename) {
            Ok(current) => {
                if current != cache_content {
                    self.dirty_read.set(true);
                    self.dirty_write.set(true);
                    return Ok(());
                }
            }
            Err(FileError::NotFound) => {
                let pending = self.journal.borrow().len();
                self.ctx.logger("loader").warn(format!(
                    "config file {} is missing, {pending} pending change(s) kept in memory",
                    self.filename.display()
                ));
                return Ok(());
            }
            Err(error) => return Err(self.persistence_failure(&error)),
        }
        // 3. 取批：快照并置空；之后的新改动归下一轮（写失败时 restore 合回来）。
        let batch = std::mem::take(&mut *self.journal.borrow_mut());
        // 4. 克隆 cache.data 与 patches，按归属分流。
        let mut data = cache_data.clone();
        let mut patches = self.config.borrow().patches.clone();
        let patched = route_journal(&batch, &mut data, &mut patches, &self.warn);
        if patched {
            // 先把新 patches 收进来（下面排的树已经反映它们），再经 fiber.update 让父 entry 持久化。
            if let Err(error) = self.persist_patches(patches) {
                // patch 没持久化：批合回 journal（下轮重试）、不写盘，失败交给 drain 记日志。
                self.restore_batch(batch);
                return Err(error);
            }
        }
        // 5. 文件内容没变（只有 patch 变了 / 只补了匿名 id）→ 只排应用，不写盘。
        if data == cache_data {
            self.schedule_apply();
            return Ok(());
        }
        let text = self.dump(&data);
        // 6. 带 expected 原子比较并写。
        match self
            .store
            .write(&self.filename, &text, Some(&cache_content))
        {
            Ok(WriteOutcome::Written) => {
                // 7. 成功：换 cache 再排应用（新内容的位置按需延迟解析）。
                *self.cache.borrow_mut() = Some(Snapshot {
                    content: text,
                    data,
                    syntax: None,
                });
                self.schedule_apply();
                Ok(())
            }
            Ok(WriteOutcome::Stale) => {
                self.restore_batch(batch);
                self.dirty_read.set(true);
                self.dirty_write.set(true);
                Ok(())
            }
            Err(FileError::PermissionDenied) => {
                self.restore_batch(batch);
                let pending = self.journal.borrow().len();
                self.ctx.logger("loader").warn(format!(
                    "config file {} is read-only, {pending} pending change(s) kept in memory",
                    self.filename.display()
                ));
                Ok(())
            }
            Err(error) => {
                self.restore_batch(batch);
                let pending = self.journal.borrow().len();
                self.ctx.logger("loader").warn(format!(
                    "failed to write config file {}, {pending} pending change(s) kept in memory",
                    self.filename.display()
                ));
                Err(self.persistence_failure(&error))
            }
        }
    }

    /// 写失败的错误形状（`loader.persistence`；带 `path` / `pending` / 原因）。
    fn persistence_failure(&self, error: &FileError) -> CordisError {
        let pending = self.journal.borrow().len();
        let path = self.filename.display().to_string();
        CordisError::new(
            ErrorCode::LoaderPersistence,
            format!("failed to write config file {path}: {error}"),
        )
        .with_detail(format!("path={path}"))
        .with_detail(format!("pending={pending}"))
        .with_detail(format!("cause={error}"))
    }

    /// 写失败后把取出的批合回 journal（`restore`：「改动不丢」；后到的改动赢）。
    fn restore_batch(&self, batch: Journal) {
        journal::restore(&mut self.journal.borrow_mut(), batch);
    }

    /// 排一次应用（§8.3 的 `_scheduleApply`）：`apply_patches` 重放 → `apply_journal` →
    /// 写进 `pending_tree`（**只保留最新一份**，`apply_journal` 按 `EntryParent` 叠上 journal）。
    fn schedule_apply(&self) {
        if self.disposed.get() {
            return;
        }
        let Some(data) = self
            .cache
            .borrow()
            .as_ref()
            .map(|snapshot| snapshot.data.clone())
        else {
            return;
        };
        let combined = {
            let mut config = self.config.borrow_mut();
            let mut data = apply_patches(&data, &mut config.patches, &self.warn).data;
            drop(config);
            journal::apply_journal(&mut data, &self.journal.borrow(), &self.warn);
            data
        };
        *self.pending_tree.borrow_mut() = Some(combined);
        self.sync_raw_patches();
        self.sync_entry_config();
    }

    /// patch 变了（`route_journal` 返回 true）：更新本 include 的 `config.patches`，通过 fiber 的
    /// `update` 让父 entry 持久化（**不 await**：`fiber.update` 在 `Retain` 路径上同步收尾；
    /// drain 循环不等 fiber）；没有父 entry（内存树）→ warn「运行时改了 patch 但无法持久化」。
    ///
    /// 返回 `Err` 表示持久化没成（fiber.update 失败 / 未在同步路径上收尾 / 卸载时回写失败）：
    /// 调用方把批合回 journal、留下未落盘的 `config.patches`，失败进 `persistence_error` 与
    /// error 日志（不静默丢）。
    fn persist_patches(&self, patches: Vec<PatchOptions>) -> Result<(), CordisError> {
        self.config.borrow_mut().patches = patches;
        self.sync_raw_patches();
        let raw = self.raw_config.borrow().clone();
        if entry_of(&self.ctx).is_none() {
            self.ctx.logger("loader").warn(format!(
                "patches of {} changed at runtime but cannot be persisted",
                self.filename.display()
            ));
            return Ok(());
        }
        let fiber = self.ctx.fiber();
        if fiber.uid().is_none() {
            // 载体 fiber 正在卸载（stop() 在 effect 清理里跑）：fiber.update 会报
            // lifecycle.inactive_context，直接走 Loader 的 L12 回写把 patch 写进父 entry 的选项
            // 并交给父树 commit（父树还在时它的 journal 收得到）。
            return crate::loader::write_back(&fiber, &raw);
        }
        match poll_now(fiber.update(raw)) {
            Some(result) => result,
            None => Err(self.unsettled_persist_error()),
        }
    }

    /// patch 持久化的 `fiber.update` 没在同步路径上收尾（`internal/update` 链上出现真异步 /
    /// 走了 Apply 分支）：错误写进 `persistence_error` 的形状（`loader.persistence`），让
    /// `flush()` 报出来而不是把未完成的 future 丢成 warn。
    fn unsettled_persist_error(&self) -> CordisError {
        let pending = self.journal.borrow().len();
        let path = self.filename.display().to_string();
        CordisError::new(
            ErrorCode::LoaderPersistence,
            format!("failed to persist patches of {path}: config update did not settle"),
        )
        .with_detail(format!("path={path}"))
        .with_detail(format!("pending={pending}"))
        .with_detail("cause=include config update did not settle synchronously")
    }

    /// 把最新的 `config.patches` 写回原始配置对象的 `patches` 键（`config` 覆盖里新分配的 id 与
    /// `route_journal` 的改动都靠它进入 `fiber.update` / 父 entry 的选项）。
    fn sync_raw_patches(&self) {
        let patches = self.config.borrow().patches.clone();
        let add_patches_key = !patches.is_empty();
        let patch_values = Value::Array(
            patches
                .into_iter()
                .map(|patch| patch.into_value().to_json())
                .collect(),
        );
        let mut raw = self.raw_config.borrow_mut();
        if let Some(object) = raw.as_object_mut() {
            if add_patches_key || object.contains_key("patches") {
                object.insert("patches".to_owned(), patch_values);
            }
        }
    }

    /// 把 include 自己当前的配置同步进父 entry 的 `options.config`（不 `commit`：dsh 里那是同一个
    /// 配置对象被就地改；这里靠镜像进 options 与父组 `data` 的那一行，让下一次读 / 提交看到最新
    /// 的 `patches`（含匿名 insert id））。
    fn sync_entry_config(&self) {
        let Some(entry) = entry_of(&self.ctx) else {
            return;
        };
        let config = ConfigValue::from_json(&self.raw_config.borrow());
        let mut options = entry.options();
        if options.config() == Some(&config) {
            return;
        }
        options.set_key("config", config);
        let id = options.id().unwrap_or_default().to_owned();
        entry.set_options(options.clone());
        entry.parent().replace_options(&id, &options);
    }

    /// Include 自己配置变了（`internal/update` 的 waterfall hook）：`path` 不变就换配置、
    /// `ensure_insert_ids`、`schedule_apply` 并 `Retain`（不重启 Include，保住 journal / cache /
    /// 匿名 id）；`path` 变了走 `next`（重挂载体，重新建 Include）。
    ///
    /// **调用方约定**：hook 只排 pending tree，树上的 apply 在 `flush()` / `refresh()` / `stop()`
    /// 里驱动 —— 改完 include 配置要一次 `flush()`（或 `refresh()`）子树才换成新配置（dsh 的 hook
    /// 返回 `_applyTask`、父树的 update 会等 apply 完成；Rust 没有异步 hook 链，留给调用方驱动）。
    fn handle_config_update(
        &self,
        raw: &Value,
        next: Next<UpdateDecision>,
    ) -> Result<UpdateDecision, CordisError> {
        let Ok(next_config) = IncludeConfig::validate(raw) else {
            return next.call();
        };
        if next_config.path != self.config.borrow().path {
            return next.call();
        }
        *self.raw_config.borrow_mut() = raw.clone();
        *self.config.borrow_mut() = next_config;
        self.ensure_insert_ids();
        self.schedule_apply();
        Ok(UpdateDecision::Retain)
    }

    /// 记一条树侧变更（`EntryTree::with_commit` 的接收方）：`parent` 是根组还是某个 group 的 id，
    /// 然后置 `dirty_write`（写盘由下一次 `refresh` / `flush` / `stop` 驱动）。
    fn record_change(&self, change: &EntryChange) {
        let is_root = self
            .tree
            .borrow()
            .as_ref()
            .is_some_and(|tree| change.group == tree.root());
        let parent = if is_root {
            EntryParent::Root
        } else {
            change
                .group
                .owner_entry()
                .and_then(|owner| owner.options().id().map(str::to_owned))
                .map_or(EntryParent::Root, EntryParent::Group)
        };
        let mut journal = self.journal.borrow_mut();
        journal::record(&mut journal, change, parent);
        self.dirty_write.set(true);
    }

    /// 初始 `ensure_insert_ids`（§8.4）：patch 的 `insert` 条目必须带 id，运行时改动才能按 id
    /// 路由回报；id 写进本 Include 的 `config.patches` 并镜像回配置对象与父 entry 的选项。
    fn ensure_insert_ids(&self) {
        let used = |id: &str| self.tree_contains(id);
        ensure_insert_ids(&mut self.config.borrow_mut().patches, &used);
        self.sync_raw_patches();
        self.sync_entry_config();
    }

    /// 子树 `store` 里有没有这个局部 id（生成的 id 避开已挂载的 entry）。
    fn tree_contains(&self, id: &str) -> bool {
        self.tree
            .borrow()
            .as_ref()
            .is_some_and(|tree| tree.resolve(id).is_ok())
    }

    /// 写回的 dump：YAML 走 `dump_include`（保留共享 alias，D-M2-19），`.json` 走缩进输出。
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
    /// 解析文档的位置（`Document::locate`）。写盘后的新内容没解析过 → 延迟解析一次。
    /// patch 内嵌 / 覆盖的条目不在文件行里 → `None`。
    fn locate_entry(&self, id: &str) -> Option<SourceLocation> {
        let mut cache = self.cache.borrow_mut();
        let snapshot = cache.as_mut()?;
        if snapshot.syntax.is_none() {
            let filename = self.filename.display().to_string();
            let parsed = parse_entry_yaml(&filename, &snapshot.content)
                .ok()
                .flatten();
            snapshot.syntax = parsed;
        }
        let document = snapshot.syntax.as_ref()?;
        let path = find_entry_path(&snapshot.data, id)?;
        document.locate(&path)
    }
}

/// 把 `fiber.update` 驱动到就绪：只用于 `internal/update` 的 `Retain` 路径（同步收尾，
/// 不起 fiber 转移；drain 不 await fiber）。超过轮数上限仍未就绪返回 `None` —— 调用方必须把
/// 失败写进 `persistence_error` / error 日志并保留未落盘的批（`persist_patches` 走这条），
/// 不能把未完成的 future 丢成 warn。
fn poll_now<F: Future>(future: F) -> Option<F::Output> {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = pin!(future);
    for _ in 0..10_000 {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return Some(value);
        }
    }
    None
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
            let include_config = IncludeConfig::validate(&config)?;
            let filename = resolve_relative(&base, &include_config.path);
            let kind = FileKind::from_path(&filename)?;
            let enable_logs = include_config
                .enable_logs
                .unwrap_or_else(|| tree.enable_logs());
            let store = loader.store().clone();
            let include: Rc<Include> = Rc::new_cyclic(|weak| Include {
                ctx: ctx.annotate(INCLUDE_KEY, Rc::new(weak.clone())),
                filename: filename.clone(),
                kind,
                store,
                config: RefCell::new(include_config),
                raw_config: RefCell::new(config),
                tree: RefCell::new(None),
                cache: RefCell::new(None),
                anonymous: RefCell::new(AnonymousIds::new()),
                warn: loader_warn(&ctx),
                journal: RefCell::new(Journal::new()),
                dirty_read: Cell::new(false),
                dirty_write: Cell::new(false),
                disposed: Cell::new(false),
                persistence_error: RefCell::new(None),
                pending_tree: RefCell::new(None),
                draining: Cell::new(false),
                applying: Gate::default(),
            });
            // include 子树带变更接收方：树侧变更进入 journal 之前发 `loader/config-update`
            // （`EntryTree::with_commit`），接收方记 journal 并置 `dirty_write`。
            let commit_include = Rc::downgrade(&include);
            let commit: Rc<dyn EntryCommit> = Rc::new(move |change: &EntryChange| {
                if let Some(include) = commit_include.upgrade() {
                    include.record_change(change);
                }
            });
            let subtree =
                EntryTree::with_commit(include.ctx.clone(), tree.deps_with_base(filename), commit)?;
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
            // Include 自己的配置更新（`path` 不变）：换配置 + 排应用并 `Retain`，不重启 Include
            // （保住 journal / cache / 匿名 id）；`path` 变了走 `next` 重挂载体。
            let hook_include = Rc::downgrade(&include);
            ctx.on(
                internal::update(),
                Hook::waterfall::<UpdateDecision, _>(move |event: &UpdateEvent, next| {
                    match hook_include.upgrade() {
                        Some(include) => include.handle_config_update(event.config(), next),
                        None => next.call(),
                    }
                }),
            )?;
            // 把句柄挂在 fiber 的 effect 上：fiber 释放时先跑 `stop()`（最后一次 flush + 停子树），
            // 再放掉强引用（不留强环）。
            let handle = include.clone();
            ctx.effect("cordis:include/handle", move |_scope| {
                Ok(Disposer::from_future(async move {
                    handle.stop().await;
                }))
            })?;
            include.read_once(true).map_err(CordisError::from)?;
            include.drive_apply().await;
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
///
/// `pub(crate)`：组合导出把 `apply_patches` 的告警收进 `Composition.warnings` 时用同一条格式化。
pub(crate) fn format_warn(message: &str, fields: &[&str]) -> String {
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

/// 解析 + 形状校验一份配置文件（`parse_entry_yaml` → 顶层数组 → 条目对象，含 group 子条目）。
///
/// 两个调用方共用**这一份**外壳：Include 的读链（[`Include::parse_content`]）与组合导出
/// （[`crate::compose::compose_entry`]，API-27 / L13）。`!!js` 走 `config.expression_unsupported`
/// （错误码来自 [`crate::yaml::YamlError::error_code`]），其余解析 / 形状失败走
/// `loader.config_file` 的 `parse` / `validate` 两支；每条 issue 都带 1 基行列。
pub(crate) fn parse_entry_file(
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
///
/// `pub(crate)`：组合导出（[`crate::compose`]）给选项校验失败补 1 基行列时用同一份查法。
pub(crate) fn find_entry_path(entries: &[EntryOptions], id: &str) -> Option<Vec<PathSeg>> {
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use cordis_core::{LogLevel, LogRecord, LogSink};
    use serde_json::json;

    use super::*;

    struct Sink {
        records: Rc<RefCell<Vec<LogRecord>>>,
    }

    impl LogSink for Sink {
        fn log(&self, record: &LogRecord) {
            self.records.borrow_mut().push(record.clone());
        }
    }

    /// 没有父 entry（内存树 / 直接构造的 Include）时改了 patch 只 warn、改的 patch 留在内存
    /// （设计 §8.3 写路径第 4 步；`persist_patches` 的「无法持久化」分支）。
    #[test]
    fn patches_changed_without_a_parent_entry_warn_and_stay_in_memory() {
        let ctx = Context::root();
        let records = Rc::new(RefCell::new(Vec::new()));
        ctx.install_log_sink(Rc::new(Sink {
            records: records.clone(),
        }));
        let include = Rc::new_cyclic(|weak| Include {
            ctx: ctx.annotate(INCLUDE_KEY, Rc::new(weak.clone())),
            filename: PathBuf::from("/proj/memory.json"),
            kind: FileKind::Json,
            store: Rc::new(crate::fs::MemoryFileStore::new()),
            config: RefCell::new(IncludeConfig {
                path: "./memory.json".to_owned(),
                initial: None,
                patches: Vec::new(),
                enable_logs: None,
            }),
            raw_config: RefCell::new(json!({"path": "./memory.json"})),
            tree: RefCell::new(None),
            cache: RefCell::new(None),
            anonymous: RefCell::new(AnonymousIds::new()),
            warn: loader_warn(&ctx),
            journal: RefCell::new(Journal::new()),
            dirty_read: Cell::new(false),
            dirty_write: Cell::new(false),
            disposed: Cell::new(false),
            persistence_error: RefCell::new(None),
            pending_tree: RefCell::new(None),
            draining: Cell::new(false),
            applying: Gate::default(),
        });
        include
            .persist_patches(vec![PatchOptions::from_json(&json!({
                "id": "a",
                "disabled": true
            }))])
            .expect("without a parent entry the patch change only warns");
        assert_eq!(
            include.config.borrow().patches.len(),
            1,
            "patch 改动留在内存"
        );
        {
            let raw = include.raw_config.borrow();
            assert_eq!(raw["patches"][0]["id"], "a");
            assert_eq!(raw["patches"][0]["disabled"], true);
        }
        let warnings: Vec<String> = records
            .borrow()
            .iter()
            .filter(|record| record.level == LogLevel::Warn)
            .map(|record| record.message.clone())
            .collect();
        assert!(
            warnings.iter().any(|line| {
                line == "patches of /proj/memory.json changed at runtime but cannot be persisted"
            }),
            "unexpected warnings: {warnings:?}"
        );
    }
}
