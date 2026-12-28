//! 固定启发式估算（P1-03 方案 §5.5 / §6.6；账本 P103-B34）：4 字符/token、每块结构开销 4、
//! 每条消息的角色开销 4、工具 schema 的 JSON 密度。
//!
//! 与上游 `@deepseek-ai/dsh-token-meter` 的 `estimate.ts` 逐项同形；两条口径写明：
//!
//! - 字符串长度按 **UTF-16 码元** 计（= JS 的 `String.prototype.length` 与 `JSON.stringify(...).length`），
//!   所以结构价与上游逐码元等长（非 BMP 字符算 2 个码元，其它 Unicode 标量算 1 个）；
//! - JSON 结构价直接用 `serde_json` 的紧凑序列化（与 `JSON.stringify` 同形：无空白、同类转义）。
//!
//! 全是纯函数：不读时钟 / 随机 / 环境，不碰会话或服务。

use serde::Serialize;

use crate::values::{ContentBlock, EpochHeader, Message, MessageRole, ToolSchema};

/// 固定文本密度：多少个字符算 1 个 token（上游 `CHARS_PER_TOKEN`）。
pub const CHARS_PER_TOKEN: u64 = 4;

/// 每个内容块的结构开销（JSON 框架与类型标签；上游 `BLOCK_OVERHEAD`）。
pub const BLOCK_OVERHEAD: u64 = 4;

/// 每条消息的角色框架开销（上游 `ROLE_OVERHEAD`；system 消息的价也含它）。
pub const ROLE_OVERHEAD: u64 = 4;

/// 字符串的 UTF-16 码元数（= JS `String.prototype.length` / `JSON.stringify(...).length` 的口径）。
fn text_units(text: &str) -> u64 {
    text.encode_utf16().count() as u64
}

/// 一个可序列化值的紧凑 JSON 码元数（`JSON.stringify` 口径）。
fn json_units<T: Serialize + ?Sized>(value: &T) -> u64 {
    // 这里的值都是本 crate 的强类型或 JsonValue：序列化不会失败（失败只可能来自非字符串 map 键，
    // 本 crate 不收这种形状）；回 0 只为不 panic（与 values 的 tool_to_json 同口径）。
    serde_json::to_string(value).map_or(0, |text| text_units(&text))
}

/// 向上取整的密度换算：`ceil(characters / CHARS_PER_TOKEN)`。
fn density_tokens(characters: u64) -> u64 {
    characters.div_ceil(CHARS_PER_TOKEN)
}

/// 一个内容块的结构 JSON 价：`BLOCK_OVERHEAD + ceil(JSON 码元数 / CHARS_PER_TOKEN)`。
///
/// 类型化分支之外的每个块（含未知块、image、file、tool-addition、tool-removal）都走这里。
/// `image` 块去掉 `offloaded` 标记再计：那条标记只改路由定价的占位文本、不改参考结构的启发式价
/// （本期不做路由定价，但价的口径照上游）。
pub fn estimate_structural_block(block: &ContentBlock) -> u64 {
    let mut value = block.to_json();
    if matches!(block, ContentBlock::Image(_)) {
        if let Some(object) = value.as_object_mut() {
            object.remove("offloaded");
        }
    }
    BLOCK_OVERHEAD + density_tokens(json_units(&value))
}

/// 内容块序列的启发式价（含每块结构开销）：
///
/// - `text` / `reasoning`：`ceil(text 码元数 / 4) + BLOCK_OVERHEAD`；
/// - `tool-call`：`ceil(name / 4) + ceil(arguments / 4) + BLOCK_OVERHEAD`；
/// - 其余块：[`estimate_structural_block`]（`4 + ceil(JSON / 4)`）。
pub fn estimate_content(blocks: &[ContentBlock]) -> u64 {
    let mut tokens = 0u64;
    for block in blocks {
        let block_tokens = match block {
            ContentBlock::Text(text) => density_tokens(text_units(&text.text)) + BLOCK_OVERHEAD,
            ContentBlock::Reasoning(reasoning) => {
                density_tokens(text_units(&reasoning.text)) + BLOCK_OVERHEAD
            }
            ContentBlock::ToolCall(call) => {
                density_tokens(text_units(&call.name))
                    + density_tokens(text_units(&call.arguments))
                    + BLOCK_OVERHEAD
            }
            _ => estimate_structural_block(block),
        };
        tokens = tokens.saturating_add(block_tokens);
    }
    tokens
}

/// 渲染后的 system prompt 的价：`system/message` 表面节点的文本。
///
/// 适配器把 system prompt 序列化成纯字符串（一个 system 角色消息或请求的 system 字段），不是类型化内容块，
/// 所以价是「文本密度 + 空行分隔（两个换行算 2 字符）+ 角色开销」，**没有**每块开销；空内容（空数组 /
/// 全是空白文本块）为 0（= 没有 system prompt）。
pub fn estimate_system_message(message: &Message) -> u64 {
    let mut characters = 0u64;
    for block in &message.content {
        // 文本块按 `trim()` 后的正文计；非文本块按同一条结构价（`json_units`，与 `JSON.stringify` 同口径）。
        let units = match block {
            ContentBlock::Text(text) => text_units(text.text.trim()),
            _ => json_units(block),
        };
        if units == 0 {
            continue;
        }
        if characters > 0 {
            characters += 2;
        }
        characters += units;
    }
    if characters == 0 {
        0
    } else {
        density_tokens(characters) + ROLE_OVERHEAD
    }
}

/// 一条模型可见消息的启发式价：`system` 角色走 [`estimate_system_message`]，其余角色走
/// `estimate_content + ROLE_OVERHEAD`。
pub fn estimate_message(message: &Message) -> u64 {
    if message.role == MessageRole::System {
        return estimate_system_message(message);
    }
    estimate_content(&message.content).saturating_add(ROLE_OVERHEAD)
}

/// 规范请求信封里工具 schema 那部分的价（信封唯一计价的字段；system prompt 是表面节点）。
///
/// 没有 header / 没有 `tools` / `tools` 为空都回 0；否则 `ceil(JSON 码元数 / 4) + BLOCK_OVERHEAD`。
pub fn estimate_tools_tokens(header: Option<&EpochHeader>) -> u64 {
    let Some(tools) = header.and_then(|header| header.tools.as_deref()) else {
        return 0;
    };
    if tools.is_empty() {
        return 0;
    }
    BLOCK_OVERHEAD + density_tokens(json_units::<[ToolSchema]>(tools))
}
