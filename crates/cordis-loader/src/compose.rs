//! 组合导出（API-27；L13、AC-12 / AC-13；方案 §1.3.2 / §6.1 / §6.5 / §8.5；D-M3-12 / D-M3-13）。
//!
//! 一条纯函数：[`compose_entry`] 吃「一条根 entry 的选项 + 一份注入的 [`FileStore`] + base」，
//! 吐一张**打平的 entry 清单**（[`Composition`]）——不建 `Context`、不 spawn fiber、不 resolve
//! 名字、不写文件。
//!
//! ## 三件被写死的事（方案 §1.3.2）
//!
//! 1. **不启动树**：整个调用只走 [`FileStore::read`]（不调 `write`），不碰 [`crate::loader`] 的
//!    `Loader` 服务、不调 [`crate::resolve::PluginResolver`]（D-M3-12：递归只认 [`CORDIS_INCLUDE`]
//!    这一个名字的数据契约，不解析插件名）。
//! 2. **与挂载同源**（L13-B1）：解析 / 形状校验走 `include::parse_entry_file`（与 Include
//!    读链**同一份**外壳）、选项校验走 [`crate::entry::validate_options`]、patch 层叠走
//!    [`crate::patch::apply_patches`]（算法唯一一份，本模块不写第二份）、id 分配走
//!    [`crate::patch::ensure_ids`] / [`crate::patch::ensure_insert_ids`]、group 子项读
//!    [`crate::group::group_children`]、include 行的配置读 `include::IncludeConfig`；
//!    id 拼接用 [`crate::tree::EntryTree::SEP`] 同一套「子树边界才加前缀」的规则 —— group 子项与
//!    父项同一棵树，**不加** group 路径（对齐 [`crate::entry::Entry::id`]）。
//! 3. **两条判定有明确形状**：AC-12 的对拍（[`Composition::entries`] 与 `tree.create` →
//!    `tree.entries()` 按 id 建表逐项比）与 AC-13 的 `!!js`（返回 `Err`，带文件与 1 基行列，
//!    **不返回** `Composition`）。
//!
//! ## 幂等与已知边界
//!
//! - 同一份 store 内容 + 同一份 root → 同一结果：除**匿名行**的 id 之外没有别的随机来源。
//! - **生效 disabled 的 `cordis:include` 行不递归**：挂载侧该 entry 的载体插件不被装配
//!   （`crate::entry::Entry::init` 先看 `disabled()`），所以它不读文件、不建子树；导出也不读、不展开 ——
//!   这一行本身仍在表里（`disabled = true`），它文件里的行一行都不在。。「沿父链 disabled」同样适用
//!   （include 行挂在一个被 disable 的 group 下面）。
//! - **匿名行（配置里没写 `id`）的 id 是导出期分配的**（走 `ensure_ids`），与挂载期
//!   （`AnonymousIds` 的复用表）不保证相同 —— 这是 D-M3-13 写进契约的已知边界：这类行在
//!   [`Composition::warnings`] 里标成 `assigned at export time`，AC-12 的 fixture 只用显式 id。
//! - 配置值**不做表达式、不化简**：`!!js` 在解析期就按 `config.expression_unsupported` 拒绝（带
//!   位置）；`Composition` 不复刻 dsh 的 `--dump-config` 文本（L13-B3 的形态：来源标注用
//!   [`ComposedEntry::origin`]，不进输出文本）。
//! - **树侧的「id 撞上自己的祖先」这条拒绝条件也复刻了**：同一棵树里一行的局部 id 等于自己祖先
//!   group 行的 id → 导出期就报 `loader.entry_invalid`（挂载侧是 `TreeError::AlreadyExists`、那一行
//!   不进表）。跨 include 边界的行不查（include 行在子树的 store 里不是一条 entry，树侧也不会拒）。
//! - 这一条只查「撞上自己的祖先 group 行」（树侧 `is_own_ancestor` 那一条）。同一棵树里**重复**的
//!   显式 id 不在导出期判错（不属 L13 的判定范围，AC-12 的 fixture 也不含重复 id）。
//!
//! ## 失败路径（方案 §8.5 的表）
//!
//! | 场景 | 错误形状 |
//! |---|---|
//! | `!!js` | `code = config.expression_unsupported`，`path` + `location` |
//! | YAML 语法错 / 未解析别名 | `code = loader.config_file`，`issues` 以 `stage=parse:` 开头，`path` + `location` |
//! | 顶层不是数组 / 条目不是对象 | `code = loader.config_file`，`issues` 以 `stage=validate:` 开头，带位置 |
//! | 选项非法 / include 行的 `config` 非法 | `code = loader.entry_invalid` + `issues`（与挂载同一批消息） |
//! | include 文件读不到 | `code = loader.config_file`，`issues[0]` 是 `stage=read: failed to read config file …`，`path` 是那个文件、`location` 为 `None` |
//! | 一行的 id 等于自己的祖先 group 行（同一棵树里） | `code = loader.entry_invalid`（树侧同一条拒绝条件：`is_own_ancestor`） |
//! | include 递归成环 | `code = loader.compose_cycle`，`issues` 带环上的路径链 |
//! | patch 未命中（id / name 不匹配） | **不是错误**：进 [`Composition::warnings`] |
//! | 匿名行 | 导出期分配 id，进 [`Composition::warnings`] |
//!
//! `stage` 的机读形式统一在 `issues` 每条前面（`stage=read:` / `stage=parse:` / `stage=validate:`）——
//! [`ComposeError`] 只有 `code / path / location / issues` 四个字段，不另开字段。

