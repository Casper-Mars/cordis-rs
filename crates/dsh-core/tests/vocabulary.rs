//! AC3（词表）：已知事件集 = 附录 A 的 66 个名字（顺序无关、无重复、无增删）。

mod support;

use std::collections::BTreeSet;

use dsh_core::session::vocabulary::{
    is_core_event_type, is_known_event_type, is_plugin_record_type, is_retired_event_type,
    is_surface_event_type, requires_message_projection, CORE_EVENT_TYPES,
    KNOWN_SESSION_EVENT_TYPES, MESSAGE_PROJECTION_EVENT_TYPES, RETIRED_EVENT_TYPES,
    SURFACE_EVENT_TYPES,
};

/// 附录 A 的 66 个名字（核心 14 + 其余 52），从方案原文抄下来的独立名单。
const APPENDIX_A_66: [&str; 66] = [
    // 核心 14 个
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
    // 其余 52 个
    "action-cards/decision",
    "agent-preset/selected",
    "agent/inbox/spliced",
    "approval/asked",
    "approval/decided",
    "approval/policy",
    "command/done",
    "command/run",
    "compaction/end",
    "compaction/prune",
    "compaction/start",
    "compaction/summary",
    "deliverables/presented",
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
    "sandbox/mode",
    "schedule/change",
    "session-log-deepseek/delivery-accepted",
    "session/title",
    "session/title-llm-request",
    "subagent/catalog",
    "subagent/descriptor",
    "subagent/model-selection-policy",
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
    "tool/ptc-dispatch",
    "tool/ptc-dispatch-start",
    "web/deepseek-search-llm-request",
    "working-directory/change",
    "workspace-root/change",
    "workspace/changes",
];

fn assert_known_set() {
    assert_eq!(
        KNOWN_SESSION_EVENT_TYPES.len(),
        66,
        "已知事件集必须是 66 个名字"
    );
    let actual: BTreeSet<&str> = KNOWN_SESSION_EVENT_TYPES.iter().copied().collect();
    assert_eq!(
        actual.len(),
        66,
        "已知事件集里不能有重复名字（去重后只剩 {} 个）",
        actual.len()
    );
    let expected: BTreeSet<&str> = APPENDIX_A_66.iter().copied().collect();
    let missing: Vec<&&str> = expected.difference(&actual).collect();
    let extra: Vec<&&str> = actual.difference(&expected).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "词表与附录 A 不一致：缺 {missing:?}，多 {extra:?}"
    );
}

fn assert_subsets() {
    // 14 个核心都在已知集里，且 已知集 = 核心 14 + 其余 52。
    assert_eq!(CORE_EVENT_TYPES.len(), 14);
    let core: BTreeSet<&str> = CORE_EVENT_TYPES.iter().copied().collect();
    assert_eq!(core.len(), 14, "核心类型不能重复");
    let known: BTreeSet<&str> = KNOWN_SESSION_EVENT_TYPES.iter().copied().collect();
    assert!(core.is_subset(&known), "核心类型必须在已知集内");
    assert_eq!(known.len() - core.len(), 52, "其余 52 个非核心类型");

    // 表面类型 5 个（含 developer/message），都是已知集成员。
    assert_eq!(SURFACE_EVENT_TYPES.len(), 5);
    let surface: BTreeSet<&str> = SURFACE_EVENT_TYPES.iter().copied().collect();
    assert_eq!(surface.len(), 5, "表面类型不能重复");
    assert!(surface.is_subset(&known), "表面类型必须在已知集内");
    assert!(
        surface.contains("developer/message"),
        "developer/message 是表面类型（F12）"
    );

    // retired 4 个，都在已知集里且都不是表面类型。
    assert_eq!(RETIRED_EVENT_TYPES.len(), 4);
    let retired: BTreeSet<&str> = RETIRED_EVENT_TYPES.iter().copied().collect();
    assert_eq!(retired.len(), 4, "retired 类型不能重复");
    assert!(retired.is_subset(&known), "retired 类型必须在已知集内");
    assert!(retired.is_disjoint(&surface), "retired 类型都不是表面类型");

    // 需要消息投影的事件类型只有 image/offload（本单元零个内置投影定义）。
    assert_eq!(MESSAGE_PROJECTION_EVENT_TYPES, ["image/offload"]);
    assert!(requires_message_projection("image/offload"));
    assert!(!requires_message_projection("tool/result"));
}

/// P101-B10：已知事件集 = 66 个名字（附录 A）。
#[test]
fn p101_b10_vocabulary_matches_ledger() {
    assert_known_set();
    assert_subsets();
}

/// AC3：词表逐项等于附录 A 的 66 个名字（顺序无关、无重复、无增删）。
#[test]
fn p1_01_ac3_vocabulary_matches_ledger() {
    assert_known_set();
    assert_subsets();

    // 分类谓词与集合一致；拼写错一个即不在已知集（不认识的名字）。
    for name in APPENDIX_A_66 {
        assert!(is_known_event_type(name), "{name} 必须在已知集内");
        assert_eq!(is_core_event_type(name), CORE_EVENT_TYPES.contains(&name));
        assert_eq!(
            is_surface_event_type(name),
            SURFACE_EVENT_TYPES.contains(&name)
        );
        assert_eq!(
            is_retired_event_type(name),
            RETIRED_EVENT_TYPES.contains(&name)
        );
    }
    for typo in ["turn/strat", "user/messages", "Turn/Start", "plugin", ""] {
        assert!(!is_known_event_type(typo), "{typo:?} 不该被认成已知类型");
    }

    // plugin: 记录语法（§5.4）：plugin: + 斜杠分隔的小写字母 / 数字 / . _ - 段，每段以字母或数字开头。
    for valid in [
        "plugin:demo/a",
        "plugin:foo",
        "plugin:a/b-c/d_e.f",
        "plugin:v1/step2",
    ] {
        assert!(is_plugin_record_type(valid), "{valid} 符合 plugin: 语法");
        assert!(!is_known_event_type(valid), "plugin 记录不进已知集");
    }
    for invalid in [
        "plugin:",
        "plugin:/a",
        "plugin:a/",
        "plugin:A",
        "plugin:a/B",
        "plugin:a//b",
        "plugin:a b",
        "plugins/a",
        "plugin:-a",
        "plugin:_a",
    ] {
        assert!(
            !is_plugin_record_type(invalid),
            "{invalid:?} 不符合 plugin: 语法"
        );
    }
}
