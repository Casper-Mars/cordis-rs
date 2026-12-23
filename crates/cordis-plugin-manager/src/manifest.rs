//! 插件包 manifest：issue #6 九字段、结构校验与未知字段保留。
//!
//! 与 `docs/plugin-distribution.md` §2.4 同源。`signature` 只做结构保留，
//! **不做真实签名验签**；`config_schema` 只做结构保留，未接 `cordis-core` schema 引擎（D9）。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::digest::Digest;
use crate::error::Error;
use crate::version::{ApiRange, PluginVersion};

/// 首期唯一接受的插件运行时形态。
pub const SUPPORTED_RUNTIME: &str = "wasm-component";

/// 分发侧车文件名（config_schema / digest / signature 从运行时 manifest 移到这里）。
pub const PACKAGE_FILE: &str = "cordis-package.yaml";
/// 运行时 manifest（上游 M4 v1.1 闭集九字段）。
pub const RUNTIME_FIELDS: [&str; 9] = [
    "manifest",
    "name",
    "version",
    "runtime",
    "api",
    "entry",
    "subscribe",
    "emit",
    "capabilities",
];
/// 侧车字段。
pub const PACKAGE_FIELDS: [&str; 5] = ["name", "version", "digest", "signature", "config_schema"];
/// 上游 M4 v1.1 能力闭集。
pub const RUNTIME_CAPABILITIES: [&str; 4] = ["log", "timer", "effect", "event"];

/// manifest 的 `capabilities` 段：只是插件的**请求**，不是授权（授权归宿主）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Capabilities {
    /// 请求使用的宿主服务名。
    #[serde(default)]
    pub services: Vec<String>,
    /// 请求的网络访问目标；首期不做授权。
    #[serde(default)]
    pub net: Vec<String>,
    /// 请求的文件系统路径；首期不做授权。
    #[serde(default)]
    pub fs: Vec<String>,
}

/// 插件包 manifest（九字段，字节面不做签名验签与授权）。
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Manifest {
    /// 插件名；同时用于本地 store 子目录名，故禁止路径分隔符与 `..`。
    pub name: String,
    /// 插件自身语义化版本（与 `api` 是两条独立版本轴）。
    pub version: String,
    /// 插件运行时形态；首期只接受 `wasm-component`。
    pub runtime: String,
    /// 可兼容的宿主插件 API 版本范围（如 `>=0.2 <0.3`），只与 WIT 插件 API 轴比对。
    pub api: String,
    /// 包目录内的单个 `.wasm` 文件名（禁止路径分隔符与 `..`）。
    pub entry: String,
    /// 权限请求；未授权。
    #[serde(default)]
    pub capabilities: Capabilities,
    /// 配置 schema 原样保留，未接内核 schema 引擎。
    #[serde(default)]
    pub config_schema: Option<serde_yaml::Value>,
    /// 产物 sha256 digest（`sha256:<64 位十六进制>`）。
    pub digest: String,
    /// 签名字段原样保留；**未做真实验签，不得据此宣称已验签**。
    #[serde(default)]
    pub signature: Option<String>,
}

/// `signature` 字段的显式状态。本 crate 不含验签器，任何签名值都不视为已验证。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureStatus {
    /// manifest 未提供 `signature` 字段。
    Absent,
    /// manifest 提供了 `signature`，但无验签器，保持未验签（不得宣称已验证）。
    UnverifiedNoVerifier,
}

impl Manifest {
    /// 显式报告签名状态；存在签名不会隐式通过验签。
    pub fn signature_status(&self) -> SignatureStatus {
        match self.signature.as_deref() {
            None => SignatureStatus::Absent,
            Some(_) => SignatureStatus::UnverifiedNoVerifier,
        }
    }

    /// 解析插件自身版本轴。
    pub fn plugin_version(&self) -> Result<PluginVersion, Error> {
        PluginVersion::parse(&self.version)
    }

    /// 解析宿主插件 API 兼容范围轴。
    pub fn api_range(&self) -> Result<ApiRange, Error> {
        ApiRange::parse(&self.api)
    }

