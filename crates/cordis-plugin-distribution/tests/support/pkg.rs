//! 测试包构造与 ed25519 测试签名（固定测试种子，不是真实私钥）。
//! 运行时 manifest.yaml 严格 M4 v1.1 闭集九字段；digest / signature / config_schema 在 cordis-package.yaml。

use cordis_plugin_manager::Digest;
use ed25519_dalek::{Signer, SigningKey};

pub const TEST_KEY_ID: &str = "cordis-test-key";
const TEST_SEED: [u8; 32] = [7u8; 32];

#[allow(dead_code)]
pub fn test_signing_key() -> SigningKey {
    SigningKey::from_bytes(&TEST_SEED)
}

#[allow(dead_code)]
pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[allow(dead_code)]
pub fn trust_root_json() -> String {
    let vk = test_signing_key().verifying_key();
    format!(
        "{{\"keys\":[{{\"id\":\"{TEST_KEY_ID}\",\"scheme\":\"ed25519\",\"public_key\":\"{}\"}}]}}",
        hex_encode(vk.as_bytes())
    )
}

/// 一对测试包文件：运行时 manifest.yaml + 分发侧车 cordis-package.yaml。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestPackage {
    /// 运行时 manifest.yaml 字节（M4 v1.1 闭集）。
    pub runtime: Vec<u8>,
    /// 侧车 cordis-package.yaml 字节（含 digest / signature）。
    pub package: Vec<u8>,
}

/// 构造运行时 manifest.yaml + 侧车（无签名）。
#[allow(dead_code)]
pub fn manifest_yaml(
    name: &str,
    version: &str,
    artifact: impl AsRef<[u8]>,
    signature: Option<&str>,
) -> TestPackage {
    let digest = Digest::of_bytes(artifact.as_ref()).as_str().to_owned();
    let sig_line = match signature {
        Some(sig) => format!("signature: \"{sig}\"\n"),
        None => String::new(),
    };
    TestPackage {
        runtime: format!(
            r#"manifest: 1
name: {name}
version: {version}
runtime: wasm-component
api: ">=0.1.0 <0.2.0"
entry: plugin.wasm
subscribe: []
emit: []
capabilities: [log]
"#
        )
        .into_bytes(),
        package: format!("name: {name}\nversion: {version}\ndigest: {digest}\n{sig_line}")
            .into_bytes(),
    }
}

/// 对包签名并写入侧车 signature 字段（签名绑定运行时 manifest 与侧车身份/digest）。
#[allow(dead_code)]
pub fn sign_manifest(pkg: &TestPackage, key_id: &str) -> TestPackage {
    let text = std::str::from_utf8(&pkg.runtime).unwrap();
    let side = std::str::from_utf8(&pkg.package).unwrap();
    let parsed = cordis_plugin_manager::parse_manifest(text, side).unwrap();
    let payload = cordis_plugin_distribution::signing_payload(&pkg.runtime, &parsed.manifest);
    let sig = test_signing_key().sign(&payload);
    let sig_value = format!("ed25519:{key_id}:{}", hex_encode(&sig.to_bytes()));
    let mut side = side.to_owned();
    side.push_str(&format!("signature: \"{sig_value}\"\n"));
    TestPackage {
        runtime: pkg.runtime.clone(),
        package: side.into_bytes(),
    }
}

#[allow(dead_code)]
pub fn signed_manifest(name: &str, version: &str, artifact: impl AsRef<[u8]>) -> TestPackage {
    let unsigned = manifest_yaml(name, version, artifact, None);
    sign_manifest(&unsigned, TEST_KEY_ID)
}

#[allow(dead_code)]
pub fn unsigned_manifest(name: &str, version: &str, artifact: impl AsRef<[u8]>) -> TestPackage {
    manifest_yaml(name, version, artifact, None)
}

#[allow(dead_code)]
pub fn component(tag: &[u8]) -> Vec<u8> {
    let mut name = b"cordis.".to_vec();
    name.extend_from_slice(tag);
    let mut content = vec![name.len() as u8];
    content.extend_from_slice(&name);
    let mut out = b"\0asm\x0d\x00\x01\x00".to_vec();
    out.push(0);
    out.push(content.len() as u8);
    out.extend_from_slice(&content);
    out
}
