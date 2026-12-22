//! 插件清单 `manifest.yaml` 的解析与字段校验（M4 方案 §6.1 / §7.2）。
//!
//! 字段逐条对齐 §6.1 的表（v1.1）：`manifest` / `name` / `version` / `runtime` / `api` / `entry` /
//! `subscribe` / `emit` / `capabilities`；`provides` / `requires` 已在 v1.1 删除（服务从组件类型推导）。
//!
//! **清单是安全边界**（§6.1）：未知字段**拒收**（不是保留），`manifest` / `runtime` 是闭集，
//! `entry` 不能跳出清单所在目录。所有清单侧失败统一是 `wasm.manifest`，`message` 里带清单路径、
//! 字段名与期望值（§7.5 的「消息里必须有什么」）。
//!
//! YAML 解析复用 `cordis_loader::yaml`（与 loader 同一份 `yaml-rust2` 与同一套 1 基行列位置）：
//! 解析失败（含 `!!js`）在这里同样归 `wasm.manifest`。

use std::fmt;
use std::path::{Component, Path};

use cordis_core::{CordisError, ErrorCode};
use cordis_loader::value::ConfigValue;
use cordis_loader::{yaml::parse_entry_yaml, yaml::Document};
use semver::{Version, VersionReq};

use crate::capability::Capability;

/// 清单文件名（§5.7：读 `<dir>/manifest.yaml`）。
pub const MANIFEST_FILE: &str = "manifest.yaml";

/// 清单格式版本：本期只能是 `1`（§6.1；别的值报 `wasm.manifest`）。
pub const MANIFEST_FORMAT_VERSION: i64 = 1;

/// `runtime` 的闭集取值：本期只能是 `wasm-component`（§6.1）。
pub const RUNTIME_WASM_COMPONENT: &str = "wasm-component";

/// 清单里认识的字段（v1.1 的九个，§6.1）：未知字段拒收。
const KNOWN_FIELDS: [&str; 9] = [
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

/// 插件清单（§6.1）：解析 + 校验后的形态。
///
/// `provides` / `requires` 不在这里：v1.1 起服务从组件 import / export 类型推导（D-M4-23）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// 插件名：进 fiber 名、日志 label、注册表键（非空、≤ 64 字符、`[A-Za-z0-9._-]`）。
    pub name: String,
    /// 插件自身版本（semver；只用于观察与热换判定，不参与兼容性判断）。
    pub version: Version,
    /// `runtime`：本期恒为 [`RUNTIME_WASM_COMPONENT`]。
    pub runtime: String,
    /// 清单 `api` 的原文（如 `>=0.1.0 <0.2.0`；消息里给「插件要求范围」用）。
    pub api_range: String,
    /// 解析后的 `api` 范围（与宿主 [`crate::CONTRACT_VERSION`] 比对，§6.5）。
    pub api: VersionReq,
    /// 组件入口：相对清单所在目录、不跳出该目录、`.wasm` 结尾（§6.1）。
    pub entry: String,
    /// 订阅的事件名（缺省 `[]`；名字要在宿主事件表里）。
    pub subscribe: Vec<String>,
    /// 会发出的事件名（缺省 `[]`；名字要在宿主事件表里）。
    pub emit: Vec<String>,
    /// 用到的宿主能力（缺省 `[]`；`log` / `timer` / `effect` / `event`）。
    pub capabilities: Vec<Capability>,
}

impl Manifest {
    /// 解析并校验一份清单源文；`path` 是清单路径（只进错误消息，不读文件）。
    ///
    /// 所有失败都是 `wasm.manifest`：YAML 解析不了 / 空文档 / 不是映射 / 缺字段 / 字段非法 /
    /// 未知字段 / `entry` 越界 / `api` 范围写不出来。
    pub fn parse(source: &str, path: &str) -> Result<Self, CordisError> {
        let document = parse_entry_yaml(path, source)
            .map_err(|error| manifest_error(path, format!("invalid yaml: {error}")))?;
        let Some(document) = document else {
            return Err(manifest_error(
                path,
                format!("manifest is empty; expected manifest format {MANIFEST_FORMAT_VERSION}"),
            ));
        };
        Self::from_document(&document)
    }

