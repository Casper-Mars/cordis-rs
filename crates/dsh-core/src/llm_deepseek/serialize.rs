//! 请求序列化（P1-03 方案 §6.3 的请求体表；上游 `serialize.ts`，去掉了图片分支）。
//!
//! 一条规则一句话：
//!
//! - **相邻同 role 合并**；`tool` role 落成 user 的 `tool_result` 块；空的 user / assistant 消息丢弃；
//!   空的 assistant 文本块丢弃；空 tool_result 保留 call id；
//! - **developer 消息**先进一个待刷的 `system` 更新队列，在**遇到 assistant 或历史结束**时刷新——
//!   刷新时最后一条必须是 user（含 `tool_result`）轮，否则 `UNSUPPORTED_CONTENT`；因此
//!   `[developer, user]` → `['user', 'system']`、`[user, developer, user]` → 两个 user 轮先合并再跟
//!   `system`、单独 `[developer]` → 拒（与上游 `serialize.ts` 的延迟刷新同语义）；
//! - **历史里的 tool 配对**四条拒绝（重复调用 id / 结果找不到调用 / 调用没结果 / 历史以未完成调用结尾）
//!   都是 `INVALID_REQUEST`；
//! - **推理档位**四值之一，且 `thinking = disabled` 时只能是 `off`（否则
//!   `UNSUPPORTED_REASONING_EFFORT`）；`off` 不带 `output_config`；
//! - **图片 / file / 未知块**一律 `UNSUPPORTED_CONTENT`（本期不做，D-P1-03-12）；
//! - 历史里的 `tool-call` 参数解析不了或不是对象 ⇒ 空对象（**历史不改**，模型输出也不修）。

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::llm::{GenerateRequest, LlmError, LlmFailure, LlmFailureCode, RequestMessage};
use crate::values::{ContentBlock, Message, MessageRole, ToolCallId};

use super::config::{DeepSeekConnection, ReasoningEffort, ThinkingMode};
use super::messages_api::MESSAGES_TOOL_CHANGES_BETA;
use super::replay::read_replay;
use super::wire::{
    WireBlock, WireMessage, WireOutputConfig, WireRequest, WireRole, WireThinking, WireTool,
};

fn unsupported(kind: impl AsRef<str>) -> LlmError {
    LlmError::new(LlmFailure::new(
        format!("DeepSeek Messages cannot represent {}", kind.as_ref()),
        LlmFailureCode::UnsupportedContent,
    ))
}

fn invalid(message: impl Into<String>) -> LlmError {
    LlmError::new(LlmFailure::new(message, LlmFailureCode::InvalidRequest))
}

/// 历史里的 tool 参数：解析不了、或不是对象 ⇒ 空对象（持久内容不改）。
fn tool_input(raw: &str) -> JsonValue {
    match serde_json::from_str::<JsonValue>(raw) {
        Ok(value) if value.is_object() => value,
        _ => JsonValue::Object(JsonMap::new()),
    }
}

/// user / tool-result 的内容：text 块保留（空的丢）、reasoning 与 tool-call 块省略，
/// **其它任何块**（image / file / 未知块）⇒ `UNSUPPORTED_CONTENT`。
fn wire_input(blocks: &[ContentBlock]) -> Result<Vec<WireBlock>, LlmError> {
    let mut output = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text(text) => {
                if !text.text.is_empty() {
                    output.push(WireBlock::Text {
                        text: text.text.clone(),
                    });
                }
            }
            ContentBlock::Reasoning(_) | ContentBlock::ToolCall(_) => {}
            other => {
                return Err(unsupported(format!(
                    "user/tool-result content {}",
                    other.block_type()
                )))
            }
        }
    }
    Ok(output)
}

/// assistant 内容：text（空的丢）→ text 块；reasoning → `thinking` 块（有 replay 的 signature 就带上）；
/// tool-call → `tool_use` 块（参数退成空对象）；其它块 ⇒ `UNSUPPORTED_CONTENT`。
fn assistant_blocks(
    message: &Message,
    model: &str,
    on_replay_degrade: &mut dyn FnMut(&str),
) -> Result<Vec<WireBlock>, LlmError> {
    let replay = read_replay(message, model, on_replay_degrade);
    let mut output = Vec::new();
    for (index, block) in message.content.iter().enumerate() {
        match block {
            ContentBlock::Text(text) => {
                if !text.text.is_empty() {
                    output.push(WireBlock::Text {
                        text: text.text.clone(),
                    });
                }
            }
            ContentBlock::Reasoning(reasoning) => {
                let signature = replay
                    .as_ref()
                    .and_then(|blocks| blocks.get(index))
                    .and_then(|block| block.signature.clone());
                output.push(WireBlock::Thinking {
                    thinking: reasoning.text.clone(),
                    signature,
                });
            }
            ContentBlock::ToolCall(call) => output.push(WireBlock::ToolUse {
                id: call.id.as_str().to_string(),
                name: call.name.clone(),
                input: tool_input(&call.arguments),
            }),
            other => {
                return Err(unsupported(format!(
                    "assistant content {}",
                    other.block_type()
                )))
            }
        }
    }
    Ok(output)
}

