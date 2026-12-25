//! AC1（运行时侧）：两代计数单调、增量派生 == 从头重放、请求头规范化与最新快照、
//! 请求序列边界、工具历史折叠与更新记录。

mod support;

use std::rc::Rc;

use dsh_core::session::{
    CoreEvent, EventPayload, RequestContextEvent, RequestHeaderEvent, RequestHeaderReason,
};
use dsh_core::session_data::SessionStateDefinition;
use dsh_core::session_store::{canonical_header, header_equals};
use dsh_core::values::{AdapterDefaults, EpochHeader};
use serde_json::json;
use support::runtime::*;
use support::OffloadProjection;

fn header_event(
    header: EpochHeader,
    reason: RequestHeaderReason,
    starts_series: bool,
) -> EventPayload {
    EventPayload::Core(CoreEvent::RequestHeader(RequestHeaderEvent {
        header,
        reason,
        starts_series: starts_series.then_some(true),
        extra: Default::default(),
    }))
}

/// AC1（运行时侧）：`replace_generation` / `content_generation` 单调不减；普通追加不改内容代，
/// replace 与插件投影各让 `content_generation` +1。
#[test]
fn p1_01_ac1_generations_monotonic() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-gen");
    let view = session.surface().expect("surface");
    assert_eq!((view.replace_generation, view.content_generation), (0, 0));

    // 普通追加：只增节点，不改两代计数
    append_and_check(&session, system_input("sys", "prompt"), &[]);
    append_and_check(&session, user_input("u1", "hello"), &[]);
    append_and_check(&session, assistant_input("a1", "answer"), &[]);
    let view = session.surface().expect("surface");
    assert_eq!(view.nodes.len(), 3);
    assert_eq!(view.replace_generation, 0);
    assert_eq!(view.content_generation, 0);

    // replace：位置替换代 +1、内容变更代 +1
    let replace = append_and_check(
        &session,
        replace_input(user_payload("u2", "rewritten"), 2, 2, &[2]),
        &[],
    );
    assert_eq!(replace.seq.get(), 3);
    let view = session.surface().expect("surface");
    assert_eq!(view.replace_generation, 1);
    assert_eq!(view.content_generation, 1);

    // 插件投影：只让内容变更代 +1（不改节点成员）
    let projection = harness
        .sessions
        .register_message_projection(Rc::new(OffloadProjection))
        .expect("register projection");
    append_and_check(
        &session,
        log_input(image_offload_payload(1, "offloaded placeholder")),
        &[Rc::new(OffloadProjection)],
    );
    let view = session.surface().expect("surface");
    assert_eq!(
        view.replace_generation, 1,
        "a projection never counts as a positional replacement"
    );
    assert_eq!(view.content_generation, 2);
    assert_eq!(
        view.nodes,
        vec![
            dsh_core::session::SessionSeq::new(0),
            dsh_core::session::SessionSeq::new(1),
            dsh_core::session::SessionSeq::new(3)
        ],
        "a projection changes no node membership"
    );

    // 再追加：两代计数保持不变（单调不减）
    let before = view;
    append_and_check(
        &session,
        user_input("u3", "tail"),
        &[Rc::new(OffloadProjection)],
    );
    let view = session.surface().expect("surface");
    assert_eq!(view.replace_generation, before.replace_generation);
    assert_eq!(view.content_generation, before.content_generation);

    // 再 replace：两代计数都 +1
    append_and_check(
        &session,
        replace_input(user_payload("u4", "tail replaced"), 5, 5, &[5]),
        &[Rc::new(OffloadProjection)],
    );
    let view = session.surface().expect("surface");
    assert_eq!(view.replace_generation, 2);
    assert_eq!(view.content_generation, 3);
    block_on(projection.dispose());
}

