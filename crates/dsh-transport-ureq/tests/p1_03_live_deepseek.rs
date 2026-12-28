//! P1-03 / AC5 联网用例：`DEEPSEEK_API_KEY` 开关 + 真请求 → 真 SSE → 装配出消息（方案 §9.3 / §7.7）。
//!
//! 两条判据都在本目标里：
//!
//! - `p1_03_ac5_live_deepseek_requires_key`：**离线**用例（CI 会跑）—— 直接调 `require_key()` 辅助函数，
//!   断言缺 key 时 panic 且消息里含那条完整命令（不起进程、不碰网络）；
//! - `p1_03_ac5_live_deepseek_stream`：**真联网**用例，标 `#[ignore]` —— 一次请求（`stream: true`、短 prompt、
//!   `max_tokens` ≤ 64、缺省模型）→ 真 SSE → `BlockAssembler` 装配出消息，打印 `requestId` 与 `usage`。
//!   **不断言文本内容**（真实模型输出会变）。CI 的 `test` 矩阵不传 `--ignored`，所以它只在人手上跑：
//!
//!   ```bash
//!   DEEPSEEK_API_KEY=sk-… cargo test -p dsh-transport-ureq --test p1_03_live_deepseek -- --ignored --nocapture
//!   ```
//!
//! key **只来自环境变量**（`DEEPSEEK_API_KEY`）：不写进仓库 / 日志 / 错误消息；任何失败输出都断言不含 key 的值。
//! 401 / 403 ⇒ key 无效，直接失败不重试；429 / 额度 ⇒ 失败写清服务端原话。

// `LlmError` 的形状由方案 §5.3 钉死（不包 `Box` 改形）；例外就近关在本测试 crate（与 `loopback.rs` 同一口径）。
#![allow(clippy::result_large_err)]

use std::env;
use std::rc::Rc;

use dsh_core::llm::assembler::{BlockAssembler, ModelSource};
use dsh_core::llm::transport::Transport;
use dsh_core::llm::{
    ChunkSink, GenerateRequest, LlmAdapter, LlmError, LlmFailureCode, RequestMessage, StreamChunk,
};
use dsh_core::llm_deepseek::{DeepSeekAdapter, FLASH_MODEL_ID};
use dsh_core::llm_deepseek_api_key::{
    ApiKeyOptions, DeepSeekApiKeyProvider, DEFAULT_API_KEY_ENV, PROVIDER_ROUTE,
};
use dsh_core::values::{ContentBlock, TextBlock};
use dsh_transport_ureq::UreqTransport;

/// 手动跑联网用例的命令（缺 key 的 panic 消息里原样打印）。
const RUN_COMMAND: &str = "DEEPSEEK_API_KEY=… cargo test -p dsh-transport-ureq --test p1_03_live_deepseek -- --ignored --nocapture";

/// 取 key：给了非空值才放行，否则 **panic**（不静默跳过）并打印那条完整命令。
///
/// 参数是「读到的值」而不是直接读进程环境：联网用例传 `env::var(DEFAULT_API_KEY_ENV).ok()`，
/// 离线用例传 `None` 来断言 panic 文案（`p1_03_ac5_live_deepseek_requires_key`，不起进程）。
fn require_key(value: Option<String>) -> String {
    match value {
        Some(key) if !key.trim().is_empty() => key,
        _ => panic!(
            "p1_03_live_deepseek 会真的向 DeepSeek 发一次请求；当前环境没有可用的 DEEPSEEK_API_KEY（未设置或为空）。要跑请设 key 后执行：{RUN_COMMAND}"
        ),
    }
}

/// 联网流的 chunk 收集器（装配与打印用）。
#[derive(Debug, Default)]
struct LiveSink {
    chunks: Vec<StreamChunk>,
}

impl ChunkSink for LiveSink {
    fn chunk(&mut self, chunk: StreamChunk) -> Result<(), LlmError> {
        self.chunks.push(chunk);
        Ok(())
    }
}

/// 离线判据（AC5）：`require_key()` 缺 key 时 panic，且消息里含那条完整命令（用户例断言，不起进程）。
#[test]
fn p1_03_ac5_live_deepseek_requires_key() {
    let panic = std::panic::catch_unwind(|| require_key(None))
        .expect_err("require_key(None) must panic instead of skipping silently");
    let message = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("<non-string panic payload>");
    assert!(
        message.contains(RUN_COMMAND),
        "缺 key 的 panic 消息必须含那条完整命令：{message}"
    );
    // 空 / 只有空白的 key 与「没设」同一口径（也 panic，不发请求）。
    assert!(std::panic::catch_unwind(|| require_key(Some(String::new()))).is_err());
    assert!(std::panic::catch_unwind(|| require_key(Some("   ".to_string()))).is_err());
    // 有非空值才放行。
    assert_eq!(require_key(Some("test-key".to_string())), "test-key");
}

