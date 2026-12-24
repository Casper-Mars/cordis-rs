//! 本地生命周期（T4 / M5 方案 §8.1 / §8.3 / §8.4 / §8.5）：`add` / `remove` / `enable` / `disable` / `list`。
//!
//! ## 这一层负责什么
//!
//! - **写命令的排他锁**（`<home>/.lock`，§7.6）：`HomeLock` 用 `std::fs::File::try_lock` 取排他锁
//!   （不引新依赖；取不到 → `plugin.state_conflict`，退出 7，消息带占锁进程 pid）；
//! - **暂存目录**（`<home>/.tmp/<op>/`，§8.1 第 2 步）：`TmpOp` 每次命令先清掉自己的那一份再建新的，
//!   退出（含出错 / 拒绝）时删掉；`add` 提交时整目录 rename 到 `plugins/<name>/<version>/`；
//! - **读状态**：`read_state` 读 `cordis.lock` 与 `plugins.yaml`（缺文件 = 空表；坏文件按
//!   `plugin.lock_broken` / `plugin.entries_broken` 退 7）；`list` 不持锁、不写文件；
//! - **输出**：`Printer` 统一 `--json` 外壳（§7.2 schema 1）与人读文本（stderr）两条出口；
//! - **时间戳**（RFC 3339 UTC，§6.1 的 `installed_at` / `last_failure.at`）；
//! - **保留名**（§5.4 / D-M5-22）与 `<name>[@<version>]` 的解析。
//!
//! ## 边界
//!
//! - 数据层（锁 / 条目 / 包段 / 摘要 / home 布局）只有一份实现，在 `cordis-plugin-store`；本模块只消费，
//!   新增的读写（`Entries::ensure_row` / `Entries::remove_row`）也回在 store 的模块里，不在这里另开一份。
//! - 探针在 `crate::probe`（§5.6），复用宿主接线 `crate::host` 的同一份契约 / 限额 / `WasmResolver`。
//! - 升级 / 回滚在 [upgrade] 里（T5，§8.2）：它复用 `add` 的 1–10 步（`add` 的 `read_local_package` /
//!   `static_check` / `confirm`，同一个 crate 可见性 `pub(crate)`），只做本地来源；旧版本目录一律不动。
//! - **共用正文只留一份**：提交点 1（`commit_version`）、`last_failure` 入锁（`record_last_failure`）、
//!   激活（`activate_version`：切 `active` / `previous` + 写 entry 行）在 `add` / `enable` / `upgrade` 之间
//!   共用；改口径时只改这里的函数，不在各命令里各写一份。
//! - registry 来源的 `add` 经 `wkg oci pull`（T7，[crate::tools]）：本模块不实现网络协议、不读凭据；
//!   vendored 来源（T9）的整文件摘要校验走 `cordis_plugin_store::vendor`（`vendor.lock` 的唯一一份解析），
//!   本层只消费；**不做** doctor（T6）、索引抓取（T8）、pack / publish（T10）；不出网。

pub mod add;
pub mod disable;
pub mod enable;
pub mod list;
pub mod remove;
pub mod upgrade;

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use cordis_loader::value::ConfigValue;
use cordis_plugin_store::lock::valid_plugin_name;
use cordis_plugin_store::{
    Entries, Home, InstalledVersion, LastFailure, Lock, LockedPlugin, Source, SourceKind,
};
use semver::Version;
use serde_json::{json, Value};

use crate::cli::GlobalFlags;
use crate::error::{self, CliError};
use crate::index::{IndexLookup, IndexOptions, LocalIndex};
use crate::resolve::{
    resolve_source, HostSettings, ResolveContext, ResolveRequest, ResolvedSource,
};

/// 保留名（§5.4 / D-M5-22）：这些名字与任何 `cordis:` 前缀都不得作为插件名（`plugin.name_reserved`，退出 4）。
pub const RESERVED_NAMES: &[&str] = &["group", "include", "timer", "logger-console", "hmr"];

