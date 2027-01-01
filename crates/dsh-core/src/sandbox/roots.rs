//! 可写根的推导（方案 §6.6 的「路径函数」；上游 `@deepseek-ai/dsh-sandbox/roots.ts`）。
//!
//! 所有「把模式表达成 canonical 白名单」的围栏方言（Seatbelt profile、进程内文件围栏）都从这里取根，
//! 于是「写工具写不了 `/tmp` 而 bash 能」这类不对称不会在两者之间出现。bwrap 与 Landlock 保留各自
//! 的授予拼写（一封 `/tmp` 临时挂载、启动器自己的开关），差异由用例钉住。
//!
//! 三个函数：
//!
//! - [`canonical_path`]：`canonicalize` 成功 ⇒ 结果；失败 ⇒ **原样返回**（缺失的根什么都匹配不上，
//!   是保守结果；编一个兜底路径等于授予调用方没点过名的路径）。
//! - [`workspace_writable_roots`]：策略的 workspace 根 + 显式追加根（canonical、去重）；`read-only` ⇒ 空。
//! - [`writable_roots`]：再加宿主 `/tmp` 与平台临时目录（`mkstemp` 家族工具的真临时区）；`read-only` ⇒ 空。
//!
//! **I2**（方案 v1.3 §1.5）：本模块不 `use` 任何服务模块，也不碰 `session`。

use std::env;
use std::fs;
use std::io;
use std::path::Path;

use crate::sandbox::values::{quote, SandboxExecutionPolicy, SandboxInvalidRootError, SandboxMode};

/// 把一条 root 解析成**围栏层真正比较的那个路径**（symlink 解开后的 canonical）：Seatbelt 过滤器与
/// 文件围栏的包含判定都比对解析过的路径 —— darwin 上 `/tmp` 就是 `/private/tmp`，按原拼写授予什么都匹配不上。
///
/// 解析失败（路径或它的某个前缀缺失 / 读不到）⇒ **原样返回**调用方的拼写。
pub fn canonical_path(path: &str) -> String {
    match fs::canonicalize(path) {
        Ok(physical) => physical.to_string_lossy().into_owned(),
        Err(_) => path.to_string(),
    }
}

/// workspace 自己的可写根 —— 策略的 workspace 根 + 它的显式追加目录，canonical 且去重。
///
/// `workspace-write` 以外（`read-only` / `danger-full-access`）⇒ 空。
///
/// 每条追加根先校验：**存在、是目录、拼写 == canonical**（符号链授予不支持）；否则
/// [`SandboxInvalidRootError`] 码 `SANDBOX_INVALID_ROOT` + 消息
/// `Invalid additional writable directory "<as spelled>": <detail>`。
pub fn workspace_writable_roots(
    policy: &SandboxExecutionPolicy,
) -> Result<Vec<String>, SandboxInvalidRootError> {
    if policy.mode != SandboxMode::WorkspaceWrite {
        return Ok(Vec::new());
    }
    let mut roots = vec![canonical_path(&policy.workspace_root)];
    for path in policy.additional_writable_roots.as_deref().unwrap_or(&[]) {
        roots.push(additional_root(path)?);
    }
    Ok(dedup(roots))
}

/// 一次围栏执行**可以写**的那些根 —— 模式的含义就是这个 canonical、去重的白名单。
///
/// `read-only` ⇒ 空；否则 = [`workspace_writable_roots`] + `canonical("/tmp")` + `canonical(平台临时目录)`。
/// 平台临时目录（`std::env::temp_dir()`，即 `os.tmpdir()` 的对应物）是真临时区：漏掉它就会拒掉模式
/// 承诺的东西。
pub fn writable_roots(
    policy: &SandboxExecutionPolicy,
) -> Result<Vec<String>, SandboxInvalidRootError> {
    if policy.mode != SandboxMode::WorkspaceWrite {
        return Ok(Vec::new());
    }
    let mut roots = workspace_writable_roots(policy)?;
    roots.push(canonical_path("/tmp"));
    roots.push(canonical_path(&env::temp_dir().to_string_lossy()));
    Ok(dedup(roots))
}