    /// 从已解析的 YAML 文档（值 + 位置）校验清单。
    pub fn from_document(document: &Document) -> Result<Self, CordisError> {
        let path = document.filename();
        Self::from_value(document.value(), path)
    }

    /// 从配置值校验清单（`path` 只进错误消息）。
    pub fn from_value(value: &ConfigValue, path: &str) -> Result<Self, CordisError> {
        let ConfigValue::Object(object) = value else {
            return Err(manifest_error(
                path,
                format!("manifest must be a mapping, got {}", value_kind(value)),
            ));
        };

        // 1) 未知字段先拒（宁可拒绝：清单是安全边界，§6.1）。
        for (key, _) in object.iter() {
            if !KNOWN_FIELDS.contains(&key) {
                if key == "provides" || key == "requires" {
                    return Err(manifest_error(
                        path,
                        format!(
                            "unknown field `{key}`: removed in manifest v1.1 (service interfaces are derived from the component type)"
                        ),
                    ));
                }
                return Err(manifest_error(
                    path,
                    format!(
                        "unknown field `{key}`; manifest format 1 accepts: {}",
                        KNOWN_FIELDS.join(", ")
                    ),
                ));
            }
        }

        // 2) 逐个字段（缺字段 / 类型错 / 取值非法都在这里）。
        let format_version = match object.get("manifest") {
            None => {
                return Err(manifest_error(
                    path,
                    format!("missing required field `manifest` (expected integer {MANIFEST_FORMAT_VERSION})"),
                ));
            }
            Some(ConfigValue::Int(version)) => *version,
            Some(other) => {
                return Err(manifest_error(
                    path,
                    format!(
                        "field `manifest`: expected integer {MANIFEST_FORMAT_VERSION}, got {}",
                        value_kind(other)
                    ),
                ));
            }
        };
        if format_version != MANIFEST_FORMAT_VERSION {
            return Err(manifest_error(
                path,
                format!(
                    "field `manifest`: unsupported manifest format {format_version} (this host supports up to {MANIFEST_FORMAT_VERSION})"
                ),
            ));
        }

        let name = required_string(object, path, "name")?;
        validate_name(path, &name)?;

        let version_raw = required_string(object, path, "version")?;
        let version = Version::parse(&version_raw).map_err(|error| {
            manifest_error(
                path,
                format!("field `version`: expected semver version, got `{version_raw}` ({error})"),
            )
        })?;

        let runtime = required_string(object, path, "runtime")?;
        if runtime != RUNTIME_WASM_COMPONENT {
            return Err(manifest_error(
                path,
                format!("field `runtime`: expected `{RUNTIME_WASM_COMPONENT}`, got `{runtime}`"),
            ));
        }

        let api_range = required_string(object, path, "api")?;
        let api = parse_api_range(&api_range).map_err(|error| {
            manifest_error(
                path,
                format!(
                    "field `api`: expected semver range such as `>=0.1.0 <0.2.0`, got `{api_range}` ({error})"
                ),
            )
        })?;

        let entry = required_string(object, path, "entry")?;
        validate_entry(path, &entry)?;

        let subscribe = optional_string_array(object, path, "subscribe")?;
        let emit = optional_string_array(object, path, "emit")?;

        let capability_words = optional_string_array(object, path, "capabilities")?;
        let mut capabilities = Vec::with_capacity(capability_words.len());
        for word in &capability_words {
            let capability = Capability::parse(word).ok_or_else(|| {
                manifest_error(
                    path,
                    format!(
                        "field `capabilities`: unknown capability `{word}`; expected one of log, timer, effect, event"
                    ),
                )
            })?;
            capabilities.push(capability);
        }

        Ok(Self {
            name,
            version,
            runtime,
            api_range,
            api,
            entry,
            subscribe,
            emit,
            capabilities,
        })
    }

    /// 清单的 `capabilities` 是否声明了这一项（§8.1 第 2 步 ④ 的覆盖判定）。
    pub fn has_capability(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }

    /// 清单 `api` 范围是否覆盖给定的契约版本（§6.5：范围**覆盖**宿主版本才算兼容）。
    pub fn api_matches(&self, version: &Version) -> bool {
        self.api.matches(version)
    }
}

