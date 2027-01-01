//! 目标解析（P1-07 / T2；方案 v1.0 §6.4 / §7.1 / §7.2 的 displayPath / resolveTarget；账本 P107-B7 / B8 /
//! B9 / B10 的断言面）。
//!
//! 逐行为照上游 `@deepseek-ai/dsh-util-file-operations` 的 `displayPath` / `resolveTarget` 与
//! `@deepseek-ai/dsh-fs-local` 的 `expandHomePrefix`（上游基线 `e018ed8`）：
//!
//! - [`expand_home`]：只展开前导 `~` / `~/`；`~user` 与后段 `~` 保持字面量。Windows 的 `~\\` 前缀不落（E11）。
//! - [`display_path`]：绝对化后的**原拼写** —— 含 `..` 段的路径不做词法归一（让内核按物理路径遍历），
//!   不含 `..` 的才 `resolve` 成规范绝对（Node `path.resolve` 的等价物）。
//! - [`resolve_target`]：六步（§7.1）—— 空路径拒；绝对化；`realpath` 成功即身份；`ENOTDIR` ⇒ 父段非目录；
//!   非 `ENOENT` ⇒ errno 归类；`ENOENT` ⇒ 最近存在祖先的 realpath + 缺失后缀（缺失段里有 `..` 跨缺失目录 ⇒ 拒）。
//!
//! 身份键（`FsTargetKey`）就是 realpath 的串（本地后端把 key 当绝对路径用，§6.4）；
//! `process_path` = key、`process_path_from_host_path` = 绝对宿主路径的词法归一键。
//!
//! ## 边界
//!
//! 本文件不 `use` 任何服务模块（不变式 I2 / I3）；依赖只有 `std::fs`（realpath）、`std::env`（`HOME` / 当前目录）
//! 与 `crate::fs` 的值层 / 错误面。
//!
//! ## 与上游的一处对账（E11）
//!
//! 上游的 `displayPath` 在 `win32` 上有盘符相对（`C:Users\\x`）与 DOS 语义分支、`expandHomePrefix` 认 `~\\`；
//! 本仓只落 POSIX 形状（E11：Windows 平台后端不落），两处都按 POSIX 走。

use std::fs as stdfs;

use crate::fs::from_errno;
use crate::fs::{FsErrorCode, FsFault, FsTarget, FsTargetKey};

/// 宿主用户的家目录（上游 `os.homedir()` 的 POSIX 面）：`HOME` 环境变量优先，缺省 `/`。
///
/// 不读 passwd 库（本 crate 没有 `libc` 依赖）；`HOME` 空 / 缺省时退回 `/`，只影响 `~` 展开。
pub fn home_dir() -> String {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_string())
}

/// 展开调用方路径的前导 `~`（上游 `expandHomePrefix`）：`~` 与 `~/` 展开，`~user` 与后段 `~` 保持字面量。
///
/// 展开后**其余拼写原样保留**（含 `..`，父段遍历仍按物理路径走）。Windows 的 `~\\` 前缀不落（E11）。
pub fn expand_home(requested: &str) -> String {
    if requested == "~" || requested.starts_with("~/") {
        format!("{}{}", home_dir(), &requested[1..])
    } else {
        requested.to_string()
    }
}

/// 绝对化后的原拼写（上游 `displayPath`，§7.1 第 2 步的 `to_absolute`）：`cwd` 缺省由调用方给（配置 `cwd`）。
///
/// 相对 `cwd` 先按进程当前目录补成绝对（与上游 `env.cwd + sep + cwd` 同形）；相对 `path` 拼到
/// `absoluteCwd` 后面。拼好的原拼写**含 `..` 段时原样保留**（不归一）；不含 `..` 时按词法归一
/// （等价 Node `path.resolve(absoluteCwd, path)`）。
pub fn display_path(cwd: &str, path: &str) -> String {
    let absolute_cwd = if is_absolute(cwd) {
        cwd.to_string()
    } else {
        format!("{}/{}", process_cwd(), cwd)
    };
    let raw = if is_absolute(path) {
        path.to_string()
    } else {
        format!("{absolute_cwd}/{path}")
    };
    if raw.split(['/', '\\']).any(|segment| segment == "..") {
        raw
    } else {
        normalize_lexical(&raw)
    }
}

/// 解析目标（§7.1 的六步；上游 `resolveTarget`）：返回 `display_path` 是原拼写、`target_key` 是 realpath 身份。
///
/// 未知目标（缺失）的身份 = 最近存在祖先的 realpath + 缺失后缀（跨缺失目录的 `..` ⇒ `FS_NOT_FOUND`）；
/// 走到根仍失败用 `display` 本身（可达性极低：文件系统根总能 realpath）。
///
/// # Errors
///
/// `FS_NOT_FOUND`（空路径 / 父段不是目录 / `..` 跨缺失目录）、其余按 errno 归类（`cannot resolve "…": …`）。
pub fn resolve_target(cwd: &str, path: &str) -> Result<FsTarget, FsFault> {
    if path.trim().is_empty() {
        return Err(FsFault::new(
            FsErrorCode::FsNotFound,
            "file_path must be a non-empty string",
        ));
    }
    let display = display_path(cwd, &expand_home(path));
    match stdfs::canonicalize(&display) {
        Ok(real) => Ok(target_of(&display, &real.to_string_lossy())),
        Err(error) => match error.raw_os_error() {
            Some(ENOTDIR) => Err(FsFault::new(
                FsErrorCode::FsNotFound,
                format!("cannot resolve \"{display}\": a parent path segment is not a directory"),
            )),
            Some(ENOENT) => resolve_missing_suffix(&display),
            _ => Err(from_errno("resolve", &display, &error)),
        },
    }
}