/// 统一出口：`--json` 时把 `data` 写成 stdout 的 schema 1 外壳（§7.2）；否则人读文本写 stderr。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Printer {
    json: bool,
    command: &'static str,
}

impl Printer {
    /// 按全局开关与 §7.2 的命令名造一个出口：命令名从 [`crate::commands::COMMAND_TABLE`] 的那一行取
    /// （`CommandId` → `command`），不在命令实现里另写字面量（两处不漂移）。
    pub(crate) fn new(global: &GlobalFlags, id: crate::commands::CommandId) -> Self {
        // `--verbose` 目前只影响错误路径的 `detail`（run_cli 的事），命令面不另打原始输出。
        Self {
            json: global.json,
            command: crate::commands::entry_of(id).command,
        }
    }

    /// `--json` 开关（确认环节要知道：`--json` 时人读文本不写 stderr）。
    pub(crate) fn is_json(&self) -> bool {
        self.json
    }

    /// 成功：`--json` → stdout 外壳（`ok: true`）；否则把人读行写 stderr（没有行就不写）。
    pub(crate) fn success(&self, data: Value, human: &[String]) {
        if self.json {
            println!("{}", crate::output::json_success(self.command, data));
        } else {
            for line in human {
                eprintln!("{line}");
            }
        }
    }

    /// `doctor` 的结果：`--json` → stdout 的 `findings` 外壳（`output::json_findings`；`ok` = 退出码为 0、
    /// `findings` 是 `data.findings` 的同一份）；否则把人读行写 stderr。[`Printer::success`] 恒 `ok: true`，
    /// `doctor` 有错误级 finding 时 `ok` 要 `false`，所以走这一档。
    pub(crate) fn findings(&self, ok: bool, data: Value, human: &[String]) {
        if self.json {
            println!("{}", crate::output::json_findings(self.command, ok, data));
        } else {
            for line in human {
                eprintln!("{line}");
            }
        }
    }

    /// 用户取消确认（退出 1，没有 `plugin.*` 码）：`--json` → 外壳（`ok: false`、`errors` 空）；
    /// 否则打印 `cancelled`。
    pub(crate) fn cancelled(&self, data: Value, human: &[String]) {
        if self.json {
            println!("{}", crate::output::json_cancelled(self.command, data));
        } else {
            for line in human {
                eprintln!("{line}");
            }
        }
    }
}

/// 当前时间（RFC 3339 UTC，秒精度，如 `2026-12-23T12:00:00Z`）：`installed_at` / `last_failure.at`。
///
/// 不引 `time` 依赖（依赖树保持 T3 之后的样子）：Unix 秒 → 公历日期用 Howard Hinnant 的
/// `civil_from_days` 算法（纯整数运算，1970-01-01 起；支持闰年）。
pub(crate) fn now_rfc3339() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// 自 1970-01-01 起的天数 → (年, 月, 日)（Howard Hinnant 的 `civil_from_days`）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// 写命令的排他锁守卫（`<home>/.lock`，§7.6）：拿到锁期间文件句柄活着，drop 时放锁。
pub(crate) struct HomeLock {
    _file: File,
}

impl std::fmt::Debug for HomeLock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("HomeLock").finish_non_exhaustive()
    }
}

/// 取 `<home>/.lock` 的排他锁（不阻塞）。
///
/// - 先建缺失的 home 根与 `.tmp/`（锁文件 / 暂存要用）；**不建 `plugins/`** —— 那是提交点的活
///   （`add` 在 rename 前 `create_dir_all(parent)` 建），这样被拒 / 校验失败的 `add` 不留下空
///   `plugins/` 目录（验收 ② 的目录层面快照也干净）；
/// - `try_lock` 拿不到（另一个 `rscordis` 持锁）→ `plugin.state_conflict`（退出 7，消息带占锁进程 pid）；
/// - 拿到后把本进程 pid 写进 `.lock`（给下一个抢锁的人看「谁占着」）。
pub(crate) fn acquire_lock(home: &Home) -> Result<HomeLock, CliError> {
    for directory in [home.root().to_path_buf(), home.tmp_dir()] {
        fs::create_dir_all(&directory).map_err(|error| {
            error::internal(format!("cannot create {}: {error}", directory.display()))
        })?;
    }
    let path = home.lock_guard();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|error| error::internal(format!("cannot open {}: {error}", path.display())))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err(error::lock_held(&path, read_holder(&mut file)));
        }
        Err(TryLockError::Error(io_error)) => {
            return Err(error::internal(format!(
                "cannot lock {}: {io_error}",
                path.display()
            )));
        }
    }
    // 记下本进程 pid（失败不影响锁本身：只是下一个人看不到 pid）。
    let _ = file.set_len(0);
    let _ = file.seek(SeekFrom::Start(0));
    let _ = file.write_all(format!("{}\n", std::process::id()).as_bytes());
    let _ = file.flush();
    Ok(HomeLock { _file: file })
}

