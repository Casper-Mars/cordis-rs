//! 路径包含判定（P1-07 / T5；方案 v1.0 §6.5 / §8 I5·I6·I8 + 账本 P107-B31；上游
//! `packages/fs/fs-sandbox/src/containment.ts`，逐行为）。
//!
//! 一条函数：[`is_path_under`] —— 目标是不是某个可写根、或在它下面。两条路：
//!
//! 1. **词法快路径**：`path == root` 或 `path` 以 `root + 分隔符` 开头 ⇒ `true`（大小写按平台：
//!    Windows 不敏感、Linux / macOS 敏感 —— 与上游 `process.platform !== 'win32'` 同）。
//! 2. **身份回溯**：拼写对不上时（别名：符号链祖先 / 8.3 名 / 大小写），从 `path` 逐级上溯，把每一级
//!    的 `(dev, ino)` 与 `root` 的身份比较：相同 ⇒ `true`；到根仍不同 ⇒ `false`。
//!
//! 失败口径与上游逐条同（`statIfPresent`）：
//!
//! - `root` 取元数据失败且是「缺失」（`ENOENT` / `ENOTDIR`）⇒ `Ok(false)`（缺失的根什么都框不住）；
//! - 其它失败（包括上溯途中某一级的非缺失失败）⇒ 按宿主 errno 归类成 [`FsFault`]（`from_errno("stat", …)`），
//!   **不静默** —— "读不到就当成不在里面" 会把一个权限错误伪装成越界。
//!
//! 边界（I2 / I8）：本文件只 `use std::fs`（`metadata` 与身份位）—— 这是 `crates/dsh-core/src/fs_sandbox/`
//! 的白名单面（`scripts/check-deps.sh` 第 6 条只放行 `std::fs`；进程与网络 API 仍禁）；
//! 不 `use` 任何服务模块。身份比较用 Unix 的 `MetadataExt::{dev, ino}`（方案 E11：Unix 实现）。

use std::fs;
use std::io;
use std::path::MAIN_SEPARATOR;

use crate::fs::{from_errno, FsFault};

/// `ENOENT`：没有那个文件或目录（与 `fs::error` 同一套 POSIX 数值）。
const ENOENT: i32 = 2;
/// `ENOTDIR`：路径上有非目录段（上游的 `MISSING_CODES` 把它也算「缺失」）。
const ENOTDIR: i32 = 20;

/// 词法比较是否区分大小写（与平台同：只有 Windows 不敏感；上游 `process.platform !== 'win32'`）。
const CASE_SENSITIVE: bool = !cfg!(windows);

/// 「缺失」= `ENOENT` / `ENOTDIR`（上游 `MISSING_CODES` 的两个码）。
fn is_missing(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(ENOENT) | Some(ENOTDIR))
}

/// 大小写口径下的可比拼写（不区分大小写时走小写）。
fn comparable(path: &str, case_sensitive: bool) -> String {
    if case_sensitive {
        path.to_string()
    } else {
        path.to_lowercase()
    }
}

/// 词法快路径：相等，或以 `root + 分隔符` 开头（`/a/bc` 不在 `/a/b` 下面）。
fn is_lexically_under(path: &str, root: &str, case_sensitive: bool) -> bool {
    let comparable_target = comparable(path, case_sensitive);
    let comparable_root = comparable(root, case_sensitive);
    if comparable_target == comparable_root {
        return true;
    }
    let prefix = if comparable_root.ends_with(MAIN_SEPARATOR) {
        comparable_root
    } else {
        format!("{comparable_root}{MAIN_SEPARATOR}")
    };
    comparable_target.starts_with(&prefix)
}

/// 取元数据，但把「缺失」折成 `None`；其它失败按 errno 归类成 `FsFault`（上游 `statIfPresent`）。
fn stat_if_present(path: &str) -> Result<Option<fs::Metadata>, FsFault> {
    match fs::metadata(path) {
        Ok(info) => Ok(Some(info)),
        Err(error) if is_missing(&error) => Ok(None),
        Err(error) => Err(from_errno("stat", path, &error)),
    }
}

/// 两个元数据是否同一个文件系统对象（`dev` + `ino`；Unix `MetadataExt`，方案 E11）。
fn same_identity(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    left.dev() == right.dev() && left.ino() == right.ino()
}

/// 上一级路径（对齐 Node `path.dirname` 的终止语义：根目录的 dirname 是它自己）。
fn parent_path(path: &str) -> String {
    let candidate = std::path::Path::new(path);
    match candidate.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_string_lossy().into_owned(),
        Some(_) => ".".to_string(),
        // 根（`/`、`C:\\`）：没有上一级 ⇒ 回自己（上溯循环靠 `parent == ancestor` 收口）。
        None => path.to_string(),
    }
}

/// `path` 是不是 `root` 本身、或在它下面（方案 §6.5；上游 `isPathUnder`）。
///
/// 先走词法快路径，再对 `root` 与 `path` 的每一级「存在的祖先」比 `(dev, ino)` 身份。
/// `root` 缺失 ⇒ `Ok(false)`；其它 `stat` 失败 ⇒ `Err(FsFault)`（按 errno 归类，消息
/// `cannot stat "<被读的那个路径>": …`）。
///
/// # Errors
///
/// `stat` 的非缺失失败（`EACCES` ⇒ `FS_PERMISSION_DENIED`、`ELOOP` / 其它 ⇒ `FS_IO_ERROR`）。
pub fn is_path_under(path: &str, root: &str) -> Result<bool, FsFault> {
    if is_lexically_under(path, root, CASE_SENSITIVE) {
        return Ok(true);
    }
    let Some(root_info) = stat_if_present(root)? else {
        return Ok(false);
    };
    let mut ancestor = path.to_string();
    loop {
        if let Some(info) = stat_if_present(&ancestor)? {
            if same_identity(&info, &root_info) {
                return Ok(true);
            }
        }
        let parent = parent_path(&ancestor);
        if parent == ancestor {
            return Ok(false);
        }
        ancestor = parent;
    }
}
