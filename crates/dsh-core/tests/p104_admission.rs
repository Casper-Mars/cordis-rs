//! P1-04 / T5 的写入口径账本用例（方案 §6.9 第三层 / §5.4 / §7.2–§7.7；附录 A P104-B20 / B21 / B22 /
//! B23 / B24 / B28）。
//!
//! 用例名逐字是账本的用例列：`p104_b20_admission_append`、`p104_b21_empty_head_reservation`、
//! `p104_b22_admission_replace_reset`、`p104_b23_admission_rebuild`、
//! `p104_b24_source_sections_and_retry`、`p104_b28_no_session_and_rejected`。
//!
//! 判据（B20）：新段空文本不写；文本变 ⇒ 写（带通知）；只改 order ⇒ 写且无通知；未变 ⇒ 空；文本变空 ⇒
//! 段仍 active 且 `contentIndex` 指空文本块；同一装配重算 ⇒ 空。
//!
//! 判据（B21）：空 head 只在 `append` 且消息空且 `surface.nodes` 为空时写（`content: []`、
//! `sections: []`）；`derive_messages` 为空；重放不再写；表面非空不预留；之后只发变化文本。
//!
//! 判据（B22）：complete 进出各一条 `reset: true`；`complete: true` 只在 complete 时出现；`sections` 全空
//! 也写（reset 才算）；每次返回写只有一条。
//!
//! 判据（B23）：已有 2 个非空尾部 system 节点 ⇒ 先两条清空 + head 最后（共 3 条）；已空节点不重写；
//! 重建文本没有 replacement / retirement 通知；中断后重做只补剩下的。
//!
//! 判据（B24）：`source.sections` 记录形状与下标（notice 在前、text 在后；retired 无 `contentIndex`）、
//! JSON 键逐字 camelCase、`reset` / `complete` 只在 true 写；`retry=true` 且无待办 ⇒ 空；有待办 ⇒ 只回
//! rebuild。
//!
//! 判据（B28）：无会话装配 ⇒ `rendered` 空、写入空；装配失败（`MultipleComplete` / 插值错）后日志没有新
//! `system/message`；装配成功但调用方不写 ⇒ 准入不变、下一次重算同一装配的写不为空。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use dsh_core::error::ErrorCode;
use dsh_core::session::{CoreEvent, EventInput, EventPayload, SurfaceIntent, SystemMessageEvent};
use dsh_core::session_store::Session;
use dsh_core::system_prompt::admission::{
    empty_system_message, section_replaced_notice, section_retired_notice, SystemPromptSource,
    SUPERSESSION_COMPLETE, SUPERSESSION_NONE, SUPERSESSION_SECTIONS,
};
use dsh_core::system_prompt::context::AssembleContext;
use dsh_core::system_prompt::fault::PromptFault;
use dsh_core::system_prompt::service::SystemPrompt;
use dsh_core::system_prompt::values::{
    PromptAssembly, PromptSection, SectionAdmissions, SectionState, SectionText, SystemUpdate,
};
use dsh_core::values::{ContentBlock, Message, MessageRole};
use serde_json::{json, Value};
use support::prompt::{prompt_harness_with, PromptHarness};
use support::runtime::{append_and_check, block_on, log_input, user_input};

/// 关掉内建 identity 段的夹具：三个内建段（prefix / suffix 为空串）都不贡献文本，隔离出被测的段。
fn isolated_harness() -> PromptHarness {
    prompt_harness_with(json!({ "includeHarnessIdentity": false }))
}

/// 一个文本每次装配读 `current` 的动态段（段定义只注册一次，靠改闭包里的值做「文本变」）。
fn dynamic_section(name: &str, order: f64, current: Rc<RefCell<String>>) -> PromptSection {
    PromptSection::new(
        name,
        order,
        SectionText::Dynamic(Rc::new(move |_context: &AssembleContext| {
            current.borrow().clone()
        })),
    )
}

/// 一次带会话的装配。
fn assemble_session(harness: &PromptHarness, session: &Rc<Session>) -> PromptAssembly {
    harness
        .assemble(&AssembleContext::new().with_session(session.clone()))
        .expect("assemble with session")
}

/// 一条消息的文本块文本（按块序）。
fn contents(message: &Message) -> Vec<String> {
    message
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::Text(text) => text.text.clone(),
            other => panic!("unexpected block: {other:?}"),
        })
        .collect()
}

/// 读一条消息的 `source`（必须是 `system-prompt` 来源）。
fn source_of(message: &Message) -> SystemPromptSource {
    SystemPromptSource::from_message(message)
        .expect("the source must decode")
        .expect("the source kind is system-prompt")
}

/// 一条消息的 `source.sections` 记录。
fn source_sections(message: &Message) -> Vec<SectionState> {
    source_of(message)
        .sections
        .expect("sections must be written")
}

/// 一条消息的 `source` 落盘 JSON（`kind` + 三键）。
fn source_json_of(message: &Message) -> Value {
    message.source.to_json()
}

/// 一个 JSON 对象的键名（排序后），用来逐字断言键。
fn sorted_keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .expect("a JSON object")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

/// 一条 `source.sections` 记录的 JSON 键名（排序后）。
fn record_keys(record: &SectionState) -> Vec<String> {
    sorted_keys(&record.to_json())
}