/// 读 `.lock` 里占锁进程记的 pid（读不到 / 不是数字 → `None`）。
fn read_holder(file: &mut File) -> Option<u32> {
    let mut text = String::new();
    let _ = file.seek(SeekFrom::Start(0));
    let _ = file.read_to_string(&mut text);
    text.trim().parse::<u32>().ok()
}

/// `<home>/.tmp/<op>/`：每次写命令先清掉自己的那一份再建新的；退出（含出错 / 拒绝）时整目录删除。
///
/// `add` 提交时把整目录 rename 到 `plugins/<name>/<version>/`（`TmpOp::disarm` 之后 Drop 不再删）。
pub(crate) struct TmpOp {
    dir: PathBuf,
    armed: bool,
}

impl TmpOp {
    /// 清掉 `<home>/.tmp/<op>`（上一次崩溃的残留）并建一个新的空目录。
    pub(crate) fn fresh(home: &Home, op: &str) -> Result<Self, CliError> {
        let dir = home.tmp_dir().join(op);
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|error| {
                error::internal(format!("cannot clear {}: {error}", dir.display()))
            })?;
        }
        fs::create_dir_all(&dir).map_err(|error| {
            error::internal(format!("cannot create {}: {error}", dir.display()))
        })?;
        Ok(Self { dir, armed: true })
    }

    /// 暂存目录路径。
    pub(crate) fn path(&self) -> &Path {
        &self.dir
    }

    /// 已 rename 走了 / 已手动清理 → Drop 不再删。
    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }

    /// 立刻整目录删除（拒绝确认时用；幂等）。
    pub(crate) fn cleanup(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.dir);
            self.armed = false;
        }
    }
}

impl std::fmt::Debug for TmpOp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TmpOp")
            .field("dir", &self.dir)
            .field("armed", &self.armed)
            .finish()
    }
}

