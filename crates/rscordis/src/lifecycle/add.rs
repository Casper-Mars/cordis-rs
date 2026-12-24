//! `rscordis plugin add <spec>`（M5 方案 §8.1 的十二步；来源支持**本地目录 / 单文件**（T4）与
//! **registry**（T7）。vendored 来源归 T9）。
//!
//! ## 十二步的落点
//!
//! | 步 | 做什么 | 在这里 |
//! | --- | --- | --- |
//! | 1 | 解析 `<spec>`（§7.1 的 1–10 行，T2 的实现）+ 保留名校验（§5.4 / D-M5-22） | `resolve_for_add` + `check_reserved_name` |
//! | 2 | 取 `<home>/.lock` 排他锁、清掉 `<home>/.tmp/add`、建暂存目录 | `acquire_lock` + `TmpOp::fresh` |
//! | 3–4 | 取包：本地目录读 `manifest.yaml` + `entry` 组件；单文件读 `.wasm` 并抽 `cordis.manifest` 段；registry 走 `wkg oci pull <ref> -o <暂存目录>/<name>.wasm`（T2 的 `Transport` / `WkgTransport`，§7.4）再按单文件读包 | `read_local_package` + `pull_registry` |
//! | 5 | 载荷摘要：剥掉清单段后 sha256 与清单 `digest` 比（目录可缺，缺则算并记） | `compute_digest` |
//! | 6 | 尺寸与字段校验（`Package` + M4 的 `Manifest::parse`） | `read_local_package` |
//! | 7 | **静态校验**：`WasmResolver::load(<暂存目录>)`（编译 + api / 事件表 / 接口 / 能力） | `static_check` |
//! | 8 | 幂等：同 `name@version` 已装且摘要相同 → 退出 0（不落盘、不改锁）；摘要不同 → `plugin.digest_conflict` | `idempotency` |
//! | 9 | **确认**：静态校验之后、落盘之前，stderr 打印 §7.2 那段并读一行 stdin | `confirm` |
//! | 10 | **提交**：暂存目录 rename 到 `plugins/<name>/<version>/`；写 `cordis.lock` 的 `installed`（提交点 1） | `run` 里 |
//! | 11 | **探针**（§5.6）：从**落盘后的目录**起一次最小宿主 | `crate::probe::probe` |
//! | 12 | 成功 → `active` + 写 `plugins.yaml` 行 `disabled: false`；失败 → `last_failure` 入锁、退出 6 | `run` 里 |
//!
//! ## 不变式（施工与验收都按它断）
//!
//! - **1 → 9 之间没有任何 store / lock / entries 的写入**（验收 3）：唯一被写的是 `<home>/.tmp/add/`；
//!   用户拒绝 → 整目录删除、退出 1、打印 `cancelled`（`Printer::cancelled`）；
//! - **非 TTY 且没有 `--yes`** → 不落盘、`plugin.usage`（退出 2）、提示「非交互环境请加 --yes」；
//! - **store 里存原始组件**（单文件来源保留 `cordis.manifest` 段）+ 抽出来的 `manifest.yaml`；
//! - **探针用的是落盘后的目录**（不是暂存目录）：与宿主将来要读的是同一份字节；
//! - `--no-probe` 跳过探针（仍做静态校验），输出标 `probe: skipped`，探针位写 `skipped`（§5.6）；
//! - **registry 来源**（T7，§8.1 步 3 / 4 / 5）：解析到 ref 后调 `wkg oci pull`，工具失败按 §7.3 转译；
//!   `--offline` 下解析层直接给 `plugin.source_unreachable`（不调 `wkg`）；锁里记 `source.kind: registry`
//!   + `source.ref`（原样，§6.1）；凭据由 `wkg` 自己读，本仓库不读、不存、不打印；
//! - 本卡**不做** vendored 来源（T9）：解析落到 `vendor` 时给 `plugin.usage` 的提示（不静默成功）。

use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use cordis_loader::fs::FileStore;
use cordis_plugin_store::package::{Package, MAX_COMPONENT_BYTES, MAX_MANIFEST_BYTES};
use cordis_plugin_store::{
    sha256_digest, Entries, Home, InstalledVersion, LastFailure, Lock, LockedPlugin, Source,
    SourceKind,
};
use cordis_runtime::StdFileStore;
use cordis_wasm::{Manifest, MANIFEST_FILE};
use serde_json::{json, Value};

