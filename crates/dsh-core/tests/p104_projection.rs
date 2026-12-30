//! P1-04 / T3 · P104-B25：`systemSections` 投影（方案 §4.4 ⑩ / §5.5 / 附录 A）。
//!
//! 用例名逐字是账本的用例列：`p104_b25_projection_fold`。
//!
//! 判据：`def.key == "systemSections"`、`state_version == Some(4)`、初始 `{[], false, false}`；
//! `compaction/summary`（opaque 事件）⇒ `needs_rebuild` 置位（重复不抖）；`reset` ⇒ 清并结束待重建；
//! 没有 `sections` 的旧 system 消息 ⇒ `{[], false, true}`；`!reset && sections 空` ⇒ 原样；
//! `complete` 跟着最后一条消息走；下标越界 / 非文本块 ⇒ `session.log_corrupt`；端到端经注册表读回。

mod support;

use cordis_core::Context;
use dsh_core::error::ErrorCode as DshCode;
use dsh_core::session::{
    CoreEvent, EventInput, EventPayload, SessionEvent, SurfaceIntent, SystemMessageEvent,
};
use dsh_core::session_projection::{SessionProjectionPlugin, SESSION_PROJECTIONS};
use dsh_core::system_prompt::admission::SystemPromptSource;
use dsh_core::system_prompt::projection::{
    apply, section_admissions_definition, COMPACTION_SUMMARY_EVENT, SYSTEM_MESSAGE_EVENT,
    SYSTEM_SECTIONS_KEY, SYSTEM_SECTIONS_STATE_VERSION,
};
use dsh_core::system_prompt::values::{CommittedSection, SectionAdmissions, SectionState};
use dsh_core::values::{ContentBlock, JsonObject, Message, MessageId, MessageRole, MessageSource};
use serde_json::{json, Value};
use support::runtime::{
    append_and_check, block_on, event_at, log_input, setup_store_in, text_block,
};

/// 一条 `system/message` 事件（source 用 `SystemPromptSource` 落三键）。
fn system_event(seq: u64, texts: &[&str], source: &SystemPromptSource) -> SessionEvent {
    let message = Message {
        id: MessageId::new(format!("message-{seq}")).expect("message id"),
        role: MessageRole::System,
        content: texts.iter().map(|text| text_block(text)).collect(),
        source: MessageSource::new("system-prompt", source.to_fields()).expect("source"),
        tool_call_id: None,
        is_error: None,
        extra: JsonObject::new(),
    };
    let payload = EventPayload::Core(CoreEvent::SystemMessage(SystemMessageEvent {
        turn: 0,
        step: 0,
        message,
        extra: JsonObject::new(),
    }));
    let input =
        EventInput::new(payload, Some(SurfaceIntent::append())).expect("system/message input");
    (*event_at(seq, input)).clone()
}

/// 一条**没有 `sections` 键**的旧 `system/message`（早期整份提示 / 占位）。
fn legacy_system_event(seq: u64, text: &str) -> SessionEvent {
    let message = Message {
        id: MessageId::new(format!("legacy-{seq}")).expect("message id"),
        role: MessageRole::System,
        content: vec![text_block(text)],
        source: MessageSource::of_kind("system-prompt").expect("source"),
        tool_call_id: None,
        is_error: None,
        extra: JsonObject::new(),
    };
    let payload = EventPayload::Core(CoreEvent::SystemMessage(SystemMessageEvent {
        turn: 0,
        step: 0,
        message,
        extra: JsonObject::new(),
    }));
    let input =
        EventInput::new(payload, Some(SurfaceIntent::append())).expect("system/message input");
    (*event_at(seq, input)).clone()
}

/// 一条 `compaction/summary` 的 opaque 事件（只认类型名）。
fn compaction_event(seq: u64) -> SessionEvent {
    let payload = EventPayload::Opaque {
        type_name: COMPACTION_SUMMARY_EVENT.to_string(),
        data: json!({}),
    };
    (*event_at(seq, log_input(payload))).clone()
}

/// 一条 active 记录（`contentIndex` 恒 0）。
fn active_source(name: &str, order: f64, reset: bool, complete: bool) -> SystemPromptSource {
    SystemPromptSource {
        sections: Some(vec![SectionState::Active {
            name: name.to_string(),
            order,
            content_index: 0,
            notice_index: Vec::new(),
        }]),
        reset,
        complete,
    }
}

