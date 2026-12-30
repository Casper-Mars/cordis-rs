//! P1-04 / T3 · AC1 契约：段序与稳定前缀（方案 §6.12 的纪律 / §8 不变式 7 / 账本 P104-B2 / B6）。
//!
//! 用例：`p1_04_ac1_order_prefix`（典型段序列的渲染前缀逐字、同 order 按码元名序与注册顺序无关、
//! complete 段恢复后是唯一段）、`p1_04_ac1_runtime_context_stability`（改 runtime context 不改
//! `render_prompt` 的字节；改一个段只让那一段变）。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use dsh_core::system_prompt::context::AssembleContext;
use dsh_core::system_prompt::render::{render_context_snapshot, render_prompt};
use dsh_core::system_prompt::service::HARNESS_IDENTITY_TEXT;
use dsh_core::system_prompt::values::{AssembledSection, PromptSection, SectionText};
use serde_json::json;
use support::prompt::{prompt_harness, prompt_harness_with, FnAssembleListener};

/// 内建三段的名字（`contributed` 过滤它们）。
const BUILT_IN: [&str; 3] = [
    "harness:identity",
    "deployment:persona-prefix",
    "deployment:persona-suffix",
];

/// 去掉内建段后的段名序列。
fn contributed_names(assembly: &dsh_core::system_prompt::values::PromptAssembly) -> Vec<String> {
    assembly
        .sections
        .iter()
        .filter(|section| !BUILT_IN.contains(&section.name.as_str()))
        .map(|section| section.name.clone())
        .collect()
}

/// `p1_04_ac1_order_prefix`：典型段序列的渲染前缀逐字；同 order 按码元名序、与注册顺序无关；
/// complete 段恢复后是唯一段。
#[test]
fn p1_04_ac1_order_prefix() {
    // ---- 典型段序列：identity → persona prefix → 段（order 升序）→ persona suffix ----
    let harness = prompt_harness_with(json!({
        "personaPrefix": "You are DeepSeek Harness.",
        "personaSuffix": "End of persona.",
    }));
    // 按**乱序**注册（装配按 order + 码元名序排，与注册顺序无关）。
    for (name, order, text) in [
        ("web:surface", 10100.0, "Web surface."),
        ("tool:read", 1100.0, "Read guidance."),
        ("behavior:updates", 100.0, "Progress updates."),
        ("harness:source", 10000.0, "Harness source."),
        ("tool:bash", 1000.0, "Bash guidance."),
    ] {
        harness
            .prompt
            .section(&harness.root, PromptSection::new(name, order, text))
            .expect("register section");
    }
    let assembly = harness.assemble(&AssembleContext::new()).expect("assemble");
    assert_eq!(
        assembly
            .sections
            .iter()
            .map(|section| section.name.as_str())
            .collect::<Vec<_>>(),
        vec![
            "harness:identity",
            "deployment:persona-prefix",
            "behavior:updates",
            "tool:bash",
            "tool:read",
            "harness:source",
            "web:surface",
            "deployment:persona-suffix",
        ],
        "段序 = order 升序（同 order 按码元名序），与注册顺序无关"
    );
    let expected = [
        HARNESS_IDENTITY_TEXT,
        "You are DeepSeek Harness.",
        "Progress updates.",
        "Bash guidance.",
        "Read guidance.",
        "Harness source.",
        "Web surface.",
        "End of persona.",
    ]
    .join("\n\n");
    let rendered = render_prompt(&assembly).expect("render");
    assert_eq!(rendered, expected, "典型段序列的渲染前缀逐字");
    assert!(
        rendered.starts_with(&format!(
            "{HARNESS_IDENTITY_TEXT}\n\nYou are DeepSeek Harness."
        )),
        "稳定前缀：identity 与 persona 在最前"
    );

    // ---- 同 order 按码元名序，与注册顺序无关（`zeta` 在 `äther` 前）----
    for names in [["äther", "zeta"], ["zeta", "äther"]] {
        let harness = prompt_harness();
        for name in names {
            harness
                .prompt
                .section(
                    &harness.root,
                    PromptSection::new(name, 10.0, SectionText::Static(name.to_string())),
                )
                .expect("register tie section");
        }
        let assembly = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(
            contributed_names(&assembly),
            vec!["zeta".to_string(), "äther".to_string()],
            "同 order 按 UTF-16 码元名序：{names:?}"
        );
        assert_eq!(
            render_prompt(&assembly).expect("render"),
            format!("{HARNESS_IDENTITY_TEXT}\n\nzeta\n\näther"),
            "同 order 的渲染顺序与注册顺序无关：{names:?}"
        );
    }

    // ---- complete 段恢复后是唯一段（waterfall 改不动它）----
    {
        let harness = prompt_harness();
        harness
            .prompt
            .section(
                &harness.root,
                PromptSection::new("complete", 10.0, "Exact prompt.").complete(true),
            )
            .expect("register complete section");
        harness
            .prompt
            .section(&harness.root, PromptSection::new("extra", 20.0, "extra"))
            .expect("register extra section");
        harness
            .prompt
            .on_assemble(
                &harness.root,
                Rc::new(FnAssembleListener::new(
                    |mut presentation, _context, next| {
                        let complete = presentation
                            .sections
                            .iter_mut()
                            .find(|section| section.name == "complete")
                            .expect("the complete section is visible before the waterfall");
                        complete.text = "mutated".to_string();
                        presentation.sections.push(AssembledSection {
                            name: "late".to_string(),
                            order: 30.0,
                            text: "late".to_string(),
                            interpolate: true,
                            complete: false,
                            replacement: None,
                            retire: false,
                        });
                        next.call(presentation)
                    },
                )),
            )
            .expect("register mutating listener");
        let assembly = harness.assemble(&AssembleContext::new()).expect("assemble");
        assert_eq!(
            assembly.sections,
            vec![AssembledSection {
                name: "complete".to_string(),
                order: 10.0,
                text: "Exact prompt.".to_string(),
                interpolate: true,
                complete: true,
                replacement: None,
                retire: false,
            }],
            "生效的 complete 段恢复成唯一段（原文本，不被 waterfall 改动）"
        );
        assert_eq!(render_prompt(&assembly).expect("render"), "Exact prompt.");
    }
}

