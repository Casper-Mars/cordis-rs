//! P1-03 / T8 回放资产与离线回放（AC5）：`tests/fixtures/p1-03/` 的 12 份 `.sse` 脚本 + 清单一致性 + 两条离线回放路径。
//!
//! 三条判据（方案 §5.7 / §9.2 / §9.4）：
//!
//! 1. `p1_03_ac5_fixture_manifest_matches_directory`：清单 ↔ 目录**双向**（每个文件都在清单里、反之亦然）、
//!    事件数 = 文件里的 `data:` 行数、每份写上上游来源（`stream.spec.ts` 的用例名）与一句话说明；
//! 2. `p1_03_ac5_replay_fixture_runs_offline`：**落盘脚本**那条路 —— 逐份读 `tests/fixtures/p1-03/*.sse`，
//!    经脚本化传输（[ScriptedTransport]，不碰网络）走完 适配器 → SSE 分帧 → 翻译 → 装配，逐条断言期望
//!    （成功流的块 / usage / finish，失败流的码与文案）；断网也绿；
//! 3. `p1_03_ac5_scripted_transport_replay_in_memory`：**脚本化传输**那条路 —— 不碰文件，把上游事件脚本
//!    在内存里拼成 SSE 文本（再切两片 + 一个时间片到点），同样走完整条链路。
//!
//! 脚本全是上游 `stream.spec.ts` / `helpers.ts` 的内联事件脚本固化（**不录真实模型响应**）。清单一致性由
//! 本文件的用例守，不新增门禁脚本。

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use dsh_core::llm::assembler::{BlockAssembler, ModelSource};
use dsh_core::llm::{
    ContentBlockType, FinishReason, LlmAdapter, LlmError, LlmFailureCode, StreamChunk,
};
use dsh_core::llm_deepseek::DeepSeekAdapter;
use dsh_core::values::MessageRole;
use serde_json::Value;
use support::deepseek as ds;
use support::transport::{ScriptedReply, ScriptedStep, ScriptedTransport};

/// 夹具目录（`crates/dsh-core/tests/fixtures/p1-03`，按 `CARGO_MANIFEST_DIR` 定位，不依赖当前目录）。
fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/p1-03")
}

/// 读 `manifest.json`。
fn manifest() -> Value {
    let path = fixtures_dir().join("manifest.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {path:?}: {err}"));
    serde_json::from_str(&text).unwrap_or_else(|err| panic!("parse {path:?}: {err}"))
}

/// 经脚本化传输回放一条 SSE 正文（**不碰网络**：回复由 [ScriptedTransport] 预置，正文步骤由用例给）。
///
/// 回 `(收到的 chunk, 适配器结果, 传输调用次数)`。
fn replay_with_steps(steps: Vec<ScriptedStep>) -> (Vec<StreamChunk>, Result<(), LlmError>, usize) {
    let transport = Rc::new(ScriptedTransport::new(vec![ScriptedReply::with_steps(
        200, steps,
    )
    .with_header("content-type", "text/event-stream")]));
    let adapter = DeepSeekAdapter::new(
        transport.clone(),
        Rc::new(ds::TestProvider::new(ds::connection())),
    );
    let mut sink = ds::VecSink::default();
    let call = ds::request(ds::durable(vec![ds::user("hello")]));
    let result = adapter.stream(&call, &mut sink);
    (sink.chunks, result, transport.call_count())
}

/// 一整段正文一次交付的脚本化回放。
fn replay_body(body: &[u8]) -> (Vec<StreamChunk>, Result<(), LlmError>, usize) {
    replay_with_steps(vec![ScriptedStep::Bytes(body.to_vec())])
}

/// 把 chunk 推给装配器（成功流断言块 / replay / usage / 消息用）。
fn assemble(chunks: &[StreamChunk]) -> BlockAssembler {
    let mut assembler = BlockAssembler::new();
    for chunk in chunks {
        assembler.push(chunk.clone());
    }
    assembler
}

