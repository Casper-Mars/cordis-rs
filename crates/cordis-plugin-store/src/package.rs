//! 插件包格式：单个 wasm component + `cordis.manifest` 自定义段 + 载荷摘要（M5 方案 §5.3 / D-M5-03）。
//!
//! - **写**（[`embed_manifest`]）：清单先算好 `digest`；用 `wasm-encoder` 在组件**末尾纯追加**一个
//!   custom section（名字 `cordis.manifest`，payload = 清单的 UTF-8 字节），**前面字节一个不动**；
//! - **读**（[`Package::read`]）：用 `wasmparser` 遍历段，找名字按字节等于 `cordis.manifest` 的
//!   custom section，**恰好一个**（没有 / 多个 → `plugin.package_invalid`）；只认组件顶层；
//! - **载荷摘要**：`sha256(去掉 `cordis.manifest` 段后其余字节)`；目录形态（没有段）等价于
//!   `sha256(组件)`（[`Package::open`] / [`sha256_digest`]）；
//! - **大小上限**：组件 ≤ 128 MiB、清单 ≤ 64 KiB；清单不是合法 UTF-8 也拒（都归 `plugin.package_invalid`）；
//! - **重编码**：任何改动组件字节的工具（优化、去调试信息）都会让载荷摘要变 → 安装 / `doctor` 报
//!   `plugin.digest_mismatch`。发布流程里 embed 是最后一步。

use std::borrow::Cow;
use std::ops::Range;

use sha2::{Digest, Sha256};
use wasm_encoder::{ComponentSection, CustomSection};
use wasmparser::{Encoding, Parser, Payload};

use crate::error::{StoreError, PACKAGE_INVALID};

/// `cordis.manifest` 自定义段的名字（按字节比较）。
pub const SECTION_NAME: &str = "cordis.manifest";

/// 组件大小上限：128 MiB。
pub const MAX_COMPONENT_BYTES: usize = 128 * 1024 * 1024;

/// 清单大小上限：64 KiB。
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;

/// 摘要前缀（`sha256:` + 64 位小写 hex）。
const DIGEST_PREFIX: &str = "sha256:";

/// 对一段字节算 `sha256:<64 小写 hex>`（目录形态的「载荷摘要」= 整个组件的摘要）。
pub fn sha256_digest(bytes: &[u8]) -> String {
    hex_prefixed(Sha256::digest(bytes))
}

/// 一个 cordis 插件包：单个 wasm component（可带 `cordis.manifest` 自定义段）+ 解出来的载荷摘要。
///
/// [`Package::read`] 读分发包（必须恰好一个段）；[`Package::open`] 读目录形态的组件（可以没有段）。
/// 两种形态的 `digest` 都按同一条规则算：有段就剥掉该段后算，没有段就是整个组件的 sha256。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    component: Vec<u8>,
    manifest: Option<Vec<u8>>,
    digest: String,
}

impl Package {
    /// 读一个**分发包**（单文件组件，`pack` 产物 / registry 拉下来的 `.wasm`）：
    /// 必须**恰好一个** `cordis.manifest` 段（没有 / 多个 → `plugin.package_invalid`）。
    ///
    /// `path` 只进错误消息（不读文件；消息带文件与实际找到的段名，§7.3）。
    pub fn read(component: Vec<u8>, path: &str) -> Result<Self, StoreError> {
        Self::scan_owned(component, path, true)
    }

    /// 读一个**目录形态**的组件（本地开发形态）：不要求带段（没有段时 `manifest()` 为 `None`、
    /// `digest()` = `sha256(组件)`）；带段时按同一条规则剥段算摘要。
    pub fn open(component: Vec<u8>, path: &str) -> Result<Self, StoreError> {
        Self::scan_owned(component, path, false)
    }

    /// 包里的组件字节（原始；分发包保留 `cordis.manifest` 段）。
    pub fn bytes(&self) -> &[u8] {
        &self.component
    }

    /// 抽出来的清单字节（`cordis.manifest` 段的 payload；目录形态没有段时 `None`）。
    pub fn manifest(&self) -> Option<&[u8]> {
        self.manifest.as_deref()
    }

    /// 清单的 UTF-8 文本（读时已经校验过 UTF-8；没有段时 `None`）。
    pub fn manifest_text(&self) -> Option<&str> {
        self.manifest
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
    }