/// AC1 / P101-B16：增量派生 == 从头重放同一份日志的派生（每一步都逐项比较）。
#[test]
fn p1_01_ac1_derived_cache_matches_scratch() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-cache");
    append_and_check(&session, system_input("sys", "prompt"), &[]);
    assert_derived_cache_matches_scratch(&session, &[]);
    append_and_check(&session, user_input("u1", "hello"), &[]);
    assert_derived_cache_matches_scratch(&session, &[]);
    append_and_check(&session, assistant_input("a1", "answer"), &[]);
    assert_derived_cache_matches_scratch(&session, &[]);
    // 增量：只多算新节点
    let first = session.derive_messages().expect("derive");
    let second = session.derive_messages().expect("derive twice");
    assert_eq!(
        fingerprints(&first),
        fingerprints(&second),
        "derivation is deterministic"
    );

    // content_generation 变了就整清重算（replace 尾部节点）
    append_and_check(
        &session,
        replace_input(user_payload("u2", "rewritten"), 2, 2, &[2]),
        &[],
    );
    assert_derived_cache_matches_scratch(&session, &[]);
    let derived = session.derive_messages().expect("derive after replace");
    let ids: Vec<&str> = derived.iter().map(|message| message.id.as_str()).collect();
    assert_eq!(ids, vec!["sys", "u1", "u2"]);

    // 投影也会改内容代：带投影重算 == 从头重放（带同一个投影定义）
    let projection = harness
        .sessions
        .register_message_projection(Rc::new(OffloadProjection))
        .expect("register projection");
    append_and_check(
        &session,
        user_input("u3", "placeholder"),
        &[Rc::new(OffloadProjection)],
    );
    append_and_check(
        &session,
        log_input(image_offload_payload(4, "offloaded")),
        &[Rc::new(OffloadProjection)],
    );
    assert_derived_cache_matches_scratch(&session, &[Rc::new(OffloadProjection)]);
    let derived = session.derive_messages().expect("derive with projection");
    let offloaded = derived
        .iter()
        .find(|message| message.id.as_str() == "u3")
        .expect("u3 is projected");
    assert!(format!("{:?}", offloaded.content).contains("offloaded"));
    // 空批 + 再追加之后仍等价
    assert!(session
        .append_batch(Vec::new())
        .expect("empty batch")
        .is_empty());
    append_and_check(
        &session,
        assistant_input("a2", ""),
        &[Rc::new(OffloadProjection)],
    );
    assert_derived_cache_matches_scratch(&session, &[Rc::new(OffloadProjection)]);
    block_on(projection.dispose());
}