/// 按 `append_and_check`（A1–A5）把一条写落进日志。
fn append_update(session: &Session, update: &SystemUpdate) {
    let payload = EventPayload::Core(CoreEvent::SystemMessage(SystemMessageEvent {
        turn: 0,
        step: 0,
        message: update.message.clone(),
        extra: Default::default(),
    }));
    let input = EventInput::new(payload, Some(update.intent.clone()))
        .expect("a system/message surface input");
    append_and_check(session, input, &[]);
}

/// 日志里 `system/message` 的条数。
fn system_message_count(session: &Session) -> usize {
    session
        .own_events()
        .iter()
        .filter(|event| event.type_name() == "system/message")
        .count()
}

/// 一条 `compaction/summary` 的 opaque 事件输入（只认类型名；投影置 `needs_rebuild`）。
fn compaction_input() -> EventInput {
    log_input(EventPayload::Opaque {
        type_name: "compaction/summary".to_string(),
        data: json!({}),
    })
}

/// P104-B20：准入 append —— 新段（空文本不发）、文本变（带通知）、只改 order（无通知）、文本变空
/// （段仍 active、`contentIndex` 指空文本块）、未变不发。
#[test]
fn p104_b20_admission_append() {
    let harness = isolated_harness();
    let (session, _entered) = harness.open_session("admission-append");
    let assemble = || assemble_session(&harness, &session);

    // ---- 空 head 预留（首次提交；B21 的详细断言在那边）----
    let first = harness.commit(&assemble());
    assert_eq!(first.len(), 1, "首次提交写一条空 head");
    assert!(contents(&first[0].message).is_empty());
    assert_eq!(first[0].intent, SurfaceIntent::append());

    // ---- 新段（非空文本）⇒ 写：一条 append，一个文本块，contentIndex 0、无通知 ----
    harness
        .prompt
        .section(
            &harness.root,
            PromptSection::new("append:alpha", 10.0, "Alpha."),
        )
        .expect("register append:alpha");
    let updates = harness.commit(&assemble());
    assert_eq!(updates.len(), 1, "新段非空 ⇒ 写一条");
    assert_eq!(updates[0].intent, SurfaceIntent::append());
    assert_eq!(contents(&updates[0].message), vec!["Alpha.".to_string()]);
    assert_eq!(
        source_sections(&updates[0].message),
        vec![SectionState::Active {
            name: "append:alpha".to_string(),
            order: 10.0,
            content_index: 0,
            notice_index: Vec::new(),
        }],
        "新段只有文本块（无通知）"
    );

    // ---- 未变 ⇒ 空（表面已非空 ⇒ 连空 head 都不写）----
    assert!(harness.commit(&assemble()).is_empty(), "未变 ⇒ 不发任何写");

    // ---- 文本变 ⇒ 写：通知在前（noticeIndex [0]）、文本在后（contentIndex 1）----
    let alpha_text = Rc::new(RefCell::new("Alpha two.".to_string()));
    harness
        .prompt
        .section(
            &harness.root,
            dynamic_section("append:alpha", 10.0, Rc::clone(&alpha_text)),
        )
        .expect("register append:alpha (dynamic)");
    let updates = harness.commit(&assemble());
    assert_eq!(updates.len(), 1, "文本变 ⇒ 写一条");
    assert_eq!(
        contents(&updates[0].message),
        vec![
            section_replaced_notice("append:alpha"),
            "Alpha two.".to_string(),
        ],
        "默认 replacement 通知在前、新文本在后"
    );
    assert_eq!(
        source_sections(&updates[0].message),
        vec![SectionState::Active {
            name: "append:alpha".to_string(),
            order: 10.0,
            content_index: 1,
            notice_index: vec![0],
        }],
        "noticeIndex 在前、contentIndex 在后（下标断言）"
    );
    match &source_sections(&updates[0].message)[0] {
        SectionState::Active {
            content_index,
            notice_index,
            ..
        } => assert!(
            notice_index.iter().all(|index| index < content_index),
            "notice 块必须排在 text 块之前"
        ),
        other => panic!("expected an active record, got {other:?}"),
    }

    // ---- 只改 order ⇒ 写且无通知 ----
    harness
        .prompt
        .section(
            &harness.root,
            dynamic_section("append:alpha", 20.0, Rc::clone(&alpha_text)),
        )
        .expect("re-register append:alpha with a new order");
    let updates = harness.commit(&assemble());
    assert_eq!(updates.len(), 1, "只改 order ⇒ 写一条");
    assert_eq!(
        contents(&updates[0].message),
        vec!["Alpha two.".to_string()],
        "只改 order 的更新不带 replacement 通知"
    );
    assert_eq!(
        source_sections(&updates[0].message),
        vec![SectionState::Active {
            name: "append:alpha".to_string(),
            order: 20.0,
            content_index: 0,
            notice_index: Vec::new(),
        }],
        "只有文本块、无 noticeIndex"
    );

    // ---- 文本变空 ⇒ 段仍 active，contentIndex 指空文本块 ----
    *alpha_text.borrow_mut() = String::new();
    let updates = harness.commit(&assemble());
    assert_eq!(updates.len(), 1, "文本变空 ⇒ 写一条");
    assert_eq!(
        contents(&updates[0].message),
        vec![section_retired_notice("append:alpha"), String::new()],
        "文本变空 ⇒ 用「不再适用」通知（段仍 active）"
    );
    assert_eq!(
        source_sections(&updates[0].message),
        vec![SectionState::Active {
            name: "append:alpha".to_string(),
            order: 20.0,
            content_index: 1,
            notice_index: vec![0],
        }],
        "文本变空 ⇒ 仍是 Active 且有 contentIndex"
    );
    assert_eq!(
        contents(&updates[0].message)[1],
        "",
        "contentIndex 指向的块是空文本"
    );

    // ---- 新段（空文本、非 complete）⇒ 不发 ----
    harness
        .prompt
        .section(&harness.root, PromptSection::new("append:blank", 30.0, ""))
        .expect("register append:blank");
    assert!(
        harness.commit(&assemble()).is_empty(),
        "首次引入空文本段 ⇒ 不写"
    );

    // ---- 计数：writes 累加（空 head + 四次 delta = 5），rebuilds / retirements 为 0 ----
    let diagnostics = harness.prompt.diagnostics();
    assert_eq!(diagnostics.writes, 5, "writes 含空 head");
    assert_eq!(diagnostics.rebuilds, 0);
    assert_eq!(diagnostics.retirements, 0);
}

