//! `vendor.lock`（M5 方案 §6.5 / §5.7 / §8.1 步 3）：分发者随宿主分发的 vendored 组件清单。
//!
//! 这是 `vendor.lock` 解析与整文件校验的**唯一一份实现**（T9 上移：`rscordis` 的 `add --vendor` 与
//! `doctor` 都消费它，不在 CLI 层另开第二份 —— T6 评审已登记的收口）。
//!
//! 形态（§6.5）：
//!
//! ```yaml
//! vendor_version: 1
//! packages:
//!   - name: helloworld
//!     version: 0.1.0
//!     file: helloworld-0.1.0.wasm
//!     digest: sha256:<整个 .wasm 文件的摘要>
//! ```
//!
//! - **整文件摘要**（`digest` 是**整个 `.wasm` 文件**的 sha256，与清单里的**载荷**摘要不是一回事）：
//!   [`verify_vendor_package`] 按它读文件、重算、比对（缺文件 / 摘要不符 → `plugin.vendor_mismatch`）；
//! - **`file` 越界校验**：`file` 必须是 `<home>/vendor/` 下的**裸文件名**（不含 `/` / `\\`、不是
//!   `.` / `..`）——分发者给的是第三方内容，不许它指到 `vendor/` 之外；
//! - **严格（不向前兼容）**：未知顶层键 / 未知条目键 / `vendor_version` 不是 `1` / 名字或版本不合法 /
//!   摘要不是 `sha256:<64 小写 hex>` / 同 `name@version` 重复列两条 → 一律 `plugin.vendor_mismatch`；
//! - 空文件 / 缺 `packages` = 空表（等价于「没有 vendored 包」），与 `cordis.lock` 同一口径；
//! - **只读**：本模块**不写** `vendor.lock`（分发者的文件）、不碰其他文件；只用 `std::fs` 与 sha2。

use std::path::{Path, PathBuf};

use cordis_loader::value::{ConfigObject, ConfigValue};
use cordis_loader::yaml::parse_entry_yaml;
use semver::Version;

use crate::error::{StoreError, INTERNAL, PACKAGE_INVALID, VENDOR_MISMATCH};
use crate::lock::{is_sha256_digest, valid_plugin_name};
use crate::package::{sha256_digest, MAX_COMPONENT_BYTES};

/// 支持的 `vendor.lock` 格式版本（§6.5：`vendor_version: 1`）。
pub const VENDOR_VERSION: i64 = 1;

/// `vendor.lock` 里的一条包记录（§6.5 的四个字段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorPackage {
    /// 插件名（满足 [`valid_plugin_name`]）。
    pub name: String,
    /// 版本（semver 字符串，原样保留）。
    pub version: String,
    /// `<home>/vendor/` 下的裸文件名（不含路径分隔符）。
    pub file: String,
    /// **整文件**的 sha256（`sha256:` + 64 位小写 hex）。
    pub digest: String,
}

impl VendorPackage {
    /// `<name>@<version>` 的展示形态（错误消息用）。
    pub fn label(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }
}

/// 一份解析好的 `vendor.lock`。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VendorLock {
    /// 包记录（按文件原顺序；`name@version` 唯一）。
    pub packages: Vec<VendorPackage>,
}

impl VendorLock {
    /// 空表（没有 vendored 包）。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 按 `name@version` 找包记录（版本按字面量比较）。
    pub fn package(&self, name: &str, version: &str) -> Option<&VendorPackage> {
        self.packages
            .iter()
            .find(|package| package.name == name && package.version == version)
    }

    /// 解析 `vendor.lock` 文本（[`parse_vendor_lock`] 的方法形态）。
    pub fn parse(source: &str, path: &str) -> Result<Self, StoreError> {
        parse_vendor_lock(source, path)
    }

    /// 从文件读 `vendor.lock`（缺文件 / 读不了 / 解析不了 → `plugin.vendor_mismatch`）。
    pub fn load(path: &Path) -> Result<Self, StoreError> {
        load_vendor_lock(path)
    }
}