use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_core::ErrorCode;
use serde_json::Value;

use crate::entry::{validate_options, EntryOptions, EntryValidationError};
use crate::fs::FileStore;
use crate::group::group_children;
use crate::include::{
    find_entry_path, format_warn, parse_entry_file, ConfigFileError, IncludeConfig,
};
use crate::locate::Locate;
use crate::patch::{
    apply_patches, ensure_ids, ensure_insert_ids, EntryOwner, PatchIndex, PatchOptions, Warn,
};
use crate::resolve::{resolve_relative, CORDIS_INCLUDE};
use crate::tree::EntryTree;
use crate::util::collect_explicit_ids;
use crate::value::{ConfigObject, ConfigValue};
use crate::yaml::{Document, PathSeg, SourceLocation};

/// 一条 entry 的来源标注（方案 §6.1 的 `origin`；取自 [`PatchIndex`] 的归属）。
///
/// 取的是该行 `config` 这个键的归属（[`PatchIndex::key`]）：被某个 patch 覆盖过是
/// `Patch{index}`，条目本身写在 patch 里是 `Embedded{index, key}`，都没命中就是 `File`。
///
/// 与 [`EntryOwner`] 同形、可以互转；只用于排错与「这个值来自哪一层」的标注，**不做字节稳定
/// 承诺**（§6.1 的 `origin` 行），也不参与 AC-12 的逐项比较。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryOrigin {
    /// 来自配置文件本身（`data`）。
    File,
    /// 来自 `patches[index]` 对某个键的覆盖。
    Patch {
        /// patch 在该 include 行 `config.patches` 里的下标。
        index: usize,
    },
    /// 条目本身写在 `patches[index]` 的 `insert` / `config` 里。
    Embedded {
        /// patch 在该 include 行 `config.patches` 里的下标。
        index: usize,
        /// 内嵌的位置（`insert` 还是 `config`）。
        key: EmbedKey,
    },
}

/// patch 内嵌条目的位置（方案 §6.1 的 `EntryOrigin::Embedded.key`）。
///
/// 就是 [`crate::patch::EmbeddedSlot`]（就地再导出，不造第二份枚举）。
pub use crate::patch::EmbeddedSlot as EmbedKey;