/// P104-B21：空 head 预留 —— 只在 `append` 且消息空且 `surface.nodes` 为空时写一条
/// `content: []`、`sections: []` 的 system 消息；重放不再写；表面非空不预留；之后只发变化文本。
#[test]
fn p104_b21_empty_head_reservation() {
    let harness = isolated_harness();
    let (session, _entered) = harness.open_session("empty-head");
    let assemble = || assemble_session(&harness, &session);

    // ---- 首次：空 head 一条；还没写之前表面仍是空的 ----
    let assembly = assemble();
    let updates = harness
        .prompt
        .system_updates(&assembly, false)
        .expect("system_updates");
    assert!(session.surface().expect("surface").nodes.is_empty());
    assert_eq!(updates.len(), 1, "表面空 + 无消息 ⇒ 预留一条空 head");
    let head = &updates[0];
    assert_eq!(head.intent, SurfaceIntent::append());
    assert_eq!(head.message.role, MessageRole::System);
    assert!(contents(&head.message).is_empty(), "content: []");
    let source = source_of(&head.message);
    assert_eq!(source.sections, Some(Vec::new()), "sections: []");
    assert!(!source.reset, "空 head 不写 reset");
    assert!(!source.complete, "空 head 不写 complete");
    assert_eq!(head.message.source.kind(), "system-prompt");
    // 空 head 与其余消息同一条 id 派生规则：system-{:016x}。
    let id = head.message.id.as_str();
    assert!(id.starts_with("system-"), "id 前缀 system-：{id}");
    assert_eq!(id.len(), "system-".len() + 16, "id 是 16 位十六进制：{id}");
    assert!(
        id["system-".len()..].chars().all(|c| c.is_ascii_hexdigit()),
        "id 尾部是十六进制：{id}"
    );
    assert_eq!(head.message, empty_system_message(), "与空消息构造器同形");

    // ---- 提交：surface.nodes 有一个 system 节点；derive_messages 为空（空内容不出消息）----
    append_update(&session, head);
    assert_eq!(session.surface().expect("surface").nodes.len(), 1);
    assert!(
        session.derive_messages().expect("derive").is_empty(),
        "空 head 不出模型消息"
    );
    assert_eq!(system_message_count(&session), 1);

    // ---- 重放同一装配 ⇒ 不再写（状态没变、表面已非空）----
    assert!(
        harness.commit(&assembly).is_empty(),
        "重放 ⇒ 不再写（表面已非空）"
    );
    assert_eq!(system_message_count(&session), 1);

    // ---- 之后注册段只发变化文本（不是空 head）----
    harness
        .prompt
        .section(
            &harness.root,
            PromptSection::new("late", 1.0, "Later instructions."),
        )
        .expect("register late");
    let updates = harness.commit(&assemble());
    assert_eq!(updates.len(), 1, "只发那一段的变化");
    assert_eq!(
        contents(&updates[0].message),
        vec!["Later instructions.".to_string()]
    );
    assert_eq!(
        source_sections(&updates[0].message),
        vec![SectionState::Active {
            name: "late".to_string(),
            order: 1.0,
            content_index: 0,
            notice_index: Vec::new(),
        }]
    );
    assert_eq!(updates[0].intent, SurfaceIntent::append());

    // ---- 表面非空（已有用户消息、没有任何 system 节点）⇒ 不预留空 head ----
    {
        let harness = isolated_harness();
        let (session, _entered) = harness.open_session("nonempty-surface");
        append_and_check(&session, user_input("u1", "Hello."), &[]);
        let assembly = assemble_session(&harness, &session);
        let updates = harness
            .prompt
            .system_updates(&assembly, false)
            .expect("system_updates");
        assert!(
            updates.is_empty(),
            "surface.nodes 非空 ⇒ 不再预留空 head（看的是全部节点，不是 system_nodes）"
        );
        assert_eq!(system_message_count(&session), 0);
        // 注册段之后正常写 delta（append 到表面尾部）。
        harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("late", 1.0, "Later instructions."),
            )
            .expect("register late");
        let updates = harness.commit(&assemble_session(&harness, &session));
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].intent, SurfaceIntent::append());
        assert_eq!(
            contents(&updates[0].message),
            vec!["Later instructions.".to_string()]
        );
    }
}