/// 解析一份 `vendor.lock`（§6.5）：整份不合法一律 `plugin.vendor_mismatch`（带文件与具体原因）。
pub fn parse_vendor_lock(source: &str, path: &str) -> Result<VendorLock, StoreError> {
    let document = match parse_entry_yaml(path, source) {
        Ok(Some(document)) => document,
        Ok(None) => return Ok(VendorLock::empty()),
        Err(error) => {
            return Err(vendor_error(
                path,
                format!(
                    "invalid yaml: {} (at {})",
                    error.message(),
                    error.location()
                ),
            ));
        }
    };
    let ConfigValue::Object(object) = document.value() else {
        return Err(vendor_error(
            path,
            format!(
                "vendor.lock must be a mapping, got {}",
                value_kind(document.value())
            ),
        ));
    };
    // 1) 未知顶层键先拒（分发者的锁按 §6.5 的形态读，不向前兼容）。
    for (key, _) in object.iter() {
        if !matches!(key, "vendor_version" | "packages") {
            return Err(vendor_error(
                path,
                format!(
                    "unknown top-level key `{key}` (vendor.lock accepts: vendor_version, packages)"
                ),
            ));
        }
    }
    match object.get("vendor_version") {
        None => {
            return Err(vendor_error(
                path,
                format!(
                    "missing required field `vendor_version` (expected integer {VENDOR_VERSION})"
                ),
            ));
        }
        Some(ConfigValue::Int(version)) if *version == VENDOR_VERSION => {}
        Some(ConfigValue::Int(version)) => {
            return Err(vendor_error(
                path,
                format!(
                    "field `vendor_version`: unsupported vendor.lock version {version} (this build supports {VENDOR_VERSION})"
                ),
            ));
        }
        Some(other) => {
            return Err(vendor_error(
                path,
                format!(
                    "field `vendor_version`: expected integer {VENDOR_VERSION}, got {}",
                    value_kind(other)
                ),
            ));
        }
    }
    let packages = match object.get("packages") {
        None | Some(ConfigValue::Null) => Vec::new(),
        Some(ConfigValue::Array(items)) => {
            let mut packages: Vec<VendorPackage> = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let package = parse_package(item, path, index)?;
                if packages
                    .iter()
                    .any(|seen| seen.name == package.name && seen.version == package.version)
                {
                    return Err(vendor_error(
                        path,
                        format!(
                            "packages[{index}]: duplicate entry for `{}` (a vendor.lock lists each name@version once)",
                            package.label()
                        ),
                    ));
                }
                packages.push(package);
            }
            packages
        }
        Some(other) => {
            return Err(vendor_error(
                path,
                format!(
                    "field `packages`: expected an array, got {}",
                    value_kind(other)
                ),
            ));
        }
    };
    Ok(VendorLock { packages })
}

/// 解析一条 `packages[i]`：四个字段都必填、都不许越界。
fn parse_package(
    value: &ConfigValue,
    path: &str,
    index: usize,
) -> Result<VendorPackage, StoreError> {
    let ConfigValue::Object(object) = value else {
        return Err(vendor_error(
            path,
            format!(
                "packages[{index}]: expected a mapping, got {}",
                value_kind(value)
            ),
        ));
    };
    for (key, _) in object.iter() {
        if !matches!(key, "name" | "version" | "file" | "digest") {
            return Err(vendor_error(
                path,
                format!(
                    "packages[{index}]: unknown key `{key}` (vendor.lock entries accept: name, version, file, digest)"
                ),
            ));
        }
    }
    let name = required_string(object, path, index, "name")?;
    let version = required_string(object, path, index, "version")?;
    let file = required_string(object, path, index, "file")?;
    let digest = required_string(object, path, index, "digest")?;
    if !valid_plugin_name(&name) {
        return Err(vendor_error(
            path,
            format!(
                "packages[{index}]: invalid plugin name `{name}` (expected 1..=64 chars of [A-Za-z0-9._-])"
            ),
        ));
    }
    if Version::parse(&version).is_err() {
        return Err(vendor_error(
            path,
            format!("packages[{index}] (`{name}`): `version` must be semver, got `{version}`"),
        ));
    }
    if !is_bare_vendor_file(&file) {
        return Err(vendor_error(
            path,
            format!(
                "packages[{index}] (`{name}`): `file` must be a bare file name inside <home>/vendor/ (no path separators, not `.` / `..`), got `{file}`"
            ),
        ));
    }
    if !is_sha256_digest(&digest) {
        return Err(vendor_error(
            path,
            format!(
                "packages[{index}] (`{name}@{version}`): `digest` must be `sha256:` followed by 64 lowercase hex characters, got `{digest}`"
            ),
        ));
    }
    Ok(VendorPackage {
        name,
        version,
        file,
        digest,
    })
}

/// 取一条包记录的必填字符串字段（缺 / 不是字符串 / 空串 → `plugin.vendor_mismatch`）。
fn required_string(
    object: &ConfigObject,
    path: &str,
    index: usize,
    field: &str,
) -> Result<String, StoreError> {
    match object.get(field) {
        Some(ConfigValue::Str(text)) if !text.trim().is_empty() => Ok(text.to_string()),
        Some(ConfigValue::Str(_)) => Err(vendor_error(
            path,
            format!("packages[{index}]: field `{field}` must not be empty"),
        )),
        Some(other) => Err(vendor_error(
            path,
            format!(
                "packages[{index}]: field `{field}`: expected a string, got {}",
                value_kind(other)
            ),
        )),
        None => Err(vendor_error(
            path,
            format!("packages[{index}]: missing required field `{field}`"),
        )),
    }
}

