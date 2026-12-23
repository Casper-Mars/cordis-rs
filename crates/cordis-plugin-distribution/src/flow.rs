//! 拉取 → 验签 → 安装/升级的编排：验签在任何 store 变更之前完成，
//! 校验失败不污染旧版本、lockfile 与授权。

use cordis_plugin_manager::{
    check_api_compatibility, check_component, parse_manifest, verify_artifact, ApiRange,
    ComponentInterface, Digest, Manifest, Outcome, SignatureInfo, Store, VersionRecord,
};

use crate::error::DistError;
use crate::index::MarketIndex;
use crate::oci::{OciClient, PulledArtifact};
use crate::reference::OciReference;
use crate::signature::{verify_signature, SignaturePolicy, SignatureVerification, TrustRoot};
use crate::transport::Transport;

/// 拉取并完成验签的产物。
#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedPull {
    /// 已按 OCI digest 校验的原始字节。
    pub pulled: PulledArtifact,
    /// 解析后的 manifest。
    pub manifest: Manifest,
    /// 组件接口静态检查报告（imports / exports）。
    pub component: ComponentInterface,
    /// 验签结论（写入 lockfile）。
    pub signature: SignatureInfo,
}

/// 拉取 OCI artifact，解析 manifest 并执行真实签名校验（绑定 manifest 与产物）。
pub fn pull_and_verify<T: Transport>(
    client: &OciClient<T>,
    reference: &OciReference,
    trust_root: &TrustRoot,
    policy: SignaturePolicy,
) -> Result<VerifiedPull, DistError> {
    let pulled = client.pull(reference)?;
    let text = std::str::from_utf8(&pulled.manifest_yaml)
        .map_err(|_| DistError::ManifestInvalid("manifest.yaml 不是合法 UTF-8".to_owned()))?;
    let package_text = std::str::from_utf8(&pulled.package_yaml)
        .map_err(|_| DistError::ManifestInvalid("cordis-package.yaml 不是合法 UTF-8".to_owned()))?;
    let parsed = parse_manifest(text, package_text)?;
    let verification =
        verify_signature(&pulled.manifest_yaml, &parsed.manifest, trust_root, policy)?;
    verify_artifact(&parsed.manifest.digest, &pulled.wasm)?;
    let component = check_component(&pulled.wasm)?;
    let signature = match verification {
        SignatureVerification::Verified { key_id } => SignatureInfo::verified(key_id),
        SignatureVerification::Absent => SignatureInfo::unverified(),
    };
    Ok(VerifiedPull {
        pulled,
        manifest: parsed.manifest,
        component,
        signature,
    })
}

/// 解析索引条目并在任何 store 变更之前核验实包的名称、版本和产物摘要。
pub fn pull_indexed<T: Transport>(
    client: &OciClient<T>,
    index: &MarketIndex,
    spec: &str,
    trust_root: &TrustRoot,
    policy: SignaturePolicy,
) -> Result<(OciReference, VerifiedPull), DistError> {
    index.validate()?;
    let (name, version) = spec
        .split_once('@')
        .map_or((spec, None), |(name, version)| (name, Some(version)));
    let item = index
        .resolve(name, version)
        .ok_or_else(|| DistError::IndexInvalid(format!("索引中没有 {spec}")))?;
    let reference = OciReference::parse(&item.oci)?;
    let verified = pull_and_verify(client, &reference, trust_root, policy)?;
    let manifest = &verified.manifest;
    if manifest.name != name || manifest.version != item.version {
        return Err(DistError::IndexIdentityMismatch(format!(
            "索引声明 {name}@{}，registry 返回 {}@{}",
            item.version, manifest.name, manifest.version
        )));
    }
    check_index_digest(&item.digest, &manifest.digest)?;
    Ok((reference, verified))
}

/// 安装已绑定索引的包；已装当前版本完全一致时不做额外写入并返回 `None`。
/// 同名不同版本需显式 upgrade，不能用 add 悄悄切换当前版本。
pub fn install_indexed(
    store: &Store,
    reference: &OciReference,
    verified: &VerifiedPull,
) -> Result<Option<Outcome>, DistError> {
    let manifest = &verified.manifest;
    check_api_compatibility(&ApiRange::parse(&manifest.api)?, store.host_api())?;
    let lock = store.load_lockfile()?;
    if let Some(existing) = lock.plugins.get(&manifest.name) {
        let current = &existing.current;
        let expected =
            VersionRecord::from_manifest_with(manifest, &current.source, &verified.signature);
        if current != &expected {
            return Err(DistError::IndexDigestMismatch(format!(
                "已装 {}@{} 与索引包 {}@{} 不一致；升级请使用 upgrade",
                manifest.name, current.version, manifest.name, manifest.version
            )));
        }
        let installed = store.read_locked_package(&manifest.name, current)?;
        if installed.manifest_yaml != verified.pulled.manifest_yaml
            || installed.package_yaml != verified.pulled.package_yaml
            || installed.wasm != verified.pulled.wasm
        {
            return Err(DistError::IndexDigestMismatch(format!(
                "已装 {}@{} 的包文件与索引包不一致",
                manifest.name, current.version
            )));
        }
        return Ok(None);
    }
    Ok(Some(store.install_bytes(
        &reference.original,
        &verified.pulled.manifest_yaml,
        &verified.pulled.package_yaml,
        &verified.pulled.wasm,
        verified.signature.clone(),
    )?))
}

fn check_index_digest(expected: &str, actual: &str) -> Result<(), DistError> {
    if Digest::parse(expected)? != Digest::parse(actual)? {
        return Err(DistError::IndexDigestMismatch(format!(
            "索引 digest {expected} 与实包 digest {actual} 不一致"
        )));
    }
    Ok(())
}

/// 拉取 → 验签 → 安装；任何校验失败都发生在 store 变更之前。
pub fn pull_install<T: Transport>(
    client: &OciClient<T>,
    reference: &OciReference,
    trust_root: &TrustRoot,
    policy: SignaturePolicy,
    store: &Store,
    index_digest: Option<&str>,
) -> Result<Outcome, DistError> {
    let verified = pull_and_verify(client, reference, trust_root, policy)?;
    if let Some(expected) = index_digest {
        check_index_digest(expected, &verified.manifest.digest)?;
    }
    let outcome = store.install_bytes(
        &reference.original,
        &verified.pulled.manifest_yaml,
        &verified.pulled.package_yaml,
        &verified.pulled.wasm,
        verified.signature,
    )?;
    Ok(outcome)
}

/// 拉取 → 验签 → 升级；任何校验失败都不动旧版本、lockfile 与授权。
pub fn pull_upgrade<T: Transport>(
    client: &OciClient<T>,
    name: &str,
    reference: &OciReference,
    trust_root: &TrustRoot,
    policy: SignaturePolicy,
    store: &Store,
    index_digest: Option<&str>,
) -> Result<Outcome, DistError> {
    let verified = pull_and_verify(client, reference, trust_root, policy)?;
    if let Some(expected) = index_digest {
        check_index_digest(expected, &verified.manifest.digest)?;
    }
    let outcome = store.upgrade_bytes(
        name,
        &reference.original,
        &verified.pulled.manifest_yaml,
        &verified.pulled.package_yaml,
        &verified.pulled.wasm,
        verified.signature,
    )?;
    Ok(outcome)
}