impl Drop for TmpOp {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// 读 `cordis.lock` + `plugins.yaml`（缺文件 = 空表；坏文件按 §7.3 的码退 7）。
pub(crate) fn read_state(home: &Home) -> Result<(Lock, Entries), CliError> {
    let lock = Lock::load(&home.lock_file())?;
    let entries = Entries::load(&home.plugins_yaml())?;
    Ok((lock, entries))
}

/// 只读 `cordis.lock`（`list` 与「先查插件在不在」用）。
pub(crate) fn read_lock(home: &Home) -> Result<Lock, CliError> {
    Ok(Lock::load(&home.lock_file())?)
}

/// 锁里的来源 → `--json` 的 `source{kind,ref,path,vendor}`（§7.2；没有的那个键写 `null`）。
pub(crate) fn source_json(source: &Source) -> Value {
    json!({
        "kind": source.kind.as_str(),
        "ref": source.reference,
        "path": source.path,
        "vendor": source.vendor,
    })
}

/// 「来源」的人读一行（确认提示与输出用）：本地 / vendor 写路径，registry 写 ref。
pub(crate) fn source_label(source: &Source) -> String {
    match source.locate() {
        Some(locate) => format!("{locate} ({})", source.kind.as_str()),
        None => format!("({})", source.kind.as_str()),
    }
}

/// `plugin.package_invalid`（退出 4）带来源 / 文件标签的形态（收包校验失败）。
pub(crate) fn package_invalid(label: &str, message: impl AsRef<str>) -> CliError {
    CliError::new(
        error::PACKAGE_INVALID,
        format!("{label}: {}", message.as_ref()),
    )
}

/// 保留名校验（§5.4 / D-M5-22）：`group` / `include` / `timer` / `logger-console` / `hmr` 与任何
/// `cordis:` 前缀 → `plugin.name_reserved`（退出 4）。
pub(crate) fn check_reserved_name(name: &str) -> Result<(), CliError> {
    if name.starts_with("cordis:") || RESERVED_NAMES.contains(&name) {
        return Err(error::name_reserved(name, RESERVED_NAMES));
    }
    Ok(())
}

/// 第 1 步（§7.1 的解析顺序）：`add` 与 `upgrade` 共用同一份（不写第二套）。
///
/// 解析本身走 T2 的 [`resolve_source`]（§7.1 的 1–10 行；索引消费在 [crate::index]）。`allow_non_local`
/// 决定**非本地**（单文件打包形态的）来源要不要收：`add` 收（registry = T7：索引 / `--registry` /
/// `--source <ref>` / `host.yaml` 默认 registry 解析到 ref 后 `wkg oci pull`；vendored = T9：
/// `--vendor` 读 `<home>/vendor/<name>-<ver>.wasm` + `vendor.lock` 的整文件摘要校验）；`upgrade` 目前
/// 只做本地来源，registry / vendor 都给 `plugin.usage`（退出 2）。
///
/// `--offline` 下需要网络的 registry 行已在 [`resolve_source`] 里给 `plugin.source_unreachable`（退出 5）。
/// `usage` 是调用方那条命令的用法行（消息里带它）。
///
/// **索引（T8）**：只有「`<name>[@<version>]`」形态才用得到索引（§7.1 的 6 / 8 两行）——本地路径 /
/// `file:` / `--vendor` / `--source` / OCI ref 形态都不读 `index-sources.yaml` 与缓存，所以坏缓存 / 坏
/// 配置**不挡住本地来源**。索引形态下走 [`crate::index::load_indexes`]：没 `--offline` 时先抓（超时 10 s、
/// 重试 1 次，抓成功写缓存），抓失败退缓存标 `stale`；坏 `index-sources.yaml` / 坏缓存 / 抓到的坏内容 →
/// `plugin.index_invalid`（退出 5，不再静默当空索引）；**索引里没命中且有源没读到** → `plugin.index_unreachable`
/// 而不是「来源未解析」（§7.3）。返回索引容错 warning（`add` 照打；不影响退出码）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_plugin_source(
    global: &GlobalFlags,
    home: &Home,
    settings: &HostSettings,
    spec: &str,
    source: Option<&str>,
    vendor: bool,
    registry: Option<&str>,
    usage: &str,
    allow_non_local: bool,
) -> Result<(ResolvedSource, Vec<String>), CliError> {
    let cwd = std::env::current_dir().map_err(|error| {
        error::internal(format!("cannot determine the current directory: {error}"))
    })?;
    let request = ResolveRequest {
        spec,
        source,
        vendor,
        registry,
        offline: global.offline,
    };
    // 索引只在「合法的 <name>[@<version>]」形态下才读 —— 判据与 `resolve_source` 的前五行同一份
    // （`resolve::index_needed`：`route` + `parse_spec`）；本地路径 / `file:` / `--vendor` / `--source` /
    // OCI ref 形态不碰索引文件，连 <spec> 都不合法的直接让 resolve 报 plugin.usage，不为坏参数去抓索引。
    let needs_index = crate::resolve::index_needed(spec, source, vendor, &cwd);
    let empty = LocalIndex::empty();
    let snapshot = if needs_index {
        Some(crate::index::load_indexes(
            home,
            IndexOptions {
                offline: global.offline,
                insecure_http: global.insecure_http,
            },
        )?)
    } else {
        None
    };
    let index_warnings = snapshot
        .as_ref()
        .map(|snapshot| snapshot.warnings().to_vec())
        .unwrap_or_default();
    let index: &dyn IndexLookup = match &snapshot {
        Some(snapshot) => snapshot,
        None => &empty,
    };
    let context = ResolveContext {
        home,
        cwd: &cwd,
        index,
        host: settings,
    };
    let resolved = match resolve_source(&request, &context) {
        Ok(resolved) => resolved,
        Err(error) => {
            // 依赖索引的路径：索引里没命中、而且这次有源没读到（抓取失败无缓存 / --offline 无缓存）
            // → 报 plugin.index_unreachable（带 url + 原因 + 仍可用的源），不报「来源未解析」。
            if let Some(snapshot) = &snapshot {
                if matches!(
                    error.code(),
                    error::SOURCE_UNRESOLVED | error::VERSION_REQUIRED
                ) && !snapshot.unavailable().is_empty()
                {
                    return Err(snapshot.unreachable_error());
                }
            }
            return Err(error);
        }
    };
    let resolved = match resolved.kind {
        SourceKind::Local => resolved,
        SourceKind::Registry | SourceKind::Vendor if allow_non_local => resolved,
        SourceKind::Registry => {
            return Err(error::usage_error(
                usage,
                "source kind `registry` is not available for this command yet (use a local path, or `add` with `--registry` / `--source <ref>`)",
            ))
        }
        SourceKind::Vendor => {
            return Err(error::usage_error(
                usage,
                "source kind `vendor` is not available for this command yet (use a local path, or `add <name>@<version> --vendor`)",
            ))
        }
    };
    Ok((resolved, index_warnings))
}

