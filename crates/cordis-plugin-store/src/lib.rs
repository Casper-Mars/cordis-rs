//! # cordis-plugin-store
//!
//! M5 的**插件分发数据层**（方案 §5.2 / §5.3 / §6.1 / §6.2 / §6.3 / §8.6 的 D1–D4 / D7 / D8 / D10）：
//!
//! - [`Home`]：宿主 home 布局（`--home` > `CORDIS_HOME` > `$HOME/.cordis`；规范化为绝对路径；写命令
//!   建缺失目录；`cordis.yaml` 只读）；
//! - [`Lock`] / [`LockedPlugin`] / [`InstalledVersion`] / [`Source`] / [`SourceKind`] / [`LastFailure`]：
//!   `cordis.lock`（`lock_version: 1`）的读写与校验（`active` / `previous` 指针、`lock_version`、
//!   未知顶层键、空 / 缺文件 = 空表；整文件原子重写、键序固定、数组按 name / version 升序）；
//! - [`Entries`]：托管 entry 树 `plugins.yaml`（复用 loader 的 YAML 与 emit；写回只改 `disabled`，
//!   其余键原样保留；解析不了 / 有 loader 拒绝的值 → `plugin.entries_broken` 且不改任何东西）；
//! - [`Package`] / [`embed_manifest`] / [`sha256_digest`]：`cordis.manifest` 自定义段的读 / 写与
//!   载荷摘要（`sha256(去掉该段后其余字节)`；目录形态 = `sha256(组件)`；缺段 / 多段 / 超大 /
//!   非 UTF-8 → `plugin.package_invalid`）；
//! - [`Finding`] / [`Severity`] / [`check_structure`]：结构检查（只读，只给 finding 不接 CLI）；
//!   D2 的判据（版本目录 / 清单 / `entry` 组件在不在）另有唯一实现 [`locate_version`] +
//!   [`VersionFiles::component`]：`doctor` 的 D2 与宿主解析期的 `StoreResolver` 同源调用；
//! - [`Index`] / [`IndexPlugin`] / [`IndexVersion`] / [`parse_index`] / [`parse_index_sources`] /
//!   [`load_cached_index`] / [`render_index_sources`] / [`write_index_sources`] / [`write_cached_index`] /
//!   [`cached_index_age_seconds`]：索引数据面（§6.4 的 `index.json` v1 容错解析、`index-sources.yaml`
//!   读写与缓存读写 / 年龄；**不抓取**、不选 CLI 码——判起来失败的 `plugin.index_invalid` 等由 CLI 层报）；
//! - [`VendorLock`] / [`VendorPackage`] / [`parse_vendor_lock`] / [`load_vendor_lock`] /
//!   [`verify_vendor_package`]：`vendor.lock`（§6.5）的**唯一一份**解析与整文件 sha256 校验
//!   （`add --vendor` 与 `doctor` 共用；`file` 越界校验在内）；
//! - [`StoreError`] 与 [`codes`]：`plugin.*` 错误码（不进 `cordis_core::ErrorCode`，D-M5-20）。
//!
//! ## 边界
//!
//! - **依赖方向只向下**：只依赖 `cordis-loader`（YAML 解析 / emit / entry 选项校验）与摘要 /
//!   wasm 段读写库；**不含** tokio / wasmtime / HTTP 客户端 / 子进程（`scripts/check-deps.sh` 断言）。
//! - **文件系统只用 `std::fs`**（门禁只放行 `std::fs`；不碰进程 / 网络模块）；所有落盘
//!   走 [`write_atomic`]（临时文件 + fsync + rename）。
//! - **不做 CLI、不调工具、不起宿主、不连网络**；不读不改 `cordis.yaml`。
//! - 本 crate 的公开面（锁 / 条目 / 包段 / 摘要 / 结构检查）是**唯一一份实现**：后续卡（`rscordis`）
//!   只消费，要新增读写就回到这里的模块。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
// 数据层只做纯数据与文件读写，不碰裸指针。
#![forbid(unsafe_code)]

pub mod check;
pub mod entries;
pub mod error;
pub mod home;
pub mod index;
pub mod lock;
pub mod package;
pub mod storage;
pub mod vendor;

pub use check::{
    check_structure, locate_version, Finding, Severity, VersionComponent, VersionDefect,
    VersionFiles, COMPONENT_INVALID_PREFIX, DIGEST_MISMATCH_PREFIX,
};
pub use entries::{row_key, Entries, MANAGED_ENTRIES_FILE};
pub use error::StoreError;
pub use home::Home;
pub use index::{
    cached_index_age_seconds, cached_index_path, load_cached_index, load_index_sources,
    parse_index, parse_index_sources, render_index_sources, valid_source_id, write_cached_index,
    write_index_sources, Index, IndexError, IndexPlugin, IndexSource, IndexVersion, ParsedIndex,
    CACHE_STALE_AFTER_SECONDS, INDEX_VERSION, MAX_INDEX_BYTES, MAX_INDEX_PLUGINS,
};
pub use lock::{
    valid_plugin_name, InstalledVersion, LastFailure, Lock, LockedPlugin, Source, SourceKind,
    DIGEST_PREFIX, LOCK_VERSION,
};
pub use package::{
    embed_manifest, sha256_digest, Package, MAX_COMPONENT_BYTES, MAX_MANIFEST_BYTES, SECTION_NAME,
};
pub use storage::write_atomic;
pub use vendor::{
    load_vendor_lock, parse_vendor_lock, verify_vendor_package, VendorLock, VendorPackage,
    VENDOR_VERSION,
};

/// `plugin.*` 错误码常量（§7.3 的码表；数据层产出的那几个）。
///
/// 与 [`StoreError::code`] 是同一批字符串：按码分桶时用它比对，不手抄字面量。
pub mod codes {
    pub use crate::error::{
        DIGEST_MISMATCH, ENTRIES_BROKEN, ENTRY_BROKEN, INTERNAL, LOCK_BROKEN, MANIFEST_MISMATCH,
        PACKAGE_INVALID, STORE_MISSING, STORE_ORPHAN, USAGE, VENDOR_MISMATCH,
    };
}
