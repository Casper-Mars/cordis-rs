//! P1-04 / T2 的注册表面 + 作用域层表 + 两个事件的钩子链账本用例（方案 §9.1 / 附录 A）。
//!
//! 十一个用例名逐字是账本的用例列（T7 登记账本时按名比对）：
//! `p104_b1_section_registration_scoping` / `p104_b2_section_order_table` /
//! `p104_b3_section_text_evaluation` / `p104_b4_replacement_notices` /
//! `p104_b5_retirement_notice` / `p104_b6_complete_section` / `p104_b7_context_registration` /
//! `p104_b8_runtime_context_suppression` / `p104_b13_variable_registration` /
//! `p104_b18_assemble_waterfall` / `p104_b19_change_notification`。
//!
//! **本卡面的边界**（卡片口径）：装配（`SystemPrompt::assemble`）归 T3 的 `p104_assemble` —— 所以
//! B3 的「每次装配各求值一次」、B6 的「两条 complete ⇒ `MultipleComplete` / waterfall 改不动 complete」、
//! B4 / B5 的准入写面、B8 的「抑制时 provider 零调用」的**装配级**复现都不在本文件；这里写到
//! **注册面 / 层表 / 钩子链能判的层面**（层表的收集与合并、注册校验、精确 disposer、change 通知、
//! 瀑布链的准入与委托、以及把层表结果喂给 T1 准入纯函数的那一步）。
//!
//! 服务面（`SystemPrompt`）在装配落地前**不回读**注册内容（装配归 T3）：作用域路由 / 精确 disposer /
//! 空层 prune / 失败不留痕 / change 通知在服务面上断言；同名遮蔽 / 释放揭示 / 抑制判据 / 有序变量表
//! 在 `PromptLayers`（层表本体）上断言。

mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::{Context, LogLevel};
use dsh_core::scope::{bind_scope_parent, ScopeKey};
use dsh_core::session::SessionId;
use dsh_core::system_prompt::admission::{
    assemble_system_admission, section_replaced_notice, section_retired_notice, SystemAdmission,
    SystemPromptSource, SUPERSESSION_COMPLETE, SUPERSESSION_NONE, SUPERSESSION_SECTIONS,
};
use dsh_core::system_prompt::context::{AssembleContext, PromptKind};
use dsh_core::system_prompt::fault::{
    duplicate_context_message, duplicate_variable_message, empty_retirement_message,
    invalid_variable_name_message, multiple_complete_message, non_finite_order_message,
    PromptFault, VARIABLE_NAME_PATTERN,
};
use dsh_core::system_prompt::hooks::{
    next_called_twice_message, AssembleNext, PromptHookChain, ASSEMBLE_EVENT, CHANGE_EVENT,
};
use dsh_core::system_prompt::layers::{PromptLayers, RetainedSource, RetainedSources};
use dsh_core::system_prompt::order::{
    compare_section_order, get_section_order, PromptSectionOrder,
};
use dsh_core::system_prompt::render::render_prompt;
use dsh_core::system_prompt::service::{PLUGIN_NAME, SYSTEM_PROMPT};
use dsh_core::system_prompt::values::{
    PromptContext, PromptPresentation, PromptSection, PromptVariables, RenderedSection,
    SectionAdmissions, SectionState,
};
use dsh_core::values::{ContentBlock, Message};
use support::prompt::{
    admissions, assembled, assembly, committed, counting_section, mint_scope, presentation_names,
    prompt_presentation, prompt_surface, rendered_retired, section, variables,
    CountingPromptChangeListener, FnAssembleListener, FnChangeListener,
};
use support::runtime::block_on;

use PromptFault as Fault;

// ---- 准入断言的小工具（照 T1 的口径；只读消息与来源）----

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

fn source_of(message: &Message) -> SystemPromptSource {
    SystemPromptSource::from_message(message)
        .expect("the source must be readable")
        .expect("the source kind is system-prompt")
}

fn expect_append(state: &SectionAdmissions, sections: &[RenderedSection]) -> Vec<Message> {
    match assemble_system_admission(state, sections) {
        SystemAdmission::Append { messages } => messages,
        other => panic!("expected append, got {other:?}"),
    }
}

/// 把一个**已注册的段定义** + 已渲染文本包成准入输入（trim 与 replacement 的 trim 照 §6.5 第 10 步；
/// 那一步的装配侧归 T3，这里只做值形转换）。
fn rendered_of(definition: &PromptSection, text: &str) -> RenderedSection {
    RenderedSection::Active {
        name: definition.name.clone(),
        order: definition.order,
        text: text.trim().to_string(),
        replacement: definition
            .replacement
            .as_deref()
            .map(str::trim)
            .map(str::to_string),
        complete: definition.complete,
    }
}

// ---- P104-B1：section() 注册 + 精确 disposer；最近作用域赢、同层最新注册赢；释放揭示下一条 ----

