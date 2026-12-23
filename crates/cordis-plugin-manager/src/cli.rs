//! 宿主侧 CLI 命令面（#6 首期本地插件管理）。
//!
//! 命令形态：`cordis --store <DIR> [--host-api <VER>] plugin <CMD> [args...]`。
//! 只做本地 store 管理，不执行插件代码、不做验签/授权/#5 激活；所有成功输出都显式写明
//! `digest matched` / `signature unverified` / `inactive`。
//!
//! 退出码：0 成功；2 用法错误；3 校验或状态错误；5 宿主 IO 写入失败。

use std::io::Write;
use std::path::PathBuf;

use crate::error::Error;
use crate::io::HostIo;
use crate::store::{Outcome, Store};
use crate::version::check_api_compatibility;
use crate::version::HostApiVersion;

/// 默认宿主插件 API 版本；调用方可通过 `--host-api` 覆盖（不硬编码在校验逻辑里）。
/// 默认宿主插件 API：与上游 `cordis_wasm::CONTRACT_VERSION = 0.1.0` 一致（三处默认值必须相等）。
pub const DEFAULT_HOST_API: &str = "0.1.0";

/// 退出码：用法错误。
pub const EXIT_USAGE: i32 = 2;
/// 退出码：校验或状态错误（api / digest / 路径 / lock 冲突等）。
pub const EXIT_VALIDATION: i32 = 3;
/// 退出码：宿主 IO 写入失败。
pub const EXIT_WRITE: i32 = 5;

/// 运行一次 CLI，并把输出写到调用方提供的流，返回进程退出码。
pub fn run(args: Vec<String>, io: Box<dyn HostIo>) -> i32 {
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    run_with(args, io, &mut out, &mut err)
}

/// 可注入输出流的入口，便于确定性测试（不启子进程）。
pub fn run_with<O: Write, E: Write>(
    args: Vec<String>,
    io: Box<dyn HostIo>,
    out: &mut O,
    err: &mut E,
) -> i32 {
    match execute(args, io) {
        Ok(lines) => {
            for line in lines {
                let _ = writeln!(out, "{line}");
            }
            0
        }
        Err(CliError {
            code,
            message,
            hint,
        }) => {
            let _ = writeln!(err, "error: {message}");
            if let Some(hint) = hint {
                let _ = writeln!(err, "hint: {hint}");
            }
            code
        }
    }
}

struct CliError {
    code: i32,
    message: String,
    hint: Option<String>,
}

impl CliError {
    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_USAGE,
            message: message.into(),
            hint: Some(
                "用法：cordis --store <DIR> [--host-api <VER>] plugin <add|list|inspect|upgrade|rollback|remove|enable|disable|grant|deny|revoke|grants|doctor|activate|deactivate|status> ...；store 为单写者；运行时 active 只来自宿主会话，本组命令仅显示 enabled 意图与 inactive: not started in this host session"
                    .to_owned(),
            ),
        }
    }

    fn from_error(e: Error) -> Self {
        let code = match e {
            Error::WriteFailed(_) => EXIT_WRITE,
            _ => EXIT_VALIDATION,
        };
        let hint = match e.code() {
            "plugin.api_incompatible" => {
                Some("核对宿主插件 API 版本（--host-api）或换用兼容范围的插件包".to_owned())
            }
            "plugin.digest_mismatch" => {
                Some("重新获取可信产物后重试；安装失败不会改动已锁定状态".to_owned())
            }
            "plugin.path_escape" => {
                Some("请使用包内相对路径，避免 .. / 绝对路径 / 盘符或保留名".to_owned())
            }
            "plugin.write_failed" => Some("解除文件占用或修复 store 目录权限后重试".to_owned()),
            "plugin.store_error" => {
                Some("先查看 list 与 inspect，再决定 upgrade / rollback / remove".to_owned())
            }
            "plugin.grant_required" => Some(
                "升级新增能力未显式授权（fail-closed）：先 plugin grant <NAME> <CAPABILITY> 后重试 upgrade"
                    .to_owned(),
            ),
            "plugin.grant_invalid" => Some(
                "服务必须是当前版本请求的项或 canonical 能力词 log/timer/effect/event，且至少指定一个"
                    .to_owned(),
            ),
            _ => Some("修正 manifest.yaml 后重试".to_owned()),
        };
        Self {
            code,
            message: format!("{}: {}", e.code(), e),
            hint,
        }
    }
}