/// 清单侧错误：`wasm.manifest`，消息带清单路径（§7.5）。
fn manifest_error(path: &str, message: impl fmt::Display) -> CordisError {
    CordisError::new(ErrorCode::WasmManifest, format!("{path}: {message}"))
}

/// 必填字符串字段（缺字段 / 类型不对都是 `wasm.manifest`，消息带字段名与期望类型）。
fn required_string(
    object: &cordis_loader::value::ConfigObject,
    path: &str,
    key: &str,
) -> Result<String, CordisError> {
    let Some(value) = object.get(key) else {
        return Err(manifest_error(
            path,
            format!("missing required field `{key}` (expected string)"),
        ));
    };
    match value {
        ConfigValue::Str(text) => Ok(text.to_string()),
        other => Err(manifest_error(
            path,
            format!("field `{key}`: expected string, got {}", value_kind(other)),
        )),
    }
}

/// 可选的字符串数组字段：缺字段或 `null` = 空数组；不是数组或元素不是字符串都拒。
fn optional_string_array(
    object: &cordis_loader::value::ConfigObject,
    path: &str,
    key: &str,
) -> Result<Vec<String>, CordisError> {
    let Some(value) = object.get(key) else {
        return Ok(Vec::new());
    };
    match value {
        ConfigValue::Null => Ok(Vec::new()),
        ConfigValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items.iter() {
                match item {
                    ConfigValue::Str(text) => out.push(text.to_string()),
                    other => {
                        return Err(manifest_error(
                            path,
                            format!(
                                "field `{key}`: expected an array of strings, got element {}",
                                value_kind(other)
                            ),
                        ));
                    }
                }
            }
            Ok(out)
        }
        other => Err(manifest_error(
            path,
            format!(
                "field `{key}`: expected an array of strings, got {}",
                value_kind(other)
            ),
        )),
    }
}

/// `name` 的取值约束（§6.1）：非空、≤ 64 字符、`[A-Za-z0-9._-]`。
fn validate_name(path: &str, name: &str) -> Result<(), CordisError> {
    if name.is_empty() {
        return Err(manifest_error(
            path,
            "field `name`: must not be empty (expected 1..=64 chars of [A-Za-z0-9._-])",
        ));
    }
    if name.chars().count() > 64 {
        return Err(manifest_error(
            path,
            format!(
                "field `name`: must be at most 64 characters, got {} (expected [A-Za-z0-9._-])",
                name.chars().count()
            ),
        ));
    }
    if let Some(bad) = name
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
    {
        return Err(manifest_error(
            path,
            format!("field `name`: invalid character `{bad}` (expected [A-Za-z0-9._-])"),
        ));
    }
    Ok(())
}