/// 历史里的 tool 变更块（只许出现在 developer 消息里）。
fn is_tool_change(block: &ContentBlock) -> bool {
    matches!(
        block,
        ContentBlock::ToolAddition(_) | ContentBlock::ToolRemoval(_)
    )
}

/// 系统更新要贴在**前一个 user / tool-result 轮之后**：没有前一个 user 轮就带 ⇒ `UNSUPPORTED_CONTENT`。
fn flush_system_updates(
    messages: &mut Vec<WireMessage>,
    pending: &mut Vec<WireMessage>,
) -> Result<(), LlmError> {
    if pending.is_empty() {
        return Ok(());
    }
    if messages.last().map(|message| message.role) != Some(WireRole::User) {
        return Err(unsupported(
            "system update without a preceding user or tool-result turn",
        ));
    }
    messages.append(pending);
    Ok(())
}

/// 本次请求要带的 beta 名（现在只有 tool 变更那一个；Files 的 beta 本期不出现）。
pub fn request_betas(request: &WireRequest) -> Vec<&'static str> {
    let mut betas = Vec::new();
    if request.has_tool_changes() {
        betas.push(MESSAGES_TOOL_CHANGES_BETA);
    }
    betas
}
/// 把一条 provider 中立的请求序列化成 Messages 请求体（上游 `serialize`，去掉图片参数）。
///
/// `on_replay_degrade` 收「历史上的 replay 信封不可用」的原因（不带消息内容与签名 —— 历史照发）。
///
/// # Errors
///
/// - `UNSUPPORTED_CONTENT`：不支持的块（image / file / 未知块）、位置不对（system 更新没有前一个
///   user 轮、tool 变更块出现在 developer 之外、非文本 system 消息）、不认识的 assistant / developer 块；
/// - `INVALID_REQUEST`：工具配对不符（重复调用 id / 结果找不到调用 / 调用没结果 / 历史以未完成调用结尾）；
/// - `UNSUPPORTED_REASONING_EFFORT`：档位不在四值里，或 `thinking = disabled` 而档位不是 `off`。
pub fn serialize(
    request: &GenerateRequest,
    connection: &DeepSeekConnection,
    on_replay_degrade: &mut dyn FnMut(&str),
) -> Result<WireRequest, LlmError> {
    let entry = connection.model_entry(&request.model);
    let in_history = entry.and_then(|entry| entry.system_prompt_update.as_deref())
        == Some(crate::llm_deepseek::config::SYSTEM_PROMPT_UPDATE_IN_HISTORY);

    let mut messages: Vec<WireMessage> = Vec::new();
    let mut history_system: Option<String> = None;
    let mut system_updates: Vec<WireMessage> = Vec::new();

    for item in &request.messages {
        let (role, content, message, tool_call_id, is_error) = match item {
            RequestMessage::Message(message) => (
                message.role,
                message.content.as_slice(),
                Some(message),
                message.tool_call_id.as_ref(),
                message.is_error,
            ),
            RequestMessage::UserInput { content } => {
                (MessageRole::User, content.as_slice(), None, None, None)
            }
        };
        if role == MessageRole::Developer {
            let mut blocks = Vec::new();
            for block in content {
                match block {
                    ContentBlock::Text(text) => {
                        if !text.text.is_empty() {
                            blocks.push(WireBlock::Text {
                                text: text.text.clone(),
                            });
                        }
                    }
                    ContentBlock::ToolAddition(addition) => {
                        blocks.push(WireBlock::ToolAddition {
                            name: addition.tool_name.clone(),
                        });
                    }
                    ContentBlock::ToolRemoval(removal) => {
                        blocks.push(WireBlock::ToolRemoval {
                            name: removal.tool_name.clone(),
                        });
                    }
                    other => {
                        return Err(unsupported(format!(
                            "developer content {}",
                            other.block_type()
                        )))
                    }
                }
            }
            if !blocks.is_empty() {
                system_updates.push(WireMessage {
                    role: WireRole::System,
                    content: blocks,
                });
            }
            continue;
        }
        if content.iter().any(is_tool_change) {
            return Err(unsupported("tool-change blocks outside developer messages"));
        }
        if role == MessageRole::System {
            if content
                .iter()
                .any(|block| !matches!(block, ContentBlock::Text(_)))
            {
                return Err(unsupported("non-text system message"));
            }
            let text = crate::llm::extract_text_content(content, "\n\n", true);
            if text.is_empty() {
                continue;
            }
            if in_history && !messages.is_empty() {
                system_updates.push(WireMessage {
                    role: WireRole::System,
                    content: vec![WireBlock::Text { text }],
                });
            } else {
                history_system = Some(match history_system.take() {
                    Some(existing) if !existing.is_empty() => format!("{existing}\n\n{text}"),
                    _ => text,
                });
            }
            continue;
        }
        let blocks = if role == MessageRole::Assistant {
            match message {
                Some(message) => assistant_blocks(message, &request.model, on_replay_degrade)?,
                None => Vec::new(),
            }
        } else if role == MessageRole::Tool {
            vec![WireBlock::ToolResult {
                tool_use_id: tool_call_id
                    .map(ToolCallId::as_str)
                    .unwrap_or_default()
                    .to_string(),
                content: wire_input(content)?,
                is_error,
            }]
        } else {
            let mut blocks = Vec::new();
            for block in content {
                blocks.extend(wire_input(std::slice::from_ref(block))?);
            }
            blocks
        };
        if (role == MessageRole::User || role == MessageRole::Assistant) && blocks.is_empty() {
            continue;
        }
        if role == MessageRole::Assistant {
            flush_system_updates(&mut messages, &mut system_updates)?;
        }
        let wire_role = if role == MessageRole::Assistant {
            WireRole::Assistant
        } else {
            WireRole::User
        };
        match messages.last_mut() {
            Some(previous) if previous.role == wire_role => previous.content.extend(blocks),
            _ => messages.push(WireMessage {
                role: wire_role,
                content: blocks,
            }),
        }
    }
    flush_system_updates(&mut messages, &mut system_updates)?;

    check_tool_pairing(&mut messages)?;

    let requested_effort = match &request.reasoning_effort {
        Some(raw) => raw.clone(),
        None => match connection.defaults.reasoning_effort {
            Some(effort) => effort.as_str().to_string(),
            None if connection.defaults.thinking == ThinkingMode::Disabled => "off".to_string(),
            None => "high".to_string(),
        },
    };
    let effort = match ReasoningEffort::parse(&requested_effort) {
        Some(effort) => effort,
        None => {
            return Err(LlmError::new(LlmFailure::new(
                format!("DeepSeek Messages does not support reasoning effort {requested_effort}"),
                LlmFailureCode::UnsupportedReasoningEffort,
            )))
        }
    };
    if connection.defaults.thinking == ThinkingMode::Disabled && effort != ReasoningEffort::Off {
        return Err(LlmError::new(LlmFailure::new(
            format!(
                "DeepSeek Messages does not support reasoning effort {}",
                effort.as_str()
            ),
            LlmFailureCode::UnsupportedReasoningEffort,
        )));
    }

    let system = [request.system.clone(), history_system]
        .into_iter()
        .flatten()
        .filter(|section| !section.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let max_tokens = request
        .max_tokens
        .or_else(|| entry.and_then(|entry| entry.max_tokens))
        .unwrap_or(connection.max_tokens);

    Ok(WireRequest {
        model: request.model.clone(),
        messages,
        max_tokens,
        thinking: WireThinking {
            disabled: effort == ReasoningEffort::Off,
        },
        output_config: if effort == ReasoningEffort::Off {
            None
        } else {
            Some(WireOutputConfig {
                effort: effort.as_str().to_string(),
            })
        },
        system: if system.is_empty() {
            None
        } else {
            Some(system)
        },
        temperature: request.temperature,
        stop_sequences: request.stop.clone(),
        tools: request.tools.as_ref().map(|tools| {
            tools
                .iter()
                .map(|tool| WireTool {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    input_schema: tool.parameters.clone(),
                    defer_loading: tool.defer_loading,
                })
                .collect()
        }),
    })
}

/// 历史里的 tool 配对（上游的四条拒绝，逐条对齐）：assistant 的 `tool_use` id 不能重复；每个
/// `tool_result` 必须对应上一条 assistant 的未完成调用；**调用必须立刻有结果**；历史以未完成调用
/// 结尾也拒。通过时把每个 user 消息里的 `tool_result` 挪到普通文本之前（并行结果成组在前）。
fn check_tool_pairing(messages: &mut [WireMessage]) -> Result<(), LlmError> {
    let mut pending: Vec<String> = Vec::new();
    for message in messages.iter_mut() {
        if message.role == WireRole::Assistant {
            let calls: Vec<String> = message
                .content
                .iter()
                .filter_map(|block| match block {
                    WireBlock::ToolUse { id, .. } => Some(id.clone()),
                    _ => None,
                })
                .collect();
            let mut unique: Vec<String> = Vec::with_capacity(calls.len());
            for id in calls.iter() {
                if !unique.contains(id) {
                    unique.push(id.clone());
                }
            }
            if unique.len() != calls.len() {
                return Err(invalid("DeepSeek Messages duplicate tool call id"));
            }
            pending = unique;
        } else if message.role == WireRole::User {
            let mut results = Vec::new();
            let mut others = Vec::new();
            for block in std::mem::take(&mut message.content) {
                match &block {
                    WireBlock::ToolResult { tool_use_id, .. } => {
                        match pending.iter().position(|id| id == tool_use_id) {
                            Some(position) => {
                                pending.remove(position);
                            }
                            None => {
                                return Err(invalid(
                                    "DeepSeek Messages tool result has no matching call",
                                ))
                            }
                        }
                        results.push(block);
                    }
                    _ => others.push(block),
                }
            }
            if !pending.is_empty() {
                return Err(invalid(
                    "DeepSeek Messages tool calls need immediate results",
                ));
            }
            results.extend(others);
            message.content = results;
        }
    }
    if !pending.is_empty() {
        return Err(invalid(
            "DeepSeek Messages history ends with unresolved tools",
        ));
    }
    Ok(())
}