fn execute(args: Vec<String>, io: Box<dyn HostIo>) -> Result<Vec<String>, CliError> {
    let mut idx = 0;
    let mut store_dir: Option<String> = None;
    let mut host_api = DEFAULT_HOST_API.to_owned();
    while idx < args.len() {
        match args[idx].as_str() {
            "--store" => {
                idx += 1;
                store_dir = Some(
                    args.get(idx)
                        .cloned()
                        .ok_or_else(|| CliError::usage("--store 缺少目录"))?,
                );
            }
            "--host-api" => {
                idx += 1;
                host_api = args
                    .get(idx)
                    .cloned()
                    .ok_or_else(|| CliError::usage("--host-api 缺少版本"))?;
            }
            "plugin" => break,
            other => return Err(CliError::usage(format!("未知全局参数：{other}"))),
        }
        idx += 1;
    }
    if args.get(idx).map(String::as_str) != Some("plugin") {
        return Err(CliError::usage("缺少 plugin 子命令前缀"));
    }
    idx += 1;
    let root = store_dir.ok_or_else(|| CliError::usage("缺少 --store <DIR>"))?;
    let host_api = HostApiVersion::parse(&host_api).map_err(CliError::from_error)?;
    let store = Store::new(PathBuf::from(root), io, host_api).map_err(CliError::from_error)?;
    let cmd = args
        .get(idx)
        .cloned()
        .ok_or_else(|| CliError::usage("缺少命令"))?;
    let rest = &args[idx + 1..];
    match cmd.as_str() {
        "add" => {
            let source = rest
                .first()
                .ok_or_else(|| CliError::usage("add 缺少 <SOURCE_DIR>"))?;
            let outcome = store
                .install(&PathBuf::from(source))
                .map_err(CliError::from_error)?;
            Ok(outcome_lines(&outcome))
        }
        "upgrade" => {
            let name = rest
                .first()
                .ok_or_else(|| CliError::usage("upgrade 缺少 <NAME>"))?;
            let source = rest
                .windows(2)
                .find(|w| w[0] == "--from")
                .map(|w| w[1].clone())
                .ok_or_else(|| CliError::usage("upgrade 需要 --from <SOURCE_DIR>"))?;
            let outcome = store
                .upgrade(name, &PathBuf::from(source))
                .map_err(CliError::from_error)?;
            Ok(outcome_lines(&outcome))
        }
        "rollback" => {
            let name = rest
                .first()
                .ok_or_else(|| CliError::usage("rollback 缺少 <NAME>"))?;
            let outcome = store.rollback(name).map_err(CliError::from_error)?;
            Ok(outcome_lines(&outcome))
        }
        "remove" => {
            let name = rest
                .first()
                .ok_or_else(|| CliError::usage("remove 缺少 <NAME>"))?;
            store.remove(name).map_err(CliError::from_error)?;
            Ok(vec![
                format!("removed: {name}"),
                "inactive: not started in this host session".to_owned(),
            ])
        }
        "list" => {
            let lock = store.load_lockfile().map_err(CliError::from_error)?;
            let mut lines = Vec::new();
            for (name, entry) in &lock.plugins {
                let mut line = format!(
                    "{} version={} digest={} api={} enabled={} (intent)",
                    name,
                    entry.current.version,
                    entry.current.digest,
                    entry.current.api,
                    entry.enabled
                );
                if entry.current.signature_verified {
                    line.push_str(" signature=verified");
                }
                lines.push(line);
            }
            if lines.is_empty() {
                lines.push("(no plugins locked)".to_owned());
            }
            Ok(lines)
        }
        "inspect" => {
            let name = rest
                .first()
                .ok_or_else(|| CliError::usage("inspect 缺少 <NAME>"))?;
            let info = store.inspect(name).map_err(CliError::from_error)?;
            let mut lines = vec![
                format!("name: {}", info.name),
                format!("version: {}", info.current.version),
                format!("source: {}", info.current.source),
                format!("digest: {}", info.current.digest),
                format!("api: {}", info.current.api),
                format!(
                    "capabilities requested: [{}]",
                    info.current.capabilities.services.join(", ")
                ),
                format!(
                    "capabilities granted: [{}]",
                    info.granted_services.join(", ")
                ),
                format!("capabilities denied: [{}]", info.denied_services.join(", ")),
                format!(
                    "capabilities unconfirmed: [{}]",
                    info.unconfirmed_services.join(", ")
                ),
                signature_line(info.signature_verified, info.signed_by.as_deref()),
                format!("enabled: {} (intent)", info.enabled),
                "inactive: not started in this host session".to_owned(),
            ];
            // 诚实声明：digest 只有真的对 store 内字节复核过才写 verified。
            match store.verify_locked_artifact(name, &info.current) {
                Ok(()) => lines.push("digest verified".to_owned()),
                Err(e) => lines.push(format!("digest mismatch: {}: {e}", e.code())),
            }
            match store.check_locked_component(name, &info.current) {
                Ok(iface) => {
                    lines.push(format!("component imports: [{}]", iface.imports.join(", ")));
                    lines.push(format!("component exports: [{}]", iface.exports.join(", ")));
                }
                Err(e) => lines.push(format!("component check: FAIL {}: {e}", e.code())),
            }
            if let Some(prev) = &info.previous {
                lines.push(format!("previous version: {}", prev.version));
            }
            Ok(lines)
        }
        "grant" | "deny" | "revoke" => {
            let name = rest
                .first()
                .ok_or_else(|| CliError::usage(format!("{cmd} 缺少 <NAME>")))?;
            let services: Vec<String> = rest[1..]
                .iter()
                .filter(|a| !a.starts_with("--"))
                .cloned()
                .collect();
            let status = match cmd.as_str() {
                "grant" => store.grant(name, &services),
                "deny" => store.deny(name, &services),
                _ => store.revoke(name, &services),
            }
            .map_err(CliError::from_error)?;
            Ok(grants_lines(name, &status))
        }
        "grants" => {
            if let Some(name) = rest.first() {
                let status = store.grants_status(name).map_err(CliError::from_error)?;
                Ok(grants_lines(name, &status))
            } else {
                let lock = store.load_lockfile().map_err(CliError::from_error)?;
                let mut lines = Vec::new();
                for name in lock.plugins.keys() {
                    let status = store.grants_status(name).map_err(CliError::from_error)?;
                    lines.extend(grants_lines(name, &status));
                }
                if lines.is_empty() {
                    lines.push("(no plugins locked)".to_owned());
                }
                Ok(lines)
            }
        }
        "enable" | "disable" => {
            let name = rest
                .first()
                .ok_or_else(|| CliError::usage(format!("{cmd} 缺少 <NAME>")))?;
            let enabled = cmd == "enable";
            store
                .set_enabled(name, enabled)
                .map_err(CliError::from_error)?;
            Ok(vec![
                format!("name: {name}"),
                format!("enabled: {enabled} (intent)"),
                "inactive: not started in this host session".to_owned(),
            ])
        }
        "doctor" => {
            let name = rest
                .first()
                .ok_or_else(|| CliError::usage("doctor 缺少 <NAME>"))?;
            let lock = store.load_lockfile().map_err(CliError::from_error)?;
            let grants = store.load_grants().map_err(CliError::from_error)?;
            let entry = match lock.plugins.get(name) {
                Some(entry) => entry,
                None => {
                    let detail = if grants.plugins.contains_key(name) {
                        format!(
                            "插件 {name} lock 无记录但 grants 有残留，请用宿主工具清理 grants.json"
                        )
                    } else {
                        format!("插件 {name} 未安装")
                    };
                    let mut lines = vec![format!("lock entry: FAIL plugin.store_error: {detail}")];
                    lines.push("doctor: FAIL [plugin.store_error]".to_owned());
                    return Err(CliError {
                        code: EXIT_VALIDATION,
                        message: format!("doctor 发现问题：plugin.store_error（{detail}）"),
                        hint: Some("先 add 安装，或按残留说明清理 grants.json 后重试".to_owned()),
                    });
                }
            };
            let status = store.grants_status(name).map_err(CliError::from_error)?;
            let granted_shown = status.granted;
            let denied_shown = status.denied;
            let unconfirmed = status.unconfirmed;
            let _ = &grants;
            let mut lines = vec![
                format!("name: {name}"),
                format!("version: {}", entry.current.version),
                format!("source: {}", entry.current.source),
                format!("digest: {}", entry.current.digest),
                format!("api: {}", entry.current.api),
                format!(
                    "capabilities requested: [{}]; granted: [{}]; denied: [{}]; unconfirmed: [{}]",
                    entry.current.capabilities.services.join(", "),
                    granted_shown.join(", "),
                    denied_shown.join(", "),
                    unconfirmed.join(", ")
                ),
                signature_line(
                    entry.current.signature_verified,
                    entry.current.signed_by.as_deref(),
                ),
                format!("enabled: {} (intent)", entry.enabled),
                "inactive: not started in this host session".to_owned(),
            ];
            let mut problems: Vec<String> = Vec::new();
            match store.verify_locked_artifact(name, &entry.current) {
                Ok(()) => lines.push("digest verified: ok".to_owned()),
                Err(e) => {
                    lines.push(format!("digest verified: FAIL {}: {e}", e.code()));
                    problems.push(e.code().to_owned());
                }
            }
            match store.check_locked_component(name, &entry.current) {
                Ok(iface) => {
                    lines.push(format!(
                        "component: ok imports=[{}] exports=[{}]",
                        iface.imports.join(", "),
                        iface.exports.join(", ")
                    ));
                }
                Err(e) => {
                    lines.push(format!("component: FAIL {}: {e}", e.code()));
                    problems.push(e.code().to_owned());
                }
            }
            let api_check = entry
                .current
                .api_range()
                .and_then(|range| check_api_compatibility(&range, store.host_api()));
            match api_check {
                Ok(()) => lines.push("api compatible: ok".to_owned()),
                Err(e) => {
                    lines.push(format!("api compatible: FAIL {}: {e}", e.code()));
                    problems.push(e.code().to_owned());
                }
            }
            for label in ["current", "previous"] {
                let record = if label == "current" {
                    Some(&entry.current)
                } else {
                    entry.previous.as_ref()
                };
                if let Some(record) = record {
                    match store.plugin_dir(name, &record.version) {
                        Err(e) => {
                            lines.push(format!("store dir {label}: FAIL {}: {e}", e.code()));
                            problems.push(e.code().to_owned());
                        }
                        Ok(dir) => {
                            if store.io_ref().exists(&dir) {
                                lines.push(format!("store dir {label}: ok"));
                            } else {
                                lines.push(format!(
                                    "store dir {label}: FAIL plugin.store_error: {}",
                                    dir.display()
                                ));
                                problems.push("plugin.store_error".to_owned());
                            }
                        }
                    }
                }
            }
            if problems.is_empty() {
                lines.push("doctor: ok".to_owned());
                Ok(lines)
            } else {
                lines.push(format!("doctor: FAIL [{}]", problems.join(", ")));
                Err(CliError {
                    code: EXIT_VALIDATION,
                    message: format!("doctor 发现问题：{}", problems.join(", ")),
                    hint: Some("按各行 FAIL 的机读码修复后重跑 doctor".to_owned()),
                })
            }
        }
        other => Err(CliError::usage(format!("未知命令：{other}"))),
    }
}