    /// 解析并规范化产物 digest。
    pub fn artifact_digest(&self) -> Result<Digest, Error> {
        Digest::parse(&self.digest)
    }
}

/// 解析结果：已校验的 manifest + 原样保留的未知字段（供 doctor 告警）。
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedManifest {
    /// 九字段 manifest。
    pub manifest: Manifest,
    /// 未在九字段中的键与原值，按 key 排序保留。
    pub unknown_fields: BTreeMap<String, serde_yaml::Value>,
}

/// 解析后的运行时 manifest（上游 M4 v1.1 闭集九字段视图）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeManifest {
    /// 格式版本（恒为 1）。
    pub manifest: i64,
    /// 插件名。
    pub name: String,
    /// 插件版本。
    pub version: String,
    /// 运行时形态（恒为 wasm-component）。
    pub runtime: String,
    /// 宿主插件 API 范围。
    pub api: String,
    /// 组件入口文件名。
    pub entry: String,
    /// 订阅事件。
    pub subscribe: Vec<String>,
    /// 发出事件。
    pub emit: Vec<String>,
    /// 请求能力（闭集 log/timer/effect/event）。
    pub capabilities: Vec<String>,
}

/// 解析后的分发侧车（cordis-package.yaml）。
#[derive(Debug, Clone, PartialEq)]
pub struct PackageSidecar {
    /// 插件名（须与运行时 manifest 一致）。
    pub name: String,
    /// 插件版本（须与运行时 manifest 一致）。
    pub version: String,
    /// 产物 sha256 digest。
    pub digest: String,
    /// 签名（可选，只保留结论，由 distribution 真实验签）。
    pub signature: Option<String>,
    /// 配置 schema（原样保留）。
    pub config_schema: Option<serde_yaml::Value>,
}

fn string_list(value: Option<&serde_yaml::Value>, field: &str) -> Result<Vec<String>, Error> {
    match value {
        None | Some(serde_yaml::Value::Null) => Ok(Vec::new()),
        Some(serde_yaml::Value::Sequence(seq)) => {
            let mut out = Vec::new();
            for item in seq {
                let Some(text) = item.as_str() else {
                    return Err(Error::Manifest(format!("{field} 必须是字符串列表")));
                };
                if text.is_empty() || out.iter().any(|x| x == text) {
                    return Err(Error::Manifest(format!("{field} 条目为空或重复：{text}")));
                }
                out.push(text.to_owned());
            }
            Ok(out)
        }
        Some(_) => Err(Error::Manifest(format!("{field} 必须是字符串列表"))),
    }
}

fn require_str<'a>(
    map: &'a serde_yaml::Mapping,
    field: &str,
    file: &str,
) -> Result<&'a str, Error> {
    map.get(serde_yaml::Value::String(field.to_owned()))
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::Manifest(format!("{file} 缺少必填字段 {field} 或类型不是字符串")))
}