/// AC1 / P101-B17：请求头重建取最新快照并规范化，比较按字段（不是 JSON 文本相等）。
#[test]
fn p1_01_ac1_request_header_canonical_latest() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-header");
    assert!(
        session.request_header().expect("read header").is_none(),
        "no header yet"
    );

    // 第一个 header：带 adapterDefaults / 未知字段（header 级与 config 级）
    let mut first = epoch_header("p1", "m1", vec![tool_schema("read")]);
    first.config.reasoning_effort = Some("high".to_string());
    first
        .config
        .extra
        .insert("unknownConfigField".into(), json!("keep"));
    first.adapter_defaults = Some(AdapterDefaults {
        reasoning_effort: Some(true),
        max_tokens: None,
        extra: Default::default(),
    });
    first.extra.insert("unknownHeaderField".into(), json!(true));
    let first_canonical = canonical_header(&first);
    append_and_check(
        &session,
        log_input(header_event(
            first.clone(),
            RequestHeaderReason::Initial,
            false,
        )),
        &[],
    );
    let latest = session
        .request_header()
        .expect("read header")
        .expect("header present");
    assert_eq!(
        *latest, first_canonical,
        "the snapshot is the canonical header: header-level unknown fields dropped, config kept"
    );
    assert!(
        latest.extra.is_empty(),
        "canonical keeps only config / adapterDefaults / tools"
    );
    assert_eq!(
        latest.config.extra.get("unknownConfigField"),
        Some(&json!("keep")),
        "config unknown fields are preserved"
    );
    assert_eq!(
        latest
            .adapter_defaults
            .as_ref()
            .and_then(|d| d.reasoning_effort),
        Some(true)
    );

    // 第二个 header（change）：最新快照换成它
    let second = epoch_header("p2", "m2", vec![tool_schema("read"), tool_schema("write")]);
    let second_canonical = canonical_header(&second);
    append_and_check(
        &session,
        log_input(header_event(
            second.clone(),
            RequestHeaderReason::Change,
            false,
        )),
        &[],
    );
    let latest = session
        .request_header()
        .expect("read header")
        .expect("header present");
    assert_eq!(*latest, second_canonical);

    // 规范化的两条规则单独验（写入边界的校验不接受空 tools / 空 adapterDefaults）
    let mut uncanonical = epoch_header("p2", "m2", Vec::new());
    uncanonical.tools = Some(Vec::new());
    uncanonical.adapter_defaults = Some(AdapterDefaults::default());
    let canonical = canonical_header(&uncanonical);
    assert!(
        canonical.tools.is_none(),
        "empty tools are dropped by canonicalization"
    );
    assert!(
        canonical.adapter_defaults.is_none(),
        "empty adapterDefaults are dropped"
    );

    // 比较按字段：config 的未知字段不参与；tools 顺序敏感
    let mut left = epoch_header("p2", "m2", vec![tool_schema("read"), tool_schema("write")]);
    left.config
        .extra
        .insert("unknownConfigField".into(), json!("a"));
    let mut right = epoch_header("p2", "m2", vec![tool_schema("read"), tool_schema("write")]);
    right
        .config
        .extra
        .insert("unknownConfigField".into(), json!("b"));
    assert!(
        header_equals(&canonical_header(&left), &canonical_header(&right)),
        "unknown config fields do not participate in comparison"
    );
    let reordered = epoch_header("p2", "m2", vec![tool_schema("write"), tool_schema("read")]);
    assert!(
        !header_equals(&canonical_header(&left), &canonical_header(&reordered)),
        "tool lists compare in order"
    );
    let other_model = epoch_header("p2", "m3", vec![tool_schema("read"), tool_schema("write")]);
    assert!(!header_equals(
        &canonical_header(&left),
        &canonical_header(&other_model)
    ));
}

/// `requestContext` 状态：遇 `request/context` 换拷贝，首个之前是 `None`。
#[test]
fn p1_01_ac1_request_context_latest() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-ctx");
    assert!(session.request_context().expect("read context").is_none());
    append_and_check(
        &session,
        log_input(request_context_payload("p1", "m1")),
        &[],
    );
    let first = session
        .request_context()
        .expect("read context")
        .expect("context");
    assert_eq!(first.provider, "p1");
    assert_eq!(first.model, "m1");
    append_and_check(&session, user_input("u1", "unrelated"), &[]);
    let still = session
        .request_context()
        .expect("read context")
        .expect("context");
    assert_eq!(*still, *first, "other events leave requestContext alone");
    append_and_check(
        &session,
        log_input(request_context_payload("p2", "m2")),
        &[],
    );
    let latest = session
        .request_context()
        .expect("read context")
        .expect("context");
    assert_eq!(
        (latest.provider.as_str(), latest.model.as_str()),
        ("p2", "m2")
    );
}