/// P104-B22：准入 replace / reset —— complete 进出、`source.reset`、`source.complete`、`sections` 全空也写
/// （reset 才算）、返回写只有一条。
#[test]
fn p104_b22_admission_replace_reset() {
    // ---- 进入 / 变更 / 空文本 / 退出 complete（中间历史保留；每次一条写）----
    {
        let harness = isolated_harness();
        let (session, _entered) = harness.open_session("replace-reset");
        let assemble = || assemble_session(&harness, &session);

        harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("replace:normal", 1.0, "Ordinary instructions."),
            )
            .expect("register replace:normal");
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1);
        assert_eq!(
            contents(&updates[0].message),
            vec!["Ordinary instructions.".to_string()]
        );

        let exclusive_text = Rc::new(RefCell::new("Exclusive instructions.".to_string()));
        let dispose = harness
            .prompt
            .section(
                &harness.root,
                dynamic_section("replace:exclusive", 2.0, Rc::clone(&exclusive_text))
                    .complete(true),
            )
            .expect("register replace:exclusive");

        // ---- 进入 complete：一条 reset + complete 的消息，先 superession 再正文 ----
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1, "返回写只有一条");
        assert_eq!(
            contents(&updates[0].message),
            vec![
                SUPERSESSION_COMPLETE.to_string(),
                "Exclusive instructions.".to_string(),
            ]
        );
        let source = source_of(&updates[0].message);
        assert!(source.reset, "reset: true");
        assert!(source.complete, "complete: true（进入 complete）");
        assert_eq!(
            source_sections(&updates[0].message),
            vec![SectionState::Active {
                name: "replace:exclusive".to_string(),
                order: 2.0,
                content_index: 1,
                notice_index: Vec::new(),
            }]
        );
        assert_eq!(updates[0].intent, SurfaceIntent::append());

        // ---- 变更（complete 仍真）：仍是 reset 的一条，supersession 第 2 条文案 ----
        *exclusive_text.borrow_mut() = "Changed exclusive instructions.".to_string();
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1, "返回写只有一条");
        assert_eq!(
            contents(&updates[0].message),
            vec![
                SUPERSESSION_COMPLETE.to_string(),
                "Changed exclusive instructions.".to_string(),
            ]
        );
        let source = source_of(&updates[0].message);
        assert!(source.reset && source.complete);
        assert_eq!(
            source_sections(&updates[0].message),
            vec![SectionState::Active {
                name: "replace:exclusive".to_string(),
                order: 2.0,
                content_index: 1,
                notice_index: Vec::new(),
            }]
        );

        // ---- 空 complete（文本空）：supersession 走第 1 条（none of the earlier … apply）----
        *exclusive_text.borrow_mut() = String::new();
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1, "返回写只有一条");
        assert_eq!(
            contents(&updates[0].message),
            vec![SUPERSESSION_NONE.to_string(), String::new()],
            "空文本的 complete 段也写（仍 active）"
        );
        let source = source_of(&updates[0].message);
        assert!(source.reset && source.complete);
        assert_eq!(
            source_sections(&updates[0].message),
            vec![SectionState::Active {
                name: "replace:exclusive".to_string(),
                order: 2.0,
                content_index: 1,
                notice_index: Vec::new(),
            }]
        );

        // ---- 退出 complete：supersession 第 3 条 + 普通段回写 + 退役通知；complete 键不写 ----
        block_on(dispose.dispose());
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1, "返回写只有一条");
        assert_eq!(
            contents(&updates[0].message),
            vec![
                SUPERSESSION_SECTIONS.to_string(),
                "Ordinary instructions.".to_string(),
                section_retired_notice("replace:exclusive"),
            ],
            "退出 complete ⇒ 普通段写回 + 被压住的 complete 段退役"
        );
        let source = source_of(&updates[0].message);
        assert!(source.reset, "退出也带 reset: true");
        assert!(!source.complete, "退出时 complete 键不写");
        assert_eq!(
            source_sections(&updates[0].message),
            vec![
                SectionState::Active {
                    name: "replace:normal".to_string(),
                    order: 1.0,
                    content_index: 1,
                    notice_index: Vec::new(),
                },
                SectionState::Retired {
                    name: "replace:exclusive".to_string(),
                    notice_index: vec![2],
                },
            ]
        );
        // 退出后的已提交状态：只留普通段，complete 回 false。
        let state = harness.admission_state(&session);
        assert!(!state.complete);
        assert_eq!(state.sections.len(), 1);
        assert_eq!(state.sections[0].name, "replace:normal");
        assert_eq!(state.sections[0].text, "Ordinary instructions.");
    }

    // ---- `sections` 全空也写（reset 才算）：退出 complete 且没有任何非空段 / 已提交名字 ----
    {
        let harness = isolated_harness();
        let (session, _entered) = harness.open_session("reset-empty-sections");
        let assemble = || assemble_session(&harness, &session);

        let dispose = harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("reset:only", 1.0, "Exclusive instructions.").complete(true),
            )
            .expect("register reset:only (complete)");
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1);
        assert_eq!(
            contents(&updates[0].message),
            vec!["Exclusive instructions.".to_string()]
        );
        assert!(source_of(&updates[0].message).reset);
        assert!(source_of(&updates[0].message).complete);

        // 退出 complete：同名的普通段是空文本（不贡献），所以这条 reset 消息的 sections 是 []。
        block_on(dispose.dispose());
        harness
            .prompt
            .section(&harness.root, PromptSection::new("reset:only", 1.0, ""))
            .expect("register reset:only (empty)");
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1, "返回写只有一条");
        assert_eq!(
            contents(&updates[0].message),
            vec![SUPERSESSION_NONE.to_string()],
            "没有非空指令 ⇒ supersession 第 1 条"
        );
        let source = source_of(&updates[0].message);
        assert_eq!(source.sections, Some(Vec::new()), "sections: [] 也写");
        assert!(source.reset, "清掉旧状态靠 reset: true");
        assert!(!source.complete, "退出时 complete 键不写");
        let fields = source.to_fields();
        assert_eq!(
            sorted_keys(&Value::Object(fields)),
            vec!["reset".to_string(), "sections".to_string()],
            "reset 只在 true 写、complete 不写"
        );
        let state = harness.admission_state(&session);
        assert_eq!(state, SectionAdmissions::default(), "reset 把状态清空");
    }
}

