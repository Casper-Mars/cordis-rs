//! 沙箱 runner 失败与文件效果拒绝的判定（方案 §6.6 的「诊断」；上游 `diagnostics.ts`）。
//!
//! 三个纯函数：
//!
//! - [`classify_runner_failure`]：把一个结束掉的进程按选定后端的**结构化失败规则**归类 —— 非零退出 +
//!   可选的退出码门 + 一条 stderr 行上的致命签名（先摘掉整行的信息行）⇒ 首个命中的**行原文**。
//! - [`matches_signature`]：非零退出 + 大小写不敏感的 stderr 子串命中（方言判定）。
//! - [`is_runner_spawn_failure`]：spawn 的拒绝是不是「runner 可执行解析 / 执行权限」失败（E10：Rust 的
//!   `io::Error` 没有 `path` / `syscall` 字段，判据比上游粗一档）。
//!
//! 判定顺序是「先过失败规则、再比方言」（见 [`crate::sandbox::ConfinedArgv`]）：runner 失败意味着命令
//! 没跑，拒绝意味着围栏正常工作并拦住了它。
//!
//! **I2**：本模块不 `use` 任何服务模块，也不碰 `session`。

use std::fs;
use std::io::{Error, ErrorKind};
use std::path::Path;

use crate::sandbox::values::RunnerFailureRule;

/// 按选定后端的结构化失败规则归类一个已结束的进程（上游 `classifyRunnerFailure`）。
///
/// 退出码 `None`（信号终止）或 `Some(0)` ⇒ 直接 `None`；逐条规则：
///
/// 1. 给了 `allowed_exit_codes` 而不含当前码 ⇒ 跳过这条规则；
/// 2. 把信息行（`to_lowercase` 之后**整行**比）排除；
/// 3. 致命签名先 `trim` 后非空过滤、再 `to_lowercase`；
/// 4. 逐行找**首个**命中（子串）⇒ 返回**该行原文**；都不中 ⇒ `None`。
pub fn classify_runner_failure(
    exit_code: Option<i32>,
    stderr: &str,
    rules: &[RunnerFailureRule],
) -> Option<String> {
    let exit_code = exit_code?;
    if exit_code == 0 {
        return None;
    }
    for rule in rules {
        if let Some(allowed) = &rule.allowed_exit_codes {
            if !allowed.contains(&exit_code) {
                continue;
            }
        }
        let informational_lines: Vec<String> = rule
            .informational_lines
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(|line| line.to_lowercase())
            .collect();
        // 空串 / 只有空白的签名不是有意义的 runner 证据：忽略它，但不牵连同规则里合法的签名。
        let fatal_signatures: Vec<String> = rule
            .fatal_signatures
            .iter()
            .filter(|signature| !signature.trim().is_empty())
            .map(|signature| signature.to_lowercase())
            .collect();
        for line in stderr
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
        {
            let lowered = line.to_lowercase();
            if informational_lines.contains(&lowered) {
                continue;
            }
            if fatal_signatures
                .iter()
                .any(|signature| lowered.contains(signature.as_str()))
            {
                return Some(line.to_string());
            }
        }
    }
    None
}

/// 非零退出 + 大小写不敏感的 stderr 子串命中（上游 `matchesSignature`）。
///
/// 信号终止（退出码 `None`）与退出码 `Some(0)` 一律 `false`；签名可以是 `&[&str]` 或 `&[String]`。
pub fn matches_signature<S: AsRef<str>>(
    exit_code: Option<i32>,
    stderr: &str,
    signatures: &[S],
) -> bool {
    match exit_code {
        None | Some(0) => return false,
        Some(_) => {}
    }
    let lowered = stderr.to_lowercase();
    signatures
        .iter()
        .any(|signature| lowered.contains(&signature.as_ref().to_lowercase()))
}

/// spawn 的拒绝能不能归给「runner 自己起不来」（上游 `isRunnerSpawnFailure`；例外 **E10**）。
///
/// 判据：给了 runner 程序名 + `workdir` 是**可进入的目录** + `error.kind()` ∈ {`NotFound`,
/// `PermissionDenied`} ⇒ `true`。
///
/// 与上游的两处差别（都记在 E10 里）：① Rust 的 `io::Error` 没有 `path` / `syscall` 字段，所以
/// 不再核「错误路径 == `argv[0]`」；只会把「runner 不在 / 起不来」判成 runner 失败，不会把命令失败判成
/// runner 失败。② 「可进入」用「是目录且能读出条目」（`read_dir` 成功）近似 Node 的
/// `access(path, X_OK)`。
pub fn is_runner_spawn_failure(
    error: &Error,
    runner_program: Option<&str>,
    workdir: &Path,
) -> bool {
    if runner_program.is_none() {
        return false;
    }
    if !is_usable_workdir(workdir) {
        return false;
    }
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::PermissionDenied
    )
}

/// 调用方自己的 spawn cwd 能不能进去（上游 `isUsableWorkdir`）。
fn is_usable_workdir(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_dir())
        .unwrap_or(false)
        && fs::read_dir(path).is_ok()
}