impl From<EntryOwner> for EntryOrigin {
    fn from(owner: EntryOwner) -> Self {
        match owner {
            EntryOwner::File => Self::File,
            EntryOwner::Patch { index } => Self::Patch { index },
            EntryOwner::Embedded { index, key } => Self::Embedded { index, key },
        }
    }
}

/// 打平后的一行（方案 §6.1 的 `ComposedEntry`）：一条 entry 的**生效**形状。
#[derive(Clone, Debug, PartialEq)]
pub struct ComposedEntry {
    /// 与挂载树一致的完整 id：只有跨子树边界（include）才加「父 id + `:`」前缀（显式 id 的行逐项
    /// 可比；匿名行的 id 是导出期分配的，见 [`Composition::warnings`]）。
    pub id: String,
    /// 父 entry 的 id（根行为 `None`；group 子行是那个 group 行，include 文件里的顶层行是
    /// include 行）。
    pub parent: Option<String>,
    /// entry 的插件名（原样，不解析）。
    pub name: String,
    /// 生效配置：文件值按该 include 的 patch 层按序叠加后的结果（不做表达式、不化简）。
    pub config: Option<ConfigValue>,
    /// 生效的 disabled：沿父链求或（group 行恒 `false`，与 [`crate::entry::Entry::disabled`] 同口径）。
    pub disabled: bool,
    /// 是否 group 载体行。
    pub group: bool,
    /// `isolate` 原样（导出不做 realm 解析）。
    pub isolate: Option<ConfigObject>,
    /// `intercept` 原样。
    pub intercept: Option<ConfigObject>,
    /// 这个值来自哪一层。
    pub origin: EntryOrigin,
}

/// 组合过程中的一条告警（无 id 行、patch 未命中……）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposeWarning {
    /// 告警文案（英文句式；`%C` 占位已按字段填好）。
    pub message: String,
    /// 相关的 entry 完整 id（匿名行给导出期分配的那个 id）；与某一行无关时为 `None`。
    pub id: Option<String>,
}

/// 组合导出的产物（API-27；方案 §6.1）。纯数据，不挂树、不持任何句柄。
#[derive(Clone, Debug, PartialEq)]
pub struct Composition {
    /// 前序（父在子前）打平后的 entry 清单。
    pub entries: Vec<ComposedEntry>,
    /// 根 entry 解析到的位置（base，或根 include 行解析到的那个文件名）。
    pub root: PathBuf,
    /// 读过的文件（前序；重复读同一份只记一次）。
    pub files: Vec<PathBuf>,
    /// 组合过程中的告警。
    pub warnings: Vec<ComposeWarning>,
}

/// 组合导出失败（API-27；方案 §6.1 / §6.5）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposeError {
    /// 稳定错误码：`loader.config_file` / `config.expression_unsupported` /
    /// `loader.entry_invalid` / `loader.compose_cycle`。
    pub code: ErrorCode,
    /// 出问题的文件（根选项非法时是 base）。
    pub path: String,
    /// 1 基行列（`!!js`、YAML 错、选项校验失败时给；读失败 / 成环时为 `None`）。
    pub location: Option<SourceLocation>,
    /// 逐条失败文案（选项校验失败时多行，与挂载同一批消息）。
    pub issues: Vec<String>,
}