/// P104-B23：准入 rebuild —— 先清非空尾部 system 节点、head 最后写（共 3 条）；已空节点不重写；重建
/// 文本里没有 replacement / retirement 通知；中断后重做只补剩下的。
#[test]
fn p104_b23_admission_rebuild() {
    let harness = isolated_harness();
    let (session, _entered) = harness.open_session("admission-rebuild");
    let policy_text = Rc::new(RefCell::new("First.".to_string()));
    harness
        .prompt
        .section(
            &harness.root,
            dynamic_section("rebuild:policy", 1.0, Rc::clone(&policy_text)),
        )
        .expect("register rebuild:policy");

    let commit_current = || {
        let assembly = assemble_session(&harness, &session);
        harness.commit(&assembly)
    };
    // 三条历史 system 消息：head + 2 个非空尾部节点。
    for text in ["First.", "Second.", "Third."] {
        *policy_text.borrow_mut() = text.to_string();
        let updates = commit_current();
        assert_eq!(updates.len(), 1, "每次变更写一条 delta");
    }
    let system_nodes = session.surface().expect("surface").system_nodes;
    assert_eq!(system_nodes.len(), 3, "head + 2 个尾部节点");
    assert!(system_nodes.iter().all(|node| !node.is_empty));
    let head_seq = system_nodes[0].seq;
    let first_tail = system_nodes[1].seq;
    let second_tail = system_nodes[2].seq;

    // 压缩摘要事件 ⇒ needs_rebuild；装配捕获的是「最新、未提交」的文本（没带通知）。
    *policy_text.borrow_mut() = "Latest.".to_string();
    let assembly = assemble_session(&harness, &session);
    append_and_check(&session, compaction_input(), &[]);
    assert!(harness.admission_state(&session).needs_rebuild);

    let updates = harness
        .prompt
        .system_updates(&assembly, false)
        .expect("system_updates");
    assert_eq!(updates.len(), 3, "2 条清尾 + head 最后（共 3 条写）");
    assert_eq!(
        updates[0].intent,
        SurfaceIntent::replace(first_tail, first_tail, vec![first_tail]),
        "先清第一个非空尾部节点"
    );
    assert!(contents(&updates[0].message).is_empty());
    assert_eq!(source_of(&updates[0].message).sections, Some(Vec::new()));
    assert_eq!(
        updates[1].intent,
        SurfaceIntent::replace(second_tail, second_tail, vec![second_tail]),
        "再清第二个非空尾部节点"
    );
    assert!(contents(&updates[1].message).is_empty());
    assert_eq!(
        updates[2].intent,
        SurfaceIntent::replace(head_seq, head_seq, vec![head_seq]),
        "head 最后写（替换第一个 system 节点）"
    );
    // 重建文本：只有正文，**没有** replacement / retirement 通知，reset: true、complete 不写。
    assert_eq!(
        contents(&updates[2].message),
        vec!["Latest.".to_string()],
        "重建不带任何通知"
    );
    let rebuilt = source_of(&updates[2].message);
    assert!(rebuilt.reset, "重建是 reset");
    assert!(!rebuilt.complete);
    assert_eq!(
        source_sections(&updates[2].message),
        vec![SectionState::Active {
            name: "rebuild:policy".to_string(),
            order: 1.0,
            content_index: 0,
            notice_index: Vec::new(),
        }]
    );

    // ---- 中断（只写了第一条清尾）⇒ 重做只补剩下的：跳过已空节点 ----
    append_update(&session, &updates[0]);
    let surface = session.surface().expect("surface");
    assert_eq!(surface.system_nodes.len(), 3);
    assert!(surface.system_nodes[1].is_empty, "第一个尾部节点已清空");
    assert!(harness.admission_state(&session).needs_rebuild, "待办仍在");

    let remaining = harness
        .prompt
        .system_updates(&assembly, false)
        .expect("system_updates");
    assert_eq!(remaining.len(), 2, "已空节点不重写");
    assert_eq!(
        remaining[0].intent,
        SurfaceIntent::replace(second_tail, second_tail, vec![second_tail]),
        "只补还没清的尾部节点"
    );
    assert_eq!(
        remaining[1].intent,
        SurfaceIntent::replace(head_seq, head_seq, vec![head_seq])
    );
    assert_eq!(contents(&remaining[1].message), vec!["Latest.".to_string()]);
    for update in &remaining {
        append_update(&session, update);
    }

    // 提交成功后 needs_rebuild = false；模型可见只剩一条重建后的 system 消息。
    let state = harness.admission_state(&session);
    assert!(!state.needs_rebuild, "head reset 提交后待办清掉");
    assert_eq!(state.sections.len(), 1);
    assert_eq!(state.sections[0].name, "rebuild:policy");
    assert_eq!(state.sections[0].text, "Latest.");
    let derived = session.derive_messages().expect("derive");
    assert_eq!(derived.len(), 1, "空的尾部节点不出模型消息");
    assert_eq!(derived[0].role, MessageRole::System);
    assert_eq!(contents(&derived[0]), vec!["Latest.".to_string()]);
    assert!(
        harness
            .prompt
            .system_updates(&assembly, false)
            .expect("system_updates")
            .is_empty(),
        "重建完成后回到普通 delta（这里没变化 ⇒ 空）"
    );

    // ---- 计数：writes 含 rebuild 的清尾 / head（3 次 delta + 3 + 2 = 8）；rebuilds 2 ----
    let diagnostics = harness.prompt.diagnostics();
    assert_eq!(diagnostics.writes, 8);
    assert_eq!(diagnostics.rebuilds, 2, "两次走 rebuild 分支");
    assert_eq!(diagnostics.retirements, 0, "重建不带退役通知");
}

