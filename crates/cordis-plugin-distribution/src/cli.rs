//! 宿主 `cordis` CLI：本地命令委托 `cordis_plugin_manager::cli`，`oci://` / `oci+http://` 命令走本 crate
//! 的拉取 → 验签 → 安装/升级链路；`push` 仅允许本地/隔离 registry（不对外发布）。
//!
//! 用法：
//! `cordis --store <DIR> [--host-api <VER>] [--trust-root <FILE>] [--registry-ca <FILE>] [--allow-unsigned] plugin <CMD> ...`
//!
//! 退出码：0 成功；2 用法；3 校验/验签/store；4 OCI 传输（网络/registry）；5 宿主 IO 写入失败。

use std::io::Write;
use std::path::{Path, PathBuf};

use cordis_plugin_manager::cli as manager_cli;
use cordis_plugin_manager::{
    check_api_compatibility, check_component, parse_manifest, ApiRange, HostApiVersion, HostIo,
    Store,
};

use crate::error::DistError;
use crate::flow::{install_indexed, pull_and_verify, pull_indexed, pull_install, pull_upgrade};
use crate::index::MarketIndex;
use crate::oci::OciClient;
use crate::reference::OciReference;
use crate::signature::{SignaturePolicy, TrustRoot, TrustedSignatures};
use crate::transport::{Transport, UreqTransport};

/// 默认宿主插件 API 版本：权威源上游 `cordis_wasm::CONTRACT_VERSION = 0.1.0`（M4 v1.1）。
pub const DEFAULT_HOST_API: &str = "0.1.0";
/// 退出码：用法错误。
pub const EXIT_USAGE: i32 = 2;

/// 运行一次 CLI（真实 stdout/stderr），返回退出码。
pub fn run(args: Vec<String>, io: Box<dyn HostIo>) -> i32 {
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    run_with(args, io, &mut out, &mut err)
}

fn is_oci_ref(arg: &str) -> bool {
    arg.starts_with("oci://") || arg.starts_with("oci+http://")
}

/// 在 `plugin` 子命令前缀之前注入 `--host-api <VER>`（全局参数须位于 plugin 之前）。
fn inject_host_api(mut args: Vec<String>, host_api: &str) -> Vec<String> {
    if args.iter().any(|a| a == "--host-api") {
        return args;
    }
    let pos = args
        .iter()
        .position(|a| a == "plugin")
        .unwrap_or(args.len());
    args.splice(pos..pos, ["--host-api".to_owned(), host_api.to_owned()]);
    args
}

fn subcommand(args: &[String]) -> Option<&str> {
    let pos = args.iter().position(|a| a == "plugin")?;
    args.get(pos + 1).map(String::as_str)
}