impl fmt::Display for ComposeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "failed to compose config file {} ({})",
            self.path,
            self.code.as_str()
        )?;
        if let Some(location) = &self.location {
            write!(formatter, " at {location}")?;
        }
        for issue in &self.issues {
            write!(formatter, "\n  - {issue}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ComposeError {}

impl From<ConfigFileError> for ComposeError {
    /// 读链的失败（`stage = read / parse / validate`；`!!js` 走 `config.expression_unsupported`）
    /// 原样搬过来：码、文件、位置、逐条文案都取自 Include 的那一份口径，不重写措辞。
    ///
    /// **`stage` 是可判的**：[`ComposeError`] 的四个字段形状不变（不加字段），机读就写在
    /// `issues` 的每一条前面 —— `stage=read: failed to read config file …`，与 M2 的
    /// [`ConfigFileError::to_cordis_error`] 在 `details` 里给 `stage=…` 同一个口径。所以
    /// 「include 文件读不到」与「解析 / 形状失败」靠 `issues[0]` 的前缀就能分开
    /// （读失败另外还没有 `location`）。
    fn from(error: ConfigFileError) -> Self {
        let stage = error.stage().as_str();
        let location = error.issues().first().map(|issue| issue.location.clone());
        let issues: Vec<String> = if error.issues().is_empty() {
            vec![format!("stage={stage}: {error}")]
        } else {
            error
                .issues()
                .iter()
                .map(|issue| format!("stage={stage}: {} (at {})", issue.message, issue.location))
                .collect()
        };
        Self {
            code: error.error_code(),
            path: error.path().to_owned(),
            location,
            issues,
        }
    }
}

/// 从一条根 entry 的选项 + 注入的文件存储算出**打平的生效配置**（API-27）。
///
/// `base` 与挂载时的 `base_url` 同一个含义（根 include 行的 `config.path` 相对它解析）；
/// `root` 是那条根 entry 的选项：`name == "cordis:include"` 时按它的 `config.path` /
/// `config.patches` 展开文件（它自己**即**表里的第一行），否则它自身就是唯一一行。
///
/// 整个调用只调 [`FileStore::read`]：不写文件、不建 `Context`、不调
/// [`crate::resolve::PluginResolver`]（D-M3-12：递归只认 [`CORDIS_INCLUDE`] 这一个名字）。
///
/// # Errors
///
/// 见模块文档的失败路径表：[`ComposeError`] 带稳定错误码与（能定位时的）1 基行列。
///
/// # Examples
///
/// ```
/// use cordis_loader::compose::compose_entry;
/// use cordis_loader::entry::EntryOptions;
/// use cordis_loader::fs::MemoryFileStore;
/// use serde_json::json;
/// use std::path::{Path, PathBuf};
///
/// let store = MemoryFileStore::new();
/// store.set_file(
///     "/proj/cordis.yml",
///     "- id: app\n  name: ./app-plugin\n  config:\n    port: 8080\n",
/// );
/// let root = EntryOptions::from_json(&json!({
///     "id": "loader",
///     "name": "cordis:include",
///     "config": {"path": "./cordis.yml"}
/// }));
/// // base 与挂载时的 `base_url` 同一个含义：根配置文件的路径（相对路径以它的目录为基准）。
/// let composition = compose_entry(&store, Path::new("/proj/cordis.yml"), &root)?;
/// // 根 include 行 + 文件里的那一行（前序；子树边界的 id 用 `:` 拼接）
/// assert_eq!(composition.entries.len(), 2);
/// assert_eq!(composition.entries[0].id, "loader");
/// assert_eq!(composition.entries[1].id, "loader:app");
/// assert_eq!(composition.entries[1].parent.as_deref(), Some("loader"));
/// assert_eq!(composition.files, vec![PathBuf::from("/proj/cordis.yml")]);
/// # Ok::<(), cordis_loader::compose::ComposeError>(())
/// ```
pub fn compose_entry(
    store: &dyn FileStore,
    base: &Path,
    root: &EntryOptions,
) -> Result<Composition, ComposeError> {
    let base_text = base.display().to_string();
    // 1. 根选项先校验（与挂载同一批规则；失败零副作用）。
    check_rows(std::slice::from_ref(root), &[], None, &base_text)?;
    // 2. 根行的 id：匿名则导出期分配（并进 warnings）。
    let explicit_root = root.id().filter(|id| !id.is_empty()).map(str::to_owned);
    let mut rows = vec![root.clone()];
    ensure_ids(&mut rows, &|_| false);
    let root_row = rows.remove(0);
    let root_id = root_row.id().unwrap_or_default().to_owned();
    let mut composer = Composer {
        store,
        entries: Vec::new(),
        files: Vec::new(),
        warnings: Vec::new(),
        stack: Vec::new(),
    };
    let root_scope = Scope {
        path: base.to_path_buf(),
        filename: base_text.clone(),
        rows: Vec::new(),
        index: None,
        explicit: explicit_root.into_iter().collect(),
    };
    // 3. 根行自己先是一行（parent = None，origin = File）；它若是 `cordis:include` 行，
    //    同一个调用里就把它自己的文件读 → 解析 → 校验 → 叠 patch → 前序展开了（不重复展开）。
    let root_path = composer
        .emit_row(
            &root_row,
            &root_id,
            &RowPath {
                prefix: "",
                parent: None,
                inherited_disabled: false,
                ancestors: &[],
            },
            &root_scope,
        )?
        .unwrap_or_else(|| base.to_path_buf());
    Ok(Composition {
        entries: composer.entries,
        root: root_path,
        files: composer.files,
        warnings: composer.warnings,
    })
}

/// `apply_patches` 的 `Warn` 回调收到的告警（message + 结构化字段），攒下来再翻成
/// [`ComposeWarning`]。
type CapturedWarnings = Vec<(String, Vec<String>)>;

/// 一层配置文件的解释结果（一棵 entry 树的组合产物 + 显式 id 的账）。
struct Scope {
    /// 这一层对应的文件（根选项行是 base）。
    path: PathBuf,
    /// 文件名的字符串形态（进 `path` 与解析文档的位置）。
    filename: String,
    /// 组合后的行（`apply_patches` 的产出）。
    rows: Vec<EntryOptions>,
    /// 归属索引（`origin` 取自它）；根选项行没有文件、也就没有归属索引。
    index: Option<PatchIndex>,
    /// 显式 id（不在这集合里的最终行 = 导出期分配的 id）。
    explicit: HashSet<String>,
}

/// 一行在 id 上的「位置账」（[`Composer::emit_row`] 的入参；参数多了才收成一个结构）。
struct RowPath<'a> {
    /// 这一层的 id 前缀（只有跨 include 边界才非空）。
    prefix: &'a str,
    /// 父 entry 的完整 id（根行为 `None`）。
    parent: Option<&'a str>,
    /// 父链上有没有 `disabled: true`（沿父链求或的那一半）。
    inherited_disabled: bool,
    /// 同一棵树里祖先 group 行的局部 id（树侧 `is_own_ancestor` 的判定用）。
    ancestors: &'a [String],
}

struct Composer<'a> {
    store: &'a dyn FileStore,
    entries: Vec<ComposedEntry>,
    files: Vec<PathBuf>,
    warnings: Vec<ComposeWarning>,
    /// 当前 include 递归栈（成环判定：同一个文件又出现在栈里）。
    stack: Vec<PathBuf>,
}