use crate::cli::{AddArgs, GlobalFlags};
use crate::commands::CommandId;
use crate::error::{self, CliError};
use crate::host::build_wasm_stack;
use crate::index::LocalIndex;
use crate::lifecycle::{
    acquire_lock, check_reserved_name, entry_config, now_rfc3339, package_invalid, read_state,
    source_json, source_label, Printer, TmpOp,
};
use crate::probe::{probe, ProbeOutcome, SilentSink, PROBE_TIMEOUT};
use crate::resolve::{
    resolve_source, HostSettings, ResolveContext, ResolveRequest, ResolvedSource,
};
use crate::tools::{
    translate_pull_error, translate_tool_error, ToolLocator, ToolOperation, Transport, WkgTransport,
};

/// `add` 的正确用法一行（`plugin.usage` 的消息里带它）。
pub const ADD_USAGE: &str =
    "rscordis plugin add <spec> [--source <ref|path>] [--registry <host>] [--vendor] [--yes] [--no-probe]";

/// 跑 `plugin add`：成功 / 幂等返回 0，用户取消返回 1；其余按 §7.3 的码（[`CliError`]）。
pub fn run(global: &GlobalFlags, args: &AddArgs) -> Result<u8, CliError> {
    let printer = Printer::new(global, CommandId::PluginAdd);
    let home = Home::discover(global.home.as_deref())?;
    let settings = HostSettings::load(&home)?;

    // 第 1 步：解析 <spec>（§7.1 的 1–10 行）。本地路径走第 1 / 2 / 4 行；registry 走索引 /
    // --registry / --source / host.yaml 默认 registry（T7）；vendor 来源归 T9。
    let resolved = resolve_for_add(global, args, &home, &settings)?;
    let source = resolved.to_store_source().ok_or_else(|| {
        error::internal(format!(
            "cannot build a store source for {} (rule {})",
            resolved.kind.as_str(),
            resolved.rule.row()
        ))
    })?;

    // 第 2 步：取 <home>/.lock 排他锁，清掉 <home>/.tmp/add，建暂存目录。
    let _guard = acquire_lock(&home)?;
    let mut tmp = TmpOp::fresh(&home, "add")?;

    // 第 3–6 步：取包 / 读包 / 摘要 / 尺寸与字段校验（全部只写 .tmp/add）。
    // registry：wkg oci pull 到暂存目录（工具失败按 §7.3 转译）再按单文件读包。
    let package = match resolved.kind {
        SourceKind::Registry => {
            let reference = resolved
                .reference
                .clone()
                .ok_or_else(|| error::internal("registry source resolved without a ref"))?;
            let pulled = pull_registry(&reference, tmp.path())?;
            let package = read_single_file_package(&pulled, tmp.path(), &source_label(&source))?;
            // 拉下来的 `<name>.wasm` 不留在 store 里（store 只放 manifest.yaml + 清单 entry 指的组件）；
            // 当它是同一路径（ref 末段与 entry 同名）时暂存的那份就是它（字节相同），不删。
            let staged_component = tmp.path().join(normalize_entry(&package.manifest.entry));
            if pulled != staged_component {
                fs::remove_file(&pulled).map_err(|error| {
                    error::internal(format!("cannot remove {}: {error}", pulled.display()))
                })?;
            }
            package
        }
        _ => {
            let source_path = resolved
                .path
                .clone()
                .ok_or_else(|| error::internal("local source resolved without a path"))?;
            read_local_package(&source_path, tmp.path(), &source_label(&source))?
        }
    };
    // 第 1 步的后半：保留名校验（名字来自清单，读完清单才能判）。
    check_reserved_name(&package.manifest.name)?;

    // 第 7 步：静态校验（暂存目录）。
    static_check(&home, &settings, tmp.path())?;

    // 第 8 步：幂等（读锁与条目；坏文件在这里就退 7，不等到提交）。
    let (mut lock, mut entries) = read_state(&home)?;
    if let Some(existing) = idempotency(&lock, &package)? {
        let data = existing_data(&existing, &package, &entries);
        printer.success(
            data,
            &[format!(
                "already installed: {}@{} (digest {})",
                package.manifest.name, package.version, package.digest
            )],
        );
        return Ok(0);
    }

    // 第 9 步：确认（静态校验通过之后、落盘之前）。
    let config = entry_config(&entries, &package.manifest.name);
    if !args.yes && !confirm(&package)? {
        tmp.cleanup();
        printer.cancelled(
            json!({
                "name": package.manifest.name,
                "version": package.version,
                "cancelled": true,
            }),
            &["cancelled".to_owned()],
        );
        return Ok(1);
    }

    // 第 10 步：提交——暂存目录 rename 到 plugins/<name>/<version>/；写锁的 installed（提交点 1）。
    let name = package.manifest.name.clone();
    let version = package.version.clone();
    let target = home.version_dir(&name, &version);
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
        version: version.clone(),
        source: source.clone(),
        digest: package.digest.clone(),
        manifest_sha256: package.manifest_sha256.clone(),
        api: package.manifest.api_range.clone(),
        capabilities: package.capability_words(),
        installed_at: now_rfc3339(),
    };
    push_installed(&mut lock, &name, installed);
    lock.write(&home.lock_file())?;

    // 第 11 步：探针（用落盘后的目录；--no-probe 跳过）。
    if args.no_probe {
        activate(&home, &mut lock, &mut entries, &package)?;
        printer.success(
            success_data(&package, &source, "enabled", "skipped"),
            &success_lines(&package, &source, "skipped"),
        );
        return Ok(0);
    }
    let outcome = probe(&home, &target, config.as_ref())?;
    match outcome {
        ProbeOutcome::Ok => {
            activate(&home, &mut lock, &mut entries, &package)?;
            printer.success(
                success_data(&package, &source, "enabled", "ok"),
                &success_lines(&package, &source, "ok"),
            );
            Ok(0)
        }
        ProbeOutcome::Failed { code, message } => {
            fail_probe(&home, &mut lock, &package, &code, &message)?;
            let error = error::activation_failed(
                &version,
                &code,
                &message,
                "installed but not enabled (the version is in cordis.lock, `active` was not set, no plugins.yaml entry was written)",
            )
            .with_data(failure_data(&package, &source, &code, &message));
            Err(error)
        }
        ProbeOutcome::Timeout => {
            let message = format!(
                "the probe entry did not settle within {}",
                error::format_duration(PROBE_TIMEOUT)
            );
            fail_probe(&home, &mut lock, &package, error::PROBE_TIMEOUT, &message)?;
            let error = error::probe_timeout(
                &version,
                PROBE_TIMEOUT,
                "installed but not enabled (the version is in cordis.lock, `active` was not set, no plugins.yaml entry was written)",
            )
            .with_data(failure_data(&package, &source, error::PROBE_TIMEOUT, &message));
            Err(error)
        }
    }
}

