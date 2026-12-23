//! `cordis` 宿主 CLI（#6 第三阶段）：本地真实 Wasm 运行时接入命令 + 其余委托分发/本地 CLI。
//!
//! 运行态口径：`active` 只来自本宿主进程的 wasm 实例账本；lockfile 的 `enabled` 只是意图。
//! 没有运行态时一律输出 `inactive: not started in this host session`，绝不写 active。

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use cordis_plugin_distribution::SignaturePolicy;
use cordis_plugin_host::{
    fetch_indexed, fetch_oci, install_local, load_trust_root, HostError, HostSession,
    CONTRACT_VERSION,
};

pub(crate) fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(args);
    ExitCode::from(code as u8)
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn subcommand(args: &[String]) -> Option<(usize, String)> {
    let pos = args.iter().position(|a| a == "plugin")?;
    let sub = args.get(pos + 1)?.clone();
    Some((pos + 1, sub))
}

fn first_positional(args: &[String], from: usize) -> Option<String> {
    let mut i = from + 1;
    while i < args.len() {
        let a = &args[i];
        if a == "--store"
            || a == "--host-api"
            || a == "--trust-root"
            || a == "--registry-ca"
            || a == "--index"
            || a == "--from"
        {
            i += 2;
            continue;
        }
        if a.starts_with("--") {
            i += 1;
            continue;
        }
        return Some(a.clone());
    }
    None
}

fn print_error(error: &HostError) {
    eprintln!("error: {}: {}", error.code, error.message);
    if let Some(hint) = &error.hint {
        eprintln!("hint: {hint}");
    }
}

fn run(args: Vec<String>) -> i32 {
    if args
        .iter()
        .any(|a| a == "--help" || a == "-h" || a == "help")
    {
        println!("{}", HostError::usage("").hint.unwrap_or_default());
        return 0;
    }
    let Some((sub_idx, sub)) = subcommand(&args) else {
        return cordis_plugin_distribution::cli::run(
            args,
            Box::new(cordis_plugin_manager::StdHostIo),
        );
    };
    // 市场查询、verify、push 与记录类操作委托分发 CLI；
    // 所有 add/upgrade/rollback 入口（包括 OCI 与索引）留在实际宿主。
    let store_root = flag_value(&args, "--store").map(PathBuf::from);
    let runtime_cmd = matches!(
        sub.as_str(),
        "add"
            | "enable"
            | "disable"
            | "activate"
            | "deactivate"
            | "status"
            | "runtime-status"
            | "remove"
            | "upgrade"
            | "rollback"
            | "doctor"
    );
    if !runtime_cmd {
        return cordis_plugin_distribution::cli::run(
            args,
            Box::new(cordis_plugin_manager::StdHostIo),
        );
    }
    let store_root = match store_root {
        Some(dir) => dir,
        None => {
            eprintln!("error: 缺少 --store <DIR>");
            return 2;
        }
    };
    let host_api = flag_value(&args, "--host-api").unwrap_or_else(|| CONTRACT_VERSION.to_owned());
    let sink: Option<std::rc::Rc<dyn cordis_core::LogSink>> = None;
    match dispatch(&sub, sub_idx, &args, &store_root, &host_api, sink) {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            0
        }
        Err(error) => {
            print_error(&error);
            error.exit
        }
    }
}