/// 插件在不在（`enable` / `disable` 的 `plugin.not_installed`，退出 3）：锁里有记录或 store 里有目录
/// （崩溃残留的孤儿目录也算「已装」）。
///
/// `remove` **不共用**它：`remove <name>` 的「有这个插件」按三处并集判（锁条目 / `plugins/<name>/`
/// 目录 / `plugins.yaml` 行任一），因为 `remove <name>@<version> --force` 删掉最后一个版本后锁记录会
/// 删掉、entry 行按 §8.3 留下，这时仍要能用 `remove <name>` 把那条孤行清掉（判定在 `remove.rs::run`）。
pub(crate) fn ensure_installed(home: &Home, lock: &Lock, name: &str) -> Result<(), CliError> {
    if lock.plugin(name).is_none() && !home.plugins_dir().join(name).exists() {
        return Err(error::not_installed(name));
    }
    Ok(())
}

/// `<name>[@<version>]` 拆开（`remove` / `enable` / `disable` 的位置参数）。
///
/// 名字必须是 `valid_plugin_name` 认可的插件名、版本必须是 semver；不合法或带了版本却用到只认名字的
/// 命令（`enable` / `disable`）→ `plugin.usage`（退出 2，带用法一行）。
pub(crate) fn parse_name_version(
    raw: &str,
    allow_version: bool,
    usage: &str,
) -> Result<(String, Option<String>), CliError> {
    let (name, version) = match raw.rsplit_once('@') {
        Some((name, version)) => (name, Some(version)),
        None => (raw, None),
    };
    if name.is_empty() || !valid_plugin_name(name) {
        return Err(error::usage_error(
            usage,
            format!("invalid plugin name `{name}` in `{raw}`"),
        ));
    }
    match version {
        Some(version) => {
            if !allow_version {
                return Err(error::usage_error(
                    usage,
                    format!("this command takes a plugin name only, got `{raw}`"),
                ));
            }
            if Version::parse(version).is_err() {
                return Err(error::usage_error(
                    usage,
                    format!("invalid version `{version}` in `{raw}`: expected semver"),
                ));
            }
            Ok((name.to_owned(), Some(version.to_owned())))
        }
        None => Ok((name.to_owned(), None)),
    }
}

/// 按 semver 升序排已装版本（`list` / `enable` 取最新用）。
pub(crate) fn sort_versions(versions: &mut [String]) {
    versions.sort_by(
        |left, right| match (Version::parse(left), Version::parse(right)) {
            (Ok(left), Ok(right)) => left.cmp(&right),
            _ => left.cmp(right),
        },
    );
}

