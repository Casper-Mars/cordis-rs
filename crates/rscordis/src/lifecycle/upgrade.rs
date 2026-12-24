//! `rscordis plugin upgrade <name>[@<version>] [--rollback]`（M5 方案 §8.2 / §6.6）。
//!
//! ## 升级（`upgrade <name>[@<version>] [--source <path>]`）
//!
//! | 步 | 做什么 | 在这里 |
//! | --- | --- | --- |
//! | 1 | 目标插件没装 → `plugin.not_installed`（退出 3）、不改任何东西 | `install` 开头 + 读包之后 |
//! | 1–10 | 按 §8.1 的 1–10 步装目标版本（**复用 `add` 的读包 / 静态校验 / 确认 / 提交**；旧版本目录一律不动） | `resolve_local_source` + `add::*` |
//! | 2 | 旧 `active` 记在内存里（**不先写** `previous`：失败时它要「不动」） | `old_active` |
//! | 11 | 探针新版本（落盘后的目录；复用 `crate::probe`） | `probe` |
//! | 12 | 成功 → `active = 新版本`、`previous = 旧 active`、`last_failure` 清掉、entry 行启用；退出 0 | `activate_success` |
//! | 12 | 失败 → `active` / `previous` 不动、`last_failure = 新版本`（version / code / message / at）、entry 行不动；退出 6，消息含 `cause` | `fail_probe` |
//!
//! - **同 `name@version` 已装**（§8.1 步 8 的口径）：摘要不同 → `plugin.digest_conflict`（退出 7）；
//!   摘要相同且目标版本已经是 `active`、entry 行启用 → 幂等（退出 0、不写任何文件、`already installed`）；
//!   摘要相同但目标版本不是 active（换版本 / 降级到已装的另一版）→ 不重装、走同一个探针 + 切指针。
//!   这样「写版本 = 换到那个版本，允许降级」与「`--rollback` 交换后再切回去」都成立。
//! - **确认环节**（§7.2）：静态校验之后、落盘之前；`y/N`、`--yes` 跳过、非 TTY 无 `--yes` → `plugin.usage`
//!   （退出 2）；幂等命中不确认（没有要落盘的东西）。`--no-probe` 跳过探针（仍做静态校验），输出
//!   `probe: skipped`。
//! - **版本并存**（§6.6 / §8.2）：`plugins/<name>/` 下多份版本目录；`active` 只有一个；**不自动清理**
//!   （上一版是回滚凭据），只有 `remove <name>` 才全清。
//! - 本卡只做**本地来源**的 upgrade（目录 / 单文件）；registry / vendored 来源给 `plugin.usage`（退出 2，
//!   T7 / T9）。
//!
//! ## 回滚（`upgrade <name> --rollback`）
//!
//! 1. 读 `previous`；没有 → `plugin.state_conflict`（退出 7，「没有可回滚的版本」）；插件没装 →
//!    `plugin.not_installed`（退出 3）；
//! 2. 探针对 `previous` 的目录（防止「上一版本身也坏了」）；`--no-probe` 跳过探针（仍做静态校验）；
//! 3. 成功 → **交换** `active` 与 `previous`（`previous` 记回刚才那一版，这样才能再切回去）、entry 行
//!    保持启用、退出 0；
//! 4. 失败 → **不动**（不写锁、不写条目，也不记 `last_failure`：§8.2「失败 → 不动」），退出 6。
//!
//! 回滚不改 `last_failure`（最近的失败记录仍是之前那一版的事实，不因一次成功回滚而抹掉）；不加
//! `rollback` 子命令（`upgrade --rollback` 够，§7.1 的七条必需子命令不变）。

use std::fs;

use cordis_plugin_store::lock::valid_plugin_name;
use cordis_plugin_store::{Entries, Home, InstalledVersion, LastFailure, Lock, Source};
use serde_json::{json, Value};

use crate::cli::{GlobalFlags, UpgradeArgs};
use crate::commands::CommandId;
use crate::error::{self, CliError};
use crate::lifecycle::add::{
    confirm, push_installed, read_local_package, static_check, LocalPackage,
};
use crate::lifecycle::{
    acquire_lock, check_reserved_name, ensure_installed, entry_config, now_rfc3339,
    parse_name_version, read_lock, read_state, resolve_local_source, source_json, source_label,
    Printer, TmpOp,
};
use crate::probe::{probe, ProbeOutcome, PROBE_TIMEOUT};
use crate::resolve::HostSettings;