/// P104-B1：全局 / 作用域同名 ⇒ 作用域赢（只留一条）；祖先 / 子作用域 ⇒ 最靠近的赢且**未选中的
/// provider 零调用**（计数）；子层 dispose 后回落父层；重复 dispose 不报错；服务面：作用域路由、
/// 精确 disposer、空层 prune（`scoped_layers` 回 0）、键值定形。
#[test]
fn p104_b1_section_registration_scoping() {
    // 键与插件名本卡定形（方案 §6.3）。
    assert_eq!(SYSTEM_PROMPT.name(), "systemPrompt");
    assert_eq!(PLUGIN_NAME, "system-prompt");

    // ---- 层表：全局 + 作用域同名 ⇒ 作用域赢（只留一条），全局装配仍用全局值 ----
    let mut layers = PromptLayers::new();
    let global_calls = Rc::new(Cell::new(0));
    let scoped_calls = Rc::new(Cell::new(0));
    let key = ScopeKey::new();
    layers.add_section(
        None,
        1,
        counting_section("shared", 0.0, global_calls.clone(), "Global instructions."),
    );
    layers.add_section(
        Some(&key),
        2,
        counting_section("shared", 1.0, scoped_calls.clone(), "Scoped instructions."),
    );
    let context = AssembleContext::new();
    let scoped_view = layers.collect_sections(Some(&key));
    assert_eq!(scoped_view.len(), 1, "同名只留一条");
    assert_eq!(scoped_view[0].name, "shared");
    assert_eq!(scoped_view[0].order, 1.0, "作用域那份的定义说了算");
    assert_eq!(
        scoped_view[0].text.evaluate(&context),
        "Scoped instructions."
    );
    assert_eq!(scoped_calls.get(), 1, "被选中的 provider 求值一次");
    assert_eq!(global_calls.get(), 0, "未选中的全局 provider 零调用");

    let global_view = layers.collect_sections(None);
    assert_eq!(global_view.len(), 1);
    assert_eq!(
        global_view[0].text.evaluate(&context),
        "Global instructions."
    );
    assert_eq!(global_calls.get(), 1, "全局装配仍用全局值");

    // ---- 祖先 / 子作用域 ⇒ 最靠近的赢，未选中的祖先 provider 零调用；dispose 子层回落父层 ----
    let parent = ScopeKey::new();
    let child = ScopeKey::new();
    bind_scope_parent(&child, &parent).expect("bind child to parent");
    let parent_calls = Rc::new(Cell::new(0));
    let child_calls = Rc::new(Cell::new(0));
    layers.add_section(
        Some(&parent),
        3,
        counting_section("shared", 1.0, parent_calls.clone(), "Parent instructions."),
    );
    layers.add_section(
        Some(&child),
        4,
        counting_section("shared", 1.0, child_calls.clone(), "Child instructions."),
    );
    let child_view = layers.collect_sections(Some(&child));
    assert_eq!(child_view.len(), 1);
    assert_eq!(child_view[0].text.evaluate(&context), "Child instructions.");
    assert_eq!(child_calls.get(), 1);
    assert_eq!(parent_calls.get(), 0, "未选中的祖先 provider 零调用");

    assert!(layers.remove_section(Some(&child), 4), "精确删掉子层那一条");
    let fallback = layers.collect_sections(Some(&child));
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].text.evaluate(&context), "Parent instructions.");
    assert_eq!(parent_calls.get(), 1, "dispose 后回落父层并用父层 provider");
    assert!(
        !layers.remove_section(Some(&child), 4),
        "重复删不报错（返回 false）"
    );

    // ---- 同层同名多条：最新注册赢；删最新那条揭示前一条 ----
    let mut same_layer = PromptLayers::new();
    same_layer.add_section(None, 10, section("s", 0.0, "First."));
    same_layer.add_section(None, 11, section("s", 0.0, "Middle."));
    same_layer.add_section(None, 12, section("s", 0.0, "Last."));
    assert_eq!(
        same_layer.collect_sections(None)[0].text.evaluate(&context),
        "Last."
    );
    assert!(same_layer.remove_section(None, 11), "删中间那条");
    assert_eq!(
        same_layer.collect_sections(None)[0].text.evaluate(&context),
        "Last.",
        "删中间那条不动最新那条"
    );
    assert!(same_layer.remove_section(None, 12));
    assert_eq!(
        same_layer.collect_sections(None)[0].text.evaluate(&context),
        "First.",
        "删最新那条揭示同层前一条"
    );
    assert!(same_layer.remove_section(None, 10));
    assert!(same_layer.collect_sections(None).is_empty());

    // ---- 服务面：作用域路由 + 精确幂等 disposer + 空层 prune ----
    let surface = prompt_surface();
    let global = surface
        .prompt
        .section(&surface.root, section("g", 0.0, "G"))
        .expect("global section");
    assert_eq!(surface.prompt.diagnostics().sections, 1);
    assert_eq!(surface.prompt.diagnostics().scoped_layers, 0);
    let scope = mint_scope(&surface.root, None);
    let scoped = surface
        .prompt
        .section(scope.ctx(), section("s", 1.0, "S"))
        .expect("scoped section");
    assert_eq!(surface.prompt.diagnostics().sections, 2);
    assert_eq!(surface.prompt.diagnostics().scoped_layers, 1);
    block_on(scoped.dispose());
    assert_eq!(
        surface.prompt.diagnostics().sections,
        1,
        "精确 disposer 只删自己那一条"
    );
    assert_eq!(
        surface.prompt.diagnostics().scoped_layers,
        0,
        "空层 prune：scoped_layers 回 0"
    );
    block_on(scoped.dispose());
    assert_eq!(
        surface.prompt.diagnostics().sections,
        1,
        "重复 dispose 不报错、不重复减"
    );
    block_on(global.dispose());
    assert_eq!(surface.prompt.diagnostics().sections, 0);
}

// ---- P104-B2：段序 = order 升序、同 order 按码元名序；33 个段名位置表 ----

/// P104-B2：33 个数字逐字相等（表里逐项）；唯一；排序与码元名序（含 `zeta` 在 `äther` 前）；
/// 同 order 与注册顺序无关（注册进层表 → 收集 → 按 `compare_section_order` 排，两种注册序同结果）。
#[test]
fn p104_b2_section_order_table() {
    const SECTIONS: [(&str, f64); 33] = [
        ("HARNESS_IDENTITY", -1000.0),
        ("DEPLOYMENT_PERSONA_PREFIX", 0.0),
        ("BEHAVIOR_PROGRESS_UPDATES", 100.0),
        ("PLAN_POLICY", 500.0),
        ("TEAM_POLICY", 600.0),
        ("PTC_ONLY", 800.0),
        ("FILE_REFERENCE", 900.0),
        ("TOOL_BASH", 1000.0),
        ("TOOL_PWSH", 1010.0),
        ("TOOL_READ", 1100.0),
        ("TOOL_WRITE", 1200.0),
        ("TOOL_EDIT", 1300.0),
        ("TOOL_APPLY_PATCH", 1350.0),
        ("TOOL_GLOB", 1400.0),
        ("TOOL_GREP", 1500.0),
        ("TOOL_JOBS", 1600.0),
        ("TOOL_PTY", 1700.0),
        ("TOOL_PTY_PANEL", 1710.0),
        ("TOOL_WEB_SEARCH", 2000.0),
        ("TOOL_WEB_FETCH", 2100.0),
        ("TOOL_LSP", 2200.0),
        ("TOOL_SESSION_QUERY", 2300.0),
        ("TOOL_GOAL", 2400.0),
        ("TOOL_SCHEDULE", 2500.0),
        ("TOOL_SUBAGENT", 2800.0),
        ("TOOL_REPORT", 2900.0),
        ("TOOL_COMPUTER_USE", 3000.0),
        ("MCP_SERVERS", 3100.0),
        ("TOOLS_SDK", 5000.0),
        ("DELIVERABLE_FILE_REFERENCES", 9000.0),
        ("HARNESS_SOURCE", 10000.0),
        ("WEB_SURFACE", 10100.0),
        ("DEPLOYMENT_PERSONA_SUFFIX", 10200.0),
    ];
    assert_eq!(PromptSectionOrder::ALL.len(), 33, "33 section placements");
    for (index, order) in PromptSectionOrder::ALL.into_iter().enumerate() {
        assert_eq!(order.as_str(), SECTIONS[index].0);
        assert_eq!(order.order(), SECTIONS[index].1);
        assert_eq!(get_section_order(order), SECTIONS[index].1);
    }
    let mut placements: Vec<f64> = PromptSectionOrder::ALL.iter().map(|o| o.order()).collect();
    placements.sort_by(|a, b| a.total_cmp(b));
    for pair in placements.windows(2) {
        assert!(
            pair[0] < pair[1],
            "33 section placements are unique: {pair:?}"
        );
    }

    // 把 33 个位置喂给注册值：位置唯一 ⇒ 名字序 = 位置升序（与注册顺序无关：逆序注册也得同一序）。
    let mut reversed = PromptLayers::new();
    for (index, (name, order)) in SECTIONS.iter().enumerate().rev() {
        reversed.add_section(None, index as u64, PromptSection::new(*name, *order, "x"));
    }
    let mut collected: Vec<PromptSection> = reversed.collect_sections(None);
    assert_eq!(collected.len(), 33, "33 个段名各一条");
    collected.sort_by(|a, b| compare_section_order(a.order, &a.name, b.order, &b.name));
    let names: Vec<&str> = collected.iter().map(|s| s.name.as_str()).collect();
    let expected: Vec<&str> = SECTIONS.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, expected, "位置升序即段序；逆序注册得到同一序");

    // 同 order：按 UTF-16 码元名序（`zeta` 在 `äther` 前），与注册顺序无关。
    for flipped in [false, true] {
        let mut layers = PromptLayers::new();
        let pair = [("zeta", "Z."), ("äther", "A.")];
        let ordered = if flipped {
            [pair[1], pair[0]]
        } else {
            [pair[0], pair[1]]
        };
        for (index, (name, text)) in ordered.iter().enumerate() {
            layers.add_section(None, index as u64, section(name, 10.0, text));
        }
        let mut collected = layers.collect_sections(None);
        collected.sort_by(|a, b| compare_section_order(a.order, &a.name, b.order, &b.name));
        assert_eq!(
            collected
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            vec!["zeta", "äther"],
            "同 order 按码元名序排（与注册顺序无关，flipped={flipped}）"
        );
    }
}

