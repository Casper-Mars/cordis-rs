//! Seatbelt 的 profile 构造（方案 v1.0 §6.6「Seatbelt profile」；上游
//! `packages/sandbox/sandbox-local/src/profiles.ts` 的 `seatbeltProfileArgs`）。
//!
//! - [`seatbelt_profile_args`]：一份围栏策略 → `sandbox-exec` 的 `-p <SBPL>` 两个参数（末尾 `--` 分隔符
//!   与调用方 argv 之前）；SBPL 的写法逐字照 §6.6。
//!
//! **不落**：Landlock 的 profile 构造（E5 —— P1 的 Linux 链只有 `bwrap`，单候选 ⇒ 不探针；上游
//! `landlockProfileArgs` 不搬）与 Windows ACL（E6）。
//!
//! **I4 / I8**：本模块只 `use` 自己的 `sandbox` 值层与 `sandbox::roots`，不 `use` 任何 `fs*` / 服务模块，
//! 也不碰进程 API（P1 不 spawn 任何进程），不直接碰文件系统（文件系统访问全在 `sandbox::roots` 里）。
//! 正文（含注释）里不写那两个模块路径的字面量 —— `scripts/check-deps.sh` 第 6 条对 `src/sandbox_local/`
//! 没有白名单。

use crate::sandbox::roots::writable_roots;
use crate::sandbox::values::{SandboxInvalidRootError, SandboxPolicy};

/// 一份策略的 `sandbox-exec` 参数（上游 `seatbeltProfileArgs`）：`-p` + 一个 SBPL 文本。
///
/// SBPL 的基础四式恒在（§6.6，逐字）：`(version 1) (allow default) (deny file-write*)
/// (allow file-write* (literal "/dev/null"))`；有可写根时再追加一条
/// `(allow file-write* (subpath "<r>") …)` —— 根来自 [`writable_roots`]（workspace + 显式追加根 +
/// `/tmp` + 平台临时目录；canonical、去重），与进程内文件围栏共用同一份根，避免两边漂移。
///
/// `workspace-write` 的一条追加根不能校验（缺失 / 非目录 / 符号链）⇒ [`SandboxInvalidRootError`]。
pub fn seatbelt_profile_args(
    policy: &SandboxPolicy,
) -> Result<Vec<String>, SandboxInvalidRootError> {
    let mut forms: Vec<String> = [
        "(version 1)".to_string(),
        "(allow default)".to_string(),
        "(deny file-write*)".to_string(),
        format!("(allow file-write* (literal {}))", sbpl_string("/dev/null")),
    ]
    .into_iter()
    .collect();
    let roots = writable_roots(&policy.execution_policy())?;
    if !roots.is_empty() {
        let grants: Vec<String> = roots
            .iter()
            .map(|root| format!("(subpath {})", sbpl_string(root)))
            .collect();
        forms.push(format!("(allow file-write* {})", grants.join(" ")));
    }
    Ok(vec!["-p".to_string(), forms.join(" ")])
}

/// 把一个路径写成 SBPL 字符串字面量（上游 `sbplString`）：反斜杠与双引号转义。
fn sbpl_string(path: &str) -> String {
    let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}