/// `upgrade` 的正确用法一行（`plugin.usage` 的消息里带它）。
pub const UPGRADE_USAGE: &str =
    "rscordis plugin upgrade <name>[@<version>] [--rollback] [--source <ref|path>] [--registry <host>] [--vendor] [--yes] [--no-probe]";

/// 位置参数的形态（§7.1）：`<name>[@<version>]` 或本地路径 / `file:<path>`。
struct Target {
    /// 名字形态时的插件名；路径形态时为 `None`（名字从清单读）。
    name: Option<String>,
    /// `<name>@<version>` 里写的版本（没写 / 路径形态 = `None`）。
    version: Option<String>,
    /// 给 §7.1 解析顺序的 `<spec>` 原文。
    raw: String,
}

/// 一次 `upgrade` / `upgrade --rollback` 的结果（人读行与 `--json` 的 `data` 用）。
struct Outcome<'a> {
    name: &'a str,
    version: &'a str,
    source: &'a Source,
    digest: &'a str,
    api: &'a str,
    capabilities: Vec<String>,
    /// `ok` / `skipped` / `failed`（§7.2 的 `probe` 字段）。
    probe: &'a str,
    /// 目标版本装之前就已经在锁里（`--json` 带 `already_installed: true`）。
    already_installed: bool,
    /// 这是 `--rollback`（`--json` 带 `rollback: true`）。
    rollback: bool,
}

/// 跑 `plugin upgrade`：成功 / 幂等返回 0，用户取消返回 1；其余按 §7.3 的码（`CliError`）。
pub fn run(global: &GlobalFlags, args: &UpgradeArgs) -> Result<u8, CliError> {
    let printer = Printer::new(global, CommandId::PluginUpgrade);
    let home = Home::discover(global.home.as_deref())?;
    let target = parse_target(&args.name, args)?;
    if args.rollback {
        return rollback(&printer, &home, args, &target);
    }
    install(&printer, global, &home, args, &target)
}

/// 位置参数 → [`Target`]：含 `@` 或整串是合法插件名 = 名字形态；其余（`file:`、带 `/` 的路径）按
/// 本地路径 spec 处理（§7.1 第 1 / 2 行）。
fn parse_target(raw: &str, args: &UpgradeArgs) -> Result<Target, CliError> {
    let name_form = raw.contains('@') || valid_plugin_name(raw);
    if !name_form {
        if args.rollback {
            return Err(error::usage_error(
                UPGRADE_USAGE,
                format!("`--rollback` takes a plugin name, got `{raw}`"),
            ));
        }
        return Ok(Target {
            name: None,
            version: None,
            raw: raw.to_owned(),
        });
    }
    let (name, version) = parse_name_version(raw, true, UPGRADE_USAGE)?;
    if args.rollback {
        if version.is_some() {
            return Err(error::usage_error(
                UPGRADE_USAGE,
                format!(
                    "`--rollback` takes a plugin name only, got `{raw}` (rollback always targets the `previous` version)"
                ),
            ));
        }
        if args.source.is_some() || args.vendor || args.registry.is_some() {
            return Err(error::usage_error(
                UPGRADE_USAGE,
                "`--rollback` cannot be combined with `--source` / `--registry` / `--vendor`: it switches to the `previous` version already in the store",
            ));
        }
    }
    Ok(Target {
        name: Some(name),
        version,
        raw: raw.to_owned(),
    })
}