impl Composer<'_> {
    /// 读过的文件（前序；重复读同一份只记一次）。
    fn note_file(&mut self, path: &Path) {
        if !self.files.iter().any(|seen| seen == path) {
            self.files.push(path.to_path_buf());
        }
    }

    /// 匿名行的「导出期分配」告警（D-M3-13）。
    fn note_anonymous(&mut self, full_id: &str) {
        self.warnings.push(ComposeWarning {
            message: format!("entry {full_id} has no id: assigned at export time"),
            id: Some(full_id.to_owned()),
        });
    }

    /// 发一行（前序），并按形状下钻：group 子项（同一棵树 → id 不加 group 路径）与
    /// `cordis:include` 的子树（跨子树边界 → id 前缀是「父 id + `:`」）。
    ///
    /// `path.prefix` 是这一层的前缀（只有跨 include 边界才非空）：group 子项与父项同一棵树，沿用
    /// 同一个前缀 —— [`EntryTree::SEP`] 的拼接规则只有子树边界才加。
    /// 返回这一行若是 `cordis:include` 行、它解析到的那个文件（其余情况 `None`）。
    fn emit_row(
        &mut self,
        row: &EntryOptions,
        full_id: &str,
        path: &RowPath<'_>,
        scope: &Scope,
    ) -> Result<Option<PathBuf>, ComposeError> {
        let local = row.id().unwrap_or_default().to_owned();
        // 树侧的同一条拒绝条件（`EntryGroup::create` 的 `is_own_ancestor`）：同一棵树里，一行的
        // 局部 id 撞上自己的祖先 group 行 → 挂载侧报 `TreeError::AlreadyExists`、那一行不进表
        // （`EntryGroup::update` 把 create 的错误记成一条 loader error 日志后继续）。导出期照样拒，
        // 不然会安静产出一张挂载拒收的表。跨 include 边界的行不查（那是另一棵树的 store）。
        if let Some(ancestor) = path.ancestors.iter().find(|ancestor| *ancestor == &local) {
            return Err(ComposeError {
                code: ErrorCode::LoaderEntryInvalid,
                path: scope.filename.clone(),
                location: None,
                issues: vec![format!(
                    "entry id {} is the id of its own ancestor {} (the tree rejects it: entry {} already exists)",
                    local, ancestor, local
                )],
            });
        }
        let group = row.group();
        let own_disabled = row.disabled();
        let disabled = if group {
            false
        } else {
            own_disabled || path.inherited_disabled
        };
        // origin 取这一行 `config` 的归属（没被任何 patch 覆盖过就回落到整条 entry 的归属）：
        // 所以「patch 覆盖过」与「patch 内嵌进来的」两类都能一眼看出来（§6.1 的 `origin` 行）。
        let origin = scope
            .index
            .as_ref()
            .map(|index| EntryOrigin::from(index.key(&local, "config")))
            .unwrap_or(EntryOrigin::File);
        self.entries.push(ComposedEntry {
            id: full_id.to_owned(),
            parent: path.parent.map(str::to_owned),
            name: row.name().unwrap_or_default().to_owned(),
            config: row.config().cloned(),
            disabled,
            group,
            isolate: row.isolate().cloned(),
            intercept: row.intercept().cloned(),
            origin,
        });
        if !scope.explicit.contains(&local) {
            self.note_anonymous(full_id);
        }
        let inherited = path.inherited_disabled || own_disabled;
        if group {
            let children = group_children(row.config());
            // group 子项与父项同一棵树：祖先链 = 本行的祖先 + 本行的局部 id（只有这一支传下去）。
            let mut child_ancestors = path.ancestors.to_vec();
            child_ancestors.push(local.clone());
            self.emit_rows(
                &children,
                scope,
                path.prefix,
                Some(full_id),
                inherited,
                &child_ancestors,
            )?;
        }
        if row.name() == Some(CORDIS_INCLUDE) {
            // **生效 disabled 的 include 行不递归**：挂载侧 `Entry::init` 先看 `disabled()`，为真就
            // 直接返回 —— 载体插件不装配，于是不读它的文件、不建子树（子行一行都不在表里，文件也不
            // 被读）。导出照样不读、不展开，这样 `entries` / `files` / `warnings` 与挂载侧一并对齐
            // （AC-12 的那一条形状）。这里的 `disabled` 是**沿父链算好的生效值**：include 行自己
            // `disabled: true`、或者它挂在一个被 disable 的 group 下面，都走这一支。
            if disabled {
                return Ok(None);
            }
            return self
                .include_subtree(&scope.path, row, &scope.filename, full_id, inherited)
                .map(Some);
        }
        Ok(None)
    }

    /// 发一张行表（同一棵树、同一个 scope）：前序、父在子前。
    fn emit_rows(
        &mut self,
        rows: &[EntryOptions],
        scope: &Scope,
        prefix: &str,
        parent: Option<&str>,
        inherited_disabled: bool,
        ancestors: &[String],
    ) -> Result<(), ComposeError> {
        for row in rows {
            let local = row.id().unwrap_or_default();
            let full_id = format!("{prefix}{local}");
            let path = RowPath {
                prefix,
                parent,
                inherited_disabled,
                ancestors,
            };
            self.emit_row(row, &full_id, &path, scope)?;
        }
        Ok(())
    }

    /// 展开一条 `cordis:include` 行：读 → 解析 → 形状校验 → id → patch 层叠 → 前序下发。
    ///
    /// 返回这一行解析到的文件（给 `Composition::root` 用）。
    fn include_subtree(
        &mut self,
        base: &Path,
        row: &EntryOptions,
        owner_file: &str,
        owner_id: &str,
        inherited_disabled: bool,
    ) -> Result<PathBuf, ComposeError> {
        let scope = self.open_file(base, row, owner_file)?;
        self.stack.push(scope.path.clone());
        let prefix = format!("{owner_id}{}", EntryTree::SEP);
        // 跨 include 边界＝进了另一棵树的 store：祖先链从空开始（树侧的 `is_own_ancestor` 走的是
        // 本树的 entry，include 行在那棵子树的 store 里不是一条 entry）。
        let outcome = self.emit_rows(
            &scope.rows,
            &scope,
            &prefix,
            Some(owner_id),
            inherited_disabled,
            &[],
        );
        self.stack.pop();
        outcome?;
        Ok(scope.path)
    }

    /// 读一份 include 文件并算出它的组合产物（方案 §8.5 的第 2–6 步）。
    fn open_file(
        &mut self,
        base: &Path,
        row: &EntryOptions,
        owner_file: &str,
    ) -> Result<Scope, ComposeError> {
        // 1. include 行的配置：`path` 必填、`patches` 数组（与 IncludeCarrier 同一份解析）。
        let raw = row
            .config()
            .map(ConfigValue::to_json)
            .unwrap_or(Value::Null);
        let config = IncludeConfig::validate(&raw).map_err(|error| ComposeError {
            code: ErrorCode::LoaderEntryInvalid,
            path: owner_file.to_owned(),
            location: None,
            issues: vec![error.message.clone()],
        })?;
        // 2. `path` 相对这一层的 base 解析（与载体的 base_url 同一套规则）。
        let path = resolve_relative(base, &config.path);
        let filename = path.display().to_string();
        // 3. 环检测：递归栈里已经出现这个文件 → `loader.compose_cycle`（issues 带路径链）。
        if let Some(position) = self.stack.iter().position(|seen| seen == &path) {
            let mut chain: Vec<String> = self.stack[position..]
                .iter()
                .map(|seen| seen.display().to_string())
                .collect();
            chain.push(filename.clone());
            return Err(ComposeError {
                code: ErrorCode::LoaderComposeCycle,
                path: filename,
                location: None,
                issues: vec![format!("compose cycle: {}", chain.join(" -> "))],
            });
        }
        // 4. 读（只读：缺文件不补写 `initial`、不写盘）。
        let content = match self.store.read(&path) {
            Ok(content) => content,
            Err(error) => {
                return Err(ConfigFileError::read(&path, Some(error.to_string())).into());
            }
        };
        self.note_file(&path);
        // 5. 解析 + 形状校验（与 Include 的读链同一份外壳）：`!!js` / YAML 错 / 顶层形状。
        let (mut data, document) = parse_entry_file(&filename, &content)?;
        // 6. 显式 id 先记下来：不在这个集合里的最终行 = 导出期分配的 id。
        let mut patches: Vec<PatchOptions> = config.patches;
        let mut explicit = HashSet::new();
        collect_explicit_ids(&data, &mut explicit);
        collect_patch_ids(&patches, &mut explicit);
        // 7. id 分配（M2 的同一批函数）：先补 patch 内嵌行，再补文件行（避开 patch 里的 id）。
        //
        // **避让口径与挂载侧不同（D-M3-13 已声明匿名 id 不保证一致，这里写明差在哪）**：挂载侧的
        // `Include::assign_ids` 只把 patch 的 `insert` 行里的显式 id 当 `blocked`，再叠
        // `AnonymousIds` 的复用表与 `tree_contains`（已挂载条目的 id）；导出期没有复用表，也没有
        // 「已挂载的树」，所以拿 `collect_patch_ids` 把 patch 的 `config` 子行里的 id 一并当占用
        // （更保守：宁可避开，不指望与挂载期拿到同一个 id）。对拍日志里匿名行的 id 不同就是这条，
        // 不是漂移；AC-12 的 fixture 只用显式 id。
        ensure_insert_ids(&mut patches, &|_| false);
        let mut blocked = HashSet::new();
        collect_patch_ids(&patches, &mut blocked);
        ensure_ids(&mut data, &|id| blocked.contains(id));
        // 8. patch 层叠（**唯一一份**实现）：告警收进 `warnings`，不是错误。
        let collected: Rc<RefCell<CapturedWarnings>> = Rc::new(RefCell::new(Vec::new()));
        let sink = collected.clone();
        let warn: Warn = Rc::new(move |message: &str, fields: &[&str]| {
            sink.borrow_mut().push((
                message.to_owned(),
                fields.iter().map(|field| (*field).to_owned()).collect(),
            ));
        });
        let result = apply_patches(&data, &mut patches, &warn);
        let captured = collected.borrow().clone();
        for (message, fields) in captured {
            let text = fields.iter().map(String::as_str).collect::<Vec<_>>();
            self.warnings.push(ComposeWarning {
                message: format_warn(&message, &text),
                id: None,
            });
        }
        // 9. 选项校验（`deep`，与挂载同一批规则）：补解析文档里的 1 基行列。
        check_rows(&result.data, &data, Some(&document), &filename)?;
        Ok(Scope {
            path,
            filename,
            rows: result.data,
            index: Some(result.index),
            explicit,
        })
    }
}