/// 严格解析上游 M4 v1.1 运行时 manifest（闭集九字段；未知字段与 provides/requires 拒收）。
pub fn parse_runtime_manifest(text: &str) -> Result<RuntimeManifest, Error> {
    let value: serde_yaml::Value = serde_yaml::from_str(text)
        .map_err(|e| Error::Manifest(format!("manifest.yaml YAML 解析失败：{e}")))?;
    let map = value
        .as_mapping()
        .ok_or_else(|| Error::Manifest("manifest.yaml 顶层必须是映射".to_owned()))?;
    for key in map.keys() {
        let Some(key) = key.as_str() else {
            return Err(Error::Manifest(
                "manifest.yaml 字段名必须是字符串".to_owned(),
            ));
        };
        if key == "provides" || key == "requires" {
            return Err(Error::Manifest(format!(
                "运行时 manifest 不接受 `{key}`（M4 v1.1 已删除；服务从组件类型推导）"
            )));
        }
        if !RUNTIME_FIELDS.contains(&key) {
            return Err(Error::Manifest(format!(
                "运行时 manifest 未知字段 `{key}`（M4 v1.1 闭集：{}）",
                RUNTIME_FIELDS.join(", ")
            )));
        }
    }
    let manifest = match map.get(serde_yaml::Value::String("manifest".to_owned())) {
        Some(serde_yaml::Value::Number(n)) if n.as_i64() == Some(1) => 1,
        Some(other) => {
            return Err(Error::Manifest(format!(
                "manifest 格式版本必须为整数 1，实得 {other:?}"
            )))
        }
        None => {
            return Err(Error::Manifest(
                "缺少必填字段 manifest（必须为 1）".to_owned(),
            ))
        }
    };
    let name = require_str(map, "name", "manifest.yaml")?.to_owned();
    let version = require_str(map, "version", "manifest.yaml")?.to_owned();
    let runtime = require_str(map, "runtime", "manifest.yaml")?.to_owned();
    let api = require_str(map, "api", "manifest.yaml")?.to_owned();
    let entry = require_str(map, "entry", "manifest.yaml")?.to_owned();
    let subscribe = string_list(
        map.get(serde_yaml::Value::String("subscribe".to_owned())),
        "subscribe",
    )?;
    let emit = string_list(
        map.get(serde_yaml::Value::String("emit".to_owned())),
        "emit",
    )?;
    let capabilities = match map.get(serde_yaml::Value::String("capabilities".to_owned())) {
        None | Some(serde_yaml::Value::Null) => Vec::new(),
        Some(serde_yaml::Value::Sequence(seq)) => {
            let mut caps = Vec::new();
            for item in seq {
                let Some(word) = item.as_str() else {
                    return Err(Error::Manifest("capabilities 必须是能力词列表".to_owned()));
                };
                if !RUNTIME_CAPABILITIES.contains(&word) {
                    return Err(Error::Manifest(format!(
                        "capabilities 含非闭集能力 `{word}`（只接受 log/timer/effect/event）"
                    )));
                }
                if caps.iter().any(|c| c == word) {
                    return Err(Error::Manifest(format!("capabilities 重复：{word}")));
                }
                caps.push(word.to_owned());
            }
            caps
        }
        Some(_) => return Err(Error::Manifest("capabilities 必须是能力词列表".to_owned())),
    };
    Ok(RuntimeManifest {
        manifest,
        name,
        version,
        runtime,
        api,
        entry,
        subscribe,
        emit,
        capabilities,
    })
}

/// 严格解析分发侧车 `cordis-package.yaml`。
pub fn parse_package_sidecar(text: &str) -> Result<PackageSidecar, Error> {
    let value: serde_yaml::Value = serde_yaml::from_str(text)
        .map_err(|e| Error::Manifest(format!("cordis-package.yaml YAML 解析失败：{e}")))?;
    let map = value
        .as_mapping()
        .ok_or_else(|| Error::Manifest("cordis-package.yaml 顶层必须是映射".to_owned()))?;
    for key in map.keys() {
        let Some(key) = key.as_str() else {
            return Err(Error::Manifest(
                "cordis-package.yaml 字段名必须是字符串".to_owned(),
            ));
        };
        if !PACKAGE_FIELDS.contains(&key) {
            return Err(Error::Manifest(format!(
                "cordis-package.yaml 未知字段 `{key}`（闭集：{}）",
                PACKAGE_FIELDS.join(", ")
            )));
        }
    }
    let name = require_str(map, "name", "cordis-package.yaml")?.to_owned();
    let version = require_str(map, "version", "cordis-package.yaml")?.to_owned();
    let digest = require_str(map, "digest", "cordis-package.yaml")?.to_owned();
    let signature = match map.get(serde_yaml::Value::String("signature".to_owned())) {
        None | Some(serde_yaml::Value::Null) => None,
        Some(serde_yaml::Value::String(sig)) => Some(sig.clone()),
        Some(_) => return Err(Error::Manifest("signature 必须是字符串".to_owned())),
    };
    let config_schema = map
        .get(serde_yaml::Value::String("config_schema".to_owned()))
        .cloned();
    Ok(PackageSidecar {
        name,
        version,
        digest,
        signature,
        config_schema,
    })
}