// ---- P104-B3：段文本静态或 provider 求值；interpolate:false 保留字面量 ----

/// P104-B3（本卡面）：注册值的两种文本来源都能求值、动态 provider 拿到本次 `AssembleContext`
/// （作用域 + 扩展袋）；`interpolate: false` 的段在渲染里保留 `{{x}}` 字面量（即便变量已注册）。
/// 「每次装配各求值一次」的装配侧复现归 T3 的 `p104_assemble`。
#[test]
fn p104_b3_section_text_evaluation() {
    // ---- 静态文本 ----
    let static_section = section("static", 0.0, "plain text");
    assert_eq!(
        static_section.text.evaluate(&AssembleContext::new()),
        "plain text"
    );

    // ---- 动态 provider：拿到本次 context（作用域 + 扩展袋），每次求值各调一次 ----
    #[derive(Debug)]
    struct Fact(u32);
    /// 动态 provider 每次求值看到的（作用域，扩展值）。
    type SeenText = (Option<ScopeKey>, Option<u32>);
    let calls = Rc::new(Cell::new(0));
    let seen: Rc<RefCell<Vec<SeenText>>> = Rc::new(RefCell::new(Vec::new()));
    let key = ScopeKey::new();
    let dynamic = PromptSection::new(
        "dynamic",
        10.0,
        dsh_core::system_prompt::values::SectionText::Dynamic(Rc::new({
            let calls = calls.clone();
            let seen = seen.clone();
            move |context: &AssembleContext| {
                calls.set(calls.get() + 1);
                seen.borrow_mut().push((
                    context.scope().cloned(),
                    context.extension::<Fact>().map(|fact| fact.0),
                ));
                "value".to_string()
            }
        })),
    );
    let mut layers = PromptLayers::new();
    layers.add_section(Some(&key), 1, dynamic);
    let context = AssembleContext::new()
        .with_scope(key.clone())
        .with_extension(Rc::new(Fact(7)));
    let collected = layers.collect_sections(Some(&key));
    assert_eq!(collected.len(), 1);
    assert_eq!(collected[0].text.evaluate(&context), "value");
    assert_eq!(calls.get(), 1, "求值一次");
    assert_eq!(
        seen.borrow().as_slice(),
        &[(Some(key.clone()), Some(7))],
        "provider 拿到本次 context（作用域 + 扩展袋）"
    );

    // ---- interpolate:false 保留 {{x}} 字面量（即便变量已注册）----
    let literal = section("literal", 20.0, "{{x}} stays literal").interpolate(false);
    let substituted = section("sub", 30.0, "x = {{x}}");
    let mut layers = PromptLayers::new();
    layers.add_section(None, 1, literal);
    layers.add_section(None, 2, substituted);
    let collected = layers.collect_sections(None);
    assert_eq!(collected.len(), 2);
    let mut rendered = Vec::new();
    for definition in &collected {
        let mut assembled_section = assembled(
            &definition.name,
            definition.order,
            &definition.text.evaluate(&AssembleContext::new()),
        );
        assembled_section.interpolate = definition.interpolate;
        rendered.push(assembled_section);
    }
    assert!(!rendered[0].interpolate, "注册标志保留到装配面");
    assert!(rendered[1].interpolate);
    rendered.sort_by(|a, b| compare_section_order(a.order, &a.name, b.order, &b.name));
    let text = render_prompt(&assembly(
        rendered,
        Vec::new(),
        variables(&[("x", Some("X"))]),
    ))
    .expect("no interpolation faults");
    assert_eq!(text, "{{x}} stays literal\n\nx = X");
}

// ---- P104-B4：replacement 通知；空白抑制；两条默认 replacement 文案 ----

/// P104-B4（本卡面）：文本变非空 ⇒ 默认「The following replaces the earlier instructions from X.」；
/// 变空 ⇒ 「The earlier instructions from X no longer apply.」；自定义 `replacement` 优先；空串 /
/// 纯空白 `replacement` ⇒ **不带通知**；只改 order ⇒ 无通知。注册面接受带 `replacement` 的定义，
/// 准入判定（T1 纯函数）按注册值给的文案出通知。
#[test]
fn p104_b4_replacement_notices() {
    let surface = prompt_surface();
    let committed_state = admissions(vec![committed("a", 10.0, "Alpha")], false, false);

    // 定义注册进服务（注册面接受带 replacement 的段；本卡不回读，定义本身用于下面的准入判定）。
    let default_replaced = section("a", 10.0, "Beta");
    let _registered = surface
        .prompt
        .section(&surface.root, default_replaced.clone())
        .expect("register default replacement section");
    assert_eq!(surface.prompt.diagnostics().sections, 1);

    // 1. 文本变非空 ⇒ 默认 replacement 文案逐字。
    let messages = expect_append(&committed_state, &[rendered_of(&default_replaced, "Beta")]);
    assert_eq!(messages.len(), 1);
    assert_eq!(
        contents(&messages[0]),
        vec![section_replaced_notice("a"), "Beta".to_string()]
    );
    assert_eq!(
        contents(&messages[0])[0],
        "The following replaces the earlier instructions from a."
    );

    // 2. 文本变空 ⇒ 默认 retirement 文案逐字。
    let messages = expect_append(&committed_state, &[rendered_of(&default_replaced, "")]);
    assert_eq!(
        contents(&messages[0]),
        vec![section_retired_notice("a"), String::new()]
    );
    assert_eq!(
        contents(&messages[0])[0],
        "The earlier instructions from a no longer apply."
    );

    // 3. 自定义 replacement 优先（注册值里的 replacement 原样进通知块）。
    let custom = section("a", 10.0, "Beta").replacement("new rules");
    let _custom_registered = surface
        .prompt
        .section(&surface.root, custom.clone())
        .expect("register custom replacement section");
    let messages = expect_append(&committed_state, &[rendered_of(&custom, "Beta")]);
    assert_eq!(contents(&messages[0]), vec!["new rules", "Beta"]);

    // 4. 空串 / 纯空白 replacement ⇒ 不带通知（trim 后为空 ⇒ 只有文本块）。
    for blank in ["", "   "] {
        let suppressed = section("a", 10.0, "Beta").replacement(blank);
        let messages = expect_append(&committed_state, &[rendered_of(&suppressed, "Beta")]);
        assert_eq!(
            contents(&messages[0]),
            vec!["Beta"],
            "空白 replacement 被抑制（blank={blank:?}）"
        );
        assert_eq!(
            source_of(&messages[0]).sections,
            Some(vec![SectionState::Active {
                name: "a".to_string(),
                order: 10.0,
                content_index: 0,
                notice_index: vec![],
            }]),
            "不带通知 ⇒ 文本块下标 0、无 noticeIndex"
        );
    }

    // 5. 只改 order ⇒ 写且**不带**通知（replacement 给了也不发 —— 文本没变）。
    let order_only = section("a", 20.0, "Alpha").replacement("ignored on order-only");
    let messages = expect_append(&committed_state, &[rendered_of(&order_only, "Alpha")]);
    assert_eq!(contents(&messages[0]), vec!["Alpha"]);
    assert_eq!(
        source_of(&messages[0]).sections,
        Some(vec![SectionState::Active {
            name: "a".to_string(),
            order: 20.0,
            content_index: 0,
            notice_index: vec![],
        }])
    );
}

// ---- P104-B5：retirement：非空校验、默认文案、未提交不退役、按最后定义给通知 ----