/// P104-B24：`source.sections` 记录形状与下标（notice 在前、text 在后；retired 无 `contentIndex`）、
/// JSON 键逐字 camelCase、`reset` / `complete` 只在 true 写；`retry` 语义。
#[test]
fn p104_b24_source_sections_and_retry() {
    // ---- 记录形状、下标与 JSON 键 ----
    {
        let harness = isolated_harness();
        let (session, _entered) = harness.open_session("source-sections");
        let text = Rc::new(RefCell::new("First.".to_string()));
        let dispose = harness
            .prompt
            .section(
                &harness.root,
                dynamic_section("shape:a", 1.0, Rc::clone(&text)),
            )
            .expect("register shape:a");
        let assemble = || assemble_session(&harness, &session);

        // 新段（无通知）：sections 记录的 JSON 键逐字（active 无 noticeIndex 时省略它）。
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1);
        let source_json = source_json_of(&updates[0].message);
        assert_eq!(
            sorted_keys(&source_json),
            vec!["kind".to_string(), "sections".to_string()],
            "reset / complete 只在 true 时写"
        );
        let records = source_json["sections"].as_array().expect("sections array");
        assert_eq!(records.len(), 1);
        assert_eq!(
            sorted_keys(&records[0]),
            vec![
                "contentIndex".to_string(),
                "name".to_string(),
                "order".to_string(),
                "state".to_string()
            ],
            "SectionState 的 JSON 键逐字 camelCase（无 noticeIndex 时省略）"
        );
        assert_eq!(records[0]["state"], "active");
        assert_eq!(records[0]["contentIndex"], 0);
        assert_eq!(records[0]["name"], "shape:a");
        assert_eq!(records[0]["order"], 1.0);
        assert_eq!(
            record_keys(&SectionState::Active {
                name: "shape:a".to_string(),
                order: 1.0,
                content_index: 0,
                notice_index: Vec::new(),
            }),
            vec![
                "contentIndex".to_string(),
                "name".to_string(),
                "order".to_string(),
                "state".to_string()
            ]
        );

        // 文本变：notice 在前、text 在后（noticeIndex[0] < contentIndex）。
        *text.borrow_mut() = "Second.".to_string();
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1);
        let records = source_json_of(&updates[0].message)["sections"]
            .as_array()
            .expect("sections array")
            .clone();
        assert_eq!(
            sorted_keys(&records[0]),
            vec![
                "contentIndex".to_string(),
                "name".to_string(),
                "noticeIndex".to_string(),
                "order".to_string(),
                "state".to_string()
            ],
            "带通知的 active 记录有 noticeIndex"
        );
        let notice_index = records[0]["noticeIndex"]
            .as_array()
            .expect("noticeIndex")
            .clone();
        assert_eq!(notice_index.len(), 1);
        let notice_at = notice_index[0].as_u64().expect("index") as usize;
        let content_at = records[0]["contentIndex"].as_u64().expect("index") as usize;
        assert!(
            notice_at < content_at,
            "notice 块在前（{notice_at}）、text 块在后（{content_at}）"
        );
        assert_eq!(
            source_sections(&updates[0].message),
            vec![SectionState::Active {
                name: "shape:a".to_string(),
                order: 1.0,
                content_index: 1,
                notice_index: vec![0],
            }]
        );

        // 退役记录：只有 noticeIndex、没有 contentIndex；JSON 键逐字。
        block_on(dispose.dispose());
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1);
        assert_eq!(
            contents(&updates[0].message),
            vec![section_retired_notice("shape:a")]
        );
        assert_eq!(
            source_sections(&updates[0].message),
            vec![SectionState::Retired {
                name: "shape:a".to_string(),
                notice_index: vec![0],
            }]
        );
        let payload = source_json_of(&updates[0].message);
        let record = &payload["sections"].as_array().expect("sections array")[0];
        assert_eq!(
            sorted_keys(record),
            vec![
                "name".to_string(),
                "noticeIndex".to_string(),
                "state".to_string()
            ],
            "retired 记录只有 name / state / noticeIndex"
        );
        assert!(
            record.get("contentIndex").is_none(),
            "retired 无 contentIndex"
        );
        assert_eq!(record["state"], "retired");

        let diagnostics = harness.prompt.diagnostics();
        assert_eq!(diagnostics.writes, 3, "三次提交各一条写");
        assert_eq!(
            diagnostics.retirements, 1,
            "写出的 retired 记录计入 retirements"
        );
        assert_eq!(diagnostics.rebuilds, 0);
    }

    // ---- reset / complete 键的写出：complete 只在 true 写 ----
    {
        let harness = isolated_harness();
        let (session, _entered) = harness.open_session("source-keys");
        let assemble = || assemble_session(&harness, &session);
        let dispose = harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("keys:complete", 1.0, "Complete.").complete(true),
            )
            .expect("register keys:complete");
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1);
        let source_json = source_json_of(&updates[0].message);
        assert_eq!(
            sorted_keys(&source_json),
            vec![
                "complete".to_string(),
                "kind".to_string(),
                "reset".to_string(),
                "sections".to_string()
            ],
            "reset 与 complete 都只在 true 时写"
        );
        assert_eq!(source_json["reset"], true);
        assert_eq!(source_json["complete"], true);

        block_on(dispose.dispose());
        let updates = harness.commit(&assemble());
        assert_eq!(updates.len(), 1);
        let source_json = source_json_of(&updates[0].message);
        assert_eq!(
            sorted_keys(&source_json),
            vec![
                "kind".to_string(),
                "reset".to_string(),
                "sections".to_string()
            ],
            "退出 complete ⇒ complete 键不写"
        );
        assert_eq!(source_json["reset"], true);
        assert!(source_json.get("complete").is_none());
    }

    // ---- retry 语义：无待办 ⇒ 空；有待办 ⇒ 只回 rebuild ----
    {
        let harness = isolated_harness();
        let (session, _entered) = harness.open_session("retry");
        let text = Rc::new(RefCell::new("Instructions.".to_string()));
        harness
            .prompt
            .section(
                &harness.root,
                dynamic_section("retry:policy", 1.0, Rc::clone(&text)),
            )
            .expect("register retry:policy");

        // 还没提交过：retry=true 且 needs_rebuild 为假 ⇒ 空（不替调用方兜底写）。
        let assembly = assemble_session(&harness, &session);
        assert!(
            harness
                .prompt
                .system_updates(&assembly, true)
                .expect("system_updates")
                .is_empty(),
            "retry=true 且无待办 ⇒ 空"
        );
        let first = harness.commit(&assembly);
        assert_eq!(first.len(), 1);
        let head_seq = session.surface().expect("surface").system_nodes[0].seq;

        // 文本变了但没压缩：retry 仍只回空（普通 delta 留给下一次非 retry 提交）。
        *text.borrow_mut() = "Updated.".to_string();
        let changed = assemble_session(&harness, &session);
        assert!(
            harness
                .prompt
                .system_updates(&changed, true)
                .expect("system_updates")
                .is_empty(),
            "retry=true 且 needs_rebuild 为假 ⇒ 空（即使文本变了）"
        );

        // 压缩摘要 ⇒ needs_rebuild；retry=true 只回 rebuild（一条，含 reset、无通知）。
        append_and_check(&session, compaction_input(), &[]);
        let updates = harness.commit_retry(&changed, true);
        assert_eq!(updates.len(), 1, "有待办 ⇒ 只回 rebuild 的写");
        assert_eq!(
            updates[0].intent,
            SurfaceIntent::replace(head_seq, head_seq, vec![head_seq])
        );
        assert_eq!(contents(&updates[0].message), vec!["Updated.".to_string()]);
        assert!(source_of(&updates[0].message).reset);
        let state = harness.admission_state(&session);
        assert!(!state.needs_rebuild, "提交后待办清掉");
        assert_eq!(state.sections[0].text, "Updated.");

        // 待办清掉之后 retry 再算 ⇒ 空。
        assert!(
            harness
                .prompt
                .system_updates(&changed, true)
                .expect("system_updates")
                .is_empty(),
            "待办清掉后 retry=true ⇒ 空"
        );

        let diagnostics = harness.prompt.diagnostics();
        assert_eq!(diagnostics.rebuilds, 1, "只有一次 rebuild");
        assert_eq!(diagnostics.writes, 2, "普通提交 1 + rebuild 1");
        assert_eq!(diagnostics.retirements, 0);
    }
}