/// 校验一条显式追加根并回它的物理路径（上游 `additionalRoot` 的拒绝序）。
///
/// 三条拒绝（前两条与上游逐字同）：① `realpath` 或 `stat` 读失败 ⇒
/// `cannot read the directory: <error>`（上游把 `realpathSync` 与 `statSync` 放在同一个
/// `try` 里，这里同样共用一个错误分支，不是「取元数据失败就算不存在」）；② 读到了但不是目录 ⇒
/// `expected an existing directory`；③ 拼写与物理路径不一致 ⇒
/// `use the physical directory path "<physical>"; symlinked grants are not supported`。
///
/// **只接受绝对物理拼写**（方案 §6.6 写的是「拼写 == canonical」，本仓不按 cwd 解析）：上游
/// `path.relative` 会把两边先按 cwd 解析成绝对路径，相对拼写因此能过；本仓不解析、一律拒（§6.6 的
/// 更强约束）。相对拼写走第 ③ 条的**相对变体**（复用同一句
/// `use the physical directory path …` 的可执行建议，尾句改成
/// `relative grants are not accepted`）：这一例上游是放行的，所以不套「symlinked grants」那句措辞
/// —— 该措辞留给真正的符号链 / 别名拼写（账本 B35 的第 ③ 类坏根）。
fn additional_root(path: &str) -> Result<String, SandboxInvalidRootError> {
    let physical = match fs::canonicalize(path) {
        Ok(physical) => physical,
        Err(error) => return Err(cannot_read_directory(path, &error)),
    };
    // 与上游同口径：取元数据失败也归到「读不到这个目录」那条，而不是「不存在 / 不是目录」。
    let directory = match fs::metadata(&physical) {
        Ok(meta) => meta.is_dir(),
        Err(error) => return Err(cannot_read_directory(path, &error)),
    };
    if !directory {
        return Err(SandboxInvalidRootError::new(
            path,
            "expected an existing directory",
            None,
        ));
    }
    let physical_text = physical.to_string_lossy().into_owned();
    // 绝对拼写用 `Path::is_absolute`（可移植：Windows 的 `C:\…` 也是绝对；硬判 `starts_with('/')`
    // 会把它误报成 relative）。
    if !Path::new(path).is_absolute() {
        return Err(physical_spelling_error(
            path,
            &physical_text,
            "relative grants are not accepted",
        ));
    }
    if lexical_path(path) != physical_text {
        return Err(physical_spelling_error(
            path,
            &physical_text,
            "symlinked grants are not supported",
        ));
    }
    Ok(physical_text)
}

/// 「拼写与物理路径不一致」那两条共用的前半段：
/// `use the physical directory path "<physical>"; <tail>`（尾句由调用方给，两条消息逐字不变）。
fn physical_spelling_error(path: &str, physical: &str, tail: &str) -> SandboxInvalidRootError {
    SandboxInvalidRootError::new(
        path,
        format!(
            "use the physical directory path {}; {tail}",
            quote(physical)
        ),
        None,
    )
}

/// 读目录失败的那条消息（上游 `cannot read the directory: ${String(error)}`）：`realpath` 与
/// `stat` 共用这一个分支，fail-closed（读不到就不授予）。
fn cannot_read_directory(path: &str, error: &io::Error) -> SandboxInvalidRootError {
    SandboxInvalidRootError::new(path, format!("cannot read the directory: {error}"), None)
}

/// 词法归一（与上游 `path.relative(a, b) === ''` 的判定同口径）：折叠 `.` 与重复分隔符、按词法解
/// `..`、去尾分隔符。上游拿它与 `realpath` 的结果比，只有拼写与物理路径一致才放行。
fn lexical_path(path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let joined = segments.join("/");
    if path.starts_with('/') {
        format!("/{joined}")
    } else {
        joined
    }
}

/// 去重并保住首次出现序（上游 `[...new Set(...)]`）。
fn dedup(roots: Vec<String>) -> Vec<String> {
    let mut unique: Vec<String> = Vec::with_capacity(roots.len());
    for root in roots {
        if !unique.contains(&root) {
            unique.push(root);
        }
    }
    unique
}