fn dispatch(
    sub: &str,
    sub_idx: usize,
    args: &[String],
    store_root: &Path,
    host_api: &str,
    sink: Option<std::rc::Rc<dyn cordis_core::LogSink>>,
) -> Result<Vec<String>, HostError> {
    let positional = first_positional(args, sub_idx);
    let index = path_flag(args, "--index")?;
    let trust = path_flag(args, "--trust-root")?;
    let ca = path_flag(args, "--registry-ca")?;
    let allow_unsigned = has_flag(args, "--allow-unsigned");
    let require_signature = has_flag(args, "--require-signature");
    if allow_unsigned && require_signature {
        return Err(HostError::usage(
            "--allow-unsigned 与 --require-signature 不能同时使用",
        ));
    }
    let session_policy = if require_signature {
        SignaturePolicy::Required
    } else {
        SignaturePolicy::Optional
    };
    let make_session = || {
        HostSession::with_trust_root(
            store_root,
            host_api,
            sink.clone(),
            load_trust_root(trust.as_deref())?,
            session_policy,
        )
    };
    let oci_policy = || {
        if allow_unsigned {
            Ok(SignaturePolicy::Optional)
        } else if trust.is_some() {
            Ok(SignaturePolicy::Required)
        } else {
            Err(HostError::usage(
                "OCI 安装或升级需要 --trust-root <FILE>（测试可显式 --allow-unsigned）",
            ))
        }
    };
    match sub {
        "add" if index.is_some() => {
            // 一键 add <NAME>[@<VER>] --index：拉取 → 验签 → 安装 →（授权齐全时）真实启用。
            let spec = positional.ok_or_else(|| HostError::usage("add 缺少 <NAME>[@<VER>]"))?;
            let index_path = index.as_deref().expect("indexed branch");
            match cordis_plugin_host::add_from_index_and_enable(
                store_root,
                host_api,
                index_path,
                &spec,
                trust.as_deref(),
                ca.as_deref(),
                allow_unsigned,
            ) {
                Ok(cordis_plugin_host::AddOutcome::EnabledWithSession {
                    report,
                    enabled: intent,
                    shutdown,
                }) => {
                    let mut lines = vec![
                        format!("name: {}", report.name),
                        format!("version: {}", report.version),
                        format!("enabled: {intent} (intent)"),
                        format!(
                            "runtime: active instance={} phase={}",
                            report.instance_id, report.instance_phase
                        ),
                    ];
                    if let Some(sd) = shutdown {
                        lines.extend(shutdown_lines(sd));
                    }
                    Ok(lines)
                }
                Ok(cordis_plugin_host::AddOutcome::NeedsGrant {
                    name,
                    version,
                    missing,
                    enabled,
                }) => Err(HostError {
                    code: "plugin.grant_required".to_owned(),
                    message: format!(
                        "已安装 {name}@{version}，但能力未获显式授权 [{}]；enabled: {enabled} (intent)，inactive: not started in this host session",
                        missing.join(", ")
                    ),
                    hint: Some(
                        "先 cordis plugin grant <NAME> <CAPABILITY> 后显式 enable；不重复 add"
                            .to_owned(),
                    ),
                    exit: 3,
                }),
                Err(e) => Err(e),
            }
        }
        "add" => {
            let dir = positional.ok_or_else(|| HostError::usage("add 缺少 <SOURCE_DIR>"))?;
            let outcome = if is_oci(&dir) {
                let (reference, package) = fetch_oci(
                    &dir,
                    ca.as_deref(),
                    &load_trust_root(trust.as_deref())?,
                    oci_policy()?,
                )?;
                let session = make_session()?;
                let outcome = session.install_pulled(&reference, &package)?;
                session.shutdown()?;
                outcome
            } else {
                install_local(store_root, host_api, Path::new(&dir))?
            };
            Ok(vec![
                format!("name: {}", outcome.name),
                format!("version: {}", outcome.version),
                format!("digest matched: {}", outcome.digest),
                format!("api: {}", outcome.api),
                format!(
                    "capabilities requested: [{}]",
                    outcome.requested_services.join(", ")
                ),
                format!("enabled: {} (intent)", outcome.enabled),
                "inactive: not started in this host session".to_owned(),
            ])
        }
        "enable" => {
            let name = positional.ok_or_else(|| HostError::usage("enable 缺少 <NAME>"))?;
            let mut session = make_session()?;
            let report = session.enable(&name)?;
            let mut lines = vec![
                format!("name: {}", report.name),
                format!("version: {}", report.version),
                "enabled: true (intent)".to_owned(),
                format!(
                    "runtime: active instance={} phase={}",
                    report.instance_id, report.instance_phase
                ),
            ];
            lines.extend(shutdown_lines(session.shutdown()?));
            Ok(lines)
        }
        "activate" => {
            let name = positional.ok_or_else(|| HostError::usage("activate 缺少 <NAME>"))?;
            let mut session = make_session()?;
            let enabled = session.store().inspect(&name)?.enabled;
            let report = session.activate(&name)?;
            let mut lines = vec![
                format!("name: {}", report.name),
                format!("version: {}", report.version),
                format!("enabled: {enabled} (intent)"),
                format!(
                    "runtime: active instance={} phase={}",
                    report.instance_id, report.instance_phase
                ),
            ];
            lines.extend(shutdown_lines(session.shutdown()?));
            Ok(lines)
        }
        "disable" => {
            let name = positional.ok_or_else(|| HostError::usage("disable 缺少 <NAME>"))?;
            let mut session = make_session()?;
            // 无实例时仅翻意图；不静默先激活。
            let was_active = session.active_for(&name).is_some();
            let remaining = session.disable(&name)?;
            let mut lines = vec![
                format!("name: {name}"),
                "enabled: false (intent)".to_owned(),
                if was_active {
                    format!("runtime: stopped ({name}: active_instances={remaining})")
                } else {
                    "inactive: not started in this host session".to_owned()
                },
            ];
            lines.extend(shutdown_lines(session.shutdown()?));
            Ok(lines)
        }
        "deactivate" => {
            let name = positional.ok_or_else(|| HostError::usage("deactivate 缺少 <NAME>"))?;
            let mut session = make_session()?;
            let was_active = session.active_for(&name).is_some();
            let remaining = session.deactivate(&name)?;
            let mut lines = vec![format!("name: {name}")];
            if was_active {
                lines.push(format!(
                    "runtime: stopped ({name}: active_instances={remaining})"
                ));
            } else {
                lines.push("inactive: not started in this host session".to_owned());
            }
            lines.extend(shutdown_lines(session.shutdown()?));
            Ok(lines)
        }
        "doctor" => {
            let mut session = make_session()?;
            let lock = session.store().load_lockfile()?;
            let names: Vec<String> = match positional {
                Some(name) => vec![name],
                None => {
                    let grants = session.store().load_grants()?;
                    let mut all: Vec<_> = lock
                        .plugins
                        .keys()
                        .chain(grants.plugins.keys())
                        .chain(grants.denied.keys())
                        .cloned()
                        .collect();
                    all.sort();
                    all.dedup();
                    all
                }
            };
            let (_, failures) = session.start_enabled();
            let result = (|| {
                let mut lines = Vec::new();
                if names.is_empty() {
                    lines.push("doctor: ok (no installed plugins)".to_owned());
                }
                for name in &names {
                    let mut out = Vec::new();
                    let mut err = Vec::new();
                    let code = cordis_plugin_manager::cli::run_with(
                        vec![
                            "--store".to_owned(),
                            store_root.display().to_string(),
                            "--host-api".to_owned(),
                            host_api.to_owned(),
                            "plugin".to_owned(),
                            "doctor".to_owned(),
                            name.clone(),
                        ],
                        Box::new(cordis_plugin_manager::StdHostIo),
                        &mut out,
                        &mut err,
                    );
                    if code != 0 {
                        return Err(HostError::new(
                            "plugin.state_inconsistent",
                            String::from_utf8_lossy(&err).trim(),
                            None,
                            code,
                        ));
                    }
                    if let Some((_, error)) = failures
                        .iter()
                        .find(|(plugin, _)| plugin == name || plugin == "(lock)")
                    {
                        return Err(error.clone());
                    }
                    let issues = session.session_inconsistencies(name);
                    if !issues.is_empty() {
                        return Err(HostError::new(
                            "plugin.state_inconsistent",
                            issues.join("; "),
                            None,
                            3,
                        ));
                    }
                    lines.extend(
                        String::from_utf8_lossy(&out)
                            .lines()
                            .filter(|line| *line != "inactive: not started in this host session")
                            .map(str::to_owned),
                    );
                    lines.push(if session.active_for(name).is_some() {
                        "runtime: active (this host session)".to_owned()
                    } else {
                        "inactive: not started in this host session".to_owned()
                    });
                }
                Ok::<_, HostError>(lines)
            })();
            let shutdown = session.shutdown();
            let mut lines = result?;
            lines.extend(shutdown_lines(shutdown?));
            Ok(lines)
        }
        "status" | "runtime-status" => {
            let mut session = make_session()?;
            let (_, failures) = session.start_enabled();
            let lock = session.store().load_lockfile().map_err(HostError::from)?;
            let mut lines = Vec::new();
            if lock.plugins.is_empty() {
                lines.push("(no plugins locked)".to_owned());
            }
            for (name, entry) in &lock.plugins {
                if let Some(filter) = positional.as_ref() {
                    if name != filter {
                        continue;
                    }
                }
                lines.push(format!(
                    "{name} version={} enabled={} (intent)",
                    entry.current.version, entry.enabled
                ));
                if let Some(report) = session.active_for(name) {
                    lines.push(format!(
                        "  runtime: active instance={} phase={}",
                        report.instance_id, report.instance_phase
                    ));
                } else if let Some((_, error)) = failures.iter().find(|(n, _)| n == name) {
                    lines.push(format!("  runtime: inactive ({})", error.code));
                } else {
                    lines.push("  inactive: not started in this host session".to_owned());
                }
            }
            lines.extend(shutdown_lines(session.shutdown()?));
            Ok(lines)
        }
        "remove" => {
            let name = positional.ok_or_else(|| HostError::usage("remove 缺少 <NAME>"))?;
            let mut session = make_session()?;
            let _ = session.start_enabled();
            let report = session.remove(&name)?;
            let mut lines = vec![
                format!("removed: {name}"),
                format!(
                    "runtime: cleaned ({name}: active_instances={})",
                    report.active_instances
                ),
            ];
            lines.extend(shutdown_lines(session.shutdown()?));
            Ok(lines)
        }
        "upgrade" => {
            let spec = positional.ok_or_else(|| HostError::usage("upgrade 缺少 <NAME>[@<VER>]"))?;
            let source = path_flag(args, "--from")?;
            let mut session = make_session()?;
            let report = if let Some(index_path) = index.as_deref() {
                if source.is_some() {
                    return Err(HostError::usage("索引升级与 --from 二选一"));
                }
                let (reference, package) = fetch_indexed(
                    index_path,
                    &spec,
                    ca.as_deref(),
                    &load_trust_root(trust.as_deref())?,
                    oci_policy()?,
                )?;
                let name = package.manifest.name.clone();
                start_target(&mut session, &name)?;
                session.upgrade_pulled(&name, &reference, package)?
            } else {
                let source = source.ok_or_else(|| {
                    HostError::usage("upgrade 需要 --from <PACKAGE_DIR|OCI_REF> 或 --index <FILE>")
                })?;
                let source_label = source.to_string_lossy();
                start_target(&mut session, &spec)?;
                if is_oci(&source_label) {
                    let (reference, package) = fetch_oci(
                        &source_label,
                        ca.as_deref(),
                        &load_trust_root(trust.as_deref())?,
                        oci_policy()?,
                    )?;
                    session.upgrade_pulled(&spec, &reference, package)?
                } else {
                    session.upgrade(&spec, &source)?
                }
            };
            let mut lines = vec![
                format!("name: {}", report.name),
                format!("version: {}", report.version),
                if report.runtime_active {
                    "runtime: active (hot-swapped; previous instance replaced only on success)"
                        .to_owned()
                } else {
                    "inactive: not started in this host session".to_owned()
                },
            ];
            lines.extend(shutdown_lines(session.shutdown()?));
            Ok(lines)
        }
        "rollback" => {
            let name = positional.ok_or_else(|| HostError::usage("rollback 缺少 <NAME>"))?;
            let mut session = make_session()?;
            start_target(&mut session, &name)?;
            let report = session.rollback(&name)?;
            let mut lines = vec![
                format!("name: {}", report.name),
                format!("version: {}", report.version),
                if report.runtime_active {
                    "runtime: active (rolled back)".to_owned()
                } else {
                    "inactive: not started in this host session".to_owned()
                },
            ];
            lines.extend(shutdown_lines(session.shutdown()?));
            Ok(lines)
        }
        other => Err(HostError::usage(format!("未知命令：{other}"))),
    }
}