    /// **载荷**摘要（`sha256:<64 hex>`）：带段 = 去掉该段后其余字节；无段 = 整个组件的 sha256。
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// 扫描 + 上限 / 清单校验 + 摘要。
    fn scan_owned(
        component: Vec<u8>,
        path: &str,
        require_section: bool,
    ) -> Result<Self, StoreError> {
        if component.len() > MAX_COMPONENT_BYTES {
            return Err(package_invalid(
                path,
                format!(
                    "component is too large: {} bytes (limit {MAX_COMPONENT_BYTES})",
                    component.len()
                ),
            ));
        }
        let scan = scan_sections(&component, path)?;
        if require_section && scan.manifest_ranges.is_empty() {
            return Err(package_invalid(
                path,
                format!(
                    "not a cordis plugin package (missing `{SECTION_NAME}` section); found sections: {}",
                    section_list(&scan.custom_names)
                ),
            ));
        }
        if scan.manifest_ranges.len() > 1 {
            return Err(package_invalid(
                path,
                format!(
                    "more than one `{SECTION_NAME}` section (found {}); found sections: {}",
                    scan.manifest_ranges.len(),
                    section_list(&scan.custom_names)
                ),
            ));
        }
        let manifest_payload = scan.manifest;
        let drop_range = scan.manifest_ranges.first().cloned();
        let (manifest, drop_range) = match (manifest_payload, drop_range) {
            (Some(bytes), Some(range)) => {
                if bytes.len() > MAX_MANIFEST_BYTES {
                    return Err(package_invalid(
                        path,
                        format!(
                            "`{SECTION_NAME}` section is too large: {} bytes (limit {MAX_MANIFEST_BYTES})",
                            bytes.len()
                        ),
                    ));
                }
                if std::str::from_utf8(&bytes).is_err() {
                    return Err(package_invalid(
                        path,
                        format!("`{SECTION_NAME}` section is not valid UTF-8"),
                    ));
                }
                (Some(bytes), Some(range.clone()))
            }
            _ => (None, None),
        };
        let digest = payload_digest(&component, drop_range);
        Ok(Self {
            component,
            manifest,
            digest,
        })
    }
}

/// 把清单嵌进组件：在组件**末尾纯追加**一个 `cordis.manifest` custom section（`wasm-encoder`）。
///
/// 前面字节一个不动；两次调用同一对输入得到逐字节相同的输出（无随机、无重编码）。
/// 清单必须是合法 UTF-8 且 ≤ 64 KiB、组件必须是合法 wasm component、≤ 128 MiB，且**还没有**
/// `cordis.manifest` 段（否则会变成两段）；不满足都归 `plugin.package_invalid`。
pub fn embed_manifest(
    component: &[u8],
    manifest: &[u8],
    path: &str,
) -> Result<Vec<u8>, StoreError> {
    if component.len() > MAX_COMPONENT_BYTES {
        return Err(package_invalid(
            path,
            format!(
                "component is too large: {} bytes (limit {MAX_COMPONENT_BYTES})",
                component.len()
            ),
        ));
    }
    if manifest.len() > MAX_MANIFEST_BYTES {
        return Err(package_invalid(
            path,
            format!(
                "manifest is too large: {} bytes (limit {MAX_MANIFEST_BYTES})",
                manifest.len()
            ),
        ));
    }
    if std::str::from_utf8(manifest).is_err() {
        return Err(package_invalid(path, "manifest is not valid UTF-8"));
    }
    let scan = scan_sections(component, path)?;
    if !scan.manifest_ranges.is_empty() {
        return Err(package_invalid(
            path,
            format!(
                "component already has a `{SECTION_NAME}` section; embed is append-only and expects an unembedded component"
            ),
        ));
    }
    let section = CustomSection {
        name: Cow::Borrowed(SECTION_NAME),
        data: Cow::Borrowed(manifest),
    };
    let mut out = Vec::with_capacity(component.len() + manifest.len() + SECTION_NAME.len() + 8);
    out.extend_from_slice(component);
    section.append_to_component(&mut out);
    if out.len() > MAX_COMPONENT_BYTES {
        return Err(package_invalid(
            path,
            format!(
                "packaged component is too large: {} bytes (limit {MAX_COMPONENT_BYTES})",
                out.len()
            ),
        ));
    }
    Ok(out)
}

/// 顶层段扫描的结果。
struct SectionScan {
    /// `cordis.manifest` 段的 payload（按出现顺序；0 / 1 / 多个都记下来，由调用方判）。
    manifest: Option<Vec<u8>>,
    /// 找到的 `cordis.manifest` 段的整段字节范围（含段头；用来剥段算载荷摘要）。
    manifest_ranges: Vec<Range<usize>>,
    /// 顶层自定义段的名字（按出现顺序；错误消息里列「实际找到的段名」）。
    custom_names: Vec<String>,
}

