//! 来源解析顺序（M5 方案 §7.1 的 `<spec>` 表 1–10 行，逐行实现）。
//!
//! 判据是方案 §7.1 那张表（**不是**工单摘要里的顺序：摘要写「本地路径 > `--source` > `--vendor`」，
//! 表里是 `file:` → `--vendor` → `--source` → ref 形态 —— 按表实现）：
//!
//! | 行 | 形态 | 判据 | 结果 kind |
//! | --- | --- | --- | --- |
//! | 1 | 本地路径 | 按当前目录解析后存在（文件 = 单个 `.wasm`，目录 = 插件目录） | `local` |
//! | 2 | `file:<path>` | 前缀（判据就是前缀，路径存在与否留给后面的校验） | `local` |
//! | 3 | `--vendor` | 开关；路径 = `<home>/vendor/<name>-<ver>.wasm` | `vendor` |
//! | 4 | `--source <ref\|path>` | 开关；ref 形态 → `registry`，其余当本地路径 | 按 ref / path |
//! | 5 | OCI ref 形态 | 含 `/` 且含 `:`，或 `@sha256:` 形态 | `registry` |
//! | 6 | `<name>@<ver>` + 索引命中 | 在已配置索引源的缓存里找到该名字该版本 | `registry`（条目的 `source`） |
//! | 7 | `<name>@<ver>` + `--registry` / `host.yaml` 的默认 registry | `ref_template` 拼 ref | `registry` |
//! | 8 | `<name>`（无版本）+ 索引 | 取最新稳定版本（无预发布） | `registry`（条目的 `source`） |
//! | 9 | `<name>`（无版本）但没索引 | — | `plugin.version_required`（退出 2） |
//! | 10 | `<name>@<ver>` 但没索引也没 `--registry` / `--source` | — | `plugin.source_unresolved`（退出 2，三条来源入口各一行） |
//!
//! **`--offline`**：解析结果带 `offline` 标记位；解析落到需要网络的那几行（4 / 5 / 6 / 7 / 8 的
//! registry 结果）时**不尝试网络路径**，直接 `plugin.source_unreachable`（退出 5，提示已开启
//! `--offline`，§5.7）。真取包是 T7（registry，`wkg oci pull`）/ T9（vendored，`<home>/vendor` +
//! `vendor.lock`）。`vendor` 一行只定位 `\<home>/vendor/<name>-<ver>.wasm\` 这个路径（有没有文件、
//! `vendor.lock` 对不对、整文件与载荷两侧摘要都归 `lifecycle::add` 的 vendored 分支）。
//!
//! 本模块**不做**：索引抓取（T8）、包内容校验 / 安装事务（T4）、`vendor.lock` 与摘要校验（T9，在
//! `lifecycle::add` + `cordis_plugin_store::vendor`）。
//! 索引解析只有一份实现，在 `cordis_plugin_store::index`（这里只消费 [`IndexLookup`]）。

use std::path::{Path, PathBuf};

use cordis_loader::value::ConfigValue;
use cordis_loader::yaml::parse_entry_yaml;
use cordis_plugin_store::lock::{valid_plugin_name, Source, SourceKind};
use cordis_plugin_store::Home;
use cordis_wasm::WasmLimits;
use semver::Version;

use crate::cli::ROOT_USAGE;
use crate::error::{self, CliError};
use crate::index::IndexLookup;

/// `host.yaml` 没写 `ref_template` 时的缺省模板（§6.5）。
pub const DEFAULT_REF_TEMPLATE: &str = "{registry}/{name}:{version}";

/// `host.yaml` 的 `wasm.auto_tick_ms` 缺省值（§6.5；D-M5-17 的 `auto_tick = Some(5ms)`）。
pub const DEFAULT_AUTO_TICK_MS: u64 = 5;

/// `<spec>` 的用法一行（`plugin.usage` 的消息里带它）。
pub const SPEC_USAGE: &str =
    "rscordis plugin add <spec> [--source <ref|path>] [--registry <host>] [--vendor]";

