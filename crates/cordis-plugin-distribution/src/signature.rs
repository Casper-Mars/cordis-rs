//! 使用 ed25519-dalek 与宿主提供的信任根校验 v2 包签名。
//! 运行时清单、包侧车的业务字段与实际产物摘要必须一起核对；不读取私钥。

use std::collections::BTreeMap;

use cordis_plugin_manager::{
    Digest, Error as ManagerError, Manifest, PackageSignatureVerifier, SignatureInfo,
};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;

use crate::error::DistError;

/// 签名前缀（ed25519）。
pub const SIGNATURE_SCHEME: &str = "ed25519";

/// 信任根中的一把公钥。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedKey {
    /// key id（与 manifest signature 中的 key id 比对）。
    pub id: String,
    /// ed25519 公钥原始 32 字节。
    pub public_key: [u8; 32],
}

/// 宿主信任根：key id → ed25519 公钥。由宿主提供，不从 manifest / registry 读取。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustRoot {
    keys: BTreeMap<String, [u8; 32]>,
}

#[derive(Debug, Deserialize)]
struct TrustRootFile {
    keys: Vec<TrustKeyEntry>,
}

#[derive(Debug, Deserialize)]
struct TrustKeyEntry {
    id: String,
    scheme: String,
    public_key: String,
}

impl TrustRoot {
    /// 从 JSON 解析信任根：
    /// `{"keys":[{"id":"...","scheme":"ed25519","public_key":"<64 hex>"}]}`。
    pub fn from_json_str(json: &str) -> Result<Self, DistError> {
        let parsed: TrustRootFile = serde_json::from_str(json)
            .map_err(|e| DistError::TrustRootInvalid(format!("JSON 解析失败：{e}")))?;
        if parsed.keys.is_empty() {
            return Err(DistError::TrustRootInvalid(
                "信任根至少需要一把公钥".to_owned(),
            ));
        }
        let mut root = Self::default();
        for entry in parsed.keys {
            root.add_key(&entry.id, &entry.scheme, &entry.public_key)?;
        }
        Ok(root)
    }

    /// 加入一把公钥并做格式校验（ed25519 / 64 hex / 合法曲线点）。
    pub fn add_key(
        &mut self,
        id: &str,
        scheme: &str,
        public_key_hex: &str,
    ) -> Result<(), DistError> {
        if id.is_empty() {
            return Err(DistError::TrustRootInvalid("key id 不能为空".to_owned()));
        }
        if scheme != SIGNATURE_SCHEME {
            return Err(DistError::TrustRootInvalid(format!(
                "仅支持 {SIGNATURE_SCHEME}：{scheme}"
            )));
        }
        let bytes = decode_hex32(public_key_hex).ok_or_else(|| {
            DistError::TrustRootInvalid(format!("公钥必须是 64 位十六进制：{id}"))
        })?;
        VerifyingKey::from_bytes(&bytes).map_err(|e| {
            DistError::TrustRootInvalid(format!("公钥不是合法 ed25519 曲线点：{id}（{e}）"))
        })?;
        if self.keys.insert(id.to_owned(), bytes).is_some() {
            return Err(DistError::TrustRootInvalid(format!("key id 重复：{id}")));
        }
        Ok(())
    }

    /// 信任根中是否含某 key id。
    pub fn contains(&self, id: &str) -> bool {
        self.keys.contains_key(id)
    }

    /// key 数量。
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

/// 验签结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureVerification {
    /// manifest 未带 signature。
    Absent,
    /// 已通过信任根中某把 key 验证。
    Verified {
        /// 验证通过的 key id。
        key_id: String,
    },
}

/// 签名策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignaturePolicy {
    /// 必须带签名并验证通过（OCI 分发默认）。
    Required,
    /// 允许无签名（视为未验签）；一旦带签名就必须验证通过。
    Optional,
}

/// 构造被签名消息 v2：绑定运行时 manifest 原始字节摘要（覆盖 M4 v1.1 全部安全字段
/// manifest/name/version/runtime/api/entry/subscribe/emit/capabilities）与侧车身份/digest/config_schema。
///
/// ```text
/// cordis-plugin-signature-v2
/// runtime-manifest-sha256=<sha256(manifest.yaml 原始字节)>
/// package-name=<sidecar.name>
/// package-version=<sidecar.version>
/// digest=<sidecar.digest>
/// package-config-sha256=<sha256(canonical config_schema JSON) 或空串>
/// ```
pub fn signing_payload(runtime_manifest_yaml: &[u8], manifest: &Manifest) -> Vec<u8> {
    let runtime_sha = Digest::of_bytes(runtime_manifest_yaml);
    let runtime_sha = runtime_sha
        .as_str()
        .strip_prefix("sha256:")
        .unwrap_or(runtime_sha.as_str());
    let config_sha = manifest
        .config_schema
        .as_ref()
        .and_then(|value| serde_json::to_vec(value).ok())
        .map(|bytes| {
            let digest = Digest::of_bytes(&bytes);
            digest
                .as_str()
                .strip_prefix("sha256:")
                .unwrap_or(digest.as_str())
                .to_owned()
        })
        .unwrap_or_default();
    format!(
        "cordis-plugin-signature-v2\nruntime-manifest-sha256={runtime_sha}\npackage-name={}\npackage-version={}\ndigest={}\npackage-config-sha256={config_sha}\n",
        manifest.name, manifest.version, manifest.digest
    )
    .into_bytes()
}