/// 成功流的共同断言：`finish` 恰好一次且在最后、`usage` 在 `finish` 之前、终态与期望一致。
fn assert_settled(chunks: &[StreamChunk], expected: &str, name: &str) {
    assert!(
        chunks.iter().filter(|chunk| chunk.is_finish()).count() == 1,
        "{name}: finish 恰好一次，got: {chunks:?}"
    );
    let last = chunks.last().expect("a non-empty chunk stream");
    assert!(last.is_finish(), "{name}: finish 是最后一个 chunk");
    let usage_at = chunks
        .iter()
        .position(|chunk| matches!(chunk, StreamChunk::Usage { .. }));
    assert!(usage_at.is_some(), "{name}: usage chunk 在 finish 之前出现");
    match (expected, last) {
        ("stop", StreamChunk::Finish { reason, .. }) => {
            assert_eq!(
                reason,
                &FinishReason::Stop,
                "{name}: stop_reason 归一为 stop"
            );
        }
        ("tool-calls", StreamChunk::Finish { reason, .. }) => {
            assert_eq!(
                reason,
                &FinishReason::ToolCalls,
                "{name}: stop_reason 归一为 tool-calls"
            );
        }
        ("max-tokens", StreamChunk::Finish { reason, .. }) => {
            assert!(
                matches!(reason, FinishReason::MaxTokens { .. }),
                "{name}: stop_reason 归一为 max-tokens"
            );
        }
        other => panic!("{name}: unexpected finish expectation {other:?}, last chunk {last:?}"),
    }
}