/// AC1 / P101-B18：request series 的边界规则（首个 header + 之后每个 reason = series 或 startsSeries）。
#[test]
fn p1_01_ac1_request_series_boundaries() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-series");
    // 0: initial（开系列 1）
    append_and_check(
        &session,
        log_input(header_event(
            epoch_header("p", "m1", Vec::new()),
            RequestHeaderReason::Initial,
            false,
        )),
        &[],
    );
    // 1: change（不开新系列）
    append_and_check(
        &session,
        log_input(header_event(
            epoch_header("p", "m2", Vec::new()),
            RequestHeaderReason::Change,
            false,
        )),
        &[],
    );
    // 2: series（开系列 2）
    append_and_check(
        &session,
        log_input(header_event(
            epoch_header("p", "m3", Vec::new()),
            RequestHeaderReason::Series,
            false,
        )),
        &[],
    );
    // 3: change + startsSeries（开系列 3）
    append_and_check(
        &session,
        log_input(header_event(
            epoch_header("p", "m4", Vec::new()),
            RequestHeaderReason::Change,
            true,
        )),
        &[],
    );
    // 4: change（不开新系列）
    append_and_check(
        &session,
        log_input(header_event(
            epoch_header("p", "m5", Vec::new()),
            RequestHeaderReason::Change,
            false,
        )),
        &[],
    );
    // 中间夹一条非 header 事件不影响边界
    append_and_check(&session, user_input("u1", "hello"), &[]);

    let series = session.request_series();
    let starts: Vec<u64> = series.iter().map(|item| item.start_seq.get()).collect();
    assert_eq!(
        starts,
        vec![0, 2, 3],
        "series start at the first header and each explicit boundary"
    );
    assert_eq!(series[0].reason, RequestHeaderReason::Initial);
    assert_eq!(series[1].reason, RequestHeaderReason::Series);
    assert_eq!(series[2].reason, RequestHeaderReason::Change);
    assert_eq!(series[0].header.config.model, "m1");
    assert_eq!(series[1].header.config.model, "m3");
    assert_eq!(series[2].header.config.model, "m4");
    // 最新快照是最后一个 header（同系列内的后续普通轮次共享它）
    let latest = session
        .request_header()
        .expect("read header")
        .expect("header");
    assert_eq!(latest.config.model, "m5");
}

/// AC1 / P101-B19：工具历史折叠（池、header 链、基线重置、add/remove、回退形态）。
#[test]
fn p1_01_ac1_tool_history_series_and_updates() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-tools");

    // 首个 header 之前：空折叠
    let empty = session
        .tool_history()
        .expect("tool history before any header");
    assert!(empty.tools.is_empty());
    assert!(empty.updates.is_empty());

    // header 0：initial，声明 read / write / grep
    append_and_check(
        &session,
        log_input(header_event(
            epoch_header(
                "p",
                "m",
                vec![
                    tool_schema("read"),
                    tool_schema("write"),
                    tool_schema("grep"),
                ],
            ),
            RequestHeaderReason::Initial,
            false,
        )),
        &[],
    );
    let history = session.tool_history().expect("tool history");
    let names: Vec<&str> = history
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(names, vec!["read", "write", "grep"]);
    assert!(history.updates.is_empty());

    // developer 消息：加回 grep（已在名单里）+ 移除 write → 活跃声明（3 个）与可用名单（2 个）对不上 → 回退形态
    append_and_check(
        &session,
        developer_input(
            "d1",
            vec![tool_addition_block("grep"), tool_removal_block("write")],
            Some(0),
        ),
        &[],
    );
    let history = session.tool_history().expect("tool history (fallback)");
    let names: Vec<&str> = history
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["read", "write", "grep"],
        "fallback = the active declarations alone"
    );
    assert!(
        history.updates.is_empty(),
        "the fallback carries no update records (the latest header lacks its update)"
    );

    // header 1：change，声明 read / grep（同名定义没变 → 不重置基线）
    append_and_check(
        &session,
        log_input(header_event(
            epoch_header("p", "m", vec![tool_schema("read"), tool_schema("grep")]),
            RequestHeaderReason::Change,
            false,
        )),
        &[],
    );
    let history = session.tool_history().expect("tool history");
    let names: Vec<&str> = history
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["read", "write", "grep"],
        "baseline tools of the current series"
    );
    assert_eq!(history.updates.len(), 1, "one recorded developer update");
    assert_eq!(history.updates[0].message_id.as_str(), "d1");
    let added: Vec<&str> = history.updates[0]
        .additions
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(added, vec!["grep"]);

    // header 2：reason = series → 基线重置（当前声明成为新基线、更新记录清空）
    append_and_check(
        &session,
        log_input(header_event(
            epoch_header("p", "m", vec![tool_schema("read")]),
            RequestHeaderReason::Series,
            false,
        )),
        &[],
    );
    let history = session
        .tool_history()
        .expect("tool history after series reset");
    let names: Vec<&str> = history
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(names, vec!["read"]);
    assert!(history.updates.is_empty());

    // header 3：change + 同名工具被重新声明成不同定义（description 变了）→ 重置基线
    let mut changed_read = tool_schema("read");
    changed_read.description = Some("read (v2)".to_string());
    append_and_check(
        &session,
        log_input(header_event(
            epoch_header("p", "m", vec![changed_read.clone(), tool_schema("grep")]),
            RequestHeaderReason::Change,
            false,
        )),
        &[],
    );
    let history = session
        .tool_history()
        .expect("tool history after redeclaration");
    let names: Vec<&str> = history
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(names, vec!["read", "grep"]);
    assert_eq!(
        history.tools[0].description.as_deref(),
        Some("read (v2)"),
        "the redeclared definition becomes the new baseline"
    );
    assert!(history.updates.is_empty());

    // header 4：change + startsSeries → 也重置基线
    append_and_check(
        &session,
        log_input(header_event(
            epoch_header("p", "m", vec![tool_schema("write")]),
            RequestHeaderReason::Change,
            true,
        )),
        &[],
    );
    let history = session
        .tool_history()
        .expect("tool history after startsSeries");
    let names: Vec<&str> = history
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(names, vec!["write"]);
    assert!(history.updates.is_empty());

    // developer 的 tool-addition 指向更早的 header（headerSeq 4 的 write）
    append_and_check(
        &session,
        developer_input("d2", vec![tool_addition_block("write")], Some(5)),
        &[],
    );
    let history = session
        .tool_history()
        .expect("tool history with a recorded addition");
    assert_eq!(history.updates.len(), 1);
    assert_eq!(history.updates[0].message_id.as_str(), "d2");
    assert_eq!(history.updates[0].additions[0].name, "write");
}