/// P104-B5（本卡面）：空 / 空白 `retirement` 在注册期报 `nonempty literal` 且**没注册上**
/// （诊断计数不变）；合法 `retirement` 留在有效定义里；没提交过的名字退役 ⇒ 不写；写了退役后
/// 投影里名字消失（准入记录只剩 retired）；同一名字多条注册全释放 ⇒ 只留一条有效定义（⇒ 至多退一次）。
#[test]
fn p104_b5_retirement_notice() {
    let surface = prompt_surface();
    let before = surface.prompt.diagnostics();
    for blank in ["", "   ", "\t"] {
        let err = surface
            .prompt
            .section(&surface.root, section("s", 0.0, "x").retirement(blank))
            .expect_err("blank retirement must be rejected");
        assert_eq!(
            err,
            Fault::EmptyRetirement {
                name: "s".to_string()
            }
        );
        assert_eq!(err.to_string(), empty_retirement_message("s"));
        assert!(
            err.to_string().contains("nonempty literal"),
            "message names the nonempty literal requirement: {err}"
        );
        assert_eq!(surface.prompt.diagnostics(), before, "失败不留注册");
    }

    // 合法 retirement（trim 后非空）留在有效定义里；同层同名多条全释放后名字消失。
    let mut layers = PromptLayers::new();
    layers.add_section(
        None,
        1,
        section("s", 0.0, "x").retirement("  custom retirement  "),
    );
    layers.add_section(None, 2, section("s", 0.0, "y"));
    let collected = layers.collect_sections(None);
    assert_eq!(collected.len(), 1);
    assert_eq!(
        collected[0].retirement.as_deref(),
        None,
        "最新注册那条生效（它没给 retirement）"
    );
    assert!(layers.remove_section(None, 2));
    assert_eq!(
        layers.collect_sections(None)[0].retirement.as_deref(),
        Some("  custom retirement  "),
        "释放最新那条揭示前一条的 retirement（原文保留，trim 归渲染 / 准入）"
    );
    assert!(layers.remove_section(None, 1));
    assert!(
        layers.collect_sections(None).is_empty(),
        "同一名字多次释放后没有有效定义（⇒ 至多退一次）"
    );

    // 保留表：观察到的有效定义进表；forget_session 清掉一张表（方案 ⑥ 的第二处清理）。
    let mut retained = RetainedSources::new();
    let session = SessionId::new("s-b5").expect("session id");
    let definition = section("s", 0.0, "x").retirement("custom retirement");
    assert!(retained
        .record(&session, "s", definition.clone(), 3)
        .is_none());
    let stored = retained.get(&session, "s").expect("retained entry");
    assert_eq!(stored.observed_at, 3);
    assert_eq!(
        stored.definition.retirement.as_deref(),
        Some("custom retirement")
    );
    assert_eq!(retained.names(&session), vec!["s".to_string()]);
    assert_eq!(retained.len(), 1);
    assert!(retained.forget_session(&session));
    assert!(retained.is_empty());
    assert_eq!(retained.names(&session), Vec::<String>::new());
    let _: Option<RetainedSource> = retained.remove(&session, "s");

    // 没提交过的名字退役 ⇒ 不写（整条被过滤）。
    let empty_state = admissions(vec![], false, false);
    let notice = definition
        .retirement
        .clone()
        .unwrap_or_else(|| section_retired_notice("s"));
    let messages = expect_append(&empty_state, &[rendered_retired("ghost", 0.0, &notice)]);
    assert!(
        messages.is_empty(),
        "未提交过的名字退役 ⇒ 不写（方案 §6.9 的 eligible）"
    );

    // 已提交的名字退役 ⇒ 只加一条通知块；记录是 Retired（没有 contentIndex），名字从有效指令里消失。
    let committed_state = admissions(vec![committed("s", 0.0, "x")], false, false);
    let messages = expect_append(&committed_state, &[rendered_retired("s", 0.0, &notice)]);
    assert_eq!(messages.len(), 1);
    assert_eq!(contents(&messages[0]), vec![notice.clone()]);
    assert_eq!(
        source_of(&messages[0]).sections,
        Some(vec![SectionState::Retired {
            name: "s".to_string(),
            notice_index: vec![0],
        }])
    );
}

// ---- P104-B6：complete 段独占；三条 supersession 文案 ----

/// P104-B6（本卡面）：`complete` 标志随注册进层表（同层 / 跨层同名按 B1 的赢家规则走）；两条
/// complete 段注册都被接受（互斥在装配第 7 步判 ⇒ T3）；三条 supersession 文案逐字（进入 / 变更 /
/// 退出各一条）。「两条 complete ⇒ `MultipleComplete`」与「waterfall 改不动 complete」归 T3 的
/// `p104_assemble`。
#[test]
fn p104_b6_complete_section() {
    // complete 标志随注册进层表；跨层同名 ⇒ 作用域那份说了算（它不 complete ⇒ 不 complete）。
    let mut layers = PromptLayers::new();
    let key = ScopeKey::new();
    layers.add_section(
        None,
        1,
        section("exact", 0.0, "Exact prompt.").complete(true),
    );
    layers.add_section(None, 2, section("extra", 20.0, "extra"));
    let visible = layers.collect_sections(None);
    assert_eq!(visible.len(), 2);
    assert_eq!(visible.iter().filter(|s| s.complete).count(), 1);
    layers.add_section(Some(&key), 3, section("exact", 0.0, "Not complete."));
    let scoped = layers.collect_sections(Some(&key));
    let winner = scoped
        .iter()
        .find(|s| s.name == "exact")
        .expect("exact wins");
    assert!(
        !winner.complete,
        "作用域那份不 complete ⇒ 覆盖全局的 complete"
    );

    // 两条 complete 段都注册得上（注册面不互斥）；互斥判定在装配（T3）。
    let surface = prompt_surface();
    let _first = surface
        .prompt
        .section(&surface.root, section("a", 0.0, "A").complete(true))
        .expect("register complete a");
    let _second = surface
        .prompt
        .section(&surface.root, section("b", 1.0, "B").complete(true))
        .expect("register complete b");
    assert_eq!(surface.prompt.diagnostics().sections, 2);
    assert_eq!(
        multiple_complete_message(&["a".to_string(), "b".to_string()]),
        "multiple complete prompt sections are active: \"a\", \"b\""
    );

    // 三条 supersession 文案（准入的 replace 分支；判定是 T1 纯函数，这里钉文案与状态迁移）。
    let committed_state = admissions(vec![committed("a", 10.0, "Alpha")], false, false);
    let complete_section = section("exact", 5.0, "Exact prompt.").complete(true);
    let entering = rendered_of(&complete_section, "Exact prompt.");
    let messages = expect_append(&committed_state, &[entering]);
    assert_eq!(messages.len(), 1);
    assert_eq!(
        contents(&messages[0])[0],
        SUPERSESSION_COMPLETE,
        "进入 complete ⇒ 第二条 supersession 文案"
    );
    assert!(source_of(&messages[0]).complete);

    // 退出 complete（complete 从 true 变 false；有非空 active 段）⇒ 第三条。
    let complete_state = admissions(vec![committed("exact", 5.0, "Exact prompt.")], true, false);
    let leaving = rendered_of(&section("exact", 5.0, "Plain prompt."), "Plain prompt.");
    let messages = expect_append(&complete_state, &[leaving]);
    assert_eq!(contents(&messages[0])[0], SUPERSESSION_SECTIONS);
    assert!(!source_of(&messages[0]).complete);

    // 退出且没有非空 active 指令 ⇒ 第一条（none）。
    let messages = expect_append(
        &complete_state,
        &[rendered_of(&section("exact", 5.0, ""), "")],
    );
    assert_eq!(
        contents(&messages[0])[0],
        SUPERSESSION_NONE,
        "没有非空指令 ⇒ 第一条 supersession 文案"
    );
    assert_eq!(
        SUPERSESSION_NONE,
        "From this point onward, none of the earlier system-prompt sections apply."
    );
}