/// P104-B28：无会话装配 ⇒ 无写入；装配失败（`MultipleComplete` / 插值错）后日志没有新
/// `system/message`；装配成功但调用方不写 ⇒ 准入不变、下一次重算同一装配的写不为空。
#[test]
fn p104_b28_no_session_and_rejected() {
    // ---- 无会话装配：rendered 为空、system_updates 回空（有注册段也一样）----
    {
        let harness = isolated_harness();
        harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("no:session", 1.0, "Text."),
            )
            .expect("register no:session");
        let assembly = harness
            .assemble(&AssembleContext::new())
            .expect("assemble without a session");
        assert!(assembly.session.is_none());
        assert!(assembly.rendered.is_empty(), "无会话 ⇒ rendered 为空");
        for retry in [false, true] {
            let updates = harness
                .prompt
                .system_updates(&assembly, retry)
                .expect("system_updates");
            assert!(updates.is_empty(), "无会话 ⇒ 无写入（retry={retry}）");
        }
        assert_eq!(
            harness.prompt.diagnostics().writes,
            0,
            "没有会话时计数也不涨"
        );
    }

    // ---- 装配失败：MultipleComplete ⇒ 日志没有新 system/message、准入不变 ----
    {
        let harness = isolated_harness();
        let (session, _entered) = harness.open_session("multiple-complete");
        harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("mc:base", 1.0, "Base instructions."),
            )
            .expect("register mc:base");
        let updates = harness.commit(&assemble_session(&harness, &session));
        assert_eq!(updates.len(), 1);
        let before_events = session.own_events().len();
        let before_state = harness.admission_state(&session);
        assert_eq!(system_message_count(&session), 1);

        harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("mc:a", 10.0, "A.").complete(true),
            )
            .expect("register mc:a");
        harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("mc:b", 20.0, "B.").complete(true),
            )
            .expect("register mc:b");
        let err = harness
            .assemble(&AssembleContext::new().with_session(session.clone()))
            .expect_err("two complete sections must fail the assembly");
        assert!(
            matches!(&err, PromptFault::MultipleComplete { names } if names == &vec!["mc:a".to_string(), "mc:b".to_string()]),
            "MultipleComplete 列出全部生效的 complete 段名：{err:?}"
        );
        assert_eq!(
            system_message_count(&session),
            1,
            "装配失败 ⇒ 日志没有新 system/message"
        );
        assert_eq!(session.own_events().len(), before_events);
        assert_eq!(harness.admission_state(&session), before_state);
    }

    // ---- 装配失败：插值错 ⇒ 日志没有新 system/message、准入不变 ----
    {
        let harness = isolated_harness();
        let (session, _entered) = harness.open_session("interpolation-error");
        harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("bad:base", 1.0, "Base instructions."),
            )
            .expect("register bad:base");
        let updates = harness.commit(&assemble_session(&harness, &session));
        assert_eq!(updates.len(), 1);
        let before_events = session.own_events().len();
        let before_state = harness.admission_state(&session);

        harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("bad:var", 2.0, "Broken {{missing}}"),
            )
            .expect("register bad:var");
        let err = harness
            .assemble(&AssembleContext::new().with_session(session.clone()))
            .expect_err("an unknown variable must fail the assembly");
        assert!(
            matches!(&err, PromptFault::UnknownVariable { name, .. } if name == "missing"),
            "插值错是 UnknownVariable：{err:?}"
        );
        assert_eq!(
            system_message_count(&session),
            1,
            "装配失败 ⇒ 日志没有新 system/message"
        );
        assert_eq!(session.own_events().len(), before_events);
        assert_eq!(harness.admission_state(&session), before_state);
    }

    // ---- 投影读失败 ⇒ `PromptFault::Session(DshError)` 保留原码（没挂投影句柄 ⇒ session.data_unavailable）----
    {
        let harness = isolated_harness();
        let (session, _entered) = harness.open_session("projection-missing");
        let assembly = assemble_session(&harness, &session);
        // 不经插件的服务（没挂 `systemSections` 投影句柄）：读已提交状态失败，包成 `Session` 并保留原码。
        let bare = SystemPrompt::new(&harness.root);
        let err = bare
            .system_updates(&assembly, false)
            .expect_err("a service without the systemSections projection must fail");
        match err {
            PromptFault::Session(inner) => {
                assert_eq!(
                    inner.code(),
                    ErrorCode::DataUnavailable,
                    "保留投影读失败的原码：{inner:?}"
                );
                assert!(
                    inner.message().contains("systemSections"),
                    "消息点名投影键：{}",
                    inner.message()
                );
            }
            other => panic!("expected PromptFault::Session, got {other:?}"),
        }
    }

    // ---- 装配成功但调用方不写 ⇒ 准入不变、下一次重算仍不为空；写进去之后才落状态 ----
    {
        let harness = isolated_harness();
        let (session, _entered) = harness.open_session("uncommitted");
        harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("reject:policy", 1.0, "Policy."),
            )
            .expect("register reject:policy");
        let assembly = assemble_session(&harness, &session);
        assert!(!assembly.rendered.is_empty());
        let first = harness
            .prompt
            .system_updates(&assembly, false)
            .expect("system_updates");
        assert_eq!(first.len(), 1, "第一次算出一条写");
        assert_eq!(contents(&first[0].message), vec!["Policy.".to_string()]);
        // 调用方没写：日志、表面、准入状态都不动。
        assert_eq!(system_message_count(&session), 0);
        assert!(session.surface().expect("surface").nodes.is_empty());
        assert_eq!(
            harness.admission_state(&session),
            SectionAdmissions::default()
        );
        // 同一装配再算一次：写仍在（准入没推进）。
        let second = harness
            .prompt
            .system_updates(&assembly, false)
            .expect("system_updates");
        assert_eq!(second, first, "同一装配重算 ⇒ 同一份写");
        // 真写进去之后状态推进，再算就空。
        let updates = harness.commit(&assembly);
        assert_eq!(updates.len(), 1);
        let state = harness.admission_state(&session);
        assert_eq!(state.sections.len(), 1);
        assert_eq!(state.sections[0].name, "reject:policy");
        assert!(
            harness
                .prompt
                .system_updates(&assembly, false)
                .expect("system_updates")
                .is_empty(),
            "提交后同一装配再算 ⇒ 空"
        );
        // 写日志走 append_and_check 的 A1–A5：message 是合法 system 形状、id 派生。
        assert_eq!(updates[0].message.role, MessageRole::System);
        assert!(updates[0].message.id.as_str().starts_with("system-"));
    }
}