/// 遍历顶层段：只认 component、只收顶层自定义段（名字按字节比较）。
fn scan_sections(component: &[u8], path: &str) -> Result<SectionScan, StoreError> {
    let mut scan = SectionScan {
        manifest: None,
        manifest_ranges: Vec::new(),
        custom_names: Vec::new(),
    };
    let mut saw_version = false;
    // `parse_all` 会递归进嵌套的 core module / 嵌套 component（它自己的 `Payload::Version` 是 Module）。
    // 只认组件**顶层**：用一个深度计数跳过嵌套段的载荷（进 `ModuleSection` / `ComponentSection` 加一，
    // 嵌套的 `End` 减一）。
    let mut depth: usize = 0;
    for payload in Parser::new(0).parse_all(component) {
        let payload = match payload {
            Ok(payload) => payload,
            Err(error) => {
                return Err(package_invalid(
                    path,
                    format!("not a valid WebAssembly component: {error}"),
                ));
            }
        };
        match payload {
            Payload::ModuleSection { .. } | Payload::ComponentSection { .. } => {
                depth += 1;
            }
            Payload::End(_) => {
                depth = depth.saturating_sub(1);
            }
            Payload::Version { encoding, .. } if depth == 0 => {
                saw_version = true;
                if encoding != Encoding::Component {
                    return Err(package_invalid(
                        path,
                        "expected a wasm component, got a core module",
                    ));
                }
            }
            Payload::CustomSection(reader) if depth == 0 => {
                let name = reader.name().to_string();
                if name.as_bytes() == SECTION_NAME.as_bytes() {
                    let content = reader.range();
                    let range = full_section_range(component, content, path)?;
                    scan.manifest = Some(reader.data().to_vec());
                    scan.manifest_ranges.push(range);
                }
                scan.custom_names.push(name);
            }
            _ => {}
        }
    }
    if !saw_version {
        return Err(package_invalid(
            path,
            "not a valid WebAssembly component: missing version header",
        ));
    }
    Ok(scan)
}

/// 把 `wasmparser` 给的自定义段**内容**范围扩成整段字节范围（含段头：id + LEB 长度）。
///
/// `wasmparser` 的 `CustomSectionReader::range` 是内容范围（节头之后的字节）；节头长
/// `1 + leb_len(content_len)`。最后核对段头首字节确实是 0（custom section 的 id），对不上说明
/// 帧格式与预期不符，直接判 `plugin.package_invalid`（不静默剥错字节）。
fn full_section_range(
    component: &[u8],
    content: Range<u64>,
    path: &str,
) -> Result<Range<usize>, StoreError> {
    let content_len = content
        .end
        .checked_sub(content.start)
        .ok_or_else(|| package_invalid(path, "malformed custom section range in the component"))?;
    let mut value = content_len;
    let mut leb = 1u64;
    while value >= 0x80 {
        value >>= 7;
        leb += 1;
    }
    let header = 1 + leb;
    let start = content.start.checked_sub(header).ok_or_else(|| {
        package_invalid(path, "malformed custom section framing in the component")
    })?;
    let (start_usize, end_usize) = (
        usize::try_from(start)
            .map_err(|_| package_invalid(path, "custom section offset overflow"))?,
        usize::try_from(content.end)
            .map_err(|_| package_invalid(path, "custom section offset overflow"))?,
    );
    match component.get(start_usize) {
        Some(0) => {}
        _ => {
            return Err(package_invalid(
                path,
                "malformed custom section framing in the component",
            ));
        }
    }
    if end_usize > component.len() {
        return Err(package_invalid(
            path,
            "custom section runs past the end of the component",
        ));
    }
    Ok(start_usize..end_usize)
}

/// 算载荷摘要：给一个要剥掉的整段范围（`None` = 不剥，整份组件）。
fn payload_digest(component: &[u8], drop_range: Option<Range<usize>>) -> String {
    let Some(range) = drop_range else {
        return sha256_digest(component);
    };
    let mut hasher = Sha256::new();
    hasher.update(&component[..range.start]);
    hasher.update(&component[range.end..]);
    hex_prefixed(hasher.finalize())
}

/// 把 sha256 的输出打成 `sha256:<64 小写 hex>`。
fn hex_prefixed(bytes: impl AsRef<[u8]>) -> String {
    let digest = bytes.as_ref();
    let mut out = String::with_capacity(DIGEST_PREFIX.len() + digest.len() * 2);
    out.push_str(DIGEST_PREFIX);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// 错误消息里的「实际找到的段名」列表（没有自定义段时写 `(none)`）。
fn section_list(names: &[String]) -> String {
    if names.is_empty() {
        return "(none)".to_owned();
    }
    names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// 包侧错误：`plugin.package_invalid`，消息带文件（§7.3）。
fn package_invalid(path: &str, message: impl Into<String>) -> StoreError {
    StoreError::new(PACKAGE_INVALID, format!("{path}: {}", message.into()))
}