// ---- P104-B7：context() 注册；非有限 order / 重名拒绝；作用域遮蔽 ----

/// P104-B7：重名 context 的 **global 与 scoped 两种文案**各一条；NaN / ±inf 的 order 被拒且没注册上
/// （诊断计数不变）；作用域遮蔽全局、dispose 后回落。
#[test]
fn p104_b7_context_registration() {
    let surface = prompt_surface();
    let root_first = surface
        .prompt
        .context(&surface.root, PromptContext::new("c", 1.0, "global"))
        .expect("first global context");

    // 重名（全局层）⇒ global 文案。
    let err = surface
        .prompt
        .context(&surface.root, PromptContext::new("c", 2.0, "again"))
        .expect_err("duplicate global context");
    assert_eq!(
        err,
        Fault::DuplicateContext {
            name: "c".to_string(),
            scoped: false
        }
    );
    assert_eq!(err.to_string(), duplicate_context_message("c", false));
    assert!(err.to_string().contains("per-agent override"));
    assert_eq!(surface.prompt.diagnostics().contexts, 1, "失败不留注册");

    // 重名（作用域层）⇒ scoped 文案；跨层同名是遮蔽，不是重名。
    let scope = mint_scope(&surface.root, None);
    let _scoped = surface
        .prompt
        .context(scope.ctx(), PromptContext::new("c", 1.0, "scoped"))
        .expect("scoped shadows global");
    assert_eq!(surface.prompt.diagnostics().contexts, 2);
    assert_eq!(surface.prompt.diagnostics().scoped_layers, 1);
    let err = surface
        .prompt
        .context(scope.ctx(), PromptContext::new("c", 3.0, "duplicate"))
        .expect_err("duplicate scoped context");
    assert_eq!(
        err,
        Fault::DuplicateContext {
            name: "c".to_string(),
            scoped: true
        }
    );
    assert_eq!(err.to_string(), duplicate_context_message("c", true));
    assert!(err.to_string().contains("already registered in this scope"));
    assert_eq!(surface.prompt.diagnostics().contexts, 2, "失败不留注册");

    // NaN / +inf / -inf 的 order ⇒ 被拒、没注册上、诊断计数不变。
    let before = surface.prompt.diagnostics();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let err = surface
            .prompt
            .context(&surface.root, PromptContext::new("bad", bad, "x"))
            .expect_err("non-finite order must be rejected");
        assert_eq!(
            err,
            Fault::NonFiniteOrder {
                kind: PromptKind::Context,
                name: "bad".to_string()
            }
        );
        assert_eq!(
            err.to_string(),
            "prompt context \"bad\" order must be a finite number",
            "文案逐字（non_finite_order_message 同形）"
        );
        assert_eq!(
            err.to_string(),
            non_finite_order_message(PromptKind::Context, "bad")
        );
        assert_eq!(surface.prompt.diagnostics(), before, "失败不留注册");
    }

    // 作用域遮蔽全局、dispose 后回落（层表）。
    let mut layers = PromptLayers::new();
    let key = ScopeKey::new();
    layers.add_context(None, 1, PromptContext::new("policy", 1.0, "global policy"));
    layers.add_context(
        Some(&key),
        2,
        PromptContext::new("policy", 1.0, "scoped policy"),
    );
    assert_eq!(
        layers
            .collect_contexts(Some(&key))
            .iter()
            .map(|c| c.text.evaluate(&AssembleContext::new()))
            .collect::<Vec<_>>(),
        vec!["scoped policy".to_string()]
    );
    assert_eq!(
        layers
            .collect_contexts(None)
            .iter()
            .map(|c| c.text.evaluate(&AssembleContext::new()))
            .collect::<Vec<_>>(),
        vec!["global policy".to_string()]
    );
    assert!(layers.remove_context(Some(&key), 2));
    assert_eq!(
        layers
            .collect_contexts(Some(&key))
            .iter()
            .map(|c| c.text.evaluate(&AssembleContext::new()))
            .collect::<Vec<_>>(),
        vec!["global policy".to_string()],
        "dispose 作用域那条后回落全局"
    );

    block_on(root_first.dispose());
    assert_eq!(surface.prompt.diagnostics().contexts, 1, "全局那条还在");
}

// ---- P104-B8：runtime context 抑制 ----

/// P104-B8（本卡面）：抑制判据 = 可见链上任意一层有 suppressor（`!include_runtime_context` 那一半
/// 归 T3 的配置）；两个 suppressor 释放一个仍抑制、都释放恢复；scoped suppressor 不影响别的作用域；
/// 抑制时可选 context 的 provider 零调用（按装配第 5 步的过滤口径在层表收集结果上判）；`required`
/// 的留下。
#[test]
fn p104_b8_runtime_context_suppression() {
    let mut layers = PromptLayers::new();
    let key = ScopeKey::new();
    let other = ScopeKey::new();
    let optional_calls = Rc::new(Cell::new(0));
    let required_calls = Rc::new(Cell::new(0));

    // 全局两个 context：一个是可选的（带计数 provider），一个是 required 的。
    let optional_text = {
        let calls = optional_calls.clone();
        dsh_core::system_prompt::values::SectionText::Dynamic(Rc::new(
            move |_context: &AssembleContext| {
                calls.set(calls.get() + 1);
                "Directory: /project".to_string()
            },
        ))
    };
    let required_text = {
        let calls = required_calls.clone();
        dsh_core::system_prompt::values::SectionText::Dynamic(Rc::new(
            move |_context: &AssembleContext| {
                calls.set(calls.get() + 1);
                "Sandbox: strict".to_string()
            },
        ))
    };
    layers.add_context(
        None,
        1,
        PromptContext::new("directory", 100.0, optional_text).interpolate(false),
    );
    layers.add_context(
        None,
        2,
        PromptContext::new("sandbox", 110.0, required_text)
            .interpolate(false)
            .required(true),
    );
    let context = AssembleContext::new();

    // 没有 suppressor ⇒ 不抑制。
    assert!(!layers.suppressed(Some(&key)));
    assert!(!layers.suppressed(None));

    // 作用域层挂两个 suppressor：释放一个仍抑制、都释放恢复。
    layers.add_suppressor(Some(&key), 10);
    layers.add_suppressor(Some(&key), 11);
    assert!(layers.suppressed(Some(&key)));
    assert!(layers.remove_suppressor(Some(&key), 10));
    assert!(layers.suppressed(Some(&key)), "释放一个仍抑制");
    assert!(layers.remove_suppressor(Some(&key), 11));
    assert!(!layers.suppressed(Some(&key)), "都释放恢复");
    assert!(!layers.remove_suppressor(Some(&key), 11), "重复释放不报错");

    // scoped suppressor 不影响别的作用域（兄弟 / 全局）。
    layers.add_suppressor(Some(&key), 12);
    assert!(layers.suppressed(Some(&key)));
    assert!(!layers.suppressed(Some(&other)), "兄弟作用域不受影响");
    assert!(!layers.suppressed(None), "全局装配不受影响");

    // 装配第 5 步的过滤口径：抑制时可选 context 的 provider **零调用**，required 的留下。
    let suppressed = layers.suppressed(Some(&key));
    let visible: Vec<PromptContext> = layers
        .collect_contexts(Some(&key))
        .into_iter()
        .filter(|entry| !suppressed || entry.required)
        .collect();
    let evaluated: Vec<String> = visible
        .iter()
        .map(|entry| entry.text.evaluate(&context))
        .collect();
    assert_eq!(evaluated, vec!["Sandbox: strict".to_string()]);
    assert_eq!(
        optional_calls.get(),
        0,
        "抑制时可选 context 的 provider 零调用"
    );
    assert_eq!(required_calls.get(), 1, "required 的留下并求值");

    // 全局 suppressor 影响作用域链上的所有作用域（可见链上任意一层）。
    layers.add_suppressor(None, 20);
    assert!(
        layers.suppressed(Some(&other)),
        "全局 suppressor 影响别的支"
    );
    layers.remove_suppressor(None, 20);
    assert!(!layers.suppressed(Some(&other)));

    // 服务面：suppress_runtime_context 计数 + 空层 prune。
    let surface = prompt_surface();
    let scope = mint_scope(&surface.root, None);
    let dispose_a = surface
        .prompt
        .suppress_runtime_context(scope.ctx())
        .expect("scoped suppressor a");
    let dispose_b = surface
        .prompt
        .suppress_runtime_context(scope.ctx())
        .expect("scoped suppressor b");
    assert_eq!(surface.prompt.diagnostics().suppressors, 2);
    assert_eq!(surface.prompt.diagnostics().scoped_layers, 1);
    block_on(dispose_a.dispose());
    assert_eq!(surface.prompt.diagnostics().suppressors, 1);
    assert_eq!(
        surface.prompt.diagnostics().scoped_layers,
        1,
        "还有一条 suppressor 在"
    );
    block_on(dispose_b.dispose());
    assert_eq!(surface.prompt.diagnostics().suppressors, 0);
    assert_eq!(surface.prompt.diagnostics().scoped_layers, 0, "空层 prune");
}