/// 可注入输出流的入口，便于确定性测试。
pub fn run_with<O: Write, E: Write>(
    args: Vec<String>,
    io: Box<dyn HostIo>,
    out: &mut O,
    err: &mut E,
) -> i32 {
    let wants_market = matches!(subcommand(&args), Some("search" | "show"));
    let has_index = args.iter().any(|a| a == "--index");
    let wants_rollback = subcommand(&args) == Some("rollback");
    if !args.iter().any(|a| is_oci_ref(a)) && !wants_market && !has_index && !wants_rollback {
        // 本地命令委托 manager CLI：未显式指定时注入权威默认宿主 API（0.1.0），
        // 保证 doctor/inspect 与 OCI 安装使用同一宿主 API 轴。
        let delegated = inject_host_api(args, DEFAULT_HOST_API);
        return manager_cli::run_with(delegated, io, out, err);
    }
    match execute_oci(args, io) {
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
                "用法：cordis --store <DIR> [--host-api <VER>] [--trust-root <FILE>] [--registry-ca <FILE>] [--index <FILE>] [--allow-unsigned] plugin <add oci://...|add <NAME>[@<VER>] --index <FILE>|upgrade <NAME> --from oci://...|upgrade <NAME>[@<VER>] --index <FILE>|verify oci://...|push <DIR> oci+http://...|search <QUERY> --index <FILE>|show <NAME> --index <FILE>>"
                    .to_owned(),
            ),
        }
    }

    fn from_dist(e: DistError) -> Self {
        let hint = match e.code() {
            "plugin.signature_missing" => {
                Some("manifest 需要合法签名；或显式加 --allow-unsigned 接受未验签（不推荐）".to_owned())
            }
            "plugin.signature_invalid" => {
                Some("manifest 或产物被篡改或签名不匹配；拒绝安装，旧版本与授权未改动".to_owned())
            }
            "plugin.signature_unknown_key" => {
                Some("把签名用的公钥加入宿主信任根（--trust-root），不要信任 manifest 自带公钥".to_owned())
            }
            "plugin.oci_digest_mismatch" => {
                Some("registry 返回字节与 digest 不符；可能被篡改或缓存损坏，拒绝安装并保留旧状态".to_owned())
            }
            "plugin.oci_pull_failed" | "plugin.oci_push_failed" => {
                Some("检查 registry 是否可达、仓库与 tag 是否存在、TLS/CA 是否匹配后重试；失败不改动 store".to_owned())
            }
            "plugin.oci_push_refused" => {
                Some("推送只允许本地/隔离 registry（loopback/私网）；禁止对外发布".to_owned())
            }
            "plugin.oci_invalid_reference" => {
                Some("OCI 引用形如 oci://host:port/repo:tag（https）或 oci+http://（仅本地/隔离）".to_owned())
            }
            "plugin.trust_root_invalid" => {
                Some("信任根为 JSON：{\"keys\":[{\"id\":\"...\",\"scheme\":\"ed25519\",\"public_key\":\"<64 hex>\"}]}".to_owned())
            }
            "plugin.oci_ca_invalid" => {
                Some("--registry-ca 需要 PEM 格式的 CA 证书（本地隔离 registry 的私有 CA）".to_owned())
            }
            "plugin.component_invalid" => {
                Some("产物必须是合法 WebAssembly component（不是 core module）".to_owned())
            }
            "plugin.index_invalid" | "plugin.index_identity_mismatch" | "plugin.index_digest_mismatch" => {
                Some("检查静态索引 JSON：schema_version=1、插件名/版本唯一、digest/oci/api/capabilities 合法".to_owned())
            }
            "plugin.grant_required" => {
                Some("升级新增能力未显式授权（fail-closed）：先 grant <NAME> <CAPABILITY> 后重试 upgrade".to_owned())
            }
            "plugin.write_failed" => {
                Some("解除文件占用或修复 store 权限后重试".to_owned())
            }
            _ => Some("按机读错误码修复后重试".to_owned()),
        };
        Self {
            code: e.exit_code(),
            message: format!("{}: {e}", e.code()),
            hint,
        }
    }
}

struct Globals {
    store_dir: Option<String>,
    host_api: String,
    trust_root_path: Option<String>,
    registry_ca_path: Option<String>,
    index_path: Option<String>,
    allow_unsigned: bool,
}

