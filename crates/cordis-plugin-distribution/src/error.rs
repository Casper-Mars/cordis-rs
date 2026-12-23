//! 分发链路错误类型（机读码对齐 CLI 契约）。

use std::fmt;

use cordis_plugin_manager::Error as ManagerError;

/// OCI 引用 / 传输 / manifest 布局 / 信任根 / 验签 / store 的错误面。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DistError {
    /// `oci://` 引用非法。
    InvalidReference(String),
    /// 传输或 registry 响应错误（拉取）。
    PullFailed(String),
    /// 传输或 registry 响应错误（推送）。
    PushFailed(String),
    /// 推送目标不是本地/隔离 registry（禁止对外发布）。
    PushRefused(String),
    /// OCI image manifest 结构或层布局非法。
    ManifestInvalid(String),
    /// 拉取到的 blob / manifest digest 或大小与声明不符（遭篡改或损坏）。
    OciDigestMismatch(String),
    /// 信任根文件缺失 / JSON 非法 / 公钥非法。
    TrustRootInvalid(String),
    /// `--registry-ca` 文件缺失 / 非 PEM / 无证书（或 TLS 连接器构建失败）。
    RegistryCaInvalid(String),
    /// 静态市场索引 JSON 非法或条目未通过校验。
    IndexInvalid(String),
    /// 索引解析出的插件名或版本与实包不一致。
    IndexIdentityMismatch(String),
    /// 索引、已安装版本与实包的产物摘要或包内容不一致。
    IndexDigestMismatch(String),
    /// 策略要求签名但 manifest 未提供 `signature`。
    SignatureMissing,
    /// 签名格式非法或密码学验证不通过。
    SignatureInvalid(String),
    /// 签名使用的 key id 不在宿主信任根中。
    SignatureUnknownKey(String),
    /// 透传本地 store / manifest 错误（保留其机读码与退出码）。
    Manager(ManagerError),
}

impl DistError {
    /// 机读错误码。
    pub fn code(&self) -> &'static str {
        match self {
            DistError::InvalidReference(_) => "plugin.oci_invalid_reference",
            DistError::PullFailed(_) => "plugin.oci_pull_failed",
            DistError::PushFailed(_) => "plugin.oci_push_failed",
            DistError::PushRefused(_) => "plugin.oci_push_refused",
            DistError::ManifestInvalid(_) => "plugin.oci_manifest_invalid",
            DistError::OciDigestMismatch(_) => "plugin.oci_digest_mismatch",
            DistError::TrustRootInvalid(_) => "plugin.trust_root_invalid",
            DistError::RegistryCaInvalid(_) => "plugin.oci_ca_invalid",
            DistError::IndexInvalid(_) => "plugin.index_invalid",
            DistError::IndexIdentityMismatch(_) => "plugin.index_identity_mismatch",
            DistError::IndexDigestMismatch(_) => "plugin.index_digest_mismatch",
            DistError::SignatureMissing => "plugin.signature_missing",
            DistError::SignatureInvalid(_) => "plugin.signature_invalid",
            DistError::SignatureUnknownKey(_) => "plugin.signature_unknown_key",
            DistError::Manager(e) => e.code(),
        }
    }

    /// CLI 退出码：0 成功由调用方处理；2 用法；3 校验/验签/store；4 网络传输；5 写入失败。
    pub fn exit_code(&self) -> i32 {
        match self {
            DistError::PullFailed(_) | DistError::PushFailed(_) => 4,
            DistError::Manager(e) => match e.code() {
                "plugin.write_failed" | "plugin.read_failed" => 5,
                _ => 3,
            },
            _ => 3,
        }
    }
}

impl From<ManagerError> for DistError {
    fn from(e: ManagerError) -> Self {
        DistError::Manager(e)
    }
}

impl fmt::Display for DistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DistError::InvalidReference(msg) => write!(f, "OCI 引用非法：{msg}"),
            DistError::PullFailed(msg) => write!(f, "OCI 拉取失败：{msg}"),
            DistError::PushFailed(msg) => write!(f, "OCI 推送失败：{msg}"),
            DistError::PushRefused(msg) => write!(f, "拒绝推送：{msg}"),
            DistError::ManifestInvalid(msg) => write!(f, "OCI manifest 无效：{msg}"),
            DistError::OciDigestMismatch(msg) => write!(f, "OCI digest 不符：{msg}"),
            DistError::TrustRootInvalid(msg) => write!(f, "信任根无效：{msg}"),
            DistError::RegistryCaInvalid(msg) => write!(f, "registry CA 无效：{msg}"),
            DistError::IndexInvalid(msg) => write!(f, "市场索引无效：{msg}"),
            DistError::IndexIdentityMismatch(msg) => write!(f, "索引身份不一致：{msg}"),
            DistError::IndexDigestMismatch(msg) => write!(f, "索引包不一致：{msg}"),
            DistError::SignatureMissing => write!(f, "manifest 缺少 signature 字段"),
            DistError::SignatureInvalid(msg) => write!(f, "签名无效：{msg}"),
            DistError::SignatureUnknownKey(id) => write!(f, "签名 key id 不在宿主信任根：{id}"),
            DistError::Manager(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for DistError {}
