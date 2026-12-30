//! P1-04-AC4 黄金对照：读 `tests/fixtures/p1-04/` 的 TS 判定（`manifest.json` / `ts-verdict.json` / 四族样本），
//! 逐份把 6 个纯函数的 Rust 结果与 TS 侧的 `expect` 比对（方案 §9.4；账本没有这一行 —— 它是 AC 契约）。
//!
//! 两份用例：
//! - `p1_04_ac4_golden_manifest_and_verdict`：样本 ↔ 清单 ↔ TS 判官（缺失 / 多出 / sha256 / 字节数 /
//!   后缀与 encoding / 每份 verdict 必须 `pass` 且 sha 与清单一致 / pin 的三个源文件 sha 记在清单里）；
//! - `p1_04_ac4_golden_cases_match_ts`：逐份样本 —— 6 个纯函数（`renderPrompt` / `renderContextSections` /
//!   `joinContextSections` / `assembleSystemAdmission` + `assertDistinctSections` / `orderTools` /
//!   `validateToolOrder`）在 Rust 侧跑同样的输入，结果与 TS 的 `expect` 整串相等；
//!   错误样本比整条 `error.message`（`PromptFault` 的 `Display`）。
//!
//! 对拍口径（与 `fixtures/p1-04/README.md` 同一份，写死）：
//! 1. `Message.id` 不参与比对（TS 是 `randomUUID`，Rust 是派生）—— 两边都先剥掉消息的 `id`；
//! 2. 字符串整串相等；JSON number 按数值比（TS 的 JSON 不分整数 / 浮点：`order: 100` 与 `100.0` 等价）；
//! 3. 段名 / 工具名按 UTF-16 码元序（样本里有补充平面 U+1D518 与 U+E000 的名字钉住它）；
//! 4. 夹具不含 U+FEFF / U+0085（Rust `str::trim` 与 JS `trim` 在这两个字符上不等价，T1 评审留的口径）。
//!
//! 不依赖 `tests/support/`（自带一份只给本用例用的 sha256，不让这个测试目标多编 P1-02 的夹具模块）。

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use dsh_core::system_prompt::admission::{
    assemble_system_admission, assert_distinct_sections, SystemAdmission,
};
use dsh_core::system_prompt::fault::PromptFault;
use dsh_core::system_prompt::render::{
    join_context_sections, render_context_sections, render_prompt, ContextSnapshotSection,
};
use dsh_core::system_prompt::tool_order::{order_tools, validate_tool_order};
use dsh_core::system_prompt::values::{
    AssembledContext, AssembledSection, CommittedSection, PromptAssembly, PromptVariables,
    RenderedSection, SectionAdmissions,
};
use dsh_core::values::ToolSchema;
use serde_json::{json, Value};

const PIN: &str = "e018ed8b99eca2bef24dcd5299146e4e9ab002c4";
const SAMPLE_SCHEMA: &str = "p1-04-golden-v1";
const MANIFEST_SCHEMA: &str = "p1-04-fixtures-v1";
const VERDICT_SCHEMA: &str = "p1-04-ts-verdict-v1";
const SUPPLEMENTARY_NAME: &str = "\u{1D518}";
const PRIVATE_USE_NAME: &str = "\u{E000}";

/// fixtures/p1-04 的绝对路径（由 crate 根算，测试从任意工作目录跑都一样）。
fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("p1-04")
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("{} must exist: {err}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|err| panic!("{} must be valid JSON: {err}", path.display()))
}

/// fixtures 目录下的样本文件（相对路径，`/` 分隔，不含清单 / 判定 / README）。
fn sample_files() -> Vec<String> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
        let mut entries: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap_or_else(|err| panic!("read {}: {err}", dir.display()))
            .map(|entry| entry.expect("a directory entry").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                walk(&path, base, out);
            } else {
                let rel = path
                    .strip_prefix(base)
                    .expect("path under fixtures root")
                    .to_string_lossy()
                    .replace('\\', "/");
                if rel != "manifest.json" && rel != "ts-verdict.json" && rel != "README.md" {
                    out.push(rel);
                }
            }
        }
    }
    let root = fixtures_dir();
    let mut out = Vec::new();
    walk(&root, &root, &mut out);
    out.sort();
    out
}