/// 第 1 步（§7.1 的解析顺序）：本地路径 / `file:` / `--source <path>` / registry（索引、`--registry`、
/// `host.yaml` 默认 registry）走 T2 的 [`resolve_source`]；vendor 来源归 T9，本卡仍给 `plugin.usage`
/// （退出 2，不静默成功）。
///
/// `--offline` 下需要网络的 registry 行已在 [`resolve_source`] 里给 `plugin.source_unreachable`（退出 5），
/// 不会走到这里的拉包。
fn resolve_for_add(
    global: &GlobalFlags,
    args: &AddArgs,
    home: &Home,
    settings: &HostSettings,
) -> Result<ResolvedSource, CliError> {
    let cwd = std::env::current_dir().map_err(|error| {
        error::internal(format!("cannot determine the current directory: {error}"))
    })?;
    // 索引读取（T8 的入口）本卡只用于解析顺序的 6 / 8 两行；坏缓存 / 缺缓存不挡住安装
    // （`plugin.index_invalid` / `index_unreachable` 与抓取归 T8）。
    let index = LocalIndex::load(home).unwrap_or_else(|_| LocalIndex::empty());
    let request = ResolveRequest {
        spec: &args.spec,
        source: args.source.as_deref(),
        vendor: args.vendor,
        registry: args.registry.as_deref(),
        offline: global.offline,
    };
    let context = ResolveContext {
        home,
        cwd: &cwd,
        index: &index,
        host: settings,
    };
    let resolved = resolve_source(&request, &context)?;
    match resolved.kind {
        SourceKind::Local | SourceKind::Registry => Ok(resolved),
        SourceKind::Vendor => Err(error::usage_error(
            ADD_USAGE,
            format!(
                "source kind `{}` is not available in this build yet (vendored sources land in T9; use a local path or a registry source with `--registry` / `--source <ref>`)",
                resolved.kind.as_str()
            ),
        )),
    }
}