/// 校验 manifest 签名。仅在 `signature` 存在时才可能返回 `Verified`，
/// 不存在时按策略返回 `Absent` 或 [`DistError::SignatureMissing`]。
pub fn verify_signature(
    runtime_manifest_yaml: &[u8],
    manifest: &Manifest,
    trust_root: &TrustRoot,
    policy: SignaturePolicy,
) -> Result<SignatureVerification, DistError> {
    let raw = match manifest.signature.as_deref() {
        Some(s) if !s.is_empty() => s,
        _ => {
            return match policy {
                SignaturePolicy::Required => Err(DistError::SignatureMissing),
                SignaturePolicy::Optional => Ok(SignatureVerification::Absent),
            };
        }
    };
    let (key_id, sig_bytes) = parse_signature(raw)?;
    let pubkey = trust_root
        .keys
        .get(key_id)
        .ok_or_else(|| DistError::SignatureUnknownKey(key_id.to_owned()))?;
    let verifying_key = VerifyingKey::from_bytes(pubkey).map_err(|e| {
        DistError::TrustRootInvalid(format!("公钥不是合法 ed25519 曲线点：{key_id}（{e}）"))
    })?;
    let signature = Signature::from_bytes(&sig_bytes);
    let payload = signing_payload(runtime_manifest_yaml, manifest);
    verifying_key
        .verify_strict(&payload, &signature)
        .map_err(|_| {
            DistError::SignatureInvalid(format!(
                "ed25519 验证不通过（key={key_id}）；manifest 或产物可能被篡改"
            ))
        })?;
    Ok(SignatureVerification::Verified {
        key_id: key_id.to_owned(),
    })
}

/// 将 distribution 的既有验签器注入 manager 的激活/回滚门。
#[derive(Debug, Clone)]
pub struct TrustedSignatures {
    root: TrustRoot,
    policy: SignaturePolicy,
}

impl TrustedSignatures {
    /// 信任根由宿主配置，不读取包内或 lock 内的密钥。
    pub fn new(root: TrustRoot, policy: SignaturePolicy) -> Self {
        Self { root, policy }
    }
}

impl PackageSignatureVerifier for TrustedSignatures {
    fn verify(
        &self,
        runtime_manifest: &[u8],
        manifest: &Manifest,
        required: bool,
    ) -> Result<SignatureInfo, ManagerError> {
        let policy = if required {
            SignaturePolicy::Required
        } else {
            self.policy
        };
        let result =
            verify_signature(runtime_manifest, manifest, &self.root, policy).map_err(|error| {
                ManagerError::Signature {
                    code: error.code(),
                    reason: error.to_string(),
                }
            })?;
        Ok(match result {
            SignatureVerification::Verified { key_id } => SignatureInfo::verified(key_id),
            SignatureVerification::Absent => SignatureInfo::unverified(),
        })
    }
}

fn parse_signature(raw: &str) -> Result<(&str, [u8; 64]), DistError> {
    let mut parts = raw.splitn(3, ':');
    let scheme = parts.next().unwrap_or("");
    let key_id = parts.next().unwrap_or("");
    let sig_hex = parts.next().unwrap_or("");
    if scheme != SIGNATURE_SCHEME || key_id.is_empty() {
        return Err(DistError::SignatureInvalid(format!(
            "签名必须形如 {SIGNATURE_SCHEME}:<key-id>:<128 hex>：{raw}"
        )));
    }
    if sig_hex.len() != 128 {
        return Err(DistError::SignatureInvalid(
            "ed25519 签名必须是 128 位十六进制".to_owned(),
        ));
    }
    let mut out = [0u8; 64];
    for (i, chunk) in sig_hex.as_bytes().chunks(2).enumerate() {
        let hi = hex_val(chunk[0]);
        let lo = hex_val(chunk[1]);
        match (hi, lo) {
            (Some(hi), Some(lo)) => out[i] = (hi << 4) | lo,
            _ => {
                return Err(DistError::SignatureInvalid(
                    "签名含非十六进制字符".to_owned(),
                ));
            }
        }
    }
    Ok((key_id, out))
}

fn decode_hex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in text.as_bytes().chunks(2).enumerate() {
        let hi = hex_val(chunk[0])?;
        let lo = hex_val(chunk[1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
