//! 事件词表与分类（方案 §5.4 / 附录 A；基线 deepseek-harness `e018ed8` 的
//! `packages/core/session/src/known-event-types.ts`）。
//!
//! - 已知集：**66** 个名字（附录 A），拼错一个即拒；
//! - 核心集：**14** 个强类型载荷（附录 B）；
//! - 表面集：**5** 个（含 `developer/message`，F12）；
//! - retired：**4** 个（仅日志；保留不强解）；
//! - 需要消息投影的事件类型：**1** 个（`image/offload`；本单元零个内置投影定义，D-P1-01-06）。

/// 已知事件集（66 个名字，`e018ed8` 的 `KNOWN_SESSION_EVENT_TYPES`；顺序即上游集合顺序）。
pub const KNOWN_SESSION_EVENT_TYPES: [&str; 66] = [
    "action-cards/decision",
    "agent-preset/selected",
    "agent/inbox/spliced",
    "approval/asked",
    "approval/decided",
    "approval/policy",
    "assistant/attempt",
    "assistant/message",
    "command/done",
    "command/run",
    "compaction/end",
    "compaction/prune",
    "compaction/start",
    "compaction/summary",
    "deliverables/presented",
    "developer/message",
    "environment/change",
    "feedback/message-delete",
    "feedback/message-put",
    "feedback/record",
    "goal/change",
    "hook/invoked",
    "hook/result",
    "image/offload",
    "job/registered",
    "job/settled",
    "llm/retry",
    "llm/retry-started",
    "model/selection",
    "permission/preset",
    "plan/mode",
    "request/context",
    "request/header",
    "sandbox/mode",
    "schedule/change",
    "session-log-deepseek/delivery-accepted",
    "session/end-seed",
    "session/title",
    "session/title-llm-request",
    "step/end",
    "step/start",
    "subagent/catalog",
    "subagent/descriptor",
    "subagent/model-selection-policy",
    "system/message",
    "team/member",
    "team/message/delivered",
    "team/message/queued",
    "team/mode",
    "team/task",
    "todo/write",
    "tool-workflow/agent-end",
    "tool-workflow/agent-start",
    "tool-workflow/run-end",
    "tool-workflow/run-start",
    "tool/call",
    "tool/ptc-dispatch",
    "tool/ptc-dispatch-start",
    "tool/result",
    "turn/end",
    "turn/start",
    "user/message",
    "web/deepseek-search-llm-request",
    "working-directory/change",
    "workspace-root/change",
    "workspace/changes",
];

/// 核心事件集（14 个强类型载荷，附录 B）。
pub const CORE_EVENT_TYPES: [&str; 14] = [
    "turn/start",
    "turn/end",
    "step/start",
    "step/end",
    "user/message",
    "developer/message",
    "system/message",
    "assistant/message",
    "assistant/attempt",
    "tool/call",
    "tool/result",
    "request/header",
    "request/context",
    "session/end-seed",
];

/// 表面事件集（5 个；只有它们能带 `surfaceOp` / `sourceEventSeqs`）。
pub const SURFACE_EVENT_TYPES: [&str; 5] = [
    "system/message",
    "developer/message",
    "user/message",
    "assistant/message",
    "tool/result",
];

/// retired 事件集（4 个；仅日志，保留不强解）。
pub const RETIRED_EVENT_TYPES: [&str; 4] = [
    "tool-workflow/agent-end",
    "tool-workflow/agent-start",
    "tool-workflow/run-end",
    "tool-workflow/run-start",
];

/// 需要消息投影定义的事件类型（1 个；未注册投影即拒，码 `session.projection_missing`）。
pub const MESSAGE_PROJECTION_EVENT_TYPES: [&str; 1] = ["image/offload"];

/// 是否已知事件类型（66 名之一）。
pub fn is_known_event_type(type_name: &str) -> bool {
    KNOWN_SESSION_EVENT_TYPES.contains(&type_name)
}

/// 是否核心事件类型（14 名之一，有强类型载荷）。
pub fn is_core_event_type(type_name: &str) -> bool {
    CORE_EVENT_TYPES.contains(&type_name)
}

/// 是否表面事件类型（5 名之一）。
pub fn is_surface_event_type(type_name: &str) -> bool {
    SURFACE_EVENT_TYPES.contains(&type_name)
}

/// 是否 retired 事件类型（4 名之一）。
pub fn is_retired_event_type(type_name: &str) -> bool {
    RETIRED_EVENT_TYPES.contains(&type_name)
}

/// 是否需要消息投影定义（未注册投影即拒）。
pub fn requires_message_projection(type_name: &str) -> bool {
    MESSAGE_PROJECTION_EVENT_TYPES.contains(&type_name)
}

/// 是否符合 `plugin:` 记录语法（§5.4）：`plugin:` 后跟斜杠分隔的小写字母 / 数字 / `.` `_` `-` 段，
/// 每段以字母或数字开头；这类记录只能是 `ignorable` 事件。
pub fn is_plugin_record_type(type_name: &str) -> bool {
    let Some(rest) = type_name.strip_prefix("plugin:") else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    rest.split('/').all(|segment| {
        let mut chars = segment.chars();
        match chars.next() {
            Some(first) if first.is_ascii_lowercase() || first.is_ascii_digit() => {}
            _ => return false,
        }
        chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
    })
}
