//! 本地插件管理错误类型（纯值类型，不依赖内核错误码）。

use std::fmt;

/// 本 crate 的错误面。每条带可读上下文；调用方按 `_` 分支匹配。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// manifest 结构或字段非法。
    Manifest(String),
    /// 插件自身版本或 API 范围解析失败。
    Version(String),
    /// manifest 声明的 API 范围与宿主插件 API 版本不兼容。
    ApiIncompatible {
        /// manifest 声明的兼容范围。
        range: String,
        /// 宿主实现的插件 API 版本。
        host: String,
    },
    /// digest 格式非法。
    Digest(String),
    /// 产物字节与 manifest 声明的 digest 不符。
    DigestMismatch {
        /// manifest 声明的 digest。
        expected: String,
        /// 实际字节算出的 digest。
        actual: String,
    },
    /// 名称或路径越出调用方指定的 store 根 / 包目录。
    PathEscape(String),
    /// 宿主 IO 写入失败（含原子替换失败）。
    WriteFailed(String),
    /// 宿主 IO 读取失败。
    ReadFailed(String),
    /// 产物不是合法 WebAssembly component 或接口静态检查失败。
    ComponentInvalid(String),
    /// 授权记录操作非法（服务未在 manifest 请求、空列表、插件未安装等）。
    Grant(String),
    /// 升级引入的新增能力尚未显式授权（fail-closed：lock 指针不切换）。
    GrantRequired(Vec<String>),
    /// 运行时或回滚前由宿主签名策略拒绝。
    Signature {
        /// 验签器提供的稳定错误码。
        code: &'static str,
        /// 拒绝原因。
        reason: String,
    },
    /// store 逻辑错误（已安装、未安装、lockfile 损坏等）。
    Store(String),
}

impl Error {
    /// 机读错误码，与 CLI 失败恢复契约对齐。
    pub fn code(&self) -> &'static str {
        match self {
            Error::Manifest(_) => "plugin.manifest_invalid",
            Error::Version(_) => "plugin.version_invalid",
            Error::ApiIncompatible { .. } => "plugin.api_incompatible",
            Error::Digest(_) => "plugin.digest_invalid",
            Error::DigestMismatch { .. } => "plugin.digest_mismatch",
            Error::PathEscape(_) => "plugin.path_escape",
            Error::WriteFailed(_) => "plugin.write_failed",
            Error::ReadFailed(_) => "plugin.read_failed",
            Error::ComponentInvalid(_) => "plugin.component_invalid",
            Error::Grant(_) => "plugin.grant_invalid",
            Error::GrantRequired(_) => "plugin.grant_required",
            Error::Signature { code, .. } => code,
            Error::Store(_) => "plugin.store_error",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Manifest(msg) => write!(f, "manifest 无效：{msg}"),
            Error::Version(msg) => write!(f, "版本字段无效：{msg}"),
            Error::ApiIncompatible { range, host } => {
                write!(
                    f,
                    "插件 API 版本不兼容：manifest.api = {range}，宿主插件 API = {host}"
                )
            }
            Error::Digest(msg) => write!(f, "digest 无效：{msg}"),
            Error::DigestMismatch { expected, actual } => {
                write!(f, "产物 sha256 不符：期望 {expected}，实际 {actual}")
            }
            Error::PathEscape(msg) => write!(f, "路径越界：{msg}"),
            Error::WriteFailed(msg) => write!(f, "写入失败：{msg}"),
            Error::ReadFailed(msg) => write!(f, "读取失败：{msg}"),
            Error::ComponentInvalid(msg) => write!(f, "组件接口无效：{msg}"),
            Error::Grant(msg) => write!(f, "授权记录操作无效：{msg}"),
            Error::GrantRequired(missing) => write!(
                f,
                "请求的能力尚未授权（fail-closed，lock 未切换）：{}；请先 grant 后重试",
                if missing.is_empty() {
                    "(unknown)".to_owned()
                } else {
                    missing.join(", ")
                }
            ),
            Error::Signature { reason, .. } => write!(f, "包签名未获信任：{reason}"),
            Error::Store(msg) => write!(f, "本地 store 错误：{msg}"),
        }
    }
}

impl std::error::Error for Error {}
