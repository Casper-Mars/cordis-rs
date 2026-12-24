//! `rscordis plugin add <spec>`（M5 方案 §8.1 的十二步；来源支持**本地目录 / 单文件**（T4）、
//! **registry**（T7）与 **vendored**（T9：`--vendor` 读 `<home>/vendor/<name>-<ver>.wasm` +
//! `vendor.lock`））。
//!
//! ## 十二步的落点
//!
//! | 步 | 做什么 | 在这里 |
//! | --- | --- | --- |
//! | 1 | 解析 `<spec>`（§7.1 的 1–10 行，T2 的实现）+ 保留名校验（§5.4 / D-M5-22） | `resolve_plugin_source` + `check_reserved_name` |
//! | 2 | 取 `<home>/.lock` 排他锁、清掉 `<home>/.tmp/add`、建暂存目录 | `acquire_lock` + `TmpOp::fresh` |
//! | 3–4 | 取包：本地目录读 `manifest.yaml` + `entry` 组件；单文件读 `.wasm` 并抽 `cordis.manifest` 段；registry 走 `wkg oci pull <ref> -o <暂存目录>/<name>.wasm`（T2 的 `Transport` / `WkgTransport`，§7.4）再按单文件读包；vendored 先按 `vendor.lock` 校**整文件** sha256（§6.5）再按单文件读包 | `read_local_package` + `pull_registry` + `verify_vendored` |
//! | 5 | 载荷摘要：剥掉清单段后 sha256 与清单 `digest` 比（目录可缺，缺则算并记） | `compute_digest` |
//! | 6 | 尺寸与字段校验（`Package` + M4 的 `Manifest::parse`） | `read_local_package` |
//! | 7 | **静态校验**：`WasmResolver::load(<暂存目录>)`（编译 + api / 事件表 / 接口 / 能力） | `static_check` |
//! | 8 | 幂等：同 `name@version` 已装且摘要相同 → 退出 0（不落盘、不改锁）；摘要不同 → `plugin.digest_conflict` | `idempotency` |
//! | 9 | **确认**：静态校验之后、落盘之前，stderr 打印 §7.2 那段并读一行 stdin | `confirm` |
//! | 10 | **提交**：暂存目录 rename 到 `plugins/<name>/<version>/`；写 `cordis.lock` 的 `installed`（提交点 1） | `lifecycle::commit_version` |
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
//! - **vendored 来源**（T9，§5.7 / §8.1 步 3 / §6.5）：`--vendor` 按 `vendor.lock` 校**整文件** sha256
//!   （缺文件 / 摘要不符 → `plugin.vendor_mismatch`，退出 8，§7.3 的码表），再按包内清单校**载荷**摘要
//!   （`plugin.digest_mismatch`，退出 4），然后照旧走静态校验 / 确认 / 提交 / 探针 / 启用；锁里记
//!   `source.kind: vendor` + `source.vendor: <name>-<ver>.wasm`（§6.1）；**不出网**（不调 `wkg`、不抓索引），
//!   `--offline` 下同样装得上。`vendor.lock` 的解析与整文件校验只有一份实现（`cordis_plugin_store::vendor`）。

use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use cordis_loader::fs::FileStore;
use cordis_plugin_store::package::{Package, MAX_COMPONENT_BYTES, MAX_MANIFEST_BYTES};
use cordis_plugin_store::vendor::{load_vendor_lock, verify_vendor_package};
use cordis_plugin_store::{sha256_digest, Entries, Home, Lock, Source, SourceKind};
use cordis_runtime::StdFileStore;
use cordis_wasm::{Manifest, MANIFEST_FILE};
use serde_json::{json, Value};