/// `entry` 的取值约束（§6.1 / §7.2）：非空、相对路径、不跳出清单所在目录、`.wasm` 结尾。
fn validate_entry(path: &str, entry: &str) -> Result<(), CordisError> {
    if entry.is_empty() {
        return Err(manifest_error(
            path,
            "field `entry`: must not be empty (expected a relative `.wasm` file inside the manifest directory)",
        ));
    }
    if !entry.ends_with(".wasm") {
        return Err(manifest_error(
            path,
            format!("field `entry`: expected a file ending with `.wasm`, got `{entry}`"),
        ));
    }
    let candidate = Path::new(entry);
    if candidate.is_absolute() {
        return Err(manifest_error(
            path,
            format!(
                "field `entry`: `{entry}` must be relative to the manifest directory, not absolute"
            ),
        ));
    }
    for component in candidate.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(manifest_error(
                    path,
                    format!(
                        "field `entry`: `{entry}` escapes the manifest directory (expected a relative `.wasm` path under the manifest directory)"
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// `api` 的 semver 范围解析：先按 semver 自己的语法（逗号分隔），再兜「空白分隔的比较器」写法
/// （方案 §7.2 的示例就是 `>=0.1.0 <0.2.0`，semver 1 的语法是逗号分隔）。
fn parse_api_range(raw: &str) -> Result<VersionReq, semver::Error> {
    let trimmed = raw.trim();
    if let Ok(requirement) = VersionReq::parse(trimmed) {
        return Ok(requirement);
    }
    let normalized = normalize_api_range(trimmed);
    VersionReq::parse(&normalized)
}

/// 把 `>=0.1.0 <0.2.0` / `>= 0.1.0, < 0.2.0` 这类写法规整成 semver 的逗号分隔形式。
fn normalize_api_range(raw: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut tokens = raw.split_whitespace().peekable();
    while let Some(token) = tokens.next() {
        let is_operator_only = matches!(token, ">=" | "<=" | ">" | "<" | "=" | "^" | "~");
        if is_operator_only {
            match tokens.next() {
                Some(next) => parts.push(format!("{token}{}", next.trim_end_matches(','))),
                None => parts.push(token.to_string()),
            }
        } else {
            let cleaned = token.trim_end_matches(',');
            if !cleaned.is_empty() {
                parts.push(cleaned.to_string());
            }
        }
    }
    parts.join(", ")
}

/// 值的类型名（错误消息里用）。
fn value_kind(value: &ConfigValue) -> &'static str {
    match value {
        ConfigValue::Null => "null",
        ConfigValue::Bool(_) => "bool",
        ConfigValue::Int(_) => "integer",
        ConfigValue::Float(_) => "float",
        ConfigValue::Str(_) => "string",
        ConfigValue::Array(_) => "array",
        ConfigValue::Object(_) => "mapping",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
manifest: 1
name: hello
version: 0.1.0
runtime: wasm-component
api: ">=0.1.0 <0.2.0"
entry: hello.wasm
subscribe: []
emit: []
capabilities: [log]
"#;

    /// §7.2 的示例清单：九个字段全部解析出来，`api` 范围覆盖 0.1.0 不覆盖 0.2.0。
    #[test]
    fn parses_the_documented_example_manifest() {
        let manifest =
            Manifest::parse(GOOD, "/plugins/hello/manifest.yaml").expect("示例清单要能解析");
        assert_eq!(manifest.name, "hello");
        assert_eq!(manifest.version, Version::parse("0.1.0").unwrap());
        assert_eq!(manifest.runtime, "wasm-component");
        assert_eq!(manifest.api_range, ">=0.1.0 <0.2.0");
        assert_eq!(manifest.entry, "hello.wasm");
        assert!(manifest.subscribe.is_empty());
        assert!(manifest.emit.is_empty());
        assert_eq!(manifest.capabilities, vec![Capability::Log]);
        assert!(manifest.has_capability(Capability::Log));
        assert!(!manifest.has_capability(Capability::Timer));
        assert!(manifest.api_matches(&Version::parse("0.1.0").unwrap()));
        assert!(manifest.api_matches(&Version::parse("0.1.9").unwrap()));
        assert!(!manifest.api_matches(&Version::parse("0.2.0").unwrap()));
    }

    /// 缺字段：`wasm.manifest`，消息里带字段名（缺哪个报哪个）与清单路径。
    #[test]
    fn missing_fields_are_rejected_with_the_field_name() {
        let cases = [
            (
                "manifest",
                r#"
name: hello
version: 0.1.0
runtime: wasm-component
api: ">=0.1.0 <0.2.0"
entry: hello.wasm
"#,
            ),
            (
                "name",
                r#"
manifest: 1
version: 0.1.0
runtime: wasm-component
api: ">=0.1.0 <0.2.0"
entry: hello.wasm
"#,
            ),
            (
                "version",
                r#"
manifest: 1
name: hello
runtime: wasm-component
api: ">=0.1.0 <0.2.0"
entry: hello.wasm
"#,
            ),
            (
                "runtime",
                r#"
manifest: 1
name: hello
version: 0.1.0
api: ">=0.1.0 <0.2.0"
entry: hello.wasm
"#,
            ),
            (
                "api",
                r#"
manifest: 1
name: hello
version: 0.1.0
runtime: wasm-component
entry: hello.wasm
"#,
            ),
            (
                "entry",
                r#"
manifest: 1
name: hello
version: 0.1.0
runtime: wasm-component
api: ">=0.1.0 <0.2.0"
"#,
            ),
        ];
        for (field, source) in cases {
            let error = Manifest::parse(source, "/p/manifest.yaml").expect_err("缺字段要拒");
            assert_eq!(
                error.code,
                ErrorCode::WasmManifest,
                "缺 {field} 归 wasm.manifest"
            );
            assert!(
                error.message.contains(field),
                "缺 {field} 的消息要指出字段名：{}",
                error.message
            );
            assert!(
                error.message.contains("/p/manifest.yaml"),
                "消息里要有清单路径：{}",
                error.message
            );
        }
    }

    /// 未知字段拒收（§6.1）：普通未知字段与 v1.1 删除的 `provides` / `requires` 都报 `wasm.manifest`。
    #[test]
    fn unknown_fields_are_rejected_by_name() {
        let with_bogus = format!("{GOOD}bogus: 1\n");
        let error = Manifest::parse(&with_bogus, "/p/manifest.yaml").expect_err("未知字段要拒");
        assert_eq!(error.code, ErrorCode::WasmManifest);
        assert!(
            error.message.contains("bogus"),
            "消息要指出字段名：{}",
            error.message
        );

        for removed in ["provides: [x]\n", "requires: [x]\n"] {
            let source = format!("{GOOD}{removed}");
            let error =
                Manifest::parse(&source, "/p/manifest.yaml").expect_err("v1.1 删掉的字段要拒");
            assert_eq!(error.code, ErrorCode::WasmManifest);
            assert!(error.message.contains("removed in manifest v1.1"));
        }
    }

    /// `entry` 越界（绝对路径 / `..` 跳出清单目录 / 不以 `.wasm` 结尾）→ `wasm.manifest`。
    #[test]
    fn entry_escape_and_suffix_are_rejected() {
        for entry in [
            "../evil.wasm",
            "/etc/evil.wasm",
            "sub/../../evil.wasm",
            "hello.txt",
            "",
        ] {
            let source = GOOD.replace("entry: hello.wasm", &format!("entry: \"{entry}\""));
            let error = Manifest::parse(&source, "/p/manifest.yaml").expect_err("entry 非法要拒");
            assert_eq!(error.code, ErrorCode::WasmManifest, "entry={entry}");
            assert!(
                error.message.contains("entry"),
                "entry={entry} 的消息要指出字段：{}",
                error.message
            );
        }
        // 清单目录内的子路径与 `./` 前缀允许。
        for entry in ["sub/hello.wasm", "./hello.wasm"] {
            let source = GOOD.replace("entry: hello.wasm", &format!("entry: \"{entry}\""));
            let manifest = Manifest::parse(&source, "/p/manifest.yaml").expect("清单目录内允许");
            assert_eq!(manifest.entry, entry);
        }
    }

    /// `runtime` 写错 → `wasm.manifest`，消息给出期望值 `wasm-component`。
    #[test]
    fn wrong_runtime_is_rejected_with_the_expected_value() {
        let source = GOOD.replace("runtime: wasm-component", "runtime: node");
        let error = Manifest::parse(&source, "/p/manifest.yaml").expect_err("runtime 写错要拒");
        assert_eq!(error.code, ErrorCode::WasmManifest);
        assert!(error.message.contains("runtime"));
        assert!(
            error.message.contains("wasm-component"),
            "消息要给期望值：{}",
            error.message
        );
        assert!(error.message.contains("node"));
    }

    /// `manifest` 只能是 1（写 2 报「支持到 1」，§6.5 的清单格式迁移条款）。
    #[test]
    fn manifest_format_version_is_closed_to_one() {
        let source = GOOD.replace("manifest: 1", "manifest: 2");
        let error = Manifest::parse(&source, "/p/manifest.yaml").expect_err("manifest: 2 要拒");
        assert_eq!(error.code, ErrorCode::WasmManifest);
        assert!(error.message.contains("manifest"));
        assert!(error.message.contains("2"));
        assert!(error.message.contains("1"), "要说明宿主支持到几");
    }

    /// `name` / `version` / `api` / `capabilities` / 数组字段的取值与类型校验。
    #[test]
    fn field_types_and_values_are_validated() {
        // name：空 / 非法字符。
        for bad in [r#""""#, r#""has space""#, r#""bad/slash""#] {
            let source = GOOD.replace("name: hello", &format!("name: {bad}"));
            let error = Manifest::parse(&source, "/p/manifest.yaml").expect_err("非法 name 要拒");
            assert_eq!(error.code, ErrorCode::WasmManifest);
            assert!(error.message.contains("name"));
        }
        let long = "a".repeat(65);
        let source = GOOD.replace("name: hello", &format!("name: \"{long}\""));
        let error = Manifest::parse(&source, "/p/manifest.yaml").expect_err("超过 64 字符要拒");
        assert_eq!(error.code, ErrorCode::WasmManifest);
        assert!(error.message.contains("64"));

        // version：不是 semver。
        let source = GOOD.replace("version: 0.1.0", "version: not-a-version");
        let error = Manifest::parse(&source, "/p/manifest.yaml").expect_err("非法 version 要拒");
        assert_eq!(error.code, ErrorCode::WasmManifest);
        assert!(error.message.contains("version"));

        // api：写不出来的范围。
        let source = GOOD.replace("api: \">=0.1.0 <0.2.0\"", "api: banana");
        let error = Manifest::parse(&source, "/p/manifest.yaml").expect_err("非法 api 范围要拒");
        assert_eq!(error.code, ErrorCode::WasmManifest);
        assert!(error.message.contains("api"));

        // capabilities：不认识的词要拒（词表是闭集）。
        let source = GOOD.replace("capabilities: [log]", "capabilities: [log, network]");
        let error = Manifest::parse(&source, "/p/manifest.yaml").expect_err("未知 capability 要拒");
        assert_eq!(error.code, ErrorCode::WasmManifest);
        assert!(error.message.contains("network"));
        assert!(error.message.contains("capabilities"));

        // subscribe 不是数组 / 元素不是字符串。
        let source = GOOD.replace("subscribe: []", "subscribe: hello");
        let error = Manifest::parse(&source, "/p/manifest.yaml").expect_err("subscribe 类型错要拒");
        assert_eq!(error.code, ErrorCode::WasmManifest);
        assert!(error.message.contains("subscribe"));
        let source = GOOD.replace("subscribe: []", "subscribe: [1]");
        let error =
            Manifest::parse(&source, "/p/manifest.yaml").expect_err("subscribe 元素类型错要拒");
        assert_eq!(error.code, ErrorCode::WasmManifest);
        assert!(error.message.contains("subscribe"));

        // 缺省数组：可空字段缺省 / null 都是空数组。
        let minimal = GOOD
            .replace("subscribe: []\n", "")
            .replace("emit: []\n", "")
            .replace("capabilities: [log]", "capabilities: null");
        let manifest = Manifest::parse(&minimal, "/p/manifest.yaml").expect("可空字段缺省要能解析");
        assert!(manifest.subscribe.is_empty());
        assert!(manifest.emit.is_empty());
        assert!(manifest.capabilities.is_empty());
    }

    /// `api` 范围两种写法（空格分隔 / 逗号分隔）都认；不覆盖宿主版本的范围能判出来。
    #[test]
    fn api_range_accepts_both_separator_styles_and_detects_non_overlap() {
        for range in [">=0.1.0 <0.2.0", ">=0.1.0, <0.2.0", ">= 0.1.0, < 0.2.0"] {
            let requirement = parse_api_range(range).expect("两种分隔都要认");
            assert!(
                requirement.matches(&Version::parse("0.1.0").unwrap()),
                "range={range}"
            );
            assert!(
                !requirement.matches(&Version::parse("0.2.0").unwrap()),
                "range={range}"
            );
        }
        let requirement = parse_api_range(">=0.2.0 <0.3.0").expect("合法范围");
        assert!(
            !requirement.matches(&Version::parse("0.1.0").unwrap()),
            "不覆盖宿主 0.1.0 的范围判得出来"
        );
    }

    /// YAML 解析失败 / 空文档 / 不是映射：同样归 `wasm.manifest`（不 panic、不静默）。
    #[test]
    fn malformed_yaml_and_empty_documents_are_manifest_errors() {
        let error =
            Manifest::parse("manifest: [unclosed", "/p/manifest.yaml").expect_err("坏 YAML 要拒");
        assert_eq!(error.code, ErrorCode::WasmManifest);
        let error =
            Manifest::parse("# only a comment\n", "/p/manifest.yaml").expect_err("空文档要拒");
        assert_eq!(error.code, ErrorCode::WasmManifest);
        let error = Manifest::parse("- a\n- b\n", "/p/manifest.yaml").expect_err("不是映射要拒");
        assert_eq!(error.code, ErrorCode::WasmManifest);
    }
}
