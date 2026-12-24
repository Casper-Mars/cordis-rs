//! 数据层的错误类型与 `plugin.*` 错误码常量（M5 方案 §7.3 / D-M5-20）。
//!
//! 数据层**不**把 `plugin.*` 塞进 `cordis_core::ErrorCode`（D-M5-20）：这里的码是 CLI 错误码表里的
//! 稳定字符串，由 CLI 层按码映射退出码。数据层只在「锁 / 条目 / 包段 / 结构检查」这几处产出码，
//! 不产出 `wasm.*`（那归 M4 的加载前校验）。

use std::fmt;

/// `cordis.lock` 解析不了 / 版本不支持 / 指针悬空（§7.3）。
pub const LOCK_BROKEN: &str = "plugin.lock_broken";
/// `plugins.yaml` 解析不了 / 有 loader 不接受的值 / 同名重复 / id 冲突（§7.3）。
pub const ENTRIES_BROKEN: &str = "plugin.entries_broken";
/// 托管 entry 引用未装插件 / 无 active（`doctor` D8，§7.3）。
pub const ENTRY_BROKEN: &str = "plugin.entry_broken";
/// 组件里没有 / 有多个 `cordis.manifest` 段；清单不是合法 UTF-8；超大（§7.3）。
pub const PACKAGE_INVALID: &str = "plugin.package_invalid";
/// 载荷 sha256 与清单 `digest`（或锁里的 `digest`）不符（§7.3）。
pub const DIGEST_MISMATCH: &str = "plugin.digest_mismatch";
/// 落盘清单的摘要与锁里的 `manifest_sha256` 不一致（§7.3）。
pub const MANIFEST_MISMATCH: &str = "plugin.manifest_mismatch";
/// 锁里有版本但目录 / 清单 / 组件缺（§7.3）。
pub const STORE_MISSING: &str = "plugin.store_missing";
/// 目录里有版本但锁里没有（`doctor` D10 警告，§7.3）。
pub const STORE_ORPHAN: &str = "plugin.store_orphan";
/// `vendor.lock` 与 `vendor/` 不一致（§7.3：`doctor` 与 `add --vendor` 的整文件校验共用这一码）。
pub const VENDOR_MISMATCH: &str = "plugin.vendor_mismatch";
/// 用法错（home 解析不出来等，由 CLI 层兜底；§7.3）。
pub const USAGE: &str = "plugin.usage";
/// 数据层内部错误（文件读写失败等，§7.3 的兜底码）。
pub const INTERNAL: &str = "plugin.internal";

/// 数据层错误：稳定的 `plugin.*` 码 + 消息（消息里带文件路径，§7.3 的「消息必须包含」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreError {
    code: &'static str,
    message: String,
}

impl StoreError {
    /// 用错误码与消息造一个错误。
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// 稳定可机读的错误码（`plugin.*` 字符串）。
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// 给人读的消息（带文件路径 / 字段 / 期望值）。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for StoreError {}