/// 收集 patch（`insert` 行 + `config` 子行，含嵌套 group 子行）里的 id。
fn collect_patch_ids(patches: &[PatchOptions], used: &mut HashSet<String>) {
    for patch in patches {
        if let Some(insert) = patch.insert() {
            collect_explicit_ids(&insert, used);
        }
        if let Some(config) = patch.config() {
            let children = group_children(Some(config));
            collect_explicit_ids(&children, used);
        }
    }
}

/// 逐行校验选项（`deep = true`；与挂载同一批消息与形状），失败打包成 `loader.entry_invalid`。
///
/// `source` 是文件行（`ensure_ids` 之后、`apply_patches` 之前）：按 id 找到解析文档路径，
/// 再叠加 issue 的选项路径，得到 1 基行列。patch 独有的行在文件里查不到 → `location` 为空。
/// 这里**只**做选项校验：匿名 id 的避让口径与挂载侧的差异在 [`Composer::open_file`] 的第 7 步写着，
/// 不影响本函数的判定。
fn check_rows(
    rows: &[EntryOptions],
    source: &[EntryOptions],
    document: Option<&Document>,
    filename: &str,
) -> Result<(), ComposeError> {
    for row in rows {
        let issues = validate_options(row, true);
        if issues.is_empty() {
            continue;
        }
        let doc_path = row.id().and_then(|id| find_entry_path(source, id));
        // 位置查询（选项路径 → 源位置）：entry 在整个文件文档里的路径，接上 issue 的选项路径。
        let locate = |path: &[PathSeg]| -> Option<SourceLocation> {
            let document = document?;
            let mut full = doc_path.clone()?;
            full.extend(path.iter().cloned());
            document.locate(&full)
        };
        // 文案不在这里拼：走 [`EntryValidationError::format`]（= [`crate::entry::format_issues`]），
        // 与挂载侧同一份拼法 —— 标题与逐条明细改了这里跟着改。
        let locate_ref: &Locate<'_> = &locate;
        let validation = EntryValidationError::new(issues.clone());
        let location = locate(&issues[0].path);
        return Err(ComposeError {
            code: ErrorCode::LoaderEntryInvalid,
            path: filename.to_owned(),
            location,
            issues: vec![validation.format(Some(locate_ref))],
        });
    }
    Ok(())
}
