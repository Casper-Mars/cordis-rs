//! # cordis-plugin-manager
//!
//! cordis-v4 issue #6 首期**本地插件管理**的宿主侧 crate（独立宿主 crate，不进
//! `cordis-core` / `cordis-loader`，保持内核零特化与不变式 6）。
//!
//! 当前面：
//!
//! - [`manifest`]：九字段 manifest 解析与结构校验，未知字段保留；
//! - [`version`]：三条独立版本轴（插件自身版本 / 插件 API 兼容范围 / 宿主 WIT API 版本）分离与兼容性比对；
//! - [`digest`]：`sha256:<hex>` 解析与产物字节 digest 校验；
//! - [`io`]：宿主二进制 IO 接缝 [`io::HostIo`] 与 [`io::StdHostIo`]；
//! - [`store`]：调用方指定根目录的本地 store、`cordis.lock`、原子安装 / 升级 / 回滚 / 移除。
//!
//! 明确**不做**、且不得宣称已验证或激活：真实签名验签、权限授权、#5 的 Wasm 后端实例化与运行时热换。
//! store 根目录由调用方指定，二进制 IO 留在宿主。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
#![forbid(unsafe_code)]

pub mod cli;
pub mod component;
pub mod digest;
pub mod error;
pub mod grants;
pub mod io;
pub mod manifest;
pub mod store;
pub mod version;

pub use component::{check_component, ComponentInterface};
pub use digest::{verify_artifact, Digest};
pub use error::Error;
pub use grants::{is_canonical_capability, Grants, CANONICAL_CAPABILITIES, GRANTS_FILE};
pub use io::{HostIo, StdHostIo};
pub use manifest::{
    parse_manifest, parse_package_sidecar, parse_runtime_manifest, validate_manifest, Capabilities,
    Manifest, PackageSidecar, ParsedManifest, RuntimeManifest, SignatureStatus, PACKAGE_FILE,
    RUNTIME_CAPABILITIES, SUPPORTED_RUNTIME,
};
pub use store::{
    InspectOutcome, LockEntry, Lockfile, Outcome, PackageSignatureVerifier, SignatureInfo, Store,
    VerifiedPackage, VersionChange, VersionRecord, LOCKFILE, MANIFEST_FILE,
};
pub use version::{check_api_compatibility, ApiRange, HostApiVersion, PluginVersion};