/// `toolHistory` 状态没注册时 `tool_history()` 回 `session.state_unregistered`（§6.3 / §6.7）。
#[test]
fn p1_01_ac1_tool_history_requires_registered_state() {
    // 独立（未装 session-store 插件）的会话：状态表里没有 toolHistory
    let service = dsh_core::session_data::SessionDataService::new();
    let id = dsh_core::session::SessionId::new("s-bare").expect("id");
    let data = block_on(service.create(&id, None)).expect("create data");
    let view = data.readonly_view();
    let session = dsh_core::session_store::Session::from_data(
        Rc::clone(&data),
        dsh_core::session::ConstructionMode::Create,
    )
    .expect("independent session");
    let err = session
        .tool_history()
        .expect_err("toolHistory is not registered");
    assert_eq!(
        err.code(),
        dsh_core::error::ErrorCode::StateUnregistered,
        "{err}"
    );
    assert!(err.message().contains("toolHistory"));
    assert!(err.message().contains("s-bare"));
    // 另外两个读面在未注册时回 None（TS 的 undefined 口径）
    assert!(session.request_header().expect("header read").is_none());
    assert!(session.request_context().expect("context read").is_none());
    // 自定义状态定义仍然可用（表本身没问题）
    let handle = service
        .register_state(SessionStateDefinition::new(
            "requestHeader",
            |_header, _inherited| None::<Rc<EpochHeader>>,
            |state: &Option<Rc<EpochHeader>>, _event| Ok(state.clone()),
        ))
        .expect("register requestHeader");
    let entry = service
        .get_state::<Option<Rc<EpochHeader>>>(&*view, "requestHeader")
        .expect("typed read")
        .expect("entry present");
    assert!(entry.value.is_none());
    assert!(entry.meta.registered);
    handle.dispose();
}

/// 让 `RequestContextEvent` 与 `serde_json::json` 的导入被用到。
#[test]
fn t2_ac1_payload_helper() {
    let context = RequestContextEvent {
        provider: "p".into(),
        model: "m".into(),
        context_window: None,
        system_prompt_update: None,
        extra: Default::default(),
    };
    assert_eq!(context.provider, "p");
    let _ = json!({});
}
