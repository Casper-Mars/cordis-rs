//! Messages API 的端点与 beta 头（P1-03 方案 §6.3；上游 `messages-api.ts`）。
//!
//! 只做两件事：端点根补 `/v1`、把 tool 变更的 beta 名报出来。Files 的 beta
//! （`files-api-2025-04-14`）本期**不出现**（不做图片 / Files，D-P1-03-12）。

/// 中途 `tool_addition` / `tool_removal` 块要带上的 beta 名。
pub const MESSAGES_TOOL_CHANGES_BETA: &str = "mid-conversation-tool-changes-2026-07-01";

/// 端点根补 `/v1`（上游 `messagesApiRoot`）：去掉尾斜杠，路径不以 `/v1` 结尾就补上。
///
/// 例：`https://api.deepseek.com/anthropic` ⇒ `https://api.deepseek.com/anthropic/v1`；
/// `https://api.deepseek.com/v1/` ⇒ `https://api.deepseek.com/v1`。
pub fn messages_api_root(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let path = match base.split_once("://") {
        Some((_, rest)) => match rest.split_once('/') {
            Some((_, path)) => format!("/{path}"),
            None => String::new(),
        },
        None => String::new(),
    };
    if path.ends_with("/v1") {
        base.to_string()
    } else {
        format!("{base}/v1")
    }
}

/// 一次模型请求的 URL：`<root>/messages`。
pub fn messages_url(base_url: &str) -> String {
    format!("{}/messages", messages_api_root(base_url))
}