/// 联网端到端（`#[ignore]`）：一次请求 → 真 SSE → `BlockAssembler` 装配出消息；打印 `requestId` 与 `usage`。
///
/// 只断言结构（消息装配得出来、finish 恰好一次、usage 可达、块非空），**不断言文本内容**。
#[test]
#[ignore = "真联网：需 DEEPSEEK_API_KEY（DEEPSEEK_API_KEY=… cargo test -p dsh-transport-ureq --test p1_03_live_deepseek -- --ignored --nocapture）"]
fn p1_03_ac5_live_deepseek_stream() {
    let key = require_key(env::var(DEFAULT_API_KEY_ENV).ok());

    // 三件同时在场：传输实现（ureq）+ 适配器 + 凭据（环境变量 `DEEPSEEK_API_KEY`）。
    let transport: Rc<dyn Transport> = Rc::new(UreqTransport::new());
    let provider = DeepSeekApiKeyProvider::new(ApiKeyOptions::new(Rc::clone(&transport)))
        .expect("the default DeepSeek connection resolves");
    let adapter = DeepSeekAdapter::new(transport, Rc::new(provider));

    // 最小请求：短 prompt、max_tokens ≤ 64、缺省模型；一次、不循环不批量。
    let model = FLASH_MODEL_ID;
    let mut request = GenerateRequest::new(PROVIDER_ROUTE, model);
    request.messages = vec![RequestMessage::UserInput {
        content: vec![ContentBlock::Text(TextBlock {
            text: "Reply with one short word: ok".to_string(),
            extra: Default::default(),
        })],
    }];
    request.max_tokens = Some(32);

    let mut sink = LiveSink::default();
    let result = adapter.stream(&request, &mut sink);

    if let Err(err) = result {
        // 任何失败输出都不许带出 key 的值（key 只进 `x-api-key` 头，绝不进消息 / Debug）。
        // 断言消息本身也要先脱敏：万一这条断言真的挂了，panic 也不能把 key 原样打到终端 / 日志。
        let rendered = format!("{err} {err:?}");
        let leaked = rendered.contains(&key);
        let redacted = rendered.replace(&key, "<redacted>");
        assert!(
            !leaked,
            "failure output must never contain the key value: {redacted}"
        );
        let status = err.failure().status;
        match err.code() {
            // 401 / 403 ⇒ key 无效：直接失败，不重试（适配器本来就只发一次请求）。
            LlmFailureCode::Auth => panic!(
                "DEEPSEEK_API_KEY 被判无效（HTTP {:?} ⇒ AUTH）：{}",
                status,
                err.message()
            ),
            // 429 / 额度 ⇒ 失败写清服务端原话（不重试）。
            LlmFailureCode::RateLimit | LlmFailureCode::Quota => panic!(
                "DeepSeek 拒绝（HTTP {:?} ⇒ {}，不重试）：{}",
                status,
                err.code().as_str(),
                err.message()
            ),
            _ => panic!(
                "live deepseek request failed: HTTP {:?} code={} message={}",
                status,
                err.code().as_str(),
                err.message()
            ),
        }
    }

    // 真 SSE → 翻译出 chunk → 装配。
    assert!(
        sink.chunks.iter().filter(|chunk| chunk.is_finish()).count() == 1,
        "a successful live stream finishes exactly once"
    );
    let (reason, request_id, trace_id) = match sink.chunks.last().expect("terminal finish chunk") {
        StreamChunk::Finish {
            reason,
            request_id,
            trace_id,
            ..
        } => (reason, request_id.clone(), trace_id.clone()),
        other => panic!("expected the terminal finish, got {other:?}"),
    };
    let mut assembler = BlockAssembler::new();
    for chunk in &sink.chunks {
        assembler.push(chunk.clone());
    }
    let blocks = assembler.blocks().expect("the live stream assembles");
    let usage = assembler.usage().expect("the live stream reports usage");
    let message = assembler
        .message(ModelSource::new(PROVIDER_ROUTE, model))
        .expect("the assembler builds the assistant message");

    println!("[p1_03_live] requestId={request_id:?} traceId={trace_id:?}");
    println!(
        "[p1_03_live] usage=input_tokens={} output_tokens={} total_tokens={:?} cache_read={:?} cache_write={:?}",
        usage.input_tokens,
        usage.output_tokens,
        usage.total_tokens,
        usage.cache_read_tokens,
        usage.cache_write_tokens
    );
    println!(
        "[p1_03_live] finish={} blocks={} message_content_blocks={}",
        reason.kind_str(),
        blocks.len(),
        message.content.len()
    );

    // 只断言结构，不断言文本内容（真实模型输出会变）。
    assert_eq!(message.content, blocks);
    assert!(
        !blocks.is_empty(),
        "a successful live response has at least one content block"
    );
}
