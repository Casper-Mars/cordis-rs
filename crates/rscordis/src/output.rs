//! 机器面（stdout）的 `--json` 外壳（M5 方案 §7.2 / §10.2，schema 1）。
//!
//! 外壳形状固定：`schema` / `command` / `ok` / `data` / `findings` / `errors`。
//! T2 只落地**失败**这一种外壳（命令面还是骨架）；各命令的 `data` payload 归各自的卡（T4–T10 往
//! `data` 里填字段、不改 `schema`）。人读走 stderr、机器读走 stdout，两者是同一份数据（§10.2）。

use crate::error::CliError;

/// `--json` 外壳的 schema 版本（§7.2：本期的兼容承诺——字段只增不删，增字段不改它）。
pub const SCHEMA_VERSION: u32 = 1;

/// 失败时的 `--json` 外壳：`ok: false`、`errors[]` 一条（码 + 消息）。
pub fn json_error(command: &str, error: &CliError) -> String {
    serde_json::json!({
        "schema": SCHEMA_VERSION,
        "command": command,
        "ok": false,
        "data": {},
        "findings": [],
        "errors": [{"code": error.code(), "message": error.message()}],
    })
    .to_string()
}