/// 解析「运行时 manifest.yaml + 侧车 cordis-package.yaml」并做结构校验；name/version 必须一致。
pub fn parse_manifest(runtime_text: &str, sidecar_text: &str) -> Result<ParsedManifest, Error> {
    let runtime = parse_runtime_manifest(runtime_text)?;
    let sidecar = parse_package_sidecar(sidecar_text)?;
    if runtime.name != sidecar.name {
        return Err(Error::Manifest(format!(
            "侧车 name={} 与运行时 manifest name={} 不一致",
            sidecar.name, runtime.name
        )));
    }
    if runtime.version != sidecar.version {
        return Err(Error::Manifest(format!(
            "侧车 version={} 与运行时 manifest version={} 不一致",
            sidecar.version, runtime.version
        )));
    }
    let manifest = Manifest {
        name: runtime.name,
        version: runtime.version,
        runtime: runtime.runtime,
        api: runtime.api,
        entry: runtime.entry,
        capabilities: Capabilities {
            services: runtime.capabilities,
            net: Vec::new(),
            fs: Vec::new(),
        },
        config_schema: sidecar.config_schema,
        digest: sidecar.digest,
        signature: sidecar.signature,
    };
    validate_manifest(&manifest)?;
    Ok(ParsedManifest {
        manifest,
        unknown_fields: BTreeMap::new(),
    })
}

/// 校验 manifest 的字段形状与三条值轴（不执行包内代码，不做验签/授权）。
pub fn validate_manifest(manifest: &Manifest) -> Result<(), Error> {
    validate_name(&manifest.name)?;
    if manifest.runtime != SUPPORTED_RUNTIME {
        return Err(Error::Manifest(format!(
            "runtime 只支持 {SUPPORTED_RUNTIME}：{}",
            manifest.runtime
        )));
    }
    validate_entry(&manifest.entry)?;
    manifest.plugin_version()?;
    manifest.api_range()?;
    manifest.artifact_digest()?;
    if !manifest.capabilities.net.is_empty() || !manifest.capabilities.fs.is_empty() {
        return Err(Error::Manifest(
            "capabilities net/fs 在 #5/M4 不授 WASI 前未支持（运行时 manifest 只接受 log/timer/effect/event）"
                .to_owned(),
        ));
    }
    for entry in &manifest.capabilities.services {
        if !RUNTIME_CAPABILITIES.contains(&entry.as_str()) {
            return Err(Error::Manifest(format!(
                "capabilities 含非闭集能力：{entry}（只接受 log/timer/effect/event）"
            )));
        }
    }
    Ok(())
}

/// 插件名需可作为 store 单个目录名：字母/数字开头，其余仅字母、数字、`_`、`-`、`.`，
/// 且不含路径分隔符、冒号、空白、尾点、`..` 或 Windows 保留设备名。
fn validate_name(name: &str) -> Result<(), Error> {
    let first = name
        .chars()
        .next()
        .ok_or_else(|| Error::Manifest("name 不能为空".to_owned()))?;
    if !first.is_ascii_alphanumeric()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        || !is_safe_segment(name)
    {
        return Err(Error::Manifest(format!(
            "name 不是安全的 store 目录名：{name}"
        )));
    }
    Ok(())
}

/// `entry` 必须是包目录内的单个安全 `.wasm` 文件名。
fn validate_entry(entry: &str) -> Result<(), Error> {
    if !entry.ends_with(".wasm") || !is_safe_segment(entry) {
        return Err(Error::Manifest(format!(
            "entry 必须是包目录内单个安全 .wasm 文件名：{entry}"
        )));
    }
    Ok(())
}

/// 单个目录/文件名段的安全口径（Windows 与 POSIX 取交集，阻断盘符、UNC、ADS、尾点/尾空格）。
fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.starts_with('.')
        && !seg.ends_with('.')
        && !seg.contains("..")
        && !seg.contains(':')
        && !seg
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\'))
        && !is_windows_reserved_basename(seg)
}

/// Windows 保留设备名（含带扩展名形式，如 `CON.wasm`），不区分大小写。
pub(crate) fn is_windows_reserved_basename(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}