/// 读进来的本地包（暂存目录里已经是 `manifest.yaml` + 组件两件）。
struct LocalPackage {
    manifest: Manifest,
    manifest_sha256: String,
    version: String,
    digest: String,
    /// 确认提示里的 `source:` 一行（`<path> (local)`）。
    source_text: String,
}

impl LocalPackage {
    /// 清单 `capabilities` 的词（`log` / `timer` / `effect` / `event`；写锁 / 输出用）。
    fn capability_words(&self) -> Vec<String> {
        self.manifest
            .capabilities
            .iter()
            .map(|capability| capability.as_str().to_owned())
            .collect()
    }
}

/// 第 3–6 步：从本地目录 / 单文件读包，写进暂存目录（`manifest.yaml` + 组件）。
///
/// - **目录**：读 `manifest.yaml` + 清单 `entry:` 指的组件（`Package::open`：不要求带段）；清单可缺
///   `digest`，缺则算并记；
/// - **单文件**：读 `.wasm` 字节，`Package::read` 找**恰好一个** `cordis.manifest` 段（没有 / 多个 →
///   `plugin.package_invalid`）；清单**必须**声明 `digest`（打包形态的收包校验，§5.3）。
fn read_local_package(
    path: &Path,
    staging: &Path,
    source_text: &str,
) -> Result<LocalPackage, CliError> {
    let metadata = fs::metadata(path).map_err(|error| {
        package_invalid(
            &path.display().to_string(),
            format!("cannot read the source: {error}"),
        )
    })?;
    if metadata.is_dir() {
        let manifest_path = path.join(MANIFEST_FILE);
        let manifest_label = manifest_path.display().to_string();
        let manifest_text = fs::read_to_string(&manifest_path).map_err(|error| {
            CliError::new(
                "wasm.manifest",
                format!("{manifest_label}: cannot read manifest.yaml: {error}"),
            )
        })?;
        let manifest = parse_manifest(&manifest_text, &manifest_label)?;
        let entry = normalize_entry(&manifest.entry);
        let component_path = path.join(&entry);
        let component = fs::read(&component_path).map_err(|error| {
            CliError::new(
                "wasm.artifact",
                format!(
                    "{}: cannot read the component: {error}",
                    component_path.display()
                ),
            )
        })?;
        let package = Package::open(component, &component_path.display().to_string())?;
        let digest = compute_digest(&manifest, package.digest(), source_text, false)?;
        return stage_package(
            staging,
            manifest,
            manifest_text,
            entry,
            package.bytes().to_vec(),
            digest,
            source_text.to_owned(),
        );
    }
    read_single_file_package(path, staging, source_text)
}

/// 单文件 / registry 拉回来的组件：读 `.wasm` 字节，找**恰好一个** `cordis.manifest` 段、抽出清单、
/// 校验载荷摘要（§8.1 步 4 / 5），再把 `manifest.yaml` + 原始组件写进暂存目录。
///
/// - 没有 / 多个 `cordis.manifest` 段 → `plugin.package_invalid`（退出 4）；
/// - 清单必须声明 `digest`（打包形态的收包校验，§5.3）；摘要不符 → `plugin.digest_mismatch`（退出 4）。
fn read_single_file_package(
    path: &Path,
    staging: &Path,
    source_text: &str,
) -> Result<LocalPackage, CliError> {
    let label = path.display().to_string();
    let component = fs::read(path).map_err(|error| {
        CliError::new(
            "wasm.artifact",
            format!("{label}: cannot read the component: {error}"),
        )
    })?;
    let package = Package::read(component, &label)?;
    let extracted = package
        .manifest_text()
        .ok_or_else(|| package_invalid(&label, "missing `cordis.manifest` section"))?;
    let manifest_text = extracted.to_owned();
    let manifest_label = format!("{label}#cordis.manifest");
    let manifest = parse_manifest(&manifest_text, &manifest_label)?;
    let entry = normalize_entry(&manifest.entry);
    let digest = compute_digest(&manifest, package.digest(), source_text, true)?;
    let component = package.bytes().to_vec();
    stage_package(
        staging,
        manifest,
        manifest_text,
        entry,
        component,
        digest,
        source_text.to_owned(),
    )
}