fn execute_oci(args: Vec<String>, io: Box<dyn HostIo>) -> Result<Vec<String>, CliError> {
    let mut idx = 0;
    let mut g = Globals {
        store_dir: None,
        host_api: DEFAULT_HOST_API.to_owned(),
        trust_root_path: None,
        registry_ca_path: None,
        index_path: None,
        allow_unsigned: false,
    };
    while idx < args.len() {
        match args[idx].as_str() {
            "--store" => {
                idx += 1;
                g.store_dir = Some(
                    args.get(idx)
                        .cloned()
                        .ok_or_else(|| CliError::usage("--store 缺少目录"))?,
                );
            }
            "--host-api" => {
                idx += 1;
                g.host_api = args
                    .get(idx)
                    .cloned()
                    .ok_or_else(|| CliError::usage("--host-api 缺少版本"))?;
            }
            "--trust-root" => {
                idx += 1;
                g.trust_root_path = Some(
                    args.get(idx)
                        .cloned()
                        .ok_or_else(|| CliError::usage("--trust-root 缺少文件"))?,
                );
            }
            "--registry-ca" => {
                idx += 1;
                g.registry_ca_path = Some(
                    args.get(idx)
                        .cloned()
                        .ok_or_else(|| CliError::usage("--registry-ca 缺少文件"))?,
                );
            }
            "--index" => {
                if g.index_path.is_some() {
                    return Err(CliError::usage("--index 只能指定一次"));
                }
                idx += 1;
                g.index_path = Some(
                    args.get(idx)
                        .cloned()
                        .filter(|p| !p.starts_with("--"))
                        .ok_or_else(|| CliError::usage("--index 缺少文件"))?,
                );
            }
            "--allow-unsigned" => g.allow_unsigned = true,
            "plugin" => break,
            other => return Err(CliError::usage(format!("未知全局参数：{other}"))),
        }
        idx += 1;
    }
    if args.get(idx).map(String::as_str) != Some("plugin") {
        return Err(CliError::usage("缺少 plugin 子命令前缀"));
    }
    idx += 1;
    let cmd = args
        .get(idx)
        .cloned()
        .ok_or_else(|| CliError::usage("缺少命令"))?;
    let mut rest = args[idx + 1..].to_vec();
    // --index 可放在命令两侧；先摘掉参数，避免把文件名误当作插件名。
    if let Some(pos) = rest.iter().position(|a| a == "--index") {
        if g.index_path.is_some() {
            return Err(CliError::usage("--index 只能指定一次"));
        }
        let path = rest
            .get(pos + 1)
            .filter(|p| !p.starts_with("--"))
            .cloned()
            .ok_or_else(|| CliError::usage("--index 缺少文件"))?;
        g.index_path = Some(path);
        rest.drain(pos..=pos + 1);
        if rest.iter().any(|a| a == "--index") {
            return Err(CliError::usage("--index 只能指定一次"));
        }
    }
    if g.index_path.is_some() && !matches!(cmd.as_str(), "search" | "show" | "add" | "upgrade") {
        return Err(CliError::usage("此命令不支持 --index"));
    }

    // TLS：给了 --registry-ca 就注入私有 CA 并禁用系统根；否则用系统根证书。
    let ca_pem = match &g.registry_ca_path {
        Some(path) => {
            let bytes = io.read(Path::new(path)).map_err(|e| {
                CliError::from_dist(DistError::RegistryCaInvalid(format!(
                    "读取 {path} 失败：{e}"
                )))
            })?;
            Some(String::from_utf8(bytes).map_err(|_| {
                CliError::from_dist(DistError::RegistryCaInvalid(
                    "registry CA 不是合法 UTF-8 PEM".to_owned(),
                ))
            })?)
        }
        None => None,
    };
    let transport = match ca_pem {
        Some(pem) => UreqTransport::with_ca_pem(pem),
        None => UreqTransport::new(),
    };
    let client = OciClient::new(transport);

    if matches!(cmd.as_str(), "search" | "show") {
        let index_path = g
            .index_path
            .clone()
            .ok_or_else(|| CliError::usage(format!("{cmd} 需要 --index <FILE>")))?;
        let index = load_index(io.as_ref(), &index_path)?;
        return if cmd == "search" {
            let query = rest
                .iter()
                .find(|a| !a.starts_with("--"))
                .map(String::as_str)
                .unwrap_or("");
            let hits = index.search(query);
            if hits.is_empty() {
                Ok(vec!["(no matching plugins)".to_owned()])
            } else {
                Ok(hits
                    .iter()
                    .map(|p| {
                        let versions: Vec<String> =
                            p.versions.iter().map(|v| v.version.clone()).collect();
                        format!(
                            "{} versions=[{}] description={} oci={}",
                            p.name,
                            versions.join(", "),
                            p.description,
                            index
                                .resolve(&p.name, None)
                                .map(|v| v.oci.as_str())
                                .unwrap_or("-")
                        )
                    })
                    .collect())
            }
        } else {
            let name = rest
                .iter()
                .find(|a| !a.starts_with("--"))
                .ok_or_else(|| CliError::usage("show 缺少 <NAME>"))?;
            let plugin = index.get(name).ok_or_else(|| {
                CliError::from_dist(DistError::IndexInvalid(format!("索引中没有插件 {name}")))
            })?;
            let mut lines = vec![
                format!("name: {}", plugin.name),
                format!("description: {}", plugin.description),
                format!("keywords: [{}]", plugin.keywords.join(", ")),
                format!(
                    "versions: [{}]",
                    plugin
                        .versions
                        .iter()
                        .map(|v| v.version.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ];
            for v in &plugin.versions {
                lines.push(format!(
                    "version {}: oci={} digest={} api={} services=[{}]",
                    v.version,
                    v.oci,
                    v.digest,
                    v.api,
                    v.capabilities.services.join(", ")
                ));
            }
            Ok(lines)
        };
    }

    if cmd == "push" {
        return push_command(&rest, &client, io.as_ref());
    }

    if cmd == "rollback" {
        let [name] = rest.as_slice() else {
            return Err(CliError::usage("rollback 需要 <NAME>"));
        };
        let root = g
            .store_dir
            .ok_or_else(|| CliError::usage("rollback 需要 --store <DIR>"))?;
        let host_api =
            HostApiVersion::parse(&g.host_api).map_err(|e| CliError::from_dist(e.into()))?;
        let trust_root = g
            .trust_root_path
            .as_deref()
            .map(|path| load_trust_root(io.as_ref(), path))
            .transpose()?;
        let mut store = Store::new(PathBuf::from(root), io, host_api)
            .map_err(|e| CliError::from_dist(e.into()))?;
        if let Some(trust_root) = trust_root {
            store = store.with_signature_verifier(Box::new(TrustedSignatures::new(
                trust_root,
                SignaturePolicy::Optional,
            )));
        }
        let outcome = store
            .rollback(name)
            .map_err(|e| CliError::from_dist(e.into()))?;
        return Ok(manager_cli::outcome_lines(&outcome));
    }

    let trust_root = match &g.trust_root_path {
        Some(path) => load_trust_root(io.as_ref(), path)?,
        None if g.allow_unsigned => TrustRoot::default(),
        None => return Err(CliError::usage("OCI 命令需要 --trust-root <FILE>")),
    };
    let policy = if g.allow_unsigned {
        SignaturePolicy::Optional
    } else {
        SignaturePolicy::Required
    };

    match cmd.as_str() {
        "add" | "upgrade" => {
            let root = g
                .store_dir
                .clone()
                .ok_or_else(|| CliError::usage(format!("{cmd} 需要 --store <DIR>")))?;
            let host_api =
                HostApiVersion::parse(&g.host_api).map_err(|e| CliError::from_dist(e.into()))?;
            if let Some(index_path) = &g.index_path {
                let [spec] = rest.as_slice() else {
                    return Err(CliError::usage(format!(
                        "{cmd} --index 需要 <NAME>[@<VER>]，不可混用 --from"
                    )));
                };
                if spec.starts_with("--") || is_oci_ref(spec) {
                    return Err(CliError::usage(format!(
                        "{cmd} --index 需要 <NAME>[@<VER>]"
                    )));
                }
                let index = load_index(io.as_ref(), index_path)?;
                let (reference, verified) =
                    pull_indexed(&client, &index, spec, &trust_root, policy)
                        .map_err(CliError::from_dist)?;
                let store = Store::new(PathBuf::from(root), io, host_api)
                    .map_err(|e| CliError::from_dist(e.into()))?;
                if cmd == "add" {
                    let outcome = install_indexed(&store, &reference, &verified)
                        .map_err(CliError::from_dist)?;
                    return match outcome {
                        Some(outcome) => Ok(manager_cli::outcome_lines(&outcome)),
                        None => Ok(vec![format!(
                            "already installed: {}@{}",
                            verified.manifest.name, verified.manifest.version
                        )]),
                    };
                }
                let outcome = store
                    .upgrade_bytes(
                        &verified.manifest.name,
                        &reference.original,
                        &verified.pulled.manifest_yaml,
                        &verified.pulled.package_yaml,
                        &verified.pulled.wasm,
                        verified.signature,
                    )
                    .map_err(|e| CliError::from_dist(e.into()))?;
                return Ok(manager_cli::outcome_lines(&outcome));
            }

            let store = Store::new(PathBuf::from(root), io, host_api)
                .map_err(|e| CliError::from_dist(e.into()))?;
            let outcome = match (cmd.as_str(), rest.as_slice()) {
                ("add", [source]) if is_oci_ref(source) => {
                    let reference = OciReference::parse(source).map_err(CliError::from_dist)?;
                    pull_install(&client, &reference, &trust_root, policy, &store, None)
                }
                ("upgrade", [name, flag, source]) if flag == "--from" && is_oci_ref(source) => {
                    let reference = OciReference::parse(source).map_err(CliError::from_dist)?;
                    pull_upgrade(&client, name, &reference, &trust_root, policy, &store, None)
                }
                ("add", _) => {
                    return Err(CliError::usage(
                        "add 需要 oci:// 引用，或用 --index 指定静态索引",
                    ))
                }
                _ => {
                    return Err(CliError::usage(
                        "upgrade 需要 <NAME> --from oci://...，或用 --index 指定静态索引",
                    ))
                }
            };
            Ok(manager_cli::outcome_lines(
                &outcome.map_err(CliError::from_dist)?,
            ))
        }
        "verify" => {
            let source = rest
                .iter()
                .find(|a| is_oci_ref(a))
                .ok_or_else(|| CliError::usage("verify 需要 oci:// 引用"))?;
            let reference = OciReference::parse(source).map_err(CliError::from_dist)?;
            let verified = pull_and_verify(&client, &reference, &trust_root, policy)
                .map_err(CliError::from_dist)?;
            let host_api =
                HostApiVersion::parse(&g.host_api).map_err(|e| CliError::from_dist(e.into()))?;
            let package_api = ApiRange::parse(&verified.manifest.api)
                .map_err(|e| CliError::from_dist(e.into()))?;
            check_api_compatibility(&package_api, &host_api)
                .map_err(|e| CliError::from_dist(e.into()))?;
            let line = manager_cli::signature_line(
                verified.signature.verified,
                verified.signature.key_id.as_deref(),
            );
            Ok(vec![
                format!("name: {}", verified.manifest.name),
                format!("version: {}", verified.manifest.version),
                format!("digest: {}", verified.manifest.digest),
                format!("api: {}", verified.manifest.api),
                format!(
                    "component imports: [{}]",
                    verified.component.imports.join(", ")
                ),
                format!(
                    "component exports: [{}]",
                    verified.component.exports.join(", ")
                ),
                "component: ok".to_owned(),
                line,
                "inactive: not started in this host session".to_owned(),
                "not installed (verify only)".to_owned(),
            ])
        }
        other => Err(CliError::usage(format!("OCI 模式不支持命令：{other}"))),
    }
}

/// `plugin push <SOURCE_DIR> <oci...>`：把本地**已签名**包原样上传到本地/隔离 registry
/// （不签名、不对外发布、不改 store）。
fn push_command<T: Transport>(
    rest: &[String],
    client: &OciClient<T>,
    io: &dyn HostIo,
) -> Result<Vec<String>, CliError> {
    let source_ref = rest
        .iter()
        .find(|a| is_oci_ref(a))
        .ok_or_else(|| CliError::usage("push 需要 oci:// 或 oci+http:// 引用"))?;
    let source_dir = rest
        .iter()
        .find(|a| !is_oci_ref(a) && !a.starts_with("--"))
        .ok_or_else(|| CliError::usage("push 缺少 <SOURCE_DIR>"))?;
    let reference = OciReference::parse(source_ref).map_err(CliError::from_dist)?;
    // 先拒非本地/私网目标，再读/校验本地包（目标策略优先于包内检查）。
    if !crate::reference::is_local_or_isolated(&reference.registry) {
        return Err(CliError::from_dist(DistError::PushRefused(format!(
            "只允许推送到本地/隔离 registry（loopback/私网）：{}",
            reference.registry
        ))));
    }
    let manifest_bytes = io
        .read(&PathBuf::from(source_dir).join("manifest.yaml"))
        .map_err(|e| CliError::from_dist(e.into()))?;
    let text = std::str::from_utf8(&manifest_bytes).map_err(|_| {
        CliError::from_dist(DistError::ManifestInvalid(
            "manifest.yaml 不是合法 UTF-8".to_owned(),
        ))
    })?;
    let package_bytes = io
        .read(&PathBuf::from(source_dir).join(cordis_plugin_manager::PACKAGE_FILE))
        .map_err(|e| CliError::from_dist(e.into()))?;
    let package_text = std::str::from_utf8(&package_bytes).map_err(|_| {
        CliError::from_dist(DistError::ManifestInvalid(
            "cordis-package.yaml 不是合法 UTF-8".to_owned(),
        ))
    })?;
    let parsed = parse_manifest(text, package_text).map_err(|e| CliError::from_dist(e.into()))?;
    let manifest = parsed.manifest;
    let artifact = io
        .read(&PathBuf::from(source_dir).join(&manifest.entry))
        .map_err(|e| CliError::from_dist(e.into()))?;
    // 推前同样做本地 digest 与组件静态检查，避免把坏包送上 registry。
    let expected = manifest
        .artifact_digest()
        .map_err(|e| CliError::from_dist(e.into()))?;
    expected
        .verify(&artifact)
        .map_err(|e| CliError::from_dist(e.into()))?;
    check_component(&artifact).map_err(|e| CliError::from_dist(e.into()))?;
    let manifest_digest = client
        .push(&reference, &manifest_bytes, &package_bytes, &artifact)
        .map_err(CliError::from_dist)?;
    Ok(vec![
        format!("name: {}", manifest.name),
        format!("version: {}", manifest.version),
        format!("oci ref: {}", reference.original),
        format!("manifest digest: {manifest_digest}"),
        format!(
            "signature: {}",
            if manifest.signature.is_some() {
                "present (uploaded as-is; host does not sign)"
            } else {
                "absent"
            }
        ),
        "local/isolated registry only: no public publish".to_owned(),
    ])
}

fn load_index(io: &dyn HostIo, path: &str) -> Result<MarketIndex, CliError> {
    let bytes = io.read(Path::new(path)).map_err(|e| {
        CliError::from_dist(DistError::IndexInvalid(format!("读取 {path} 失败：{e}")))
    })?;
    let text = std::str::from_utf8(&bytes).map_err(|_| {
        CliError::from_dist(DistError::IndexInvalid("索引不是合法 UTF-8".to_owned()))
    })?;
    MarketIndex::parse(text).map_err(CliError::from_dist)
}

fn load_trust_root(io: &dyn HostIo, path: &str) -> Result<TrustRoot, CliError> {
    let bytes = io.read(Path::new(path)).map_err(|e| {
        CliError::from_dist(DistError::TrustRootInvalid(format!(
            "读取 {path} 失败：{e}"
        )))
    })?;
    let text = std::str::from_utf8(&bytes).map_err(|_| {
        CliError::from_dist(DistError::TrustRootInvalid(
            "信任根不是合法 UTF-8".to_owned(),
        ))
    })?;
    TrustRoot::from_json_str(text).map_err(CliError::from_dist)
}