/// `host.yaml` 的 `wasm` 段（§6.5）：宿主接线的 `WasmConfig` 从它来（缺失用默认）。
///
/// `limits` 的七个字段与 M4 的 `WasmLimits` 同名同义（`fuel` / `time_ms` / `tick_ms` /
/// `memory_bytes` / `max_handles` / `max_stack_bytes` / `max_instances`）；没写的字段用默认值，
/// 写了不认识的键 / 类型不对都是 `plugin.usage`（退出 2，与 `registry` 段同一档）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasmSettings {
    /// M4 的限额（缺省 [`WasmLimits::default`]）。
    pub limits: WasmLimits,
    /// epoch 自动推进间隔（ms；缺省 [`DEFAULT_AUTO_TICK_MS`] = 5）。
    pub auto_tick_ms: u64,
}

impl Default for WasmSettings {
    fn default() -> Self {
        Self {
            limits: WasmLimits::default(),
            auto_tick_ms: DEFAULT_AUTO_TICK_MS,
        }
    }
}

/// `host.yaml` 的两段（§6.5）：`registry`（来源解析用）与 `wasm`（宿主接线用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSettings {
    /// `registry.default`：缺省 registry（`--registry` 覆盖它）。
    pub registry_default: Option<String>,
    /// `registry.ref_template`：拼 ref 的模板（`{registry}` / `{name}` / `{version}`）。
    pub ref_template: String,
    /// `wasm` 段：限额与 `auto_tick_ms`（§6.5；宿主接线 T3 消费）。
    pub wasm: WasmSettings,
}

impl Default for HostSettings {
    fn default() -> Self {
        Self {
            registry_default: None,
            ref_template: DEFAULT_REF_TEMPLATE.to_owned(),
            wasm: WasmSettings::default(),
        }
    }
}

impl HostSettings {
    /// 读 `<home>/host.yaml`（缺失 / 空文件 = 默认设置）。
    ///
    /// 解析不了 / 字段类型不对 → `plugin.usage`（退出 2），消息带文件 + 字段（或 yaml 的行列位置）：
    /// 与 §8.6 D16（`host.yaml` 能解析 → 错误级 finding `plugin.usage`）同一档；T4 的 `add` 与 T6 的
    /// `doctor` 都按这一档，不出现「同一条错误两处退出码不同」。
    pub fn load(home: &Home) -> Result<Self, CliError> {
        let path = home.host_yaml();
        let label = path.display().to_string();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => {
                return Err(host_yaml_error(
                    &label,
                    format!("cannot read host.yaml: {error}"),
                ));
            }
        };
        let document = match parse_entry_yaml(&label, &text) {
            Ok(Some(document)) => document,
            Ok(None) => return Ok(Self::default()),
            Err(error) => {
                return Err(host_yaml_error(
                    &label,
                    format!(
                        "invalid yaml: {} (at {})",
                        error.message(),
                        error.location()
                    ),
                ));
            }
        };
        let mut settings = Self::default();
        if let Some(registry) = document.value().get("registry") {
            if !matches!(registry, ConfigValue::Object(_)) {
                return Err(host_yaml_error(
                    &label,
                    format!("registry: expected a mapping, got {}", value_kind(registry)),
                ));
            }
            parse_registry(&mut settings, registry, &label)?;
        }
        if let Some(wasm) = document.value().get("wasm") {
            parse_wasm(&mut settings, wasm, &label)?;
        }
        Ok(settings)
    }

    /// 用 `ref_template` 拼 ref（`{registry}` / `{name}` / `{version}` 三个占位符）。
    pub fn build_ref(&self, registry: &str, name: &str, version: &str) -> String {
        self.ref_template
            .replace("{registry}", registry)
            .replace("{name}", name)
            .replace("{version}", version)
    }
}