/// 落盘脚本的逐份期望（成功流：块 / usage / replay；失败流：码与一条可辨认的文案）。
///
/// 与 `manifest.json` 的 `expect` 一起构成两份判据：这里钉语义，清单钉计数与来源。
///
/// 这些期望与 `crates/dsh-core/tests/p1_03_ac2_sse_events.rs` 的脚本同源（同一组上游事实两处正文）：
/// 改一处要同步另一处。
fn assert_fixture_semantics(name: &str, chunks: &[StreamChunk], result: &Result<(), LlmError>) {
    match name {
        "text-basic" => {
            let assembler = assemble(chunks);
            assert_eq!(
                assembler.blocks().expect("blocks"),
                vec![ds::text("Hello 世界")]
            );
            let usage = assembler.usage().expect("usage");
            assert_eq!(usage.input_tokens, 12);
            assert_eq!(usage.output_tokens, 5);
            assert_eq!(usage.total_tokens, Some(17));
            let message = assembler
                .message(ModelSource::new(ds::PROVIDER, ds::MODEL))
                .expect("assistant message");
            assert_eq!(message.role, MessageRole::Assistant);
            assert_eq!(message.content, vec![ds::text("Hello 世界")]);
        }
        "text-with-initial" => {
            // 起始块自带文本 ⇒ 第一块内容就是 initial（不是空串，也没有多发一条空 delta）。
            let assembler = assemble(chunks);
            assert_eq!(
                assembler.blocks().expect("blocks"),
                vec![ds::text("initial")]
            );
            assert!(matches!(
                &chunks[1],
                StreamChunk::TextDelta { index: 0, text } if text == "initial"
            ));
        }
        "thinking-tool-use" => {
            // 首见块按 0 / 1 编号（线上 index 4 / 9）；reasoning 带签名；tool-call 参数原样拼接；
            // usage 四桶不相交、totalTokens = 12 + 5 + 30 + 7。
            assert!(matches!(
                &chunks[0],
                StreamChunk::BlockStart {
                    index: 0,
                    block_type: ContentBlockType::Reasoning,
                }
            ));
            let assembler = assemble(chunks);
            assert_eq!(
                assembler.blocks().expect("blocks"),
                vec![
                    ds::reasoning("first thought"),
                    ds::call_with("call_1", "{\"path\": \"a\"}"),
                ]
            );
            let usage = assembler.usage().expect("usage");
            assert_eq!(usage.input_tokens, 12);
            assert_eq!(usage.output_tokens, 5);
            assert_eq!(usage.cache_read_tokens, Some(30));
            assert_eq!(usage.cache_write_tokens, Some(7));
            assert_eq!(usage.total_tokens, Some(54));
            let replay = serde_json::to_value(assembler.replay_state().expect("replay"))
                .expect("replay json");
            assert_eq!(
                replay["blocks"],
                serde_json::json!([
                    { "type": "reasoning", "signature": "signature" },
                    { "type": "tool-call" }
                ])
            );
            let message = assembler
                .message(ModelSource::new(ds::PROVIDER, ds::MODEL))
                .expect("assistant message");
            assert_eq!(message.content.len(), 2);
        }
        "max-tokens-truncated" => {
            // 只有签名的 thinking 保留；被 max_tokens 截断的 tool-call 连同 replay 条目一起裁掉。
            let assembler = assemble(chunks);
            assert_eq!(assembler.blocks().expect("blocks"), vec![ds::reasoning("")]);
            let replay = serde_json::to_value(assembler.replay_state().expect("replay"))
                .expect("replay json");
            assert_eq!(
                replay["blocks"],
                serde_json::json!([{ "type": "reasoning", "signature": "opaque" }])
            );
            assert_eq!(assembler.finish().kind_str(), "max-tokens");
        }
        "refusal" => {
            let err = result.as_ref().expect_err("refusal must fail");
            assert_eq!(err.code(), &LlmFailureCode::ContentRefused);
            // 先报 usage 再失败：最后一个 chunk 是 usage，且被拒之前没有 finish。
            match chunks.last() {
                Some(StreamChunk::Usage { usage }) => {
                    assert_eq!(usage.input_tokens, 12);
                    assert_eq!(usage.output_tokens, 5);
                    assert_eq!(usage.total_tokens, Some(17));
                }
                other => panic!("refusal must report billed usage first, got {other:?}"),
            }
            assert!(
                chunks.iter().all(|chunk| !chunk.is_finish()),
                "a refused stream never emits finish"
            );
            assert!(
                err.message().contains("refused to answer"),
                "{}",
                err.message()
            );
        }
        "tool-args-invalid" => {
            let err = result.as_ref().expect_err("non-object tool JSON must fail");
            assert_eq!(err.code(), &LlmFailureCode::InvalidToolArguments);
            assert!(
                err.message()
                    .contains("Tool call \"read\": Tool arguments must be a JSON object"),
                "{}",
                err.message()
            );
            assert!(
                err.message().contains("Received arguments:\n[]"),
                "收到的参数原文进消息（不修）：{}",
                err.message()
            );
        }
        "malformed-order" => {
            let err = result
                .as_ref()
                .expect_err("duplicate message_start must fail");
            assert_eq!(err.code(), &LlmFailureCode::MalformedResponse);
            assert!(
                err.message().contains("duplicate message_start"),
                "{}",
                err.message()
            );
        }
        "malformed-bad-json" => {
            let err = result.as_ref().expect_err("non-JSON data must fail");
            assert_eq!(err.code(), &LlmFailureCode::MalformedResponse);
            assert!(err.message().contains("invalid JSON"), "{}", err.message());
        }
        "malformed-event-mismatch" => {
            let err = result.as_ref().expect_err("event name mismatch must fail");
            assert_eq!(err.code(), &LlmFailureCode::MalformedResponse);
            assert!(
                err.message().contains("event type mismatch"),
                "{}",
                err.message()
            );
        }
        "malformed-unterminated" => {
            let err = result.as_ref().expect_err("unterminated tail must fail");
            assert_eq!(err.code(), &LlmFailureCode::StreamClosed);
            assert!(err.message().contains("message_stop"), "{}", err.message());
        }
        "error-in-band" => {
            let err = result.as_ref().expect_err("in-band error must fail");
            assert_eq!(err.code(), &LlmFailureCode::Server);
            assert!(err.message().contains("busy"), "{}", err.message());
        }
        "empty-response" => {
            let err = result.as_ref().expect_err("empty response must fail");
            assert_eq!(err.code(), &LlmFailureCode::EmptyResponse);
            assert!(err.message().contains("no content"), "{}", err.message());
        }
        other => panic!("no expectations registered for fixture {other:?}"),
    }
}

