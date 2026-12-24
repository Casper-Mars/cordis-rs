//! 机器面（stdout）的 `--json` 外壳（M5 方案 §7.2 / §10.2，schema 1）。
//!
//! 外壳形状固定：`schema` / `command` / `ok` / `data` / `findings` / `errors`。
//! T2 只落地**失败**这一种外壳（命令面还是骨架）；各命令的 `data` payload 归各自的卡（T4–T10 往
//! `data` 里填字段、不改 `schema`）。人读走 stderr、机器读走 stdout，两者是同一份数据（§10.2）。

use crate::error::CliError;

/// `--json` 外壳的 schema 版本（§7.2：本期的兼容承诺——字段只增不删，增字段不改它）。
pub const SCHEMA_VERSION: u32 = 1;

/// 失败时的 `--json` 外壳：`ok: false`、`errors[]` 一条（码 + 消息）；`data` 带错误上附的机器面
/// 信息（没有就是 `{}`）。
pub fn json_error(command: &str, error: &CliError) -> String {
    serde_json::json!({
        "schema": SCHEMA_VERSION,
        "command": command,
        "ok": false,
        "data": error.data().cloned().unwrap_or_else(|| serde_json::json!({})),
        "findings": [],
        "errors": [{"code": error.code(), "message": error.message()}],
    })
    .to_string()
}

/// 成功时的 `--json` 外壳：`ok: true`、`data` 是该命令的 payload（§7.2 的表）、`findings` / `errors`
/// 空数组。`command` 用 §7.2 的命令名（`add` / `list` / `enable` …）。
pub fn json_success(command: &str, data: serde_json::Value) -> String {
    serde_json::json!({
        "schema": SCHEMA_VERSION,
        "command": command,
        "ok": true,
        "data": data,
        "findings": [],
        "errors": [],
    })
    .to_string()
}

/// `doctor` 的结果外壳（§7.2，schema 1）：`findings` 是 `data.findings` 的同一份（§7.2：`findings`
/// 只在 `doctor` 用）；`ok` = 退出码为 0（有错误级 finding 时 `ok: false`），`errors` 空数组。
pub fn json_findings(command: &str, ok: bool, data: serde_json::Value) -> String {
    let findings = data
        .get("findings")
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    serde_json::json!({
        "schema": SCHEMA_VERSION,
        "command": command,
        "ok": ok,
        "data": data,
        "findings": findings,
        "errors": [],
    })
    .to_string()
}

/// 失败但不是「错误」（用户取消：退出码 1、没有 `plugin.*` 码）时的 `--json` 外壳：
/// `ok: false`、`data` 给取消说明、`errors` 空数组（§7.2：`ok` = 退出码为 0）。
pub fn json_cancelled(command: &str, data: serde_json::Value) -> String {
    serde_json::json!({
        "schema": SCHEMA_VERSION,
        "command": command,
        "ok": false,
        "data": data,
        "findings": [],
        "errors": [],
    })
    .to_string()
}