/// `upgrade <name>[@<version>]`：按 §8.1 的 1–10 步装目标版本，探针通过才切指针（§8.2）。
fn install(
    printer: &Printer,
    global: &GlobalFlags,
    home: &Home,
    args: &UpgradeArgs,
    target: &Target,
) -> Result<u8, CliError> {
    let settings = HostSettings::load(home)?;

    // 「目标插件没装 → plugin.not_installed（退出 3）、不改任何东西」：名字形态在拿锁 / 建目录之前判。
    if let Some(name) = &target.name {
        let lock = read_lock(home)?;
        ensure_installed(home, &lock, name)?;
    }

    // 第 1 步：解析本地来源（§7.1 的 1–10 行，与 add 共用同一份）。
    let resolved = resolve_local_source(
        global,
        home,
        &settings,
        &target.raw,
        args.source.as_deref(),
        args.vendor,
        args.registry.as_deref(),
        UPGRADE_USAGE,
    )?;
    let source_path = resolved
        .path
        .clone()
        .ok_or_else(|| error::internal("local source resolved without a path"))?;
    let source = resolved.to_store_source().ok_or_else(|| {
        error::internal(format!(
            "cannot build a store source for {}",
            source_path.display()
        ))
    })?;

    // 第 2 步：取 <home>/.lock 排他锁，清掉 <home>/.tmp/upgrade，建暂存目录。
    let _guard = acquire_lock(home)?;
    let mut tmp = TmpOp::fresh(home, "upgrade")?;

    // 第 3–7 步：取包 / 读包 / 摘要 / 校验（只写 .tmp/upgrade）。
    let package = read_local_package(&source_path, tmp.path(), &source_label(&source))?;
    check_reserved_name(&package.manifest.name)?;
    let name = package.manifest.name.clone();
    let version = package.version.clone();
    check_requested(target, &package)?;

    // 装没装：路径形态到这里才知道名字（名字形态上面已经判过）；没装 → 退出 3，清掉暂存、不改三处。
    let (mut lock, mut entries) = read_state(home)?;
    if lock.plugin(&name).is_none() && !home.plugins_dir().join(&name).exists() {
        tmp.cleanup();
        return Err(error::not_installed(&name));
    }

    // 静态校验（暂存目录）：编译 + api / 事件表 / 接口 / 能力，失败原样透出 wasm.*（退出 4）。
    static_check(home, &settings, tmp.path())?;

    // 第 8 步：同 `name@version` 已装 → 摘要不同 = 冲突（退出 7）；摘要相同 = 用已落盘那份，不重写。
    let existing = lock
        .plugin(&name)
        .and_then(|plugin| plugin.installed_version(&version))
        .cloned();
    if let Some(installed) = &existing {
        if installed.digest != package.digest {
            tmp.cleanup();
            return Err(error::digest_conflict(
                &name,
                &version,
                &installed.digest,
                &package.digest,
            ));
        }
        let active_now = lock.plugin(&name).and_then(|plugin| plugin.active.clone());
        let previous_now = lock
            .plugin(&name)
            .and_then(|plugin| plugin.previous.clone());
        if active_now.as_deref() == Some(version.as_str()) && entry_enabled(&entries, &name) {
            // 幂等：目标版本已经是 active 且 entry 行启用 → 不写任何文件、退出 0（§7.6 的幂等边界）。
            tmp.cleanup();
            let outcome = Outcome {
                name: &name,
                version: &version,
                source: &installed.source,
                digest: &installed.digest,
                api: &installed.api,
                capabilities: installed.capabilities.clone(),
                probe: "skipped",
                already_installed: true,
                rollback: false,
            };
            let mut lines = vec![
                format!(
                    "already installed: {name}@{version} (digest {})",
                    installed.digest
                ),
                "nothing to do: that version is already active and enabled".to_owned(),
            ];
            lines.extend(detail_lines(
                &outcome,
                &entries,
                active_now.as_deref(),
                previous_now.as_deref(),
            ));
            printer.success(
                outcome_json(
                    &outcome,
                    &entries,
                    active_now.as_deref(),
                    previous_now.as_deref(),
                ),
                &lines,
            );
            return Ok(0);
        }
    }

    // 第 9 步：确认（静态校验之后、落盘之前；`--yes` 跳过）。
    let config = entry_config(&entries, &name);
    if !args.yes && !confirm(&package, UPGRADE_USAGE)? {
        tmp.cleanup();
        printer.cancelled(
            json!({ "name": name, "version": version, "cancelled": true }),
            &["cancelled".to_owned()],
        );
        return Ok(1);
    }

    // 第 10 步：提交——只有新版本才 rename 落盘 / 记 installed（提交点 1）；已装那份不重写。
    if existing.is_none() {
        let target_dir = home.version_dir(&name, &version);
        if target_dir.exists() {
            tmp.cleanup();
            return Err(error::state_conflict(format!(
                "{} already exists but is not recorded in cordis.lock; run `rscordis plugin list` / doctor or remove that directory first",
                target_dir.display()
            )));
        }
        if let Some(parent) = target_dir.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                error::internal(format!("cannot create {}: {error}", parent.display()))
            })?;
        }
        fs::rename(tmp.path(), &target_dir).map_err(|error| {
            error::internal(format!(
                "cannot move {} to {}: {error}",
                tmp.path().display(),
                target_dir.display()
            ))
        })?;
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
    } else {
        tmp.cleanup();
    }

    // 第 11–12 步：探针新版本 + 切指针（失败 → `last_failure = 新版本`、`active` / `previous` / entry
    // 行不动，退出 6，消息含 cause）。
    let target_dir = home.version_dir(&name, &version);
    let old_active = lock.plugin(&name).and_then(|plugin| plugin.active.clone());
    let old_previous = lock
        .plugin(&name)
        .and_then(|plugin| plugin.previous.clone());
    let api = package.manifest.api_range.clone();
    let capabilities = package.capability_words();
    let probe_state = if args.no_probe {
        "skipped"
    } else {
        match probe(home, &target_dir, config.as_ref())? {
            ProbeOutcome::Ok => "ok",
            ProbeOutcome::Failed { code, message } => {
                fail_probe(home, &mut lock, &name, &version, &code, &message)?;
                let outcome = Outcome {
                    name: &name,
                    version: &version,
                    source: &source,
                    digest: &package.digest,
                    api: &api,
                    capabilities: capabilities.clone(),
                    probe: "failed",
                    already_installed: existing.is_some(),
                    rollback: false,
                };
                let data = with_last_failure(
                    outcome_json(
                        &outcome,
                        &entries,
                        old_active.as_deref(),
                        old_previous.as_deref(),
                    ),
                    &lock,
                    &name,
                );
                return Err(error::activation_failed(
                    &version,
                    &code,
                    &message,
                    &stay_consequence(&name, old_active.as_deref()),
                )
                .with_data(data));
            }
            ProbeOutcome::Timeout => {
                let message = format!(
                    "the probe entry did not settle within {}",
                    error::format_duration(PROBE_TIMEOUT)
                );
                fail_probe(
                    home,
                    &mut lock,
                    &name,
                    &version,
                    error::PROBE_TIMEOUT,
                    &message,
                )?;
                let outcome = Outcome {
                    name: &name,
                    version: &version,
                    source: &source,
                    digest: &package.digest,
                    api: &api,
                    capabilities: capabilities.clone(),
                    probe: "failed",
                    already_installed: existing.is_some(),
                    rollback: false,
                };
                let data = with_last_failure(
                    outcome_json(
                        &outcome,
                        &entries,
                        old_active.as_deref(),
                        old_previous.as_deref(),
                    ),
                    &lock,
                    &name,
                );
                return Err(error::probe_timeout(
                    &version,
                    PROBE_TIMEOUT,
                    &stay_consequence(&name, old_active.as_deref()),
                )
                .with_data(data));
            }
        }
    };

    // 成功（§8.2 第 4 步）：`active = 新版本`、`previous = 旧 active`、`last_failure` 清掉、entry 行启用。
    let (active, previous_now) = activate_success(home, &mut lock, &mut entries, &name, &version)?;
    let outcome = Outcome {
        name: &name,
        version: &version,
        source: &source,
        digest: &package.digest,
        api: &api,
        capabilities,
        probe: probe_state,
        already_installed: existing.is_some(),
        rollback: false,
    };
    let mut lines = vec![format!(
        "upgraded {name}: {} -> {version}",
        old_active.as_deref().unwrap_or("(none)")
    )];
    lines.extend(detail_lines(
        &outcome,
        &entries,
        active.as_deref(),
        previous_now.as_deref(),
    ));
    printer.success(
        outcome_json(
            &outcome,
            &entries,
            active.as_deref(),
            previous_now.as_deref(),
        ),
        &lines,
    );
    Ok(0)
}

