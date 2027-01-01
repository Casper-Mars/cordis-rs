//! 路径包含判定（P1-07 / T5；方案 v1.0 §6.5 / §8 I5·I6·I8 + 账本 P107-B31；上游
//! `packages/fs/fs-sandbox/src/containment.ts`，逐行为）。
//!
//! **只支持 Unix**（方案 E11 已定 Unix 实现）：身份比较走 `std::os::unix::fs::MetadataExt` 的
//! `(dev, ino)`，非 Unix 目标在编译期 `compile_error!` 拒绝 —— **不**退回词法近似，也**不**假装
//! Windows 可用（上游的 Windows 大小写不敏感 / 8.3 名分支随 Windows 替换语义 E11 一起不做）。
//!
//! 一条函数：[`is_path_under`] —— 目标是不是某个可写根、或在它下面。两条路（词法快路径零分配；身份回溯逐级 stat + 构造祖先路径）：
//!
//! 1. **词法快路径**（无分配）：`path == root`，或 `path.strip_prefix(root)` 的余下部分以分隔符开头
//!    （`root` 自带尾分隔符时直接 `starts_with`）；`/a/bc` 不在 `/a/b` 下面。大小写敏感（Unix）。
//! 2. **身份回溯**：拼写对不上时（别名：符号链接祖先 / 硬链接这类等价身份），从 `path` 逐级上溯，把每
//!    一级的 `(dev, ino)` 与 `root` 的身份比较：相同 ⇒ `true`；到根仍不同 ⇒ `false`。
//!
//! 失败口径与上游逐条同（`statIfPresent`）：
//!
//! - `root` 取元数据失败且是「缺失」（`ENOENT` / `ENOTDIR`）⇒ `Ok(false)`（缺失的根什么都框不住）；
//! - 其它失败（包括上溯途中某一级的非缺失失败）⇒ 按宿主 errno 归类成 [`FsFault`]（`from_errno("stat", …)`），
//!   **不静默** —— "读不到就当成不在里面" 会把一个权限错误伪装成越界。
//!
//! 边界（I2 / I8）：本文件只 `use std::fs`（`metadata` 与身份位）—— 这是 `crates/dsh-core/src/fs_sandbox/`
//! 的白名单面（`scripts/check-deps.sh` 第 6 条只放行 `std::fs`；进程与网络 API 仍禁）；
//! 不 `use` 任何服务模块。

use std::fs;
use std::io;
use std::path::MAIN_SEPARATOR;

use crate::fs::{from_errno, FsFault};

#[cfg(not(unix))]
compile_error!(
    "fs_sandbox::containment only supports Unix: path identity is (dev, ino) via std::os::unix::fs::MetadataExt (E11)"
);

/// `ENOENT`：没有那个文件或目录（与 `fs::error` 同一套 POSIX 数值）。
const ENOENT: i32 = 2;
/// `ENOTDIR`：路径上有非目录段（上游的 `MISSING_CODES` 把它也算「缺失」）。
const ENOTDIR: i32 = 20;

/// 「缺失」= `ENOENT` / `ENOTDIR`（上游 `MISSING_CODES` 的两个码）。
fn is_missing(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(ENOENT) | Some(ENOTDIR))
}

/// 词法快路径（**零分配**）：相等，或以 `root + 分隔符` 开头（`/a/bc` 不在 `/a/b` 下面）。
fn is_lexically_under(path: &str, root: &str) -> bool {
    if path == root {
        return true;
    }
    if root.ends_with(MAIN_SEPARATOR) {
        return path.starts_with(root);
    }
    match path.strip_prefix(root) {
        Some(rest) => rest.starts_with(MAIN_SEPARATOR),
        None => false,
    }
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
        // 根（`/`）：没有上一级 ⇒ 回自己（上溯循环靠 `parent == ancestor` 收口）。
        None => path.to_string(),
    }
}

/// `path` 是不是 `root` 本身、或在它下面（方案 §6.5；上游 `isPathUnder`）。
///
/// 先走词法快路径（零分配），再对 `root` 与 `path` 的每一级「存在的祖先」比 `(dev, ino)` 身份。
/// `root` 缺失 ⇒ `Ok(false)`；其它 `stat` 失败 ⇒ `Err(FsFault)`（按 errno 归类，消息
/// `cannot stat "<被读的那个路径>": …`）。**只支持 Unix**（见模块文档）。
///
/// # Errors
///
/// `stat` 的非缺失失败（`EACCES` ⇒ `FS_PERMISSION_DENIED`、`ELOOP` / 其它 ⇒ `FS_IO_ERROR`）。
pub fn is_path_under(path: &str, root: &str) -> Result<bool, FsFault> {
    if is_lexically_under(path, root) {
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