/// 托管 entry 行里的 `config`（没有行或没有 `config` 键 → `None`）；探针按它与宿主同口径加载。
pub(crate) fn entry_config(entries: &Entries, name: &str) -> Option<ConfigValue> {
    entries.row(name).and_then(|row| row.get("config").cloned())
}

/// 探针 entry（§5.6 第 ⑤ 步）：`{ id: "probe", name: <目录绝对路径>, config: <entry 的 config 或 {}> }`。
///
/// 「或 {}」按 loader 的缺省口径落成**不带 `config` 键**（等价于 JSON `null`，与宿主加载同一条行时
/// 送进 guest 的字节相同）：显式写 `{}` 会让 `hello` 这类 `config.parse::<()>()` 的插件在 `configure`
/// 里以 `config.invalid` 失败，探针就会拒掉一个宿主本来能装的插件（与「探针与宿主同口径」相悖）。
pub(crate) fn probe_entry(dir: &Path, config: Option<&ConfigValue>) -> Value {
    let mut entry = json!({
        "id": "probe",
        "name": dir.display().to_string(),
    });
    if let Some(config) = config {
        entry["config"] = config.to_json();
    }
    entry
}

/// 把 `min` 个字符的文本补齐到 `width`（表格列对齐用；按字符数算宽度）。
pub(crate) fn pad(text: &str, width: usize) -> String {
    let length = text.chars().count();
    if length >= width {
        text.to_owned()
    } else {
        format!("{text}{}", " ".repeat(width - length))
    }
}

/// 提交点 1（§8.1 第 10 步 / §7.6）：把暂存目录 rename 到 `plugins/<name>/<version>/`，再往 `cordis.lock`
/// 记这个版本的 `installed` 并写回。**`add` 与 `upgrade` 共用这一份**（T7 / T9 改提交口径时只改这里）。
///
/// - 目标目录已经存在却没在锁里（orphan 目录残留）→ `plugin.state_conflict`（退出 7），不动它；
/// - rename 走了之后 `tmp` 不再归 `TmpOp` 管（`disarm`）：目标目录现在归 store；失败路径由调用方清暂存；
/// - 返回写进锁的那条 `InstalledVersion`。
#[allow(clippy::too_many_arguments)] // 参数就是提交要的几件事实（home / 锁 / 暂存 / 名字 / 版本 / 来源 / 包），一一对应，不另造打包结构
pub(crate) fn commit_version(
    home: &Home,
    lock: &mut Lock,
    tmp: &mut TmpOp,
    name: &str,
    version: &str,
    source: &Source,
    package: &add::LocalPackage,
) -> Result<InstalledVersion, CliError> {
    let target = home.version_dir(name, version);
    if target.exists() {
        return Err(error::state_conflict(format!(
            "{} already exists but is not recorded in cordis.lock; run `rscordis plugin list` / doctor or remove that directory first",
            target.display()
        )));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            error::internal(format!("cannot create {}: {error}", parent.display()))
        })?;
    }
    fs::rename(tmp.path(), &target).map_err(|error| {
        error::internal(format!(
            "cannot move {} to {}: {error}",
            tmp.path().display(),
            target.display()
        ))
    })?;
    // rename 走了：Drop 不再删（目标现在归 store）。
    tmp.disarm();

    let installed = InstalledVersion {
        version: version.to_owned(),
        source: source.clone(),
        digest: package.digest.clone(),
        manifest_sha256: package.manifest_sha256.clone(),
        api: package.manifest.api_range.clone(),
        capabilities: package.capability_words(),
        installed_at: now_rfc3339(),
    };
    push_installed(lock, name, installed.clone());
    lock.write(&home.lock_file())?;
    Ok(installed)
}

/// 往锁里记一个已装版本（没有这个插件的记录就先建一条）；只由 [commit_version] 调。
fn push_installed(lock: &mut Lock, name: &str, installed: InstalledVersion) {
    match lock.plugin_mut(name) {
        Some(plugin) => plugin.installed.push(installed),
        None => {
            let mut plugin = LockedPlugin::new(name);
            plugin.installed.push(installed);
            lock.plugins.push(plugin);
        }
    }
}