/// 清单 ↔ 目录一致性（双向）+ 事件数 = `data:` 行数 + 每份写上上游来源与一句话说明。
#[test]
fn p1_03_ac5_fixture_manifest_matches_directory() {
    let dir = fixtures_dir();
    let manifest = manifest();
    assert_eq!(manifest["schema"], "p1-03-fixtures-v1", "清单 schema");
    assert!(
        manifest["upstream"]["baseline"]
            .as_str()
            .is_some_and(|baseline| baseline.starts_with("e018ed8")),
        "上游基线钉在 e018ed8（方案 §1 / 附录）：{:?}",
        manifest["upstream"]
    );
    let entries = manifest["fixtures"]
        .as_array()
        .expect("manifest.fixtures must be an array");
    assert!(
        (8..=12).contains(&entries.len()),
        "8–12 份 .sse 脚本，manifest 里是 {} 份",
        entries.len()
    );

    // 目录里的 .sse 文件（隐藏文件不算；目录只允许 .sse + manifest.json + README.md）。
    let mut on_disk: Vec<String> = Vec::new();
    let mut unexpected: Vec<String> = Vec::new();
    for entry in fs::read_dir(&dir).unwrap_or_else(|err| panic!("read_dir {dir:?}: {err}")) {
        let entry = entry.expect("dir entry");
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if file_name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "sse") {
            on_disk.push(file_name);
        } else if file_name != "manifest.json" && file_name != "README.md" {
            unexpected.push(file_name);
        }
    }
    assert!(
        unexpected.is_empty(),
        "夹具目录只允许 .sse / manifest.json / README.md，多出：{unexpected:?}"
    );
    on_disk.sort();
    assert!(
        (8..=12).contains(&on_disk.len()),
        "目录里应有 8–12 份 .sse 脚本，实际 {} 份：{on_disk:?}",
        on_disk.len()
    );

    // 双向：清单里列的文件都在目录里，目录里的文件都在清单里。
    let mut listed: Vec<String> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        let name = entry["name"]
            .as_str()
            .unwrap_or_else(|| panic!("entry missing name: {entry}"));
        let file = entry["file"]
            .as_str()
            .unwrap_or_else(|| panic!("entry missing file: {entry}"));
        assert!(
            file.ends_with(".sse"),
            "{name}: 清单的 file 必须是 .sse 脚本：{file}"
        );
        assert_eq!(
            file.strip_suffix(".sse"),
            Some(name),
            "{name}: name 与 file 的 stem 必须一致：{file}"
        );
        listed.push(file.to_string());
        names.push(name.to_string());

        let source = entry["source"]
            .as_str()
            .unwrap_or_else(|| panic!("{name}: 每份都要写上上游来源（source）"));
        assert!(
            source.contains("stream.spec.ts"),
            "{name}: 上游来源要指向 stream.spec.ts 的用例名，实际：{source}"
        );
        assert!(
            entry["description"]
                .as_str()
                .is_some_and(|description| !description.trim().is_empty()),
            "{name}: 一句话说明不能为空"
        );
        let expect = entry["expect"]
            .as_str()
            .unwrap_or_else(|| panic!("{name}: 清单要写 expect"));
        assert!(
            expect.starts_with("ok:") || expect.starts_with("error:"),
            "{name}: expect 只能是 ok:<finish> 或 error:<code>，实际：{expect}"
        );

        // 事件数 = 文件里的 data: 行数（本目录的脚本每条事件恰好一行 data:）。
        let body = fs::read_to_string(dir.join(file))
            .unwrap_or_else(|err| panic!("{name}: read {file}: {err}"));
        let data_lines = body
            .lines()
            .filter(|line| line.starts_with("data:"))
            .count();
        assert!(
            data_lines >= 1,
            "{name}: 一份脚本至少有一个事件（data: 行）"
        );
        assert_eq!(
            entry["events"].as_u64(),
            Some(data_lines as u64),
            "{name}: 清单的 events 必须等于文件里的 data: 行数（{file} 实际 {data_lines} 行）"
        );
    }
    listed.sort();
    assert_eq!(
        listed, on_disk,
        "清单 ↔ 目录双向：每个文件都在清单里、反之亦然（清单={listed:?} 目录={on_disk:?}）"
    );
    names.sort();
    names.dedup();
    assert_eq!(
        names.len(),
        entries.len(),
        "清单里的 name 必须唯一（重名会让回放用例的期望撞车）"
    );
}