/// 验签状态文案：只有真实验签通过才写 verified（带 key id），否则 unverified。
pub fn signature_line(verified: bool, key_id: Option<&str>) -> String {
    if verified {
        format!("signature verified: key={}", key_id.unwrap_or("-"))
    } else {
        "signature unverified".to_owned()
    }
}

/// 把成功结果格式化成 CLI 输出行（供本地与 OCI 分发 CLI 共用）。
fn grants_lines(name: &str, status: &crate::grants::GrantsStatus) -> Vec<String> {
    vec![
        format!("name: {name}"),
        format!("capabilities requested: [{}]", status.requested.join(", ")),
        format!("capabilities granted: [{}]", status.granted.join(", ")),
        format!("capabilities denied: [{}]", status.denied.join(", ")),
        format!(
            "capabilities unconfirmed: [{}] (default denied until granted)",
            status.unconfirmed.join(", ")
        ),
    ]
}

/// 把成功结果格式化成 CLI 输出行（供本地与 OCI 分发 CLI 共用）。
pub fn outcome_lines(outcome: &Outcome) -> Vec<String> {
    let mut lines = vec![
        format!("name: {}", outcome.name),
        format!("version: {}", outcome.version),
        format!("digest matched: {}", outcome.digest),
        signature_line(outcome.signature_verified, outcome.signed_by.as_deref()),
        format!("enabled: {} (intent)", outcome.enabled),
        "inactive: not started in this host session".to_owned(),
        format!("api: {}", outcome.api),
        format!(
            "capabilities requested: [{}]",
            outcome.requested_services.join(", ")
        ),
        format!(
            "capabilities granted: [{}]",
            outcome.granted_services.join(", ")
        ),
        format!(
            "capabilities denied: [{}]",
            outcome.denied_services.join(", ")
        ),
        format!(
            "capabilities unconfirmed: [{}]",
            outcome.unconfirmed_services.join(", ")
        ),
    ];
    if outcome.grant_review_required {
        // 只列本次升级新增请求、且尚未授权的服务，避免与既有未授权项混淆。
        let pending: Vec<String> = outcome
            .newly_requested_services
            .iter()
            .filter(|svc| !outcome.granted_services.contains(svc))
            .cloned()
            .collect();
        lines.push(format!(
            "grant review required: [{}] (unconfirmed stays denied until granted)",
            pending.join(", ")
        ));
    }
    lines
}