/// 有索引容错 warning 时往 `--json` 的 `data` 里加一个 `warnings[]`（§7.2 的字段只增不删）；
/// 没有 warning 就不动形状（既有用例的 data 形状不变）。`add` 与 `upgrade` 共用这一份。
pub(crate) fn with_warnings(mut data: Value, warnings: &[String]) -> Value {
    if !warnings.is_empty() {
        if let Some(object) = data.as_object_mut() {
            object.insert("warnings".to_owned(), json!(warnings));
        }
    }
    data
}

/// 探针失败 / 超时的记账（§6.1 / §8.2 第 5 步）：`last_failure{version, code, message, at}` 入锁并写回。
///
/// **`add` / `enable` / `upgrade` 共用这一份**（同一个字段的装配与写回只有一处）；不动 `active` /
/// `previous` / `plugins.yaml` 行。`version` 是失败的那个版本（`add` / `upgrade` 是新版本，`enable` 是
/// 选中的版本）。
pub(crate) fn record_last_failure(
    home: &Home,
    lock: &mut Lock,
    name: &str,
    version: &str,
    code: &str,
    message: &str,
) -> Result<(), CliError> {
    let plugin = lock
        .plugin_mut(name)
        .ok_or_else(|| error::internal(format!("plugin `{name}` disappeared from cordis.lock")))?;
    plugin.last_failure = Some(LastFailure {
        version: version.to_owned(),
        code: code.to_owned(),
        message: message.to_owned(),
        at: now_rfc3339(),
    });
    lock.write(&home.lock_file())?;
    Ok(())
}

/// 激活成功时 `last_failure` 的清法（`add` / `enable` 与 `upgrade` 行为不同，做成显式参数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailureClear {
    /// 只清**同一个版本**的失败记录（`add` / `enable`：别的版本的失败保留给 `list` 看）。
    SameVersion,
    /// 全清（`upgrade`：§8.2 第 4 步「`last_failure` 清掉」）。
    All,
}

/// 激活成功（§8.1 第 12 步 / §8.2 第 4 步 / §8.4）：切 `active` / `previous`、按 [FailureClear] 清
/// `last_failure`、写回 `cordis.lock`，并把 `plugins.yaml` 那一行写回 `disabled: false`（原本停用的行会被
/// **重新启用**——§6.6：探针通过是 `enabled` 的进入条件）。返回新的 `(active, previous)`。
///
/// **`add` / `enable` / `upgrade`（及 `--rollback` 的交换不在这里）共用这一份**；`previous` 只在
/// `active` 真的换了时才记旧值（原来 active 为 `None` 时不碰 `previous`）。
pub(crate) fn activate_version(
    home: &Home,
    lock: &mut Lock,
    entries: &mut Entries,
    name: &str,
    version: &str,
    clear: FailureClear,
) -> Result<(Option<String>, Option<String>), CliError> {
    let plugin = lock
        .plugin_mut(name)
        .ok_or_else(|| error::internal(format!("plugin `{name}` disappeared from cordis.lock")))?;
    let old_active = plugin.active.clone();
    if old_active.as_deref() != Some(version) {
        if let Some(old) = old_active {
            plugin.previous = Some(old);
        }
        plugin.active = Some(version.to_owned());
    }
    match clear {
        FailureClear::All => plugin.last_failure = None,
        FailureClear::SameVersion => {
            if plugin
                .last_failure
                .as_ref()
                .is_some_and(|failure| failure.version == version)
            {
                plugin.last_failure = None;
            }
        }
    }
    let active = plugin.active.clone();
    let previous = plugin.previous.clone();
    lock.write(&home.lock_file())?;

    let was = entries.disabled(name);
    let added = entries.ensure_row(name, name, false);
    if added || was != Some(false) {
        entries.write(&home.plugins_yaml())?;
    }
    Ok((active, previous))
}