// ---- P104-B13：variable() 注册：名字正则、重名拒、作用域遮蔽、有序 ----

/// P104-B13：`Not Valid` ⇒ `invalid prompt variable name` 文案（用 `VARIABLE_NAME_PATTERN` 拼、
/// 不手抄账本）；重名 global / scoped 两种文案；scoped 遮蔽全局且全局装配仍用全局值；
/// **重复赋值不动键位**（清单序 = 首次注册序）。
#[test]
fn p104_b13_variable_registration() {
    let surface = prompt_surface();
    let before = surface.prompt.diagnostics();
    let provider: dsh_core::system_prompt::layers::VariableProvider =
        Rc::new(|_context: &AssembleContext| Some("value".to_string()));

    // 名字不合 /^[a-z][a-z0-9_]*$/ ⇒ InvalidVariableName；文案用 VARIABLE_NAME_PATTERN 拼。
    for bad in ["Not Valid", "", "1abc", "with-dash", "Upper"] {
        let err = surface
            .prompt
            .variable(&surface.root, bad, provider.clone())
            .expect_err("invalid variable name must be rejected");
        assert_eq!(
            err,
            Fault::InvalidVariableName {
                name: bad.to_string()
            }
        );
        let expected =
            format!("invalid prompt variable name \"{bad}\" (must match {VARIABLE_NAME_PATTERN})");
        assert_eq!(err.to_string(), expected);
        assert_eq!(err.to_string(), invalid_variable_name_message(bad));
        assert_eq!(surface.prompt.diagnostics(), before, "失败不留注册");
    }

    // 重名（全局层）⇒ global 文案。
    let _global_mode = surface
        .prompt
        .variable(&surface.root, "mode", provider.clone())
        .expect("global variable");
    let err = surface
        .prompt
        .variable(&surface.root, "mode", provider.clone())
        .expect_err("duplicate global variable");
    assert_eq!(
        err,
        Fault::DuplicateVariable {
            name: "mode".to_string(),
            scoped: false
        }
    );
    assert_eq!(err.to_string(), duplicate_variable_message("mode", false));
    assert!(err.to_string().contains("per-agent value"));
    assert_eq!(surface.prompt.diagnostics().variables, 1, "失败不留注册");

    // 重名（作用域层）⇒ scoped 文案；跨层同名是遮蔽。
    let scope = mint_scope(&surface.root, None);
    let _scoped_mode = surface
        .prompt
        .variable(scope.ctx(), "mode", provider.clone())
        .expect("scoped shadows global");
    assert_eq!(surface.prompt.diagnostics().variables, 2);
    assert_eq!(surface.prompt.diagnostics().scoped_layers, 1);
    let err = surface
        .prompt
        .variable(scope.ctx(), "mode", provider.clone())
        .expect_err("duplicate scoped variable");
    assert_eq!(
        err,
        Fault::DuplicateVariable {
            name: "mode".to_string(),
            scoped: true
        }
    );
    assert_eq!(err.to_string(), duplicate_variable_message("mode", true));
    assert!(err.to_string().contains("already registered in this scope"));
    assert_eq!(surface.prompt.diagnostics().variables, 2, "失败不留注册");

    // 合法名字（含数字与下划线）注册得上。
    for name in ["a", "a1_b"] {
        let disposer = surface
            .prompt
            .variable(&surface.root, name, provider.clone())
            .expect("valid variable name");
        block_on(disposer.dispose());
    }

    // ---- 层表：scoped 遮蔽全局（全局装配仍用全局值）；重复赋值不动键位 ----
    let mut layers = PromptLayers::new();
    let key = ScopeKey::new();
    let global_mode: dsh_core::system_prompt::layers::VariableProvider =
        Rc::new(|_context: &AssembleContext| Some("normal".to_string()));
    let scoped_mode: dsh_core::system_prompt::layers::VariableProvider =
        Rc::new(|_context: &AssembleContext| Some("strict".to_string()));
    let other: dsh_core::system_prompt::layers::VariableProvider =
        Rc::new(|_context: &AssembleContext| Some("other".to_string()));
    layers.add_variable(None, 1, "mode", global_mode.clone());
    layers.add_variable(None, 2, "other", other.clone());
    layers.add_variable(Some(&key), 3, "mode", scoped_mode.clone());
    let context = AssembleContext::new();

    let mut scoped_table = PromptVariables::new();
    for (name, provider) in layers.collect_variables(Some(&key)) {
        scoped_table.insert(name, provider(&context));
    }
    assert_eq!(
        scoped_table.get("mode"),
        Some(&Some("strict".to_string())),
        "scoped 遮蔽全局"
    );
    assert_eq!(
        scoped_table.names().collect::<Vec<_>>(),
        vec!["mode", "other"],
        "重复赋值不动键位（清单序 = 首次注册序）"
    );
    assert_eq!(scoped_table.len(), 2);

    let mut global_table = PromptVariables::new();
    for (name, provider) in layers.collect_variables(None) {
        global_table.insert(name, provider(&context));
    }
    assert_eq!(
        global_table.get("mode"),
        Some(&Some("normal".to_string())),
        "全局装配仍用全局值"
    );

    // 释放 scoped 那条后回落全局值。
    assert!(layers.remove_variable(Some(&key), 3));
    let mut fallback = PromptVariables::new();
    for (name, provider) in layers.collect_variables(Some(&key)) {
        fallback.insert(name, provider(&context));
    }
    assert_eq!(fallback.get("mode"), Some(&Some("normal".to_string())));
}

// ---- P104-B18：system-prompt/assemble waterfall ----