/// 第 3 步（registry 分支）：`wkg oci pull <ref> -o <暂存目录>/<name>.wasm`（§7.4 / §8.1 步 3）。
///
/// - 工具查找走 `CORDIS_WKG`（绝对路径）否则 `PATH`（[`ToolLocator`]）：找不到 → `plugin.tool_missing`（退出 5）；
/// - 拉之前跑一次 `wkg --version`：不在支持的版本线 → `plugin.tool_version`（退出 5）；
/// - `oci pull` 非 0 / 超时 → `plugin.source_unreachable`（退出 5，ref + stderr 前 3 行 + 离线入口提示）；
/// - 拉完 `.wasm` 不是恰好一个 → `plugin.package_invalid`（退出 4）；
/// - **凭据**由 `wkg` 自己读它的配置，这里不读、不存、不打印。
fn pull_registry(reference: &str, staging: &Path) -> Result<PathBuf, CliError> {
    let locator = ToolLocator::from_env();
    let transport = WkgTransport::discover(&locator)
        .map_err(|error| translate_tool_error(ToolOperation::Pull, Some(reference), &error))?;
    transport
        .version()
        .map_err(|error| translate_tool_error(ToolOperation::VersionCheck, None, &error))?;
    transport
        .pull(reference, staging)
        .map_err(|error| translate_pull_error(reference, &error))
}

/// 写暂存目录（`manifest.yaml` + 组件）并回填摘要。
fn stage_package(
    staging: &Path,
    manifest: Manifest,
    manifest_text: String,
    entry: PathBuf,
    component: Vec<u8>,
    digest: String,
    source_text: String,
) -> Result<LocalPackage, CliError> {
    if component.len() > MAX_COMPONENT_BYTES {
        return Err(package_invalid(
            &staging.display().to_string(),
            format!("component is too large: {} bytes", component.len()),
        ));
    }
    if manifest_text.len() > MAX_MANIFEST_BYTES {
        return Err(package_invalid(
            &staging.display().to_string(),
            format!("manifest is too large: {} bytes", manifest_text.len()),
        ));
    }
    let manifest_sha256 = sha256_digest(manifest_text.as_bytes());
    let manifest_path = staging.join(MANIFEST_FILE);
    fs::write(&manifest_path, manifest_text.as_bytes()).map_err(|error| {
        error::internal(format!("cannot write {}: {error}", manifest_path.display()))
    })?;
    let component_path = staging.join(&entry);
    if let Some(parent) = component_path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            error::internal(format!("cannot create {}: {error}", parent.display()))
        })?;
    }
    fs::write(&component_path, &component).map_err(|error| {
        error::internal(format!(
            "cannot write {}: {error}",
            component_path.display()
        ))
    })?;
    let version = manifest.version.to_string();
    Ok(LocalPackage {
        manifest,
        manifest_sha256,
        version,
        digest,
        source_text,
    })
}

/// 清单解析（M4 的同一份实现）：失败原样透出 `wasm.manifest`。
fn parse_manifest(text: &str, label: &str) -> Result<Manifest, CliError> {
    Manifest::parse(text, label).map_err(|error| CliError::new(error.code.as_str(), error.message))
}

/// 第 5 步：载荷摘要校验。清单声明了 `digest` 就必须相等；目录来源可缺（缺则算并记）；
/// 单文件来源（打包形态）**必须**声明 `digest`。
fn compute_digest(
    manifest: &Manifest,
    computed: &str,
    label: &str,
    packaged: bool,
) -> Result<String, CliError> {
    match &manifest.digest {
        Some(expected) => {
            if expected != computed {
                return Err(error::digest_mismatch(expected, computed, label));
            }
            Ok(computed.to_owned())
        }
        None if packaged => Err(package_invalid(
            label,
            "a packaged component must declare `digest` in its manifest (only directory installs may omit it)",
        )),
        None => Ok(computed.to_owned()),
    }
}