/// `file` 是不是 `<home>/vendor/` 下的**裸文件名**（**唯一的判据**：解析 `parse_package` 与
/// [`verify_vendor_package`] 都用它，各自拼各自的报错消息，不互相借错误）。
///
/// 拒绝：空 / `.` / `..` / 含 `/` 或 `\\` / 含 NUL —— 分发者给的是第三方内容，
/// 不许它指到 `vendor/` 之外（`add --vendor` 会按它读文件）。
fn is_bare_vendor_file(file: &str) -> bool {
    !file.is_empty()
        && file != "."
        && file != ".."
        && !file.contains('/')
        && !file.contains('\\')
        && !file.contains('\0')
}

/// 从文件读 `vendor.lock`：缺文件 / 读不了 / 解析不了 → `plugin.vendor_mismatch`。
pub fn load_vendor_lock(path: &Path) -> Result<VendorLock, StoreError> {
    let label = path.display().to_string();
    match std::fs::read_to_string(path) {
        Ok(text) => parse_vendor_lock(&text, &label),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(vendor_error(
            &label,
            "vendor.lock not found (a vendored install needs <home>/vendor/vendor.lock next to the packaged components)",
        )),
        Err(error) => Err(vendor_error(
            &label,
            format!("cannot read vendor.lock: {error}"),
        )),
    }
}

/// 按 `vendor.lock` 校验一条包记录的**整文件** sha256（§8.1 步 3 的 vendored 分支）。
///
/// - `file` 再查一次越界（[`VendorPackage`] 也可能是手搭的，判据与解析共用 [`is_bare_vendor_file`]）；
///   路径 = `vendor_dir.join(file)`；
/// - **先看大小再读**：`metadata().len()` 超过 [`MAX_COMPONENT_BYTES`] 直接 `plugin.package_invalid`
///   （退出 4，与 `add` 后面那道「组件太大」同一码），不把整份文件读进内存；
/// - 缺文件 → `plugin.vendor_mismatch`（名字 + 路径：`vendor.lock` 列了它，目录里没有）；
/// - 读文件失败（非「缺文件」）→ `plugin.internal`；
/// - 整文件 sha256 ≠ `digest` → `plugin.vendor_mismatch`（**名字 + 期望值 + 实际值 + 路径**，§7.3）；
/// - 通过时返回那个文件的路径。**注意口径**：本函数只校验、不保留字节，调用方（`add --vendor`）
///   拿返回的路径**重新读**这份文件（`read_single_file_package`）——`<home>/vendor/` 是本机文件、
///   两步之间没有别的写者，重读与留字节等价；要合成就得改 `add` 的读包签名，本卡不引这笔改动。
pub fn verify_vendor_package(
    package: &VendorPackage,
    vendor_dir: &Path,
) -> Result<PathBuf, StoreError> {
    let label = package.label();
    if !is_bare_vendor_file(&package.file) {
        return Err(StoreError::new(
            VENDOR_MISMATCH,
            format!(
                "`{label}`: vendor.lock `file` must be a bare file name inside <home>/vendor/ (no path separators, not `.` / `..`), got `{}`",
                package.file
            ),
        ));
    }
    let path = vendor_dir.join(&package.file);
    let shown = format!("vendor/{}", package.file);
    // 先按 metadata 的字节数挡超限：超大文件不进内存，也不去算 sha256。
    match std::fs::metadata(&path) {
        Ok(metadata) if metadata.len() > MAX_COMPONENT_BYTES as u64 => {
            return Err(StoreError::new(
                PACKAGE_INVALID,
                format!(
                    "`{label}`: {shown} ({}) is {} bytes, over the {MAX_COMPONENT_BYTES}-byte component limit",
                    path.display(),
                    metadata.len()
                ),
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(StoreError::new(
                VENDOR_MISMATCH,
                format!(
                    "`{label}`: {shown} is listed in vendor.lock but the component is missing ({}); a vendored install needs the file next to vendor.lock",
                    path.display()
                ),
            ));
        }
        Err(error) => {
            return Err(StoreError::new(
                INTERNAL,
                format!("cannot stat {}: {error}", path.display()),
            ));
        }
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(StoreError::new(
                VENDOR_MISMATCH,
                format!(
                    "`{label}`: {shown} is listed in vendor.lock but the component is missing ({}); a vendored install needs the file next to vendor.lock",
                    path.display()
                ),
            ));
        }
        Err(error) => {
            return Err(StoreError::new(
                INTERNAL,
                format!("cannot read {}: {error}", path.display()),
            ));
        }
    };
    let actual = sha256_digest(&bytes);
    if actual != package.digest {
        return Err(StoreError::new(
            VENDOR_MISMATCH,
            format!(
                "`{label}`: whole-file digest mismatch for {shown} ({}): expected {}, got {}",
                path.display(),
                package.digest,
                actual
            ),
        ));
    }
    Ok(path)
}

/// `plugin.vendor_mismatch`（退出 8）：消息以文件标签开头（§7.3 的「消息必须包含」）。
fn vendor_error(path: &str, message: impl AsRef<str>) -> StoreError {
    StoreError::new(VENDOR_MISMATCH, format!("{path}: {}", message.as_ref()))
}

/// 值类型名（报错用）。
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