/// P104-B18（本卡面，链级）：两个监听按序组合（后注册的看到前一位的贡献）；不调 `next` 短路；
/// `next` 两次 ⇒ `Invariant`（消息逐字）；监听者拿到的 `context` 与调用方一致；作用域外的
/// 监听者**不跑**（近作用域先、全局最后、同层注册序）。装配侧的 complete 恢复归 T3。
#[test]
fn p104_b18_assemble_waterfall() {
    let root = Context::root();
    let chain = PromptHookChain::new(root.logger("system-prompt"));
    let log: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let seen_by_second: Rc<RefCell<Vec<Vec<String>>>> = Rc::new(RefCell::new(Vec::new()));

    let parent = ScopeKey::new();
    let child = ScopeKey::new();
    bind_scope_parent(&child, &parent).expect("bind child to parent");
    let sibling = ScopeKey::new();

    // 全局 G1（先注册）：加一段再委托；全局 G2（后注册）：记录自己看到的段名再委托。
    let g1 = chain.add_assemble_listener(
        None,
        Rc::new(FnAssembleListener::new({
            let log = log.clone();
            move |mut presentation: PromptPresentation,
                  _context: &AssembleContext,
                  next: AssembleNext| {
                log.borrow_mut().push("G1".to_string());
                presentation.sections.push(assembled("from-g1", 40.0, "g1"));
                next.call(presentation)
            }
        })),
    );
    let g2 = chain.add_assemble_listener(
        None,
        Rc::new(FnAssembleListener::new({
            let log = log.clone();
            let seen = seen_by_second.clone();
            move |presentation, _context, next| {
                log.borrow_mut().push("G2".to_string());
                seen.borrow_mut().push(presentation_names(&presentation));
                next.call(presentation)
            }
        })),
    );
    let p1 = chain.add_assemble_listener(
        Some(&parent),
        Rc::new(FnAssembleListener::new({
            let log = log.clone();
            move |presentation, _context, next| {
                log.borrow_mut().push("P1".to_string());
                next.call(presentation)
            }
        })),
    );
    let p2 = chain.add_assemble_listener(
        Some(&parent),
        Rc::new(FnAssembleListener::new({
            let log = log.clone();
            move |presentation, _context, next| {
                log.borrow_mut().push("P2".to_string());
                next.call(presentation)
            }
        })),
    );
    let c = chain.add_assemble_listener(
        Some(&child),
        Rc::new(FnAssembleListener::new({
            let log = log.clone();
            move |presentation, _context, next| {
                log.borrow_mut().push("C".to_string());
                next.call(presentation)
            }
        })),
    );
    let x = chain.add_assemble_listener(
        Some(&sibling),
        Rc::new(FnAssembleListener::new({
            let log = log.clone();
            move |presentation, _context, next| {
                log.borrow_mut().push("X".to_string());
                next.call(presentation)
            }
        })),
    );
    assert_eq!(chain.assemble_listeners(), 6);

    // 子作用域装配：近作用域先、全局最后、同层注册序；兄弟作用域的 X 不跑。
    let child_context = AssembleContext::new().with_scope(child.clone());
    let result = chain
        .assemble(
            prompt_presentation(&[("base", 10.0, "base")]),
            &child_context,
        )
        .expect("waterfall");
    assert_eq!(
        log.borrow().as_slice(),
        ["C", "P1", "P2", "G1", "G2"],
        "近作用域先、全局最后、同层注册序"
    );
    assert_eq!(
        presentation_names(&result),
        vec!["base".to_string(), "from-g1".to_string()],
        "链的返回值带着后一位的贡献"
    );
    assert_eq!(
        seen_by_second.borrow().as_slice(),
        &[vec!["base".to_string(), "from-g1".to_string()]],
        "后注册的全局监听看到前一位的贡献"
    );

    // 兄弟作用域：只有它自己的监听 + 全局的最后。
    log.borrow_mut().clear();
    let sibling_context = AssembleContext::new().with_scope(sibling.clone());
    let _ = chain
        .assemble(
            prompt_presentation(&[("base", 10.0, "base")]),
            &sibling_context,
        )
        .expect("waterfall");
    assert_eq!(log.borrow().as_slice(), ["X", "G1", "G2"]);

    // 无作用域：只有全局监听。
    log.borrow_mut().clear();
    let _ = chain
        .assemble(
            prompt_presentation(&[("base", 10.0, "base")]),
            &AssembleContext::new(),
        )
        .expect("waterfall");
    assert_eq!(log.borrow().as_slice(), ["G1", "G2"]);

    // 摘掉注册（disposer 的链级对应物）：释放后不再跑。
    chain.remove_assemble_listener(x);
    chain.remove_assemble_listener(c);
    chain.remove_assemble_listener(p1);
    chain.remove_assemble_listener(p2);
    log.borrow_mut().clear();
    let _ = chain
        .assemble(
            prompt_presentation(&[("base", 10.0, "base")]),
            &child_context,
        )
        .expect("waterfall");
    assert_eq!(log.borrow().as_slice(), ["G1", "G2"]);
    assert_eq!(chain.assemble_listeners(), 2);

    // 不调 next ⇒ 短路（后面的监听不跑，返回自己的呈现面）。
    let short_chain = PromptHookChain::new(root.logger("system-prompt"));
    let after_ran = Rc::new(Cell::new(false));
    let _short = short_chain.add_assemble_listener(
        None,
        Rc::new(FnAssembleListener::new(|_presentation, _context, _next| {
            Ok(prompt_presentation(&[("only", 0.0, "mine")]))
        })),
    );
    let _never = short_chain.add_assemble_listener(
        None,
        Rc::new(FnAssembleListener::new({
            let after_ran = after_ran.clone();
            move |presentation, _context, next| {
                after_ran.set(true);
                next.call(presentation)
            }
        })),
    );
    let shorted = short_chain
        .assemble(
            prompt_presentation(&[("base", 10.0, "base")]),
            &AssembleContext::new(),
        )
        .expect("short circuit is not an error");
    assert_eq!(presentation_names(&shorted), vec!["only".to_string()]);
    assert!(!after_ran.get(), "短路后后面的监听不跑");

    // next 调两次 ⇒ Invariant（消息逐字 system-prompt/assemble next was called more than once）。
    let twice_chain = PromptHookChain::new(root.logger("system-prompt"));
    let _twice = twice_chain.add_assemble_listener(
        None,
        Rc::new(FnAssembleListener::new(|presentation, _context, next| {
            let first = next.call(presentation.clone())?;
            assert_eq!(presentation_names(&first), vec!["base".to_string()]);
            next.call(presentation)
        })),
    );
    let err = twice_chain
        .assemble(
            prompt_presentation(&[("base", 10.0, "base")]),
            &AssembleContext::new(),
        )
        .expect_err("calling next twice is an invariant violation");
    assert_eq!(
        err,
        Fault::Invariant {
            message: "system-prompt/assemble next was called more than once".to_string()
        }
    );
    assert_eq!(
        next_called_twice_message(ASSEMBLE_EVENT),
        "system-prompt/assemble next was called more than once"
    );
    assert_eq!(ASSEMBLE_EVENT, "system-prompt/assemble");

    // 监听者拿到的 context 与调用方一致：第一位拿到的就是调用方的引用（指针相等），
    // 后续环拿到内容相同的克隆（作用域 + 扩展袋一致）。
    #[derive(Debug)]
    struct Marker(u64);
    let captured_pointer = Rc::new(Cell::new(0usize));
    let captured_scope: Rc<RefCell<Option<ScopeKey>>> = Rc::new(RefCell::new(None));
    let captured_marker = Rc::new(Cell::new(0u64));
    let context_chain = PromptHookChain::new(root.logger("system-prompt"));
    let _first = context_chain.add_assemble_listener(
        None,
        Rc::new(FnAssembleListener::new({
            let captured_pointer = captured_pointer.clone();
            let captured_scope = captured_scope.clone();
            let captured_marker = captured_marker.clone();
            move |presentation, context, next| {
                captured_pointer.set(context as *const AssembleContext as usize);
                *captured_scope.borrow_mut() = context.scope().cloned();
                captured_marker.set(context.extension::<Marker>().map(|m| m.0).unwrap_or(0));
                next.call(presentation)
            }
        })),
    );
    let second_scope: Rc<RefCell<Option<ScopeKey>>> = Rc::new(RefCell::new(None));
    let second_marker = Rc::new(Cell::new(0u64));
    let _second = context_chain.add_assemble_listener(
        None,
        Rc::new(FnAssembleListener::new({
            let second_scope = second_scope.clone();
            let second_marker = second_marker.clone();
            move |presentation, context, next| {
                *second_scope.borrow_mut() = context.scope().cloned();
                second_marker.set(context.extension::<Marker>().map(|m| m.0).unwrap_or(0));
                next.call(presentation)
            }
        })),
    );
    let caller_context = AssembleContext::new()
        .with_scope(child.clone())
        .with_extension(Rc::new(Marker(9)));
    let _ = context_chain
        .assemble(
            prompt_presentation(&[("base", 10.0, "base")]),
            &caller_context,
        )
        .expect("waterfall");
    assert_eq!(
        captured_pointer.get(),
        &caller_context as *const AssembleContext as usize,
        "第一位监听拿到的就是调用方的 context 引用"
    );
    assert_eq!(*captured_scope.borrow(), Some(child.clone()));
    assert_eq!(captured_marker.get(), 9);
    assert_eq!(
        *second_scope.borrow(),
        Some(child.clone()),
        "后续环的 context 内容一致"
    );
    assert_eq!(second_marker.get(), 9);

    // 服务面的监听入口：注册 / 释放后 diagnostics 的 assemble_listeners 跟着走。
    let surface = prompt_surface();
    let listener = surface
        .prompt
        .on_assemble(
            &surface.root,
            Rc::new(FnAssembleListener::new(|presentation, _context, next| {
                next.call(presentation)
            })),
        )
        .expect("on_assemble");
    assert_eq!(surface.prompt.diagnostics().assemble_listeners, 1);
    block_on(listener.dispose());
    assert_eq!(surface.prompt.diagnostics().assemble_listeners, 0);
    block_on(listener.dispose());
    assert_eq!(
        surface.prompt.diagnostics().assemble_listeners,
        0,
        "重复 dispose 不报错"
    );

    // 释放链上那几条（清表用）。
    chain.remove_assemble_listener(g1);
    chain.remove_assemble_listener(g2);
}