/// 第 7 步：静态校验（`WasmResolver::load(<暂存目录>)`）：编译 + api / 事件表 / 接口 / 能力。
///
/// **不改 M4 的任何一步**：复用宿主同一份接线（`WasmConfig` / 契约 / `WasmResolver`），失败原样透出
/// `wasm.*`（退出 4）。
fn static_check(home: &Home, settings: &HostSettings, staging: &Path) -> Result<(), CliError> {
    let stack = build_wasm_stack(home, settings, Rc::new(SilentSink))?;
    let store: Rc<dyn FileStore> = Rc::new(StdFileStore::new());
    let resolver = stack
        .wasm
        .resolver(Rc::clone(&store), Rc::clone(&stack.contract));
    let dir = staging.to_str().ok_or_else(|| {
        error::internal(format!(
            "{}: staging directory is not valid UTF-8",
            staging.display()
        ))
    })?;
    resolver
        .load(dir)
        .map(|_| ())
        .map_err(|error| CliError::new(error.code.as_str(), error.message))
}

/// 第 8 步：幂等。同 `name@version` 已装且摘要相同 → 返回已有的输出数据（退出 0，不写任何文件）；
/// 摘要不同 → `plugin.digest_conflict`（退出 7）。
fn idempotency(lock: &Lock, package: &LocalPackage) -> Result<Option<Existing>, CliError> {
    let name = &package.manifest.name;
    let Some(plugin) = lock.plugin(name) else {
        return Ok(None);
    };
    let Some(installed) = plugin.installed_version(&package.version) else {
        return Ok(None);
    };
    if installed.digest != package.digest {
        return Err(error::digest_conflict(
            name,
            &package.version,
            &installed.digest,
            &package.digest,
        ));
    }
    Ok(Some(Existing {
        source: installed.source.clone(),
        digest: installed.digest.clone(),
        api: installed.api.clone(),
        capabilities: installed.capabilities.clone(),
        active: plugin.active.clone(),
    }))
}

/// 幂等命中时从锁里读回来的已有记录（输出用）。
struct Existing {
    source: Source,
    digest: String,
    api: String,
    capabilities: Vec<String>,
    active: Option<String>,
}

/// 幂等命中时的 `--json` data：与 `add` 的同形字段，`state` 按现状（`enabled` / `inactive`），
/// `probe` 写 `skipped`（这次没跑探针、也没写任何东西）。
fn existing_data(existing: &Existing, package: &LocalPackage, entries: &Entries) -> Value {
    let name = &package.manifest.name;
    let enabled = existing.active.as_deref() == Some(package.version.as_str())
        && entries.disabled(name) == Some(false);
    json!({
        "name": name,
        "version": package.version,
        "state": if enabled { "enabled" } else { "inactive" },
        "source": source_json(&existing.source),
        "digest": existing.digest,
        "api": existing.api,
        "capabilities": existing.capabilities,
        "entry": { "id": name, "enabled": enabled },
        "probe": "skipped",
        "already_installed": true,
    })
}

/// 第 9 步：确认（§7.2）：向 stderr 打印 name / version / source / digest / api / capabilities，读一行 stdin。
///
/// - 只接受 `y` / `yes`（大小写不敏感）；其余 = 拒绝 → `Ok(false)`（调用方删暂存、退出 1、打印 cancelled）；
/// - **非 TTY** → `plugin.usage`（退出 2），提示加 `--yes`（调用方只在没有 `--yes` 时走到这里）。
fn confirm(package: &LocalPackage) -> Result<bool, CliError> {
    if !std::io::stdin().is_terminal() {
        return Err(error::usage_error(
            ADD_USAGE,
            "stdin is not a TTY and `--yes` was not passed: non-interactive environment, add --yes (非交互环境请加 --yes)",
        ));
    }
    let capabilities = package.capability_words().join(", ");
    let prompt = format!(
        "about to install:\n  name:      {}\n  version:   {}\n  source:    {}\n  digest:    {}\n  api:       {}\n  capabilities: {}\nproceed? [y/N]\n",
        package.manifest.name,
        package.version,
        package.source_text,
        package.digest,
        package.manifest.api_range,
        if capabilities.is_empty() {
            "(none)".to_owned()
        } else {
            capabilities
        },
    );
    let mut stderr = std::io::stderr().lock();
    stderr
        .write_all(prompt.as_bytes())
        .and_then(|()| stderr.flush())
        .map_err(|error| {
            error::internal(format!("cannot write the confirmation prompt: {error}"))
        })?;
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|error| {
            error::internal(format!("cannot read the confirmation answer: {error}"))
        })?;
    let answer = line.trim().to_ascii_lowercase();
    Ok(answer == "y" || answer == "yes")
}