/// 缺失目标的身份（§7.1 第 4 步的 `ENOENT` 分支）：逐级上溯找最近存在祖先的 realpath，把缺失段拼回去。
fn resolve_missing_suffix(display: &str) -> Result<FsTarget, FsFault> {
    let mut missing: Vec<String> = vec![base_name(display)];
    let mut ancestor = parent_path(display);
    loop {
        match stdfs::canonicalize(&ancestor) {
            Ok(real) => {
                if missing.iter().any(|segment| segment == "..") {
                    return Err(FsFault::new(
                        FsErrorCode::FsNotFound,
                        format!(
                            "cannot resolve \"{display}\": parent traversal crosses a missing directory"
                        ),
                    ));
                }
                let real = real.to_string_lossy().into_owned();
                let key = join_paths(&real, &missing);
                return Ok(target_of(display, &key));
            }
            Err(error) => {
                if error.raw_os_error() != Some(ENOENT) {
                    return Err(from_errno("resolve", display, &error));
                }
                let parent = parent_path(&ancestor);
                if parent == ancestor {
                    // 走到根仍失败：身份回退成 display 本身（上游同一分支）。
                    return Ok(target_of(display, display));
                }
                missing.insert(0, base_name(&ancestor));
                ancestor = parent;
            }
        }
    }
}

/// 造一条目标（key = 身份串，display = 展示拼写）。
fn target_of(display: &str, key: &str) -> FsTarget {
    FsTarget::new(FsTargetKey::new(key), display)
}

/// 一次绝对化（`expand_home` 之后再过 `display_path`）：`lstat` 这类路径形入口用。
pub(crate) fn absolute_display(cwd: &str, path: &str) -> String {
    display_path(cwd, &expand_home(path))
}

/// 进程当前目录（配置 `cwd` 的缺省、相对 `cwd` 的基准）。
pub(crate) fn process_cwd() -> String {
    std::env::current_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "/".to_string())
}

/// 是否绝对路径（POSIX：前导 `/`）。
pub(crate) fn is_absolute(path: &str) -> bool {
    path.starts_with('/')
}

/// Node `path.posix.dirname` 的等价物。
pub(crate) fn parent_path(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_string();
    }
    match trimmed.rfind('/') {
        None => ".".to_string(),
        Some(0) => "/".to_string(),
        Some(index) => {
            let parent = trimmed[..index].trim_end_matches('/');
            if parent.is_empty() {
                "/".to_string()
            } else {
                parent.to_string()
            }
        }
    }
}

/// Node `path.posix.basename` 的等价物。
pub(crate) fn base_name(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    match trimmed.rfind('/') {
        Some(index) => trimmed[index + 1..].to_string(),
        None => trimmed.to_string(),
    }
}

/// Node `path.posix.join` 的等价物：把 `base` 与 `segments` 拼起来再词法归一。
pub(crate) fn join_paths(base: &str, segments: &[String]) -> String {
    let mut joined = base.to_string();
    for segment in segments {
        joined.push('/');
        joined.push_str(segment);
    }
    normalize_lexical(&joined)
}

/// Node `path.posix.resolve(path)`（绝对输入）的等价物：词法归一并消掉 `.` / `..` / 重复斜杠。
pub(crate) fn normalize_lexical(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if stack.last().is_some_and(|last| *last != "..") {
                    stack.pop();
                } else if !absolute {
                    stack.push("..");
                }
            }
            name => stack.push(name),
        }
    }
    let body = stack.join("/");
    if absolute {
        format!("/{body}")
    } else if body.is_empty() {
        ".".to_string()
    } else {
        body
    }
}

/// Node `path.posix.relative` 的等价物（`contains` 的判据）：`from` → `to` 的相对拼写，同路径回空串。
pub(crate) fn relative_path(from: &str, to: &str) -> String {
    let from = normalize_lexical(from);
    let to = normalize_lexical(to);
    if from == to {
        return String::new();
    }
    let from_parts: Vec<&str> = from.split('/').filter(|part| !part.is_empty()).collect();
    let to_parts: Vec<&str> = to.split('/').filter(|part| !part.is_empty()).collect();
    let mut common = 0;
    while common < from_parts.len()
        && common < to_parts.len()
        && from_parts[common] == to_parts[common]
    {
        common += 1;
    }
    let mut parts: Vec<&str> = vec![".."; from_parts.len() - common];
    parts.extend_from_slice(&to_parts[common..]);
    parts.join("/")
}

/// 绝对宿主路径的词法归一键（上游 `processPathFromHostPath`：`isAbsolute(hostPath) ? resolve(hostPath) : undefined`）。
pub(crate) fn host_path_key(host_path: &str) -> Option<String> {
    if is_absolute(host_path) {
        Some(normalize_lexical(host_path))
    } else {
        None
    }
}

/// `ENOTDIR`（POSIX；与 `fs::error` 的同一份数值）。
const ENOTDIR: i32 = 20;
/// `ENOENT`（POSIX）。
const ENOENT: i32 = 2;