fn path_flag(args: &[String], flag: &str) -> Result<Option<PathBuf>, HostError> {
    if has_flag(args, flag) {
        let path = flag_value(args, flag).filter(|value| !value.starts_with("--"));
        return path
            .map(PathBuf::from)
            .map(Some)
            .ok_or_else(|| HostError::usage(format!("{flag} 缺少值")));
    }
    Ok(None)
}

fn is_oci(value: &str) -> bool {
    value.starts_with("oci://") || value.starts_with("oci+http://")
}

fn start_target(session: &mut HostSession, name: &str) -> Result<(), HostError> {
    let (_, failures) = session.start_enabled();
    if let Some((_, error)) = failures
        .into_iter()
        .find(|(plugin, _)| plugin == name || plugin == "(lock)")
    {
        return Err(error);
    }
    Ok(())
}

fn shutdown_lines(report: cordis_plugin_host::ShutdownReport) -> Vec<String> {
    vec![format!(
        "runtime shutdown: active_instances={} live_stores={} event_hooks={} timer_pending={} wasm_service={} root_effects={} ledger_entries={}",
        report.active_instances,
        report.live_stores,
        report.event_hooks,
        report.timer_pending,
        report.wasm_service,
        report.root_effects,
        report.ledger_entries
    )]
}