// ---- P104-B19：system-prompt/change：注册 / 释放都发、不过滤 ----

/// P104-B19：五类注册各发一次 `system-prompt/change`、各释放一次；**不过滤**（别的作用域的监听者
/// 也收到）；监听失败只记一条 warn 且**不回滚**贡献（E9）；摘掉监听后不再通知、`change_listeners`
/// 归零。
#[test]
fn p104_b19_change_notification() {
    assert_eq!(CHANGE_EVENT, "system-prompt/change");
    let surface = prompt_surface();
    let root = surface.root.clone();
    let counter = Rc::new(CountingPromptChangeListener::new());
    let listener_disposer = surface
        .prompt
        .on_change(&root, counter.clone())
        .expect("on_change");
    assert_eq!(counter.count(), 0, "挂监听本身不发 change（不是贡献）");

    // 作用域里的监听者：change 不过滤，别的作用域的注册它也收到。
    let scope = mint_scope(&root, None);
    let scoped_counter = Rc::new(CountingPromptChangeListener::new());
    let scoped_disposer = surface
        .prompt
        .on_change(scope.ctx(), scoped_counter.clone())
        .expect("scoped on_change");

    // 五类注册：各发一次；各释放：各再发一次。
    let section_disposer = surface
        .prompt
        .section(&root, section("s", 0.0, "S"))
        .expect("section");
    assert_eq!(counter.count(), 1, "section 注册发一次");
    assert_eq!(
        scoped_counter.count(),
        1,
        "别的作用域的监听也收到（不过滤）"
    );

    let context_disposer = surface
        .prompt
        .context(&root, PromptContext::new("c", 0.0, "C"))
        .expect("context");
    assert_eq!(counter.count(), 2, "context 注册发一次");

    let suppressor_disposer = surface
        .prompt
        .suppress_runtime_context(&root)
        .expect("suppressor");
    assert_eq!(counter.count(), 3, "suppress_runtime_context 注册发一次");

    let provider: dsh_core::system_prompt::layers::ToolProvider =
        Rc::new(|_context: &AssembleContext| Default::default());
    let tools_disposer = surface.prompt.tools(&root, provider).expect("tools");
    assert_eq!(counter.count(), 4, "tools 注册发一次");

    let variable_provider: dsh_core::system_prompt::layers::VariableProvider =
        Rc::new(|_context: &AssembleContext| Some("v".to_string()));
    let variable_disposer = surface
        .prompt
        .variable(&root, "v", variable_provider)
        .expect("variable");
    assert_eq!(counter.count(), 5, "variable 注册发一次");

    for disposer in [
        section_disposer,
        context_disposer,
        suppressor_disposer,
        tools_disposer,
        variable_disposer,
    ] {
        block_on(disposer.dispose());
    }
    assert_eq!(counter.count(), 10, "五类各释放一次");
    assert_eq!(scoped_counter.count(), 10, "作用域监听同样收到十次");
    assert_eq!(surface.prompt.diagnostics().sections, 0);
    assert_eq!(surface.prompt.diagnostics().contexts, 0);
    assert_eq!(surface.prompt.diagnostics().suppressors, 0);
    assert_eq!(surface.prompt.diagnostics().tool_providers, 0);
    assert_eq!(surface.prompt.diagnostics().variables, 0);
    assert_eq!(surface.prompt.diagnostics().scoped_layers, 0);

    // 监听抛错 ⇒ 只记一条 warn、贡献仍在（E9：不回滚）。
    let panic_listener = surface
        .prompt
        .on_change(
            &root,
            Rc::new(FnChangeListener::new(|| {
                panic!("prompt change listener exploded")
            })),
        )
        .expect("on_change panicking");
    let kept = surface
        .prompt
        .section(&root, section("kept", 0.0, "kept"))
        .expect("register with a panicking listener");
    assert_eq!(
        surface.prompt.diagnostics().sections,
        1,
        "E9: the contribution stays registered"
    );
    let history = root.logger_service().history(usize::MAX);
    let failures: Vec<_> = history
        .iter()
        .filter(|message| {
            message.level == LogLevel::Warn
                && message.name.as_ref() == "system-prompt"
                && message
                    .content
                    .contains("system-prompt/change listener failed")
        })
        .collect();
    assert_eq!(failures.len(), 1, "监听失败只记一条 warn：{failures:?}");
    assert!(
        failures[0]
            .content
            .contains("the contribution stays registered"),
        "warn 说明贡献仍在：{}",
        failures[0].content
    );
    assert!(
        failures[0]
            .content
            .contains("prompt change listener exploded"),
        "warn 带原 panic 消息：{}",
        failures[0].content
    );
    assert_eq!(counter.count(), 11, "panic 的监听不影响别的监听者");

    // 摘掉监听 ⇒ 不再通知；change_listeners 归零。
    block_on(listener_disposer.dispose());
    block_on(scoped_disposer.dispose());
    block_on(panic_listener.dispose());
    assert_eq!(surface.prompt.diagnostics().change_listeners, 0);
    let before = counter.count();
    block_on(kept.dispose());
    assert_eq!(counter.count(), before, "摘掉监听后不再通知");
    assert_eq!(surface.prompt.diagnostics().sections, 0);
}