/// 位置参数写的名字 / 版本必须与来源包对得上（`<name>[@<version>]` + `--source` 组合的防呆；
/// 本地来源的版本只来自清单本身，对不上就是用法错，退出 2）。
fn check_requested(target: &Target, package: &LocalPackage) -> Result<(), CliError> {
    if let Some(name) = &target.name {
        if name != &package.manifest.name {
            return Err(error::usage_error(
                UPGRADE_USAGE,
                format!(
                    "`upgrade {name}` but the source is plugin `{}` ({}); pass the name from that manifest",
                    package.manifest.name, package.source_text
                ),
            ));
        }
    }
    if let Some(version) = &target.version {
        if version != &package.version {
            return Err(error::usage_error(
                UPGRADE_USAGE,
                format!(
                    "`upgrade ...@{version}` but the source is version `{}` ({}); a local source carries exactly the version in its manifest",
                    package.version, package.source_text
                ),
            ));
        }
    }
    Ok(())
}

/// `upgrade <name> --rollback`（§8.2）：探针 `previous` 的目录，通过才**交换** `active` 与 `previous`。
fn rollback(
    printer: &Printer,
    home: &Home,
    args: &UpgradeArgs,
    target: &Target,
) -> Result<u8, CliError> {
    let settings = HostSettings::load(home)?;
    let name = target
        .name
        .clone()
        .ok_or_else(|| error::internal("rollback target without a plugin name"))?;

    // 没装 → 退出 3，不改任何东西（在拿锁 / 建目录之前判）。
    let lock = read_lock(home)?;
    ensure_installed(home, &lock, &name)?;

    let _guard = acquire_lock(home)?;
    let (mut lock, mut entries) = read_state(home)?;
    let Some(plugin) = lock.plugin(&name) else {
        return Err(error::not_installed(&name));
    };
    // 1：读 `previous`；没有 → `plugin.state_conflict`（退出 7，「没有可回滚的版本」）。
    let Some(previous) = plugin.previous.clone() else {
        return Err(error::state_conflict(format!(
            "plugin `{name}` has no previous version to roll back to (没有可回滚的版本): cordis.lock records no `previous` pointer for it"
        )));
    };
    let current = plugin.active.clone();
    let installed = plugin.installed_version(&previous).cloned().ok_or_else(|| {
        error::state_conflict(format!(
            "plugin `{name}`: field `previous` points at `{previous}`, which is not in installed; run `rscordis plugin doctor`"
        ))
    })?;
    let dir = home.version_dir(&name, &previous);
    let config = entry_config(&entries, &name);

    // 2：探针对 `previous` 的目录（`--no-probe` 跳过探针，但仍做静态校验）。
    let probe_state = if args.no_probe {
        static_check(home, &settings, &dir)?;
        "skipped"
    } else {
        match probe(home, &dir, config.as_ref())? {
            ProbeOutcome::Ok => "ok",
            ProbeOutcome::Failed { code, message } => {
                // 4：失败 → 不动（不写锁、不写条目、不记 last_failure），退出 6。
                let outcome = Outcome {
                    name: &name,
                    version: &previous,
                    source: &installed.source,
                    digest: &installed.digest,
                    api: &installed.api,
                    capabilities: installed.capabilities.clone(),
                    probe: "failed",
                    already_installed: false,
                    rollback: true,
                };
                return Err(error::activation_failed(
                    &previous,
                    &code,
                    &message,
                    "rollback was not applied (active and previous unchanged, entry row unchanged)",
                )
                .with_data(outcome_json(
                    &outcome,
                    &entries,
                    current.as_deref(),
                    Some(previous.as_str()),
                )));
            }
            ProbeOutcome::Timeout => {
                let outcome = Outcome {
                    name: &name,
                    version: &previous,
                    source: &installed.source,
                    digest: &installed.digest,
                    api: &installed.api,
                    capabilities: installed.capabilities.clone(),
                    probe: "failed",
                    already_installed: false,
                    rollback: true,
                };
                return Err(error::probe_timeout(
                    &previous,
                    PROBE_TIMEOUT,
                    "rollback was not applied (active and previous unchanged, entry row unchanged)",
                )
                .with_data(outcome_json(
                    &outcome,
                    &entries,
                    current.as_deref(),
                    Some(previous.as_str()),
                )));
            }
        }
    };

    // 3：交换 `active` 与 `previous`（`previous` 记回刚才那一版，这样还能再切回去）；entry 行保持启用。
    let plugin = lock
        .plugin_mut(&name)
        .ok_or_else(|| error::internal(format!("plugin `{name}` disappeared from cordis.lock")))?;
    plugin.active = Some(previous.clone());
    plugin.previous = current.clone().filter(|old| old != &previous);
    let active = plugin.active.clone();
    let previous_now = plugin.previous.clone();
    lock.write(&home.lock_file())?;
    let was = entries.disabled(&name);
    let added = entries.ensure_row(&name, &name, false);
    if added || was != Some(false) {
        entries.write(&home.plugins_yaml())?;
    }

    let outcome = Outcome {
        name: &name,
        version: &previous,
        source: &installed.source,
        digest: &installed.digest,
        api: &installed.api,
        capabilities: installed.capabilities.clone(),
        probe: probe_state,
        already_installed: false,
        rollback: true,
    };
    let mut lines = vec![format!(
        "rolled back {name}: {} -> {previous}",
        current.as_deref().unwrap_or("(none)")
    )];
    lines.extend(detail_lines(
        &outcome,
        &entries,
        active.as_deref(),
        previous_now.as_deref(),
    ));
    printer.success(
        outcome_json(
            &outcome,
            &entries,
            active.as_deref(),
            previous_now.as_deref(),
        ),
        &lines,
    );
    Ok(0)
}

