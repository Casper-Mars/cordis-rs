//! OCI Artifact 布局：image manifest + 三个 layer（运行时 manifest.yaml、侧车 cordis-package.yaml 与 wasm 产物）。
//!
//! 媒体类型：
//! - image manifest：`application/vnd.oci.image.manifest.v1+json`
//! - config：`application/vnd.cordis.plugin.config.v1+json`（`{}` 占位）
//! - manifest 层：`application/vnd.cordis.plugin.manifest.v1+yaml`
//! - wasm 层：`application/vnd.cordis.plugin.wasm.v1+wasm`

use cordis_plugin_manager::Digest;
use serde::{Deserialize, Serialize};

/// image manifest 媒体类型。
pub const MEDIA_TYPE_OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
/// config 占位 blob 媒体类型。
pub const MEDIA_TYPE_CONFIG: &str = "application/vnd.cordis.plugin.config.v1+json";
/// 运行时 manifest.yaml 层媒体类型。
pub const MEDIA_TYPE_MANIFEST_LAYER: &str = "application/vnd.cordis.plugin.manifest.v1+yaml";
/// 分发侧车 cordis-package.yaml 层媒体类型。
pub const MEDIA_TYPE_PACKAGE_LAYER: &str = "application/vnd.cordis.plugin.package.v1+yaml";
/// wasm 产物层媒体类型。
pub const MEDIA_TYPE_WASM_LAYER: &str = "application/vnd.cordis.plugin.wasm.v1+wasm";

/// OCI content descriptor。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Descriptor {
    /// 媒体类型。
    #[serde(rename = "mediaType")]
    pub media_type: String,
    /// 内容摘要（`sha256:<64 hex>`）。
    pub digest: String,
    /// 字节长度。
    pub size: u64,
}

/// OCI image manifest（schemaVersion 2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageManifest {
    /// 固定为 2。
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    /// 固定为 [`MEDIA_TYPE_OCI_MANIFEST`]。
    #[serde(rename = "mediaType")]
    pub media_type: String,
    /// config 占位 descriptor。
    pub config: Descriptor,
    /// 层：manifest 层 + wasm 层。
    pub layers: Vec<Descriptor>,
}

/// 由运行时 manifest.yaml、侧车 cordis-package.yaml 与 wasm 字节构造 OCI image manifest 及 blob 集合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltArtifact {
    /// config 占位 blob（`{}`）。
    pub config_bytes: Vec<u8>,
    /// 原始运行时 manifest.yaml 字节。
    pub manifest_yaml: Vec<u8>,
    /// 原始侧车 cordis-package.yaml 字节。
    pub package_yaml: Vec<u8>,
    /// 原始 wasm 字节。
    pub wasm: Vec<u8>,
    /// 序列化后的 image manifest 字节。
    pub image_manifest_bytes: Vec<u8>,
}

fn descriptor(media_type: &str, bytes: &[u8]) -> Descriptor {
    Descriptor {
        media_type: media_type.to_owned(),
        digest: Digest::of_bytes(bytes).as_str().to_owned(),
        size: bytes.len() as u64,
    }
}

/// 构造 OCI artifact（digest 均对原始字节计算）。
pub fn build_artifact(manifest_yaml: &[u8], package_yaml: &[u8], wasm: &[u8]) -> BuiltArtifact {
    let config_bytes = b"{}".to_vec();
    let manifest = ImageManifest {
        schema_version: 2,
        media_type: MEDIA_TYPE_OCI_MANIFEST.to_owned(),
        config: descriptor(MEDIA_TYPE_CONFIG, &config_bytes),
        layers: vec![
            descriptor(MEDIA_TYPE_MANIFEST_LAYER, manifest_yaml),
            descriptor(MEDIA_TYPE_PACKAGE_LAYER, package_yaml),
            descriptor(MEDIA_TYPE_WASM_LAYER, wasm),
        ],
    };
    let image_manifest_bytes =
        serde_json::to_vec(&manifest).expect("image manifest 序列化不应失败");
    BuiltArtifact {
        config_bytes,
        manifest_yaml: manifest_yaml.to_vec(),
        package_yaml: package_yaml.to_vec(),
        wasm: wasm.to_vec(),
        image_manifest_bytes,
    }
}

/// 从 image manifest 取唯一的指定媒体类型层。
pub fn find_layer<'a>(
    manifest: &'a ImageManifest,
    media_type: &str,
) -> Result<&'a Descriptor, String> {
    let mut matched = manifest
        .layers
        .iter()
        .filter(|l| l.media_type == media_type);
    let first = matched
        .next()
        .ok_or_else(|| format!("缺少层：{media_type}"))?;
    if matched.next().is_some() {
        return Err(format!("层重复：{media_type}"));
    }
    Ok(first)
}
