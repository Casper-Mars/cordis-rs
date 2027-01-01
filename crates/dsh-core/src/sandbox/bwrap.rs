//! Bubblewrap（`bwrap`）的 profile 构造与它的两张表（方案 §6.6 的「bwrap profile」；上游
//! `@deepseek-ai/dsh-util-bwrap`）。
//!
//! - [`bwrap_profile_args`]：一份文件效果策略 → bwrap 的 profile 参数（末尾 `--` 分隔符与调用方 argv 之前）；
//! - [`BWRAP_DENIAL_SIGNATURES`]：`bwrap` 的拒绝方言（只读绑定拒掉文件效果时的 `EROFS` 文本）；
//! - [`BWRAP_RUNNER_FAILURE_RULES`]：`bwrap` 的结构化失败规则（**无退出码门** —— bwrap 不为自己那些
//!   失败保留退出状态）。
//!
//! 本单元**不做** Landlock 的 profile 构造（E5：P1 的 Linux 链只有 `bwrap`，单候选 ⇒ 不探针）；它的
//! 方言与失败规则表由 T4 的平台后端落。
//!
//! **I2**（方案 v1.3 §1.5）：本模块只 `use` 自己的 `sandbox` 值层，**不** `use` 任何 `fs` 模块、任何
//! 服务模块，也不碰 `session`。

use std::sync::LazyLock;

use crate::sandbox::roots::workspace_writable_roots;
use crate::sandbox::values::{
    ConfinedSandboxMode, RunnerFailureRule, SandboxInvalidRootError, SandboxPolicy,
};

/// `bwrap` 的拒绝方言（方案 §6.6）：大小写不敏感的 stderr 子串，被 profile 的只读绑定拒掉的文件效果
/// 会产生它们（`EROFS` 的文本）。
pub const BWRAP_DENIAL_SIGNATURES: [&str; 1] = ["read-only file system"];

/// `bwrap` 的结构化失败规则（方案 §6.6）：一条规则、一个致命签名 `"bwrap: "`、**无退出码门**。
///
/// 形状是 `Vec<RunnerFailureRule>`（[`RunnerFailureRule`] 的签名是 `String`），所以它不是 `const` 而是
/// 一次算好的表 —— 这正是 [`crate::sandbox::ConfinedArgv::runner_failure_rules`] 要的类型，直接 `clone` 进结果。
pub static BWRAP_RUNNER_FAILURE_RULES: LazyLock<Vec<RunnerFailureRule>> = LazyLock::new(|| {
    vec![RunnerFailureRule {
        allowed_exit_codes: None,
        fatal_signatures: vec!["bwrap: ".to_string()],
        informational_lines: None,
    }]
});

/// 一份策略的 bwrap profile 参数（上游 `bwrapProfileArgs`）：末尾 `--` 分隔符与命令 argv 之前的那一段。
///
/// 基础段（**五项恒在**，上游 `util/bwrap/src/index.ts:38` 是 5 个开关 / 9 个 token）：
/// `--ro-bind / /`、`--dev /dev`、`--unshare-pid`、`--proc /proc`、
/// `--die-with-parent`。`workspace-write` 追加 `--tmpfs /tmp`，然后对
/// [`workspace_writable_roots`] 的每个 root 追加 `--bind <root> <root>`。
///
/// 一条 `workspace-write` 的追加根不能校验（缺失 / 非目录 / 符号链）⇒
/// [`SandboxInvalidRootError`]（码 `SANDBOX_INVALID_ROOT`）。
pub fn bwrap_profile_args(policy: &SandboxPolicy) -> Result<Vec<String>, SandboxInvalidRootError> {
    let mut args: Vec<String> = [
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--unshare-pid",
        "--proc",
        "/proc",
        "--die-with-parent",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    if policy.mode == ConfinedSandboxMode::WorkspaceWrite {
        args.push("--tmpfs".to_string());
        args.push("/tmp".to_string());
        for root in workspace_writable_roots(&policy.execution_policy())? {
            args.push("--bind".to_string());
            args.push(root.clone());
            args.push(root);
        }
    }
    Ok(args)
}