use crate::cli::{AddArgs, GlobalFlags};
use crate::commands::CommandId;
use crate::error::{self, CliError};
use crate::host::build_wasm_stack;
use crate::lifecycle::{
    acquire_lock, activate_version, check_reserved_name, commit_version, entry_config,
    package_invalid, read_state, record_last_failure, resolve_plugin_source, source_json,
    source_label, with_warnings, FailureClear, Printer, TmpOp,
};
use crate::probe::{probe, ProbeOutcome, SilentSink, PROBE_TIMEOUT};
use crate::resolve::{vendor_file_name, HostSettings, ResolvedSource};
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
    // --registry / --source / host.yaml 默认 registry（T7）；`--vendor` 走第 3 行（T9：`<home>/vendor` + `vendor.lock`）。
    // 索引读取（T8）带出容错 warning：人读写 stderr（不影响退出码）、--json 进 data.warnings。
    let (resolved, index_warnings) = resolve_plugin_source(
        global,
        &home,
        &settings,
        &args.spec,
        args.source.as_deref(),
        args.vendor,
        args.registry.as_deref(),
        ADD_USAGE,
        true,
    )?;
    let warnings = index_warnings;
    if !printer.is_json() {
        for warning in &warnings {
            eprintln!("warning: {warning}");
        }
    }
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
            // 拉下来的 `<name>.wasm` 不留在 store 里（store 只放 manifest.yaml + 清单 entry 指的组件）。
            // `pull` 的落名是 `<staging>/<artifact_name(ref)>.wasm`（ref 末段去 tag / digest 后经字符过滤）；
            // 暂存组件的落名是 `<staging>/<normalize_entry(entry)>`（去掉 `./` 这类 CurDir 段后的相对路径）。
            // 两条路径**恰好相等**只会出现在：ref 末段名与清单 `entry` 命中同一份，即
            // `artifact_name(ref)` + `.wasm` == `entry` 归一后的相对路径——例如
            // `registry.internal/team/hello:0.1.0` → `hello` 落成 `hello.wasm`，清单 `entry: hello.wasm`
            // （或 `./hello.wasm`）。这时 `read_single_file_package` 的 `stage_package` 已用同一份组件
            // 字节覆盖写回原路径，不删；其余情况（ref 末段与 entry 不同名、entry 带子目录等）`pull` 那份
            // 是多余文件，必须删掉——`commit_version` 会把整个暂存目录 rename 进 store。
            let staged_component = tmp.path().join(normalize_entry(&package.manifest.entry));
            if pulled != staged_component {
                fs::remove_file(&pulled).map_err(|error| {
                    error::internal(format!(
                        "cannot remove the pulled artifact {} from the staging directory {}: {error}",
                        pulled.display(),
                        tmp.path().display()
                    ))
                })?;
            }
            package
        }
        // vendored（T9）：先按 vendor.lock 校**整文件** sha256（§6.5 / §8.1 步 3），再按单文件读包
        // （载荷摘要那一侧在 read_single_file_package 里校，§8.1 步 5）。不出网。
        SourceKind::Vendor => {
            let vendored = verify_vendored(&home, &resolved)?;
            let package =
                read_single_file_package(&vendored.path, tmp.path(), &source_label(&source))?;
            // vendor.lock 里那条 `hello@0.1.0` 指到的组件，包内清单必须就是 `hello@0.1.0`：
            // 整文件摘要对得上不等于它就是这一个插件，两处一致才落盘。
            if package.manifest.name != vendored.name || package.version != vendored.version {
                return Err(CliError::new(
                    error::VENDOR_MISMATCH,
                    format!(
                        "vendor.lock entry `{}@{}` points at {} ({}) but the component declares `{}@{}`; the vendored file must be the package listed for that name and version",
                        vendored.name,
                        vendored.version,
                        vendored.file,
                        vendored.path.display(),
                        package.manifest.name,
                        package.version
                    ),
                ));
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

    // 索引 `digest` 预检（§6.4 / §5.7：**索引字段不参与安全判定**——`digest` 只做预检，权威是包内清单）：
    // 拉回包之后清单 `digest` 与索引条目的 `digest` 不一致 → 直接拒，码仍是 `plugin.digest_mismatch`（4），
    // 消息写明「索引声明 X，包内清单 Y」。索引条目没写 `digest`（或不是索引来源）就不预检。
    if let Some(index_digest) = resolved.index_digest.as_deref() {
        if index_digest != package.digest {
            return Err(error::index_digest_mismatch(
                index_digest,
                &package.digest,
                &source_label(&source),
            ));
        }
    }

    // 第 7 步：静态校验（暂存目录）。
    static_check(&home, &settings, tmp.path())?;

    // 第 8 步：幂等（读锁与条目；坏文件在这里就退 7，不等到提交）。
    let (mut lock, mut entries) = read_state(&home)?;
    if let Some(existing) = idempotency(&lock, &package)? {
        let data = with_warnings(existing_data(&existing, &package, &entries), &warnings);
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
    if !args.yes && !confirm(&package, ADD_USAGE)? {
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
    // 提交点 1 的正文在 lifecycle::commit_version（add / upgrade 共用同一份）。
    let name = package.manifest.name.clone();
    let version = package.version.clone();
    commit_version(
        &home, &mut lock, &mut tmp, &name, &version, &source, &package,
    )?;

    // 第 11 步：探针（用落盘后的目录；--no-probe 跳过）。
    let target = home.version_dir(&name, &version);
    if args.no_probe {
        activate_version(
            &home,
            &mut lock,
            &mut entries,
            &name,
            &version,
            FailureClear::SameVersion,
        )?;
        printer.success(
            with_warnings(
                success_data(&package, &source, "enabled", "skipped"),
                &warnings,
            ),
            &success_lines(&package, &source, "skipped"),
        );
        return Ok(0);
    }
    let outcome = probe(&home, &target, config.as_ref())?;
    match outcome {
        ProbeOutcome::Ok => {
            activate_version(
                &home,
                &mut lock,
                &mut entries,
                &name,
                &version,
                FailureClear::SameVersion,
            )?;
            printer.success(
                with_warnings(success_data(&package, &source, "enabled", "ok"), &warnings),
                &success_lines(&package, &source, "ok"),
            );
            Ok(0)
        }
        ProbeOutcome::Failed { code, message } => {
            record_last_failure(
                &home,
                &mut lock,
                &package.manifest.name,
                &package.version,
                &code,
                &message,
            )?;
            let error = error::activation_failed(
                &version,
                &code,
                &message,
                "installed but not enabled (the version is in cordis.lock, `active` was not set, no plugins.yaml entry was written)",
            )
            .with_data(with_warnings(
                failure_data(&package, &source, &code, &message),
                &warnings,
            ));
            Err(error)
        }
        ProbeOutcome::Timeout => {
            let message = format!(
                "the probe entry did not settle within {}",
                error::format_duration(PROBE_TIMEOUT)
            );
            record_last_failure(
                &home,
                &mut lock,
                &package.manifest.name,
                &package.version,
                error::PROBE_TIMEOUT,
                &message,
            )?;
            let error = error::probe_timeout(
                &version,
                PROBE_TIMEOUT,
                "installed but not enabled (the version is in cordis.lock, `active` was not set, no plugins.yaml entry was written)",
            )
            .with_data(with_warnings(
                failure_data(&package, &source, error::PROBE_TIMEOUT, &message),
                &warnings,
            ));
            Err(error)
        }
    }
}

/// 读进来的包（本地目录 / 单文件 / registry 拉回的组件；暂存目录里已经是 `manifest.yaml` + 组件两件）；
/// `add` 与 `upgrade` 共用这一份读包结果（upgrade 复用 1–10 步，不另读一份包）。
pub(crate) struct LocalPackage {
    pub(crate) manifest: Manifest,
    pub(crate) manifest_sha256: String,
    pub(crate) version: String,
    pub(crate) digest: String,
    /// 确认提示里的 `source:` 一行：本地来源是 `<path> (local)`，registry 来源是 `<ref> (registry)`
    /// （都取自 `source_label(&source)`）。
    pub(crate) source_text: String,
}

impl LocalPackage {
    /// 清单 `capabilities` 的词（`log` / `timer` / `effect` / `event`；写锁 / 输出用）。
    pub(crate) fn capability_words(&self) -> Vec<String> {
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
/// - **单文件**（本地 `.wasm` 与 **registry 拉回来的组件**都走这一支，正文在 `read_single_file_package`）：
///   读 `.wasm` 字节，`Package::read` 找**恰好一个** `cordis.manifest` 段（没有 / 多个 →
///   `plugin.package_invalid`）；清单**必须**声明 `digest`（打包形态的收包校验，§5.3）。
///
/// registry 来源由 `add` 先把 `wkg oci pull` 拉回的文件路径交进来（暂存目录里的单文件），与本地的单文件
/// 来源走同一套收包校验，不另写一份读包实现。
pub(crate) fn read_local_package(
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

/// vendored 分支要读的那份组件：整文件摘要已按 `vendor.lock` 校验过（§6.5）。
pub(crate) struct VerifiedVendor {
    /// 组件文件路径（`<home>/vendor/<file>`）——就是刚校验过整文件摘要的那一份。
    pub(crate) path: PathBuf,
    /// `vendor.lock` 里那条记录的名字。
    pub(crate) name: String,
    /// `vendor.lock` 里那条记录的版本。
    pub(crate) version: String,
    /// 文件名（`<name>-<ver>.wasm`；错误消息用）。
    pub(crate) file: String,
}

/// 第 3 步（vendored 分支，§5.7 / §8.1 步 3 / §6.5）：读 `<home>/vendor/vendor.lock`，找到 `name@version`
/// 那条记录，按它的**整文件** sha256 校验 `<home>/vendor/<file>`。**不出网**（不调 `wkg`、不抓索引）。
///
/// 错误一律 `plugin.vendor_mismatch`（退出 8，§7.3 的码表；与 `doctor` 同码，不为 `add` 另开一档）：
///
/// - 缺 `vendor.lock` / 解析不了 / 未知字段 / `vendor_version` 不支持 / `file` 越界 → `cordis_plugin_store::vendor`
///   的同一份实现报（`load_vendor_lock` → 本函数用 `?` 转成 `CliError`，码与消息不变）；
/// - `vendor.lock` 里没列这个 `name@version` → 本函数报（消息带文件 + 名字 + 该往哪写）；
/// - 列的 `file` 与 `--vendor` 的取件路径 `<name>-<ver>.wasm` 不一致 → 本函数报（两个名字都给）；
/// - 文件缺 / 整文件 sha256 不符 → `verify_vendor_package` 报（名字 + 期望值 + 实际值 + 路径）；
/// - 摘要对得上但包内清单的名字 / 版本不是请求那个 → 调用方（`run`）报，仍是这一码。
fn verify_vendored(home: &Home, resolved: &ResolvedSource) -> Result<VerifiedVendor, CliError> {
    let name = resolved
        .name
        .clone()
        .ok_or_else(|| error::internal("vendored source resolved without a name"))?;
    let version = resolved
        .version
        .clone()
        .ok_or_else(|| error::internal("vendored source resolved without a version"))?;
    let lock_path = home.vendor_lock();
    let lock = load_vendor_lock(&lock_path)?;
    let package = lock.package(&name, &version).ok_or_else(|| {
        CliError::new(
            error::VENDOR_MISMATCH,
            format!(
                "vendor.lock ({}): no `packages[]` entry for `{name}@{version}`; a vendored install needs a record with name / version / file / digest",
                lock_path.display()
            ),
        )
    })?;
    // 期望的文件名与 §7.1 第 3 行的取件路径**同一份命名**（`resolve::vendor_file_name`，不在这里再拼一遍）。
    let expected = vendor_file_name(&name, &version);
    if package.file != expected {
        return Err(CliError::new(
            error::VENDOR_MISMATCH,
            format!(
                "vendor.lock ({}): `{name}@{version}` lists file `{}`, but `--vendor` reads `vendor/{expected}` (<home>/vendor/<name>-<version>.wasm)",
                lock_path.display(),
                package.file
            ),
        ));
    }
    // 整文件 sha256：缺文件 / 摘要不符 → plugin.vendor_mismatch（退出 8）。
    let path = verify_vendor_package(package, &home.vendor_dir())?;
    Ok(VerifiedVendor {
        path,
        name,
        version,
        file: package.file.clone(),
    })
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
pub(crate) fn static_check(
    home: &Home,
    settings: &HostSettings,
    staging: &Path,
) -> Result<(), CliError> {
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
pub(crate) fn confirm(package: &LocalPackage, usage: &str) -> Result<bool, CliError> {
    if !std::io::stdin().is_terminal() {
        return Err(error::usage_error(
            usage,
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

// 第 12 步的正文在 lifecycle：成功 → `activate_version`（`FailureClear::SameVersion`：只清同版本的
// 失败记录、行写回 `disabled: false`）；失败 / 超时 → `record_last_failure`（`last_failure` 入锁，
// 不写 `active`、不写 entry 行）。`add` / `enable` / `upgrade` 共用同一份。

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
///
/// 发布侧（[`crate::publish`] 的 `pack`）读目录时用**同一份**归一，不另写一份。
pub(crate) fn normalize_entry(entry: &str) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in Path::new(entry).components() {
        if let Component::Normal(part) = component {
            normalized.push(part);
        }
    }
    normalized
}
