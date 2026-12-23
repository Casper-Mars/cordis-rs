//! # cordis-plugin-distribution
//!
//! cordis-v4 issue #6 第二阶段的**宿主侧 OCI 分发链路与真实签名校验**（独立宿主 crate，
//! 不改 `cordis-core` / `cordis-loader`）。
//!
//! - [`mod@reference`]：`oci://` 引用解析；
//! - [`transport`]：HTTP 传输接缝 [`transport::Transport`] 与默认 [`transport::UreqTransport`]；
//! - [`layout`]：OCI image manifest + 三个 layer（manifest.yaml / cordis-package.yaml / wasm）；
//! - [`oci`]：OCI pull/push 与逐 blob digest 校验；
//! - [`signature`]：ed25519 真实验签、宿主信任根、签名策略（绑定 manifest 与产物）；
//! - [`flow`]：拉取 → 验签 → 安装/升级，校验失败不污染旧版本与授权；
//! - [`index`]：静态 JSON 市场索引（元数据 / 搜索 / 版本列表，不接外网、不发布）；
//! - [`cli`]：宿主 `cordis` CLI（本地命令委托 manager，`oci://` 命令走本 crate）。
//!
//! HTTPS 为默认，明文与 push 只允许本地/隔离 registry；本 crate 不持有私钥。
//! 运行时激活由宿主负责，本 crate 的 CLI 只报告安装状态。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
#![forbid(unsafe_code)]

pub mod cli;
pub mod error;
pub mod flow;
pub mod index;
pub mod layout;
pub mod oci;
pub mod reference;
pub mod signature;
pub mod transport;

pub use error::DistError;
pub use flow::{
    install_indexed, pull_and_verify, pull_indexed, pull_install, pull_upgrade, VerifiedPull,
};
pub use index::{MarketIndex, PluginEntry, VersionEntry, INDEX_SCHEMA_VERSION};
pub use oci::{OciClient, PulledArtifact};
pub use reference::OciReference;
pub use signature::{
    signing_payload, verify_signature, SignaturePolicy, SignatureVerification, TrustRoot,
    TrustedKey,
};
pub use transport::{HttpResponse, Transport, UreqTransport};