/// 第 12 步（成功）：写 `active`（如需要）与 `plugins.yaml` 行 `disabled: false`。
fn activate(
    home: &Home,
    lock: &mut Lock,
    entries: &mut Entries,
    package: &LocalPackage,
) -> Result<(), CliError> {
    let name = &package.manifest.name;
    let plugin = lock
        .plugin_mut(name)
        .ok_or_else(|| error::internal(format!("plugin `{name}` disappeared from cordis.lock")))?;
    let previous_active = plugin.active.clone();
    if previous_active.as_deref() != Some(package.version.as_str()) {
        if let Some(old) = previous_active {
            plugin.previous = Some(old);
        }
        plugin.active = Some(package.version.clone());
    }
    // 这次激活成功：同一版本的旧失败记录不再成立（别的版本的失败保留给 `list` 看）。
    if plugin
        .last_failure
        .as_ref()
        .is_some_and(|failure| failure.version == package.version)
    {
        plugin.last_failure = None;
    }
    lock.write(&home.lock_file())?;

    let was = entries.disabled(name);
    let added = entries.ensure_row(name, name, false);
    if added || was != Some(false) {
        entries.write(&home.plugins_yaml())?;
    }
    Ok(())
}

/// 第 12 步（探针失败 / 超时）：`last_failure` 入锁（`version` / `code` / `message` / `at`），
/// 不写 `active`、不写 entry 行。
fn fail_probe(
    home: &Home,
    lock: &mut Lock,
    package: &LocalPackage,
    code: &str,
    message: &str,
) -> Result<(), CliError> {
    let name = &package.manifest.name;
    let plugin = lock
        .plugin_mut(name)
        .ok_or_else(|| error::internal(format!("plugin `{name}` disappeared from cordis.lock")))?;
    plugin.last_failure = Some(LastFailure {
        version: package.version.clone(),
        code: code.to_owned(),
        message: message.to_owned(),
        at: now_rfc3339(),
    });
    lock.write(&home.lock_file())?;
    Ok(())
}

/// 成功时的 `--json` `data`（§7.2 的 `add` 行：`name / version / state / source / digest / api /
/// capabilities[] / entry{id,enabled} / probe`）。
fn success_data(package: &LocalPackage, source: &Source, state: &str, probe_state: &str) -> Value {
    let name = &package.manifest.name;
    json!({
        "name": name,
        "version": package.version,
        "state": state,
        "source": source_json(source),
        "digest": package.digest,
        "api": package.manifest.api_range,
        "capabilities": package.capability_words(),
        "entry": { "id": name, "enabled": true },
        "probe": probe_state,
    })
}

/// 探针失败时的 `--json` `data`：`state: inactive`、`probe: failed`、`last_failure` 带码与原文。
fn failure_data(package: &LocalPackage, source: &Source, code: &str, message: &str) -> Value {
    let name = &package.manifest.name;
    json!({
        "name": name,
        "version": package.version,
        "state": "inactive",
        "source": source_json(source),
        "digest": package.digest,
        "api": package.manifest.api_range,
        "capabilities": package.capability_words(),
        "entry": { "id": name, "enabled": false },
        "probe": "failed",
        "last_failure": {
            "version": package.version,
            "code": code,
            "message": message,
        },
    })
}

/// 成功时的人读行（stderr；`--no-probe` 时 `probe: skipped`）。
fn success_lines(package: &LocalPackage, source: &Source, probe_state: &str) -> Vec<String> {
    let name = &package.manifest.name;
    let capabilities = package.capability_words().join(", ");
    vec![
        format!("installed {}@{}", name, package.version),
        format!("  source:       {}", source_label(source)),
        format!("  digest:       {}", package.digest),
        format!("  api:          {}", package.manifest.api_range),
        format!(
            "  capabilities: {}",
            if capabilities.is_empty() {
                "(none)".to_owned()
            } else {
                capabilities
            }
        ),
        format!("  probe:        {probe_state}"),
        format!("  entry:        id={name} enabled=true"),
    ]
}

/// 清单 `entry` 的词法归一（去掉 `./` 这类 CurDir 段；`Manifest::parse` 已拒绝绝对路径与 `..`）。
fn normalize_entry(entry: &str) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in Path::new(entry).components() {
        if let Component::Normal(part) = component {
            normalized.push(part);
        }
    }
    normalized
}

/// 往锁里记一个已装版本（没有这个插件的记录就先建一条）。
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