/// `host.yaml` 的 `registry` 段（§6.5）：`default` 与 `ref_template`。
fn parse_registry(
    settings: &mut HostSettings,
    registry: &ConfigValue,
    label: &str,
) -> Result<(), CliError> {
    if let Some(default) = registry.get("default") {
        match default {
            ConfigValue::Str(text) => settings.registry_default = Some(text.to_string()),
            other => {
                return Err(host_yaml_error(
                    label,
                    format!(
                        "registry.default: expected a string, got {}",
                        value_kind(other)
                    ),
                ));
            }
        }
    }
    if let Some(template) = registry.get("ref_template") {
        match template {
            ConfigValue::Str(text) if !text.trim().is_empty() => {
                settings.ref_template = text.to_string();
            }
            ConfigValue::Str(_) => {
                return Err(host_yaml_error(
                    label,
                    "registry.ref_template: must not be empty",
                ));
            }
            other => {
                return Err(host_yaml_error(
                    label,
                    format!(
                        "registry.ref_template: expected a string, got {}",
                        value_kind(other)
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// `host.yaml` 的 `wasm` 段（§6.5）：`limits`（七个字段，与 `WasmLimits` 同名）与 `auto_tick_ms`。
///
/// 未知子键 / 未知 limits 键 / 类型不对 → `plugin.usage`（退出 2）：拼错的字段名不该静默落回默认值。
/// 值域（如 `max_stack_bytes == 0`）不在这里判：那是 `WasmConfig::validate` 的事，宿主启动时报
/// 同一档（`plugin.usage`）。
fn parse_wasm(
    settings: &mut HostSettings,
    wasm: &ConfigValue,
    label: &str,
) -> Result<(), CliError> {
    if !matches!(wasm, ConfigValue::Object(_)) {
        return Err(host_yaml_error(
            label,
            format!("wasm: expected a mapping, got {}", value_kind(wasm)),
        ));
    }
    for (key, value) in wasm_object(wasm) {
        match key {
            "limits" => parse_wasm_limits(&mut settings.wasm.limits, value, label)?,
            "auto_tick_ms" => match value {
                ConfigValue::Int(number) if *number > 0 => {
                    settings.wasm.auto_tick_ms = *number as u64;
                }
                ConfigValue::Int(_) => {
                    return Err(host_yaml_error(
                        label,
                        "wasm.auto_tick_ms: must be greater than 0",
                    ));
                }
                other => {
                    return Err(host_yaml_error(
                        label,
                        format!(
                            "wasm.auto_tick_ms: expected an integer, got {}",
                            value_kind(other)
                        ),
                    ));
                }
            },
            other => {
                return Err(host_yaml_error(
                    label,
                    format!("wasm: unknown key `{other}` (wasm accepts: limits, auto_tick_ms)"),
                ));
            }
        }
    }
    Ok(())
}

/// `wasm.limits`（§6.5）：七个字段与 `WasmLimits` 同名；没写的用默认值。
fn parse_wasm_limits(
    limits: &mut WasmLimits,
    value: &ConfigValue,
    label: &str,
) -> Result<(), CliError> {
    if !matches!(value, ConfigValue::Object(_)) {
        return Err(host_yaml_error(
            label,
            format!("wasm.limits: expected a mapping, got {}", value_kind(value)),
        ));
    }
    for (key, value) in wasm_object(value) {
        let ConfigValue::Int(number) = value else {
            return Err(host_yaml_error(
                label,
                format!(
                    "wasm.limits.{key}: expected an integer, got {}",
                    value_kind(value)
                ),
            ));
        };
        if *number < 0 {
            return Err(host_yaml_error(
                label,
                format!("wasm.limits.{key}: must not be negative"),
            ));
        }
        let number = *number as u64;
        let convert = |target: &str, error: std::num::TryFromIntError| {
            host_yaml_error(
                label,
                format!("wasm.limits.{target}: out of range ({error})"),
            )
        };
        match key {
            "fuel" => limits.fuel = number,
            "time_ms" => limits.time_ms = number,
            "tick_ms" => limits.tick_ms = number,
            "memory_bytes" => {
                limits.memory_bytes = usize::try_from(number).map_err(|e| convert(key, e))?
            }
            "max_handles" => {
                limits.max_handles = u32::try_from(number).map_err(|e| convert(key, e))?
            }
            "max_stack_bytes" => {
                limits.max_stack_bytes = usize::try_from(number).map_err(|e| convert(key, e))?
            }
            "max_instances" => {
                limits.max_instances = usize::try_from(number).map_err(|e| convert(key, e))?
            }
            other => {
                return Err(host_yaml_error(
                    label,
                    format!(
                        "wasm.limits: unknown key `{other}` (limits accepts: fuel, time_ms, tick_ms, memory_bytes, max_handles, max_stack_bytes, max_instances)"
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// 对象值里按插入序迭代的 `(键, 值)`（非对象给空：调用方已经判过形状）。
fn wasm_object(value: &ConfigValue) -> Vec<(&str, &ConfigValue)> {
    match value {
        ConfigValue::Object(object) => object.iter().collect(),
        _ => Vec::new(),
    }
}

/// `host.yaml` 不合法：`plugin.usage`（退出 2），消息带文件 + 字段 / 位置 + 正确用法一行
/// （§8.6 D16 的同一档；T4 的 `add` 与 T6 的 `doctor` 沿用）。
fn host_yaml_error(label: &str, detail: impl AsRef<str>) -> CliError {
    error::usage_error(ROOT_USAGE, format!("{label}: {}", detail.as_ref()))
}

/// 值的类型名（错误消息里用）。
fn value_kind(value: &ConfigValue) -> &'static str {
    match value {
        ConfigValue::Null => "null",
        ConfigValue::Bool(_) => "bool",
        ConfigValue::Int(_) => "int",
        ConfigValue::Float(_) => "float",
        ConfigValue::Str(_) => "string",
        ConfigValue::Array(_) => "array",
        ConfigValue::Object(_) => "mapping",
    }
}

/// 来源解析的输入：`<spec>` 位置参数 + 影响顺序的开关（§7.1 / §7.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolveRequest<'a> {
    /// `<spec>` 原文。
    pub spec: &'a str,
    /// `--source <ref|path>`。
    pub source: Option<&'a str>,
    /// `--vendor`。
    pub vendor: bool,
    /// `--registry <host>`。
    pub registry: Option<&'a str>,
    /// `--offline`：不尝试网络路径，结果里带标记位。
    pub offline: bool,
}

/// 解析上下文：home（vendor 路径）、当前目录（本地路径判据）、索引、`host.yaml` 的 registry 设置。
#[derive(Debug)]
pub struct ResolveContext<'a> {
    /// 宿主 home（`<home>/vendor/<name>-<ver>.wasm`）。
    pub home: &'a Home,
    /// 当前目录（本地路径按它解析）。
    pub cwd: &'a Path,
    /// 索引（本地缓存快照或 T8 的抓取实现）。
    pub index: &'a dyn IndexLookup,
    /// `host.yaml` 的 registry 设置。
    pub host: &'a HostSettings,
}

/// 命中的 §7.1 表格行（1–8 行的成功出口；9 / 10 是错误出口，不出现在结果里）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionRule {
    /// 第 1 行：本地路径（按当前目录解析后存在）。
    LocalPath,
    /// 第 2 行：`file:<path>` 前缀。
    FileScheme,
    /// 第 3 行：`--vendor` 开关。
    Vendor,
    /// 第 4 行：`--source <ref|path>` 开关。
    SourceFlag,
    /// 第 5 行：OCI ref 形态。
    OciRef,
    /// 第 6 行：`<name>@<ver>` + 索引命中。
    IndexExact,
    /// 第 7 行：`<name>@<ver>` + `--registry` / `host.yaml` 的默认 registry。
    RegistryDefault,
    /// 第 8 行：`<name>`（无版本）+ 索引取最新稳定。
    IndexLatest,
}

impl ResolutionRule {
    /// 表格行号（1–8），日志与用例按它对账。
    pub fn row(&self) -> u8 {
        match self {
            Self::LocalPath => 1,
            Self::FileScheme => 2,
            Self::Vendor => 3,
            Self::SourceFlag => 4,
            Self::OciRef => 5,
            Self::IndexExact => 6,
            Self::RegistryDefault => 7,
            Self::IndexLatest => 8,
        }
    }
}

/// 来源解析结果：来源 kind + 定位 + `offline` 标记位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSource {
    /// 来源 kind（`local` / `vendor` / `registry`）。
    pub kind: SourceKind,
    /// 命中的 §7.1 表格行。
    pub rule: ResolutionRule,
    /// 解析出的插件名（能确定时）。
    pub name: Option<String>,
    /// 解析出的版本（能确定时）。
    pub version: Option<String>,
    /// 本地 / vendored 路径（`local` / `vendor` 时）。
    pub path: Option<PathBuf>,
    /// 注册来源 ref（`registry` 时）。
    pub reference: Option<String>,
    /// `--offline` 标记位（`true` = 这次解析没有碰网络路径）。
    pub offline: bool,
    /// 索引条目的 `digest`（**只做预检**，§6.4：`add` 拉回包后与包内清单比；不一致 → 拒；
    /// 权威是包内清单）。非索引来源 / 索引条目没写 `digest` 时为 `None`。
    pub index_digest: Option<String>,
}

impl ResolvedSource {
    /// 转成锁里记的 `Source`（§6.1：`registry` 记 ref、`local` 记 path、`vendor` 记文件名）。
    pub fn to_store_source(&self) -> Option<Source> {
        match self.kind {
            SourceKind::Registry => self.reference.as_deref().map(Source::registry),
            SourceKind::Local => self
                .path
                .as_ref()
                .map(|path| Source::local(path.display().to_string())),
            SourceKind::Vendor => self
                .path
                .as_ref()
                .and_then(|path| path.file_name())
                .map(|name| Source::vendor(name.to_string_lossy().into_owned())),
        }
    }
}

/// §7.1 第 4 行 `--source <ref|path>` 的两种形态（ref 还是路径）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum SourceFlagKind {
    /// `--source file:<path>` 或本地路径（已按 cwd 接好）。
    Path(PathBuf),
    /// `--source <oci ref>`。
    Reference(String),
}

/// §7.1 的 1–5 行（**不依赖索引**的来源形态）命中的那一行；五行都不命中 = `None`（剩下的 6–10 行是
/// `<name>[@<version>]` 的解析，**只有它才可能读索引**）。判据只有一份：`[route]`。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Route {
    /// 第 1 行：本地路径（按当前目录解析后存在；文件 = 单个 .wasm，目录 = 插件目录）。
    LocalPath(PathBuf),
    /// 第 2 行：`file:<path>`（判据就是前缀）。
    FileScheme(PathBuf),
    /// 第 3 行：`--vendor`。
    Vendor,
    /// 第 4 行：`--source <ref|path>`。
    SourceFlag(SourceFlagKind),
    /// 第 5 行：OCI ref 形态（`<spec>` 本身）。
    OciRef,
}

/// §7.1 第 1–5 行的**唯一一份**判据（按表格顺序）：看 `<spec>` / `--vendor` / `--source` 命中哪一行；
/// 五行都不命中返回 `None`。
///
/// 两个消费方共用它：`[resolve_source]` 按它落到 1–5 行的解析结果，`[index_needed]` 用它判「这次解析
/// 要不要读 `index-sources.yaml` 与缓存」—— 不各写一遍（两份判据一漂移，本地来源就会被坏索引挡住）。
fn route(spec: &str, source: Option<&str>, vendor: bool, cwd: &Path) -> Option<Route> {
    // 第 1 行：本地路径（按当前目录解析后存在）。
    let local = resolve_local_path(spec, cwd);
    if local.exists() {
        return Some(Route::LocalPath(local));
    }
    // 第 2 行：file:<path>（判据就是前缀）。
    if let Some(rest) = spec.strip_prefix("file:") {
        return Some(Route::FileScheme(resolve_local_path(rest, cwd)));
    }
    // 第 3 行：--vendor（只定位 <home>/vendor/<name>-<ver>.wasm；有没有文件、vendor.lock 对不对
    // 归 lifecycle::add 的 vendored 分支）。
    if vendor {
        return Some(Route::Vendor);
    }
    // 第 4 行：--source <ref|path>（ref 形态 → registry，其余当本地路径）。
    if let Some(source) = source {
        if let Some(rest) = source.strip_prefix("file:") {
            return Some(Route::SourceFlag(SourceFlagKind::Path(resolve_local_path(
                rest, cwd,
            ))));
        }
        if looks_like_oci_ref(source) {
            return Some(Route::SourceFlag(SourceFlagKind::Reference(
                source.to_owned(),
            )));
        }
        return Some(Route::SourceFlag(SourceFlagKind::Path(resolve_local_path(
            source, cwd,
        ))));
    }
    // 第 5 行：OCI ref 形态。
    if looks_like_oci_ref(spec) {
        return Some(Route::OciRef);
    }
    None
}

/// 这次 `<spec>` 解析要不要读索引（§7.1 的 6 / 8 两行）：1–5 行都不命中，且 `<spec>` 是合法的
/// `<name>[@<version>]`。
///
/// 判据与 `[resolve_source]` 的前五行是同一份（`[route]`）；「合法 `<name>[@<version>]`」与
/// `[resolve_source]` 里用的 `[parse_spec]` 是同一条规则。lifecycle 的 `resolve_plugin_source` 用它决定
/// 要不要读 `index-sources.yaml` 与缓存：本地路径 / `file:` / `--vendor` / `--source` / OCI ref 形态
/// **不读**索引（坏索引不挡本地来源）；连 `<spec>` 都不合法的也不读（让 `resolve_source` 报
/// `plugin.usage`，不为坏参数去抓索引）。
pub(crate) fn index_needed(spec: &str, source: Option<&str>, vendor: bool, cwd: &Path) -> bool {
    route(spec, source, vendor, cwd).is_none() && parse_spec(spec).is_ok()
}

/// 按 §7.1 的表格顺序解析 `<spec>` 的来源（逐行见模块文档）。
pub fn resolve_source(
    request: &ResolveRequest<'_>,
    context: &ResolveContext<'_>,
) -> Result<ResolvedSource, CliError> {
    let offline = request.offline;

    // 第 1–5 行：不依赖索引的来源形态（判据只有一份：`[route]`，`[index_needed]` 也用它）。
    match route(request.spec, request.source, request.vendor, context.cwd) {
        Some(Route::LocalPath(path)) => {
            return Ok(local_source(path, ResolutionRule::LocalPath, offline))
        }
        Some(Route::FileScheme(path)) => {
            return Ok(local_source(path, ResolutionRule::FileScheme, offline))
        }
        // 第 3 行：--vendor。
        Some(Route::Vendor) => {
            let parsed = parse_spec(request.spec)?;
            let version = parsed
                .version
                .ok_or_else(|| error::version_required(&parsed.name))?;
            let file = vendor_file_name(&parsed.name, &version);
            let path = context.home.vendor_dir().join(file);
            return Ok(ResolvedSource {
                kind: SourceKind::Vendor,
                rule: ResolutionRule::Vendor,
                name: Some(parsed.name),
                version: Some(version),
                path: Some(path),
                reference: None,
                offline,
                index_digest: None,
            });
        }
        // 第 4 行：--source <ref|path>。
        Some(Route::SourceFlag(SourceFlagKind::Path(path))) => {
            return Ok(local_source(path, ResolutionRule::SourceFlag, offline))
        }
        Some(Route::SourceFlag(SourceFlagKind::Reference(reference))) => {
            let (name, version) = name_version_from_ref(&reference);
            return registry_source(
                reference,
                ResolutionRule::SourceFlag,
                name,
                version,
                offline,
                None,
            );
        }
        // 第 5 行：OCI ref 形态。
        Some(Route::OciRef) => {
            let (name, version) = name_version_from_ref(request.spec);
            return registry_source(
                request.spec.to_owned(),
                ResolutionRule::OciRef,
                name,
                version,
                offline,
                None,
            );
        }
        None => {}
    }

    // 6–10 行：<name>[@<version>]。
    let parsed = parse_spec(request.spec)?;
    match parsed.version {
        Some(version) => {
            // 第 6 行：索引命中（用条目的 source；条目的 digest 带出去做预检，不参与信任）。
            if let Some(hit) = context
                .index
                .lookup(&parsed.name)
                .and_then(|plugin| plugin.version(&version))
            {
                return from_index_source(
                    &hit.source,
                    hit.digest.as_deref(),
                    &parsed.name,
                    &version,
                    ResolutionRule::IndexExact,
                    offline,
                );
            }
            // 第 7 行：--registry / host.yaml 的默认 registry 的 ref_template。
            if let Some(registry) = request
                .registry
                .or(context.host.registry_default.as_deref())
            {
                let reference = context.host.build_ref(registry, &parsed.name, &version);
                return registry_source(
                    reference,
                    ResolutionRule::RegistryDefault,
                    Some(parsed.name),
                    Some(version),
                    offline,
                    None,
                );
            }
            // 第 10 行：有名字和版本，但没索引也没 --registry / --source。
            Err(error::source_unresolved(&parsed.name, &version))
        }
        None => {
            // 第 8 行：<name>（无版本）+ 索引 → 最新稳定版本（无预发布）。
            if let Some(latest) = context
                .index
                .lookup(&parsed.name)
                .and_then(|plugin| plugin.latest_stable())
            {
                return from_index_source(
                    &latest.source,
                    latest.digest.as_deref(),
                    &parsed.name,
                    &latest.version,
                    ResolutionRule::IndexLatest,
                    offline,
                );
            }
            // 第 9 行：<name>（无版本）但没索引。
            Err(error::version_required(&parsed.name))
        }
    }
}

/// OCI ref 形态的判据（§7.1 第 5 行）：含 `/` 且含 `:`，或 `@sha256:` 形态。
pub fn looks_like_oci_ref(spec: &str) -> bool {
    (spec.contains('/') && spec.contains(':')) || spec.contains("@sha256:")
}

/// `<spec>` 拆成名字与版本（`<name>` / `<name>@<version>`）；不合法 → `plugin.usage`（退出 2）。
struct ParsedSpec {
    name: String,
    version: Option<String>,
}

fn parse_spec(spec: &str) -> Result<ParsedSpec, CliError> {
    match spec.rsplit_once('@') {
        Some((name, version)) => {
            if name.is_empty()
                || version.is_empty()
                || !valid_plugin_name(name)
                || Version::parse(version).is_err()
            {
                return Err(invalid_spec(spec));
            }
            Ok(ParsedSpec {
                name: name.to_owned(),
                version: Some(version.to_owned()),
            })
        }
        None => {
            if !valid_plugin_name(spec) {
                return Err(invalid_spec(spec));
            }
            Ok(ParsedSpec {
                name: spec.to_owned(),
                version: None,
            })
        }
    }
}

/// `<spec>` 不合法：`plugin.usage`（退出 2，带正确用法一行）。
fn invalid_spec(spec: &str) -> CliError {
    error::usage_error(
        SPEC_USAGE,
        format!(
            "invalid spec `{spec}`: expected <name>[@<version>], a local path, file:<path> or an OCI ref"
        ),
    )
}

/// `--vendor` 的取件文件名：`<name>-<ver>.wasm`（§7.1 第 3 行的路径在**这里**命名，只此一处）。
///
/// 两个消费方共用：第 3 行的解析（[`resolve_source`] 拿它接 `<home>/vendor/`）与 `add --vendor` 校验
/// `vendor.lock` 的 `file` 字段（`lifecycle::add::verify_vendored` 拿它比「锁里写的是不是同一个文件」——
/// 两处各写一遍 `format!` 的话，改命名规则会漏一处）。
///
/// **不做**存在性检查：有没有这个文件、`vendor.lock` 对不对、摘要符不符都归 `lifecycle::add` 的
/// vendored 分支（`resolve` 只定位）。
pub(crate) fn vendor_file_name(name: &str, version: &str) -> String {
    format!("{name}-{version}.wasm")
}

/// 本地路径：绝对路径原样，相对路径接在当前目录上（§7.1 的判据、起抓与读文件的路径解析**共用这一份**）。
pub(crate) fn resolve_local_path(raw: &str, cwd: &Path) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

/// `local` 来源的结果。
fn local_source(path: PathBuf, rule: ResolutionRule, offline: bool) -> ResolvedSource {
    ResolvedSource {
        kind: SourceKind::Local,
        rule,
        name: None,
        version: None,
        path: Some(path),
        reference: None,
        offline,
        index_digest: None,
    }
}

/// `registry` 来源的结果：`--offline` 下不尝试网络路径，直接 `plugin.source_unreachable`（§5.7）。
fn registry_source(
    reference: String,
    rule: ResolutionRule,
    name: Option<String>,
    version: Option<String>,
    offline: bool,
    index_digest: Option<String>,
) -> Result<ResolvedSource, CliError> {
    if offline {
        return Err(error::source_blocked_by_offline(&reference));
    }
    Ok(ResolvedSource {
        kind: SourceKind::Registry,
        rule,
        name,
        version,
        path: None,
        reference: Some(reference),
        offline: false,
        index_digest,
    })
}

/// 索引条目的 `source` → 解析结果：`file:` 路径按本地，其余按注册来源 ref。
fn from_index_source(
    source: &str,
    digest: Option<&str>,
    name: &str,
    version: &str,
    rule: ResolutionRule,
    offline: bool,
) -> Result<ResolvedSource, CliError> {
    let index_digest = digest.map(str::to_owned);
    if let Some(rest) = source.strip_prefix("file:") {
        return Ok(ResolvedSource {
            kind: SourceKind::Local,
            rule,
            name: Some(name.to_owned()),
            version: Some(version.to_owned()),
            path: Some(PathBuf::from(rest)),
            reference: None,
            offline,
            index_digest,
        });
    }
    registry_source(
        source.to_owned(),
        rule,
        Some(name.to_owned()),
        Some(version.to_owned()),
        offline,
        index_digest,
    )
}

/// 从 OCI ref 里抽名字与版本（`ghcr.io/x/helloworld:0.1.0` → `(Some(helloworld), Some(0.1.0))`；
/// `@sha256:` 形态没有版本）。
fn name_version_from_ref(reference: &str) -> (Option<String>, Option<String>) {
    let tail = reference.rsplit('/').next().unwrap_or(reference);
    let (name_part, version) = if let Some((name, _digest)) = tail.split_once('@') {
        (name, None)
    } else if let Some((name, tag)) = tail.rsplit_once(':') {
        (name, Some(tag.to_owned()))
    } else {
        (tail, None)
    };
    let name = valid_plugin_name(name_part).then(|| name_part.to_owned());
    let version = version.filter(|candidate| Version::parse(candidate).is_ok());
    (name, version)
}