/// P104-B25：投影定义的键 / 版本 / 初始值 + 两条事件的 fold 逐条 + 端到端经注册表读回。
#[test]
fn p104_b25_projection_fold() {
    // ---- 定义：key + state_version ----
    let definition = section_admissions_definition();
    assert_eq!(definition.key(), "systemSections");
    assert_eq!(definition.key(), SYSTEM_SECTIONS_KEY);
    assert_eq!(definition.state_version, Some(4));
    assert_eq!(
        definition.state_version,
        Some(SYSTEM_SECTIONS_STATE_VERSION)
    );

    // ---- 初始值：经注册表对空会话读回 {[], false, false} ----
    {
        let store = setup_store_in(&Context::root());
        let root = store.root.clone();
        let projection_fiber = root
            .plugin(SessionProjectionPlugin, Value::Null)
            .expect("load session-projection plugin");
        block_on(projection_fiber.await_settled()).expect("session-projection active");
        let registry = root.get(&SESSION_PROJECTIONS).expect("sessionProjections");
        let handle = registry
            .register(&root, section_admissions_definition())
            .expect("register systemSections");
        let (session, _entered) = store.open_session("projection-initial");
        let view = session.readonly_view();
        let state = (*handle.state_of(&*view).expect("state_of")).clone();
        assert_eq!(
            state,
            SectionAdmissions {
                sections: Vec::new(),
                complete: false,
                needs_rebuild: false,
            },
            "the initial projection state is {{[], false, false}}"
        );
        handle.dispose();
    }

    // ---- 纯 apply 逐条 ----
    let initial = SectionAdmissions::default();

    // 1. `!reset && sections 空` ⇒ 原样（空 head 的预留消息）。
    let empty_delta = system_event(
        0,
        &[],
        &SystemPromptSource {
            sections: Some(Vec::new()),
            reset: false,
            complete: false,
        },
    );
    assert_eq!(apply(&initial, &empty_delta).expect("apply"), initial);

    // 2. active 记录 ⇒ 用 contentIndex 取文本块；complete 跟着消息走。
    let source = active_source("harness:identity", -1000.0, false, false);
    let add = system_event(1, &[""], &source);
    let state = apply(&initial, &add).expect("apply");
    assert_eq!(
        state,
        SectionAdmissions {
            sections: vec![CommittedSection {
                name: "harness:identity".to_string(),
                order: -1000.0,
                text: String::new(),
            }],
            complete: false,
            needs_rebuild: false,
        },
        "contentIndex 0 指向那个文本块（这里是空串）"
    );

    // 用非空文本再折一次：complete=true 跟着最后一条走；已有名字原位覆盖（不换位）。
    let mut record_source = SystemPromptSource {
        sections: Some(vec![SectionState::Active {
            name: "harness:identity".to_string(),
            order: -1000.0,
            content_index: 0,
            notice_index: Vec::new(),
        }]),
        reset: false,
        complete: true,
    };
    let with_text = system_event(2, &["You are an AI agent."], &record_source);
    let state = apply(&state, &with_text).expect("apply");
    assert_eq!(state.sections.len(), 1);
    assert_eq!(state.sections[0].text, "You are an AI agent.");
    assert!(state.complete, "complete 跟着最后一条消息走");

    // 3. retired 记录 ⇒ 删名（只带 noticeIndex，没有 contentIndex）。
    let retire_source = SystemPromptSource {
        sections: Some(vec![SectionState::Retired {
            name: "harness:identity".to_string(),
            notice_index: vec![0],
        }]),
        reset: false,
        complete: false,
    };
    let retire = system_event(
        3,
        &["The earlier instructions from harness:identity no longer apply."],
        &retire_source,
    );
    let state = apply(&state, &retire).expect("apply");
    assert!(state.sections.is_empty(), "retired 删名");
    assert!(!state.complete, "complete 跟着最后一条（false）走");

    // 4. 两条记录（active + retired）在同一 reset 消息里：先清再合并。
    record_source.reset = true;
    record_source.complete = false;
    record_source.sections = Some(vec![
        SectionState::Active {
            name: "b".to_string(),
            order: 2.0,
            content_index: 0,
            notice_index: Vec::new(),
        },
        SectionState::Active {
            name: "a".to_string(),
            order: 1.0,
            content_index: 1,
            notice_index: Vec::new(),
        },
    ]);
    let reset_event = system_event(4, &["B text", "A text"], &record_source);
    let state = apply(&state, &reset_event).expect("apply");
    assert_eq!(
        state.sections,
        vec![
            CommittedSection {
                name: "b".to_string(),
                order: 2.0,
                text: "B text".to_string(),
            },
            CommittedSection {
                name: "a".to_string(),
                order: 1.0,
                text: "A text".to_string(),
            },
        ],
        "记录按出现序合并（同名原位覆盖）"
    );

    // 5. compaction/summary ⇒ needs_rebuild 置位；已 true 就不变。
    let compaction = compaction_event(5);
    let state = apply(&state, &compaction).expect("apply");
    assert!(state.needs_rebuild, "压缩摘要事件 ⇒ 待重建");
    assert_eq!(state.sections.len(), 2, "其余字段不动");
    assert_eq!(
        apply(&state, &compaction).expect("apply"),
        state,
        "已 true 就不变"
    );

    // 6. 没有 sections 的旧 system 消息 ⇒ {[], false, true}。
    let legacy = legacy_system_event(6, "old whole prompt");
    assert_eq!(
        apply(&state, &legacy).expect("apply"),
        SectionAdmissions {
            sections: Vec::new(),
            complete: false,
            needs_rebuild: true,
        }
    );

    // 7. reset ⇒ 清并结束待重建（needs_rebuild 只由 reset 清）。
    let end_rebuild = SystemPromptSource {
        sections: Some(vec![SectionState::Active {
            name: "restored".to_string(),
            order: 10.0,
            content_index: 0,
            notice_index: Vec::new(),
        }]),
        reset: true,
        complete: false,
    };
    let end_event = system_event(7, &["Restored text"], &end_rebuild);
    let state = apply(&state, &end_event).expect("apply");
    assert!(!state.needs_rebuild, "reset 结束待重建");
    assert_eq!(
        state.sections,
        vec![CommittedSection {
            name: "restored".to_string(),
            order: 10.0,
            text: "Restored text".to_string(),
        }]
    );

    // 非 reset 的普通增量消息不动 needs_rebuild（它没被置位过，保持 false）。
    let plain = SystemPromptSource {
        sections: Some(vec![SectionState::Active {
            name: "restored".to_string(),
            order: 10.0,
            content_index: 0,
            notice_index: Vec::new(),
        }]),
        reset: false,
        complete: false,
    };
    let plain_event = system_event(8, &["Updated text"], &plain);
    let state = apply(&state, &plain_event).expect("apply");
    assert_eq!(state.sections[0].text, "Updated text");
    assert!(!state.needs_rebuild);

    // 非 system 事件 / 非 compaction 事件 ⇒ 原样。
    let other = (*event_at(
        9,
        log_input(EventPayload::Opaque {
            type_name: "compaction/start".to_string(),
            data: json!({}),
        }),
    ))
    .clone();
    assert_eq!(apply(&state, &other).expect("apply"), state, "其余事件原样");

    // 8. 畸形记录：下标越界 / 该位置不是文本块 ⇒ session.log_corrupt。
    let mut out_of_range = SystemPromptSource {
        sections: Some(vec![SectionState::Active {
            name: "bad".to_string(),
            order: 1.0,
            content_index: 3,
            notice_index: Vec::new(),
        }]),
        reset: true,
        complete: false,
    };
    let out_event = system_event(10, &["only one block"], &out_of_range);
    let err = apply(&state, &out_event).expect_err("out of range must fail");
    assert_eq!(err.code(), DshCode::LogCorrupt);
    assert!(err.message().contains("systemSections:"), "{err}");
    assert!(err.message().contains("out of range"), "{err}");

    // 非文本块：用 tool-addition 块占位 contentIndex 0。
    out_of_range.sections = Some(vec![SectionState::Active {
        name: "bad".to_string(),
        order: 1.0,
        content_index: 0,
        notice_index: Vec::new(),
    }]);
    let message = Message {
        id: MessageId::new("message-not-text").expect("id"),
        role: MessageRole::System,
        content: vec![ContentBlock::ToolAddition(
            dsh_core::values::ToolAdditionBlock {
                tool_name: "bash".to_string(),
                extra: JsonObject::new(),
            },
        )],
        source: MessageSource::new("system-prompt", out_of_range.to_fields()).expect("source"),
        tool_call_id: None,
        is_error: None,
        extra: JsonObject::new(),
    };
    let payload = EventPayload::Core(CoreEvent::SystemMessage(SystemMessageEvent {
        turn: 0,
        step: 0,
        message,
        extra: JsonObject::new(),
    }));
    let bad_block = (*event_at(
        11,
        EventInput::new(payload, Some(SurfaceIntent::append())).expect("input"),
    ))
    .clone();
    let err = apply(&state, &bad_block).expect_err("non-text block must fail");
    assert_eq!(err.code(), DshCode::LogCorrupt);
    assert!(err.message().contains("not a text block"), "{err}");

    // ---- 端到端：经注册表读回 —— 空 head 不动状态；压缩摘要事件 ⇒ 待重建；reset 后回到 false ----
    {
        let store = setup_store_in(&Context::root());
        let root = store.root.clone();
        let projection_fiber = root
            .plugin(SessionProjectionPlugin, Value::Null)
            .expect("load session-projection plugin");
        block_on(projection_fiber.await_settled()).expect("session-projection active");
        let registry = root.get(&SESSION_PROJECTIONS).expect("sessionProjections");
        let handle = registry
            .register(&root, section_admissions_definition())
            .expect("register systemSections");
        let (session, _entered) = store.open_session("projection-e2e");
        let read = || {
            let view = session.readonly_view();
            (*handle.state_of(&*view).expect("state_of")).clone()
        };
        assert_eq!(read(), SectionAdmissions::default());

        // 空 head 预留（sections 空、无 reset）⇒ 状态原样。
        let empty_source = SystemPromptSource {
            sections: Some(Vec::new()),
            reset: false,
            complete: false,
        };
        let payload = EventPayload::Core(CoreEvent::SystemMessage(SystemMessageEvent {
            turn: 0,
            step: 0,
            message: Message {
                id: MessageId::new("empty-head").expect("id"),
                role: MessageRole::System,
                content: Vec::new(),
                source: MessageSource::new("system-prompt", empty_source.to_fields())
                    .expect("source"),
                tool_call_id: None,
                is_error: None,
                extra: JsonObject::new(),
            },
            extra: JsonObject::new(),
        }));
        append_and_check(
            &session,
            EventInput::new(payload, Some(SurfaceIntent::append())).expect("input"),
            &[],
        );
        assert_eq!(
            read(),
            SectionAdmissions::default(),
            "空 delta 不动投影状态"
        );

        // 正常一条：identity 生效。
        let source = SystemPromptSource {
            sections: Some(vec![SectionState::Active {
                name: "harness:identity".to_string(),
                order: -1000.0,
                content_index: 0,
                notice_index: Vec::new(),
            }]),
            reset: false,
            complete: false,
        };
        let payload = EventPayload::Core(CoreEvent::SystemMessage(SystemMessageEvent {
            turn: 0,
            step: 0,
            message: Message {
                id: MessageId::new("identity").expect("id"),
                role: MessageRole::System,
                content: vec![text_block(
                    "You are an AI agent powered by DeepSeek Harness.",
                )],
                source: MessageSource::new("system-prompt", source.to_fields()).expect("source"),
                tool_call_id: None,
                is_error: None,
                extra: JsonObject::new(),
            },
            extra: JsonObject::new(),
        }));
        append_and_check(
            &session,
            EventInput::new(payload, Some(SurfaceIntent::append())).expect("input"),
            &[],
        );
        let state = read();
        assert_eq!(state.sections.len(), 1);
        assert_eq!(state.sections[0].name, "harness:identity");
        assert!(!state.needs_rebuild);

        // 压缩摘要事件（opaque 载荷）⇒ 待重建。
        let compaction_payload = EventPayload::Opaque {
            type_name: "compaction/summary".to_string(),
            data: json!({}),
        };
        append_and_check(&session, log_input(compaction_payload), &[]);
        let state = read();
        assert!(state.needs_rebuild, "压缩摘要事件 ⇒ 待重建");
        assert_eq!(state.sections.len(), 1, "已提交段仍在");

        // reset 消息 ⇒ 回到 false。
        let reset_source = SystemPromptSource {
            sections: Some(vec![SectionState::Active {
                name: "harness:identity".to_string(),
                order: -1000.0,
                content_index: 0,
                notice_index: Vec::new(),
            }]),
            reset: true,
            complete: false,
        };
        let payload = EventPayload::Core(CoreEvent::SystemMessage(SystemMessageEvent {
            turn: 0,
            step: 0,
            message: Message {
                id: MessageId::new("reset").expect("id"),
                role: MessageRole::System,
                content: vec![text_block(
                    "You are an AI agent powered by DeepSeek Harness.",
                )],
                source: MessageSource::new("system-prompt", reset_source.to_fields())
                    .expect("source"),
                tool_call_id: None,
                is_error: None,
                extra: JsonObject::new(),
            },
            extra: JsonObject::new(),
        }));
        append_and_check(
            &session,
            EventInput::new(payload, Some(SurfaceIntent::append())).expect("input"),
            &[],
        );
        let state = read();
        assert!(!state.needs_rebuild, "reset 后回到 false");
    }

    // SYSTEM_MESSAGE_EVENT 常量与事件名逐字（本模块按 type_name 判）。
    assert_eq!(SYSTEM_MESSAGE_EVENT, "system/message");
}