/// 离线回放（**落盘脚本**那条路）：逐份读 `tests/fixtures/p1-03/*.sse` 经脚本化传输回放，
/// 按清单的 `expect` 与逐份语义断言成功流 / 失败流。全程不碰网络（传输是 [ScriptedTransport]）。
#[test]
fn p1_03_ac5_replay_fixture_runs_offline() {
    let dir = fixtures_dir();
    let manifest = manifest();
    let entries = manifest["fixtures"]
        .as_array()
        .expect("manifest.fixtures must be an array");
    let mut successful = 0usize;
    let mut failed = 0usize;
    for entry in entries {
        let name = entry["name"].as_str().expect("name");
        let file = entry["file"].as_str().expect("file");
        let expect = entry["expect"].as_str().expect("expect");
        let body =
            fs::read(dir.join(file)).unwrap_or_else(|err| panic!("{name}: read {file}: {err}"));

        let (chunks, result, calls) = replay_body(&body);
        assert_eq!(
            calls, 1,
            "{name}: 离线回放恰好一次传输调用（脚本化传输，不碰网络）"
        );

        if let Some(finish) = expect.strip_prefix("ok:") {
            successful += 1;
            match &result {
                Ok(()) => {}
                Err(err) => panic!("{name}: expected {expect}, got {err}"),
            }
            assert_settled(&chunks, finish, name);
        } else if let Some(code) = expect.strip_prefix("error:") {
            failed += 1;
            let err = match &result {
                Ok(()) => panic!("{name}: expected {expect}, but the replay succeeded"),
                Err(err) => err,
            };
            assert_eq!(
                err.code(),
                &LlmFailureCode::parse(code),
                "{name}: expected {expect}, got {}: {err}",
                err.code().as_str()
            );
        } else {
            panic!("{name}: unexpected expect {expect:?}");
        }

        assert_fixture_semantics(name, &chunks, &result);
    }
    assert!(successful >= 4, "成功流样本至少 4 份，实际 {successful}");
    assert!(failed >= 4, "失败流样本至少 4 份，实际 {failed}");
}

/// 离线回放（**脚本化传输**那条路）：不碰文件，把上游事件脚本在内存里拼成 SSE 文本，
/// 再按「半段 + 一个时间片到点（WouldBlock）+ 后半段」交付 —— 读循环在无网络下把同一条流拼完整。
#[test]
fn p1_03_ac5_scripted_transport_replay_in_memory() {
    // —— 成功流：textEvents，正文切两片、中间插一个时间片到点 ——
    let payload = ds::sse_text(&ds::text_events());
    let cut = payload
        .find("event: content_block_stop")
        .expect("the cut point exists");
    let steps = vec![
        ScriptedStep::Bytes(payload.as_bytes()[..cut].to_vec()),
        ScriptedStep::Slice,
        ScriptedStep::Bytes(payload.as_bytes()[cut..].to_vec()),
    ];
    let (chunks, result, calls) = replay_with_steps(steps);
    result.expect("the in-memory replay completes across a read slice");
    assert_eq!(calls, 1, "一条脚本 = 一次传输调用");
    assert_eq!(
        chunks.len(),
        5,
        "block-start / text-delta / block-end / usage / finish，got: {chunks:?}"
    );
    assert!(matches!(
        &chunks[0],
        StreamChunk::BlockStart {
            index: 0,
            block_type: ContentBlockType::Text,
        }
    ));
    assert!(matches!(
        &chunks[1],
        StreamChunk::TextDelta { index: 0, text } if text == "Hello 世界"
    ));
    assert_settled(&chunks, "stop", "in-memory text");
    let assembler = assemble(&chunks);
    assert_eq!(
        assembler.blocks().expect("blocks"),
        vec![ds::text("Hello 世界")]
    );
    assert_eq!(assembler.finish(), FinishReason::Stop);
    assert_eq!(assembler.usage().expect("usage").total_tokens, Some(17));
    let message = assembler
        .message(ModelSource::new(ds::PROVIDER, ds::MODEL))
        .expect("assistant message");
    assert_eq!(message.role, MessageRole::Assistant);
    assert_eq!(message.content, vec![ds::text("Hello 世界")]);

    // —— 失败流（同样不碰文件）：refusal 先报 usage 再抛；in-band overload 归一成 SERVER ——
    let mut refusal_events = ds::text_events()[..4].to_vec();
    refusal_events.extend(ds::end_events("refusal"));
    let (chunks, result, calls) = replay_body(ds::sse_text(&refusal_events).as_bytes());
    assert_eq!(calls, 1);
    let err = result.expect_err("refusal must fail");
    assert_eq!(err.code(), &LlmFailureCode::ContentRefused);
    assert!(matches!(
        chunks.last(),
        Some(StreamChunk::Usage { usage }) if usage.total_tokens == Some(17)
    ));

    let in_band = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"busy\"}}\n\n";
    let (_, result, calls) = replay_body(in_band.as_bytes());
    assert_eq!(calls, 1);
    let err = result.expect_err("in-band overload must fail");
    assert_eq!(err.code(), &LlmFailureCode::Server);
    assert!(err.message().contains("busy"), "{}", err.message());
}