/// `p1_04_ac1_runtime_context_stability`：改 runtime context 不改 `render_prompt` 的字节；改一个段只让
/// 那一段变。
#[test]
fn p1_04_ac1_runtime_context_stability() {
    let harness = prompt_harness();
    let (session, _entered) = harness.open_session("ac1-stability");

    // 一个会变的运行事实（runtime context，不进 system 段）。
    let cwd = Rc::new(RefCell::new("dir /a".to_string()));
    let cwd_text = Rc::clone(&cwd);
    harness
        .prompt
        .context(
            &harness.root,
            dsh_core::system_prompt::values::PromptContext::new(
                "runtime:cwd",
                100.0,
                SectionText::Dynamic(Rc::new(move |_context: &AssembleContext| {
                    cwd_text.borrow().clone()
                })),
            )
            .interpolate(false),
        )
        .expect("register runtime context");

    // 一个会变的段（用来判「改一个段只让那一段变」）。
    let editable = Rc::new(RefCell::new("Editable v1.".to_string()));
    let editable_text = Rc::clone(&editable);
    harness
        .prompt
        .section(
            &harness.root,
            PromptSection::new(
                "editable",
                10.0,
                SectionText::Dynamic(Rc::new(move |_context: &AssembleContext| {
                    editable_text.borrow().clone()
                })),
            ),
        )
        .expect("register editable section");
    harness
        .prompt
        .section(
            &harness.root,
            PromptSection::new("behavior:updates", 100.0, "Stable guidance."),
        )
        .expect("register stable section");
    harness
        .prompt
        .section(
            &harness.root,
            PromptSection::new("tool:bash", 1000.0, "Bash guidance."),
        )
        .expect("register tool section");

    let assemble = || {
        harness
            .assemble(&AssembleContext::new().with_session(session.clone()))
            .expect("assemble with session")
    };
    let first = assemble();
    let prompt_before = render_prompt(&first).expect("render");
    let snapshot_before = render_context_snapshot(&first).expect("context snapshot");
    assert_eq!(
        prompt_before,
        [
            HARNESS_IDENTITY_TEXT,
            "Editable v1.",
            "Stable guidance.",
            "Bash guidance.",
        ]
        .join("\n\n")
    );
    assert!(snapshot_before.contains("dir /a"));
    assert!(!prompt_before.contains("dir /a"), "运行事实不进 system 段");

    // 改 runtime context ⇒ render_prompt 的字节不动，快照变新。
    *cwd.borrow_mut() = "dir /b".to_string();
    let second = assemble();
    let prompt_after = render_prompt(&second).expect("render");
    assert_eq!(
        prompt_after.as_bytes(),
        prompt_before.as_bytes(),
        "改 runtime context 不改 render_prompt 的字节"
    );
    let snapshot_after = render_context_snapshot(&second).expect("context snapshot");
    assert_ne!(snapshot_before, snapshot_after, "快照反映当前事实");
    assert!(snapshot_after.contains("dir /b"));
    assert_eq!(first.rendered, second.rendered, "段渲染面逐字段相等");

    // 改一个段 ⇒ 只有那一段变（其它段逐字段相等；渲染只在那段位置不同）。
    *editable.borrow_mut() = "Editable v2.".to_string();
    let third = assemble();
    let prompt_edited = render_prompt(&third).expect("render");
    for (before, after) in second.sections.iter().zip(third.sections.iter()) {
        assert_eq!(before.name, after.name, "段名序列不变");
        if after.name == "editable" {
            assert_eq!(before.text, "Editable v1.");
            assert_eq!(after.text, "Editable v2.");
        } else {
            assert_eq!(before.text, after.text, "其它段不变：{}", after.name);
        }
    }
    assert_eq!(
        prompt_edited,
        prompt_after.replace("Editable v1.", "Editable v2."),
        "只有被改的那一段变了"
    );
    let stable_prefix = format!("{HARNESS_IDENTITY_TEXT}\n\n");
    assert!(
        prompt_before.starts_with(&stable_prefix) && prompt_edited.starts_with(&stable_prefix),
        "易变段之后的内容不影响前缀"
    );
    let stable_tail = "\n\nStable guidance.\n\nBash guidance.";
    assert!(
        prompt_before.ends_with(stable_tail) && prompt_edited.ends_with(stable_tail),
        "稳定尾段逐字节一致"
    );
}