/// 逐份样本的 6 个纯函数比对（`expect` 都是 TS 侧跑出来的）。
#[test]
fn p1_04_ac4_golden_cases_match_ts() {
    let manifest = read_json(&fixtures_dir().join("manifest.json"));
    let samples = manifest["samples"].as_array().expect("manifest.samples");

    let mut functions = BTreeSet::new();
    let mut tool_names: Vec<String> = Vec::new();
    let mut checked = 0usize;
    for entry in samples {
        let name = entry["name"].as_str().expect("name");
        let rel = entry["path"].as_str().expect("path");
        let sample = read_json(&fixtures_dir().join(rel));
        assert_eq!(
            sample["schema"], SAMPLE_SCHEMA,
            "{name}: sample schema must be {SAMPLE_SCHEMA}"
        );
        assert_eq!(sample["name"], name, "{name}: sample name matches manifest");
        let function = sample["function"].as_str().expect("function");
        assert_eq!(
            function,
            entry["function"].as_str().expect("manifest function"),
            "{name}: sample function matches manifest"
        );
        functions.insert(function.to_string());

        let input = &sample["input"];
        if let Some(schemas) = input["schemas"].as_array() {
            for schema in schemas {
                tool_names.push(schema["name"].as_str().expect("tool name").to_string());
            }
        }

        // 运行 Rust 侧（错误路径收成 PromptFault 的 Display 文案）。
        let actual = match function {
            "renderPrompt" => match render_prompt(&assembly_of(input)) {
                Ok(text) => json!({ "ok": text }),
                Err(fault) => error_json(&fault),
            },
            "renderContextSections" => match render_context_sections(&assembly_of(input)) {
                Ok(sections) => json!({
                    "ok": sections
                        .iter()
                        .map(|section| json!({ "name": section.name, "text": section.text }))
                        .collect::<Vec<_>>()
                }),
                Err(fault) => error_json(&fault),
            },
            "joinContextSections" => {
                let sections = context_sections_of(input);
                json!({ "ok": join_context_sections(&sections) })
            }
            "assembleSystemAdmission" => {
                let state = state_of(&input["state"]);
                let sections = rendered_sections_of(&input["sections"]);
                match assemble_system_admission(&state, &sections) {
                    SystemAdmission::Append { messages } => json!({
                        "ok": {
                            "kind": "append",
                            "messages": messages.iter().map(message_json).collect::<Vec<_>>(),
                        }
                    }),
                    SystemAdmission::Rebuild { message } => json!({
                        "ok": { "kind": "rebuild", "message": message_json(&message) }
                    }),
                }
            }
            "assertDistinctSections" => {
                let sections = rendered_sections_of(&input["sections"]);
                match assert_distinct_sections(&sections) {
                    Ok(()) => json!({ "ok": null }),
                    Err(fault) => error_json(&fault),
                }
            }
            "orderTools" => {
                let schemas = input["schemas"]
                    .as_array()
                    .expect("orderTools input.schemas")
                    .iter()
                    .map(|value| {
                        serde_json::from_value::<ToolSchema>(value.clone())
                            .expect("a ToolSchema input")
                    })
                    .collect::<Vec<_>>();
                let order = string_list(&input["order"]);
                let known: HashSet<String> = input["knownNames"]
                    .as_array()
                    .expect("orderTools input.knownNames")
                    .iter()
                    .map(|value| value.as_str().expect("known name").to_string())
                    .collect();
                match order_tools(schemas, order.as_deref(), &known) {
                    Ok(tools) => json!({
                        "ok": serde_json::to_value(&tools).expect("ToolSchema serializes")
                    }),
                    Err(fault) => error_json(&fault),
                }
            }
            "validateToolOrder" => {
                let order = string_list(&input["order"]);
                match validate_tool_order(order.as_deref()) {
                    Ok(validated) => json!({
                        "ok": validated.map(|order| json!(order)).unwrap_or(Value::Null)
                    }),
                    Err(fault) => error_json(&fault),
                }
            }
            other => panic!("{name}: unknown golden function {other}"),
        };

        // 对拍：两侧都先剥消息的 id，再整串 / 逐字段比（JSON number 按数值比）。
        let expect = strip_message_ids(&sample["expect"]);
        let actual = strip_message_ids(&actual);
        assert!(
            json_equal(&actual, &expect),
            "{name}: Rust result differs from the TS expect\n  rust:   {actual}\n  ts:     {expect}"
        );
        checked += 1;
    }

    assert_eq!(checked, samples.len());
    assert_eq!(
        functions,
        [
            "assertDistinctSections",
            "assembleSystemAdmission",
            "joinContextSections",
            "orderTools",
            "renderContextSections",
            "renderPrompt",
            "validateToolOrder",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<BTreeSet<_>>(),
        "all six golden functions (plus assertDistinctSections) must be covered by samples"
    );
    // UTF-16 名序的钉子：样本里必须有补充平面（U+1D518）与 U+E000–U+FFFF 的名字。
    assert!(
        tool_names.iter().any(|name| name == SUPPLEMENTARY_NAME),
        "a supplementary-plane tool name (U+1D518) must appear in the samples"
    );
    assert!(
        tool_names.iter().any(|name| name == PRIVATE_USE_NAME),
        "a U+E000 tool name must appear in the samples"
    );
}

/// 清单 ↔ 目录 ↔ TS 判官（`ts-verdict.json`）三向自证。
#[test]
fn p1_04_ac4_golden_manifest_and_verdict() {
    // 本用例自带的 sha256 先自证（空串 / "abc"）。
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    let manifest = read_json(&fixtures_dir().join("manifest.json"));
    assert_eq!(manifest["schema"], MANIFEST_SCHEMA);
    assert_eq!(
        manifest["upstream"]["baseline"], PIN,
        "the manifest names the upstream pin"
    );
    assert_eq!(manifest["verdict"], "ts-verdict.json");
    let sources = manifest["upstream"]["sources"]
        .as_array()
        .expect("manifest.upstream.sources");
    assert_eq!(sources.len(), 3, "three pinned source files");
    for source in sources {
        assert_eq!(
            source["sha256"].as_str().expect("sha256").len(),
            64,
            "each pinned source carries its sha256"
        );
        assert!(
            source["path"]
                .as_str()
                .expect("path")
                .starts_with("packages/core/system-prompt/src/"),
            "pinned sources live under packages/core/system-prompt/src/"
        );
    }

    let samples = manifest["samples"].as_array().expect("manifest.samples");
    assert!(!samples.is_empty(), "the manifest lists samples");
    // 样本缺失 / 多出：清单的文件集合 == 盘上的样本文件集合。
    let mut listed: Vec<String> = samples
        .iter()
        .map(|sample| sample["path"].as_str().expect("path").to_string())
        .collect();
    listed.sort();
    assert_eq!(
        listed,
        sample_files(),
        "manifest.json and the fixture tree must list the same files (missing or extra sample)"
    );

    let verdict = read_json(&fixtures_dir().join("ts-verdict.json"));
    assert_eq!(verdict["schema"], VERDICT_SCHEMA);
    assert_eq!(verdict["upstream"]["baseline"], PIN);
    assert_eq!(
        verdict["result"], "pass",
        "ts-verdict.json must be a real TS run that passed (never hand-written)"
    );
    let results = verdict["samples"].as_object().expect("verdict.samples");

    let mut names: Vec<String> = Vec::new();
    for sample in samples {
        let name = sample["name"].as_str().expect("name");
        names.push(name.to_string());
        let rel = sample["path"].as_str().expect("path");
        let bytes = fs::read(fixtures_dir().join(rel))
            .unwrap_or_else(|err| panic!("fixture {rel} must exist: {err}"));
        assert_eq!(
            sha256_hex(&bytes),
            sample["sha256"].as_str().expect("sha256"),
            "{name}: sha256 must match the committed bytes"
        );
        assert_eq!(
            bytes.len() as u64,
            sample["bytes"].as_u64().expect("bytes"),
            "{name}: byte count must match"
        );
        // 后缀 ↔ encoding（.json ↔ utf8）。
        let encoding = sample["encoding"].as_str().expect("encoding");
        assert_eq!(
            rel.ends_with(".json"),
            encoding == "utf8",
            "{name}: suffix and encoding must agree"
        );
        assert!(
            matches!(
                sample["function"].as_str(),
                Some(
                    "renderPrompt"
                        | "renderContextSections"
                        | "joinContextSections"
                        | "assembleSystemAdmission"
                        | "assertDistinctSections"
                        | "orderTools"
                        | "validateToolOrder"
                )
            ),
            "{name}: function must be one of the golden set"
        );
        let entry = results
            .get(name)
            .unwrap_or_else(|| panic!("ts-verdict.json carries no entry for {name}"));
        assert_eq!(
            entry["sha256"], sample["sha256"],
            "{name}: verdict sha256 must equal the manifest sha256"
        );
        assert_eq!(
            entry["bytes"], sample["bytes"],
            "{name}: verdict bytes must equal the manifest bytes"
        );
        assert_eq!(
            entry["result"], "pass",
            "{name}: the TS judge must have passed this sample"
        );
    }
    assert_eq!(
        names.iter().collect::<BTreeSet<_>>().len(),
        names.len(),
        "sample names must be unique"
    );
    let mut wanted: Vec<&String> = names.iter().collect();
    wanted.sort();
    let mut got: Vec<&String> = results.keys().collect();
    got.sort();
    assert_eq!(
        wanted, got,
        "ts-verdict.json must cover exactly the manifest samples (missing or extra verdict)"
    );
}

// ── 输入映射（夹具的中性 JSON → Rust 值） ──────────────────────────────────

fn error_json(fault: &PromptFault) -> Value {
    json!({ "error": { "message": fault.to_string() } })
}

/// 消息的 JSON 形态**去掉 `id`**（对拍口径 1：TS 是 randomUUID、Rust 是派生，不参与比对）。
fn message_json(message: &dsh_core::values::Message) -> Value {
    let mut value = serde_json::to_value(message).expect("Message serializes");
    value
        .as_object_mut()
        .expect("a serialized message is an object")
        .remove("id");
    value
}

fn assembly_of(input: &Value) -> PromptAssembly {
    let sections = input["sections"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| AssembledSection {
                    name: item["name"].as_str().expect("section name").to_string(),
                    order: item["order"].as_f64().expect("section order"),
                    text: item["text"].as_str().expect("section text").to_string(),
                    interpolate: item["interpolate"].as_bool().unwrap_or(true),
                    complete: item["complete"].as_bool().unwrap_or(false),
                    replacement: item["replacement"].as_str().map(str::to_string),
                    retire: item["retire"].as_bool().unwrap_or(false),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let contexts = input["contexts"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| AssembledContext {
                    name: item["name"].as_str().expect("context name").to_string(),
                    text: item["text"].as_str().expect("context text").to_string(),
                    interpolate: item["interpolate"].as_bool().unwrap_or(true),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut variables = PromptVariables::new();
    for entry in input["variables"].as_array().into_iter().flatten() {
        variables.insert(
            entry["name"].as_str().expect("variable name"),
            entry["value"].as_str().map(str::to_string),
        );
    }
    PromptAssembly {
        sections,
        contexts,
        variables,
        tools: Vec::new(),
        session: None,
        rendered: std::rc::Rc::from(Vec::new()),
    }
}

fn context_sections_of(input: &Value) -> Vec<ContextSnapshotSection> {
    input["sections"]
        .as_array()
        .expect("joinContextSections input.sections")
        .iter()
        .map(|item| ContextSnapshotSection {
            name: item["name"].as_str().expect("section name").to_string(),
            text: item["text"].as_str().expect("section text").to_string(),
        })
        .collect()
}

fn state_of(value: &Value) -> SectionAdmissions {
    let sections = value["sections"]
        .as_array()
        .expect("state.sections")
        .iter()
        .map(|item| CommittedSection {
            name: item["name"].as_str().expect("committed name").to_string(),
            order: item["order"].as_f64().expect("committed order"),
            text: item["text"].as_str().expect("committed text").to_string(),
        })
        .collect();
    SectionAdmissions {
        sections,
        complete: value["complete"].as_bool().expect("state.complete"),
        needs_rebuild: value["needsRebuild"].as_bool().expect("state.needsRebuild"),
    }
}

fn rendered_sections_of(value: &Value) -> Vec<RenderedSection> {
    value
        .as_array()
        .expect("rendered sections array")
        .iter()
        .map(|item| {
            let name = item["name"].as_str().expect("rendered name").to_string();
            let order = item["order"].as_f64().expect("rendered order");
            let complete = item["complete"].as_bool().expect("rendered complete");
            match item["kind"].as_str().expect("rendered kind") {
                "active" => RenderedSection::Active {
                    name,
                    order,
                    text: item["text"].as_str().expect("active text").to_string(),
                    replacement: item["replacement"].as_str().map(str::to_string),
                    complete,
                },
                "retired" => RenderedSection::Retired {
                    name,
                    order,
                    notice: item["notice"].as_str().expect("retired notice").to_string(),
                    complete,
                },
                other => panic!("unknown rendered section kind {other}"),
            }
        })
        .collect()
}

/// `toolOrder` / `knownNames`：JSON `null` ⇒ 未配置（`None`），数组 ⇒ 列名。
fn string_list(value: &Value) -> Option<Vec<String>> {
    value.as_array().map(|items| {
        items
            .iter()
            .map(|item| item.as_str().expect("a string entry").to_string())
            .collect()
    })
}

// ── 比较 ──────────────────────────────────────────────────────────────────

/// 递归剥掉消息对象（有 `role` 与 `content` 的对象）的 `id`（对拍口径 1）。
fn strip_message_ids(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let is_message = object.contains_key("role") && object.contains_key("content");
            let mut out = serde_json::Map::new();
            for (key, item) in object {
                if is_message && key == "id" {
                    continue;
                }
                out.insert(key.clone(), strip_message_ids(item));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(strip_message_ids).collect()),
        other => other.clone(),
    }
}

/// JSON 语义相等：对象不看键序、数组有序、**number 按数值比**（TS 的 JSON 不分整数 / 浮点：
/// 样本里的 `order: 100` 与 Rust `SectionState::to_json` 写出的 `100.0` 是同一个数）。
fn json_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => match (a.as_f64(), b.as_f64()) {
            (Some(x), Some(y)) => x == y,
            _ => a == b,
        },
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| json_equal(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            if a.keys().collect::<BTreeSet<_>>() != b.keys().collect::<BTreeSet<_>>() {
                return false;
            }
            a.keys().all(|key| json_equal(&a[key], &b[key]))
        }
        _ => left == right,
    }
}

// ── 只给本用例用的 sha256（不引依赖：dsh-core 的依赖面被依赖门钉死） ───────

fn sha256_hex(bytes: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    let mut message = bytes.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (index, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[index] = u32::from_be_bytes(*word);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let mut v = state;
        for index in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let temp1 = v[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let temp2 = s0.wrapping_add(maj);
            v[7] = v[6];
            v[6] = v[5];
            v[5] = v[4];
            v[4] = v[3].wrapping_add(temp1);
            v[3] = v[2];
            v[2] = v[1];
            v[1] = v[0];
            v[0] = temp1.wrapping_add(temp2);
        }
        for (slot, add) in state.iter_mut().zip(v) {
            *slot = slot.wrapping_add(add);
        }
    }
    state
        .iter()
        .map(|word| format!("{word:08x}"))
        .collect::<Vec<String>>()
        .join("")
}