/// 升级成功（§8.2 第 4 步）：`active = 新版本`、`previous = 旧 active`、`last_failure` 清掉、entry 行
/// 保持启用（§6.6：探针通过是 `enabled` 的进入条件）。返回新的 `(active, previous)`。
fn activate_success(
    home: &Home,
    lock: &mut Lock,
    entries: &mut Entries,
    name: &str,
    version: &str,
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
    plugin.last_failure = None;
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

/// 探针失败 / 超时：`last_failure` 入锁（`version / code / message / at`），不动 `active` / `previous` /
/// entry 行（§8.2 第 5 步）。
fn fail_probe(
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

/// 升级失败时那句后果说明（§7.3：`plugin.activation_failed` 的消息要写清「旧版仍在服务」）。
fn stay_consequence(name: &str, old_active: Option<&str>) -> String {
    match old_active {
        Some(old) => format!(
            "version `{old}` stays active for plugin `{name}` (active and previous unchanged, entry row unchanged)"
        ),
        None => format!(
            "no version is active for plugin `{name}` (active and previous unchanged, entry row unchanged)"
        ),
    }
}

/// 托管 entry 行是否启用（有行且没写 `disabled: true`）。
fn entry_enabled(entries: &Entries, name: &str) -> bool {
    entries.row(name).is_some() && entries.disabled(name) != Some(true)
}

/// `--json` 的 `data`（§7.2 的 `add` / `upgrade` 共用形状 + `active` / `previous` 两个指针；
/// 回滚再带 `rollback: true`，已装再切换带 `already_installed: true`）。
fn outcome_json(
    outcome: &Outcome<'_>,
    entries: &Entries,
    active: Option<&str>,
    previous: Option<&str>,
) -> Value {
    let state = match entries.disabled(outcome.name) {
        Some(false) => "enabled",
        Some(true) => "disabled",
        None => "inactive",
    };
    let mut data = json!({
        "name": outcome.name,
        "version": outcome.version,
        "state": state,
        "source": source_json(outcome.source),
        "digest": outcome.digest,
        "api": outcome.api,
        "capabilities": outcome.capabilities,
        "entry": { "id": outcome.name, "enabled": entry_enabled(entries, outcome.name) },
        "probe": outcome.probe,
        "active": active,
        "previous": previous,
    });
    if outcome.already_installed {
        data["already_installed"] = Value::Bool(true);
    }
    if outcome.rollback {
        data["rollback"] = Value::Bool(true);
    }
    data
}

/// 升级失败时在 `data` 里补上 `last_failure`（`version / code / message / at`，读回刚入锁的那条）。
fn with_last_failure(mut data: Value, lock: &Lock, name: &str) -> Value {
    if let Some(failure) = lock
        .plugin(name)
        .and_then(|plugin| plugin.last_failure.as_ref())
    {
        data["last_failure"] = json!({
            "version": failure.version,
            "code": failure.code,
            "message": failure.message,
            "at": failure.at,
        });
    }
    data
}

/// 人读结果里的明细行（与 `add` 同样的字段、同样的列宽；`probe` 写 `ok` / `skipped` / `failed`）。
fn detail_lines(
    outcome: &Outcome<'_>,
    entries: &Entries,
    active: Option<&str>,
    previous: Option<&str>,
) -> Vec<String> {
    let capabilities = if outcome.capabilities.is_empty() {
        "(none)".to_owned()
    } else {
        outcome.capabilities.join(", ")
    };
    vec![
        format!("  source:       {}", source_label(outcome.source)),
        format!("  digest:       {}", outcome.digest),
        format!("  api:          {}", outcome.api),
        format!("  capabilities: {capabilities}"),
        format!("  probe:        {}", outcome.probe),
        format!(
            "  entry:        id={} enabled={}",
            outcome.name,
            entry_enabled(entries, outcome.name)
        ),
        format!("  active:       {}", active.unwrap_or("-")),
        format!("  previous:     {}", previous.unwrap_or("-")),
    ]
}
