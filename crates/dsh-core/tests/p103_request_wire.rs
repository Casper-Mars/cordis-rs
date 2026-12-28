//! P1-03 / T4 的请求序列化用例（账本 P103-B25 / B26）：Messages 请求体逐例对上游
//! `serialize.spec.ts`（不含图片类）、序列化拒绝面（不支持的块 / 位置不对 / 配对不符 / 推理档位），
//! 外加配置解析的拒绝项（`resolve_options`）。
//!
//! 与上游的差异只在「本轮不做」的那几条：图片 / Files 相关用例整组不在本文件（D-P1-03-12），
//! 序列化遇到 `image` / `file` 块一律 `UNSUPPORTED_CONTENT`。

mod support;

use dsh_core::llm::{LlmError, LlmFailureCode, RequestMessage, ToolSchema};
use dsh_core::llm_deepseek::{
    read_replay, replay_state, resolve_options, DeepSeekCatalogModel, DeepSeekOptions, ReplayBlock,
    ThinkingMode,
};
use dsh_core::values::{ContentBlock, Message, ToolAdditionBlock, ToolRemovalBlock};
use serde_json::{json, Value};
use support::deepseek::*;

/// `helpers.ts` 的 `body`：一条用户输入 + 可选覆盖，用缺省连接序列化。
fn body(messages: Vec<RequestMessage>) -> Value {
    body_of(&request(messages), &connection())
}

/// `helpers.ts` 的 `nativeBody`：durable 消息列表 + `systemPromptUpdate = in-history` 的连接。
fn native_body(messages: Vec<Message>) -> Value {
    body_of(&request(durable(messages)), &capable_connection())
}

/// 一个 tool 变更块（tool-addition）。
fn addition(name: &str) -> ContentBlock {
    ContentBlock::ToolAddition(ToolAdditionBlock {
        tool_name: name.to_string(),
        extra: Default::default(),
    })
}

/// 一个 tool 变更块（tool-removal）。
fn removal(name: &str) -> ContentBlock {
    ContentBlock::ToolRemoval(ToolRemovalBlock {
        tool_name: name.to_string(),
        extra: Default::default(),
    })
}

/// 一条消息列表的 role 序列（断言「顺序」的那些用例用）。
fn roles(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .map(|message| message["role"].as_str().expect("role").to_string())
        .collect()
}

/// 一条 assistant 消息的 `source.replayState`（readReplay 的入参）。
fn replay_of(model: &str, blocks: &[(&str, Option<&str>)]) -> Value {
    replay_json(model, blocks)
}

#[test]
fn p103_b25_serialize_request() {
    let plain = connection();

    // ---- 1 丢掉保存下来的空 assistant 文本块，不改 tool id 与 thinking 签名 ----
    let id = "toolu_example|toolu_example";
    let content = vec![
        text(""),
        reasoning("reason"),
        call_with(id, "{\"path\":\"a\"}"),
        text(""),
    ];
    let message = assistant_with_replay(
        content.clone(),
        Some(replay_of(
            MODEL,
            &[
                ("text", None),
                ("reasoning", Some("signed")),
                ("tool-call", None),
                ("text", None),
            ],
        )),
    );
    let serialized = body(vec![
        RequestMessage::Message(user("hello")),
        RequestMessage::Message(assistant(vec![text("")])),
        RequestMessage::Message(message.clone()),
        RequestMessage::Message(tool_result(id, vec![text("result")], Some(false))),
    ]);
    assert_eq!(
        serialized["messages"],
        json!([
            { "role": "user", "content": [{ "type": "text", "text": "hello" }] },
            { "role": "assistant", "content": [
                { "type": "thinking", "thinking": "reason", "signature": "signed" },
                { "type": "tool_use", "id": id, "name": "read", "input": { "path": "a" } },
            ] },
            { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": id, "content": [{ "type": "text", "text": "result" }], "is_error": false },
            ] },
        ])
    );
    // durable 内容一个字没改（序列化不改历史）。
    assert_eq!(message.content, content);
    // 只有空串被丢：空白文本块照发。
    let blank = body(vec![RequestMessage::Message(assistant(vec![text(" ")]))]);
    assert_eq!(
        blank["messages"][0]["content"],
        json!([{ "type": "text", "text": " " }])
    );

    // ---- 2 空的 assistant 消息被省略时，不在这里 flush 系统更新 ----
    let native = native_body(vec![
        user("hello"),
        system("updated"),
        assistant(vec![text("")]),
        user("hello"),
        assistant(vec![text("answer")]),
    ]);
    assert_eq!(
        native["messages"],
        json!([
            { "role": "user", "content": [
                { "type": "text", "text": "hello" }, { "type": "text", "text": "hello" },
            ] },
            { "role": "system", "content": [{ "type": "text", "text": "updated" }] },
            { "role": "assistant", "content": [{ "type": "text", "text": "answer" }] },
        ])
    );

    // ---- 5 / 6 defer_loading 与全 deferred 列表 ----
    let mut deferred = request(vec![RequestMessage::Message(user("hello"))]);
    deferred.tools = Some(vec![
        ToolSchema {
            defer_loading: Some(true),
            name: "search".to_string(),
            description: Some("Search".to_string()),
            parameters: Some(json!({})),
            extra: Default::default(),
        },
        ToolSchema {
            defer_loading: None,
            name: "fetch".to_string(),
            description: Some("Fetch".to_string()),
            parameters: Some(json!({})),
            extra: Default::default(),
        },
    ]);
    assert_eq!(
        body_of(&deferred, &plain)["tools"],
        json!([
            { "name": "search", "description": "Search", "input_schema": {}, "defer_loading": true },
            { "name": "fetch", "description": "Fetch", "input_schema": {} },
        ])
    );
    let mut all_deferred = request(vec![RequestMessage::Message(user("hello"))]);
    all_deferred.tools = Some(vec![ToolSchema {
        defer_loading: Some(true),
        name: "search".to_string(),
        description: Some("Search".to_string()),
        parameters: Some(json!({})),
        extra: Default::default(),
    }]);
    assert_eq!(
        body_of(&all_deferred, &plain)["tools"],
        json!([{ "name": "search", "description": "Search", "input_schema": {}, "defer_loading": true }])
    );

    // ---- 7 缺省与空工具表 ----
    assert!(body(vec![RequestMessage::Message(user("hello"))])
        .get("tools")
        .is_none());
    let mut empty_tools = request(vec![RequestMessage::Message(user("hello"))]);
    empty_tools.tools = Some(Vec::new());
    assert_eq!(body_of(&empty_tools, &plain)["tools"], json!([]));

    // ---- 8 只用于本次请求的输入与 durable 用户消息序列化出同一个请求 ----
    let prefix = vec![
        RequestMessage::Message(user("hello")),
        RequestMessage::Message(assistant(vec![call("a")])),
        RequestMessage::Message(tool_result("a", vec![text("result")], Some(false))),
    ];
    let mut with_input = request(
        [
            prefix.clone(),
            vec![request_only_user_input(vec![text(
                "review or summarize this input",
            )])],
        ]
        .concat(),
    );
    with_input.system = Some("policy".to_string());
    let mut with_durable = request(
        [
            prefix.clone(),
            vec![RequestMessage::Message(user(
                "review or summarize this input",
            ))],
        ]
        .concat(),
    );
    with_durable.system = Some("policy".to_string());
    assert_eq!(body_of(&with_input, &plain), body_of(&with_durable, &plain));

    // ---- 9 developer 的工具变更落成前一个 user 轮之后的系统更新 ----
    let changes = developer(vec![
        addition("search"),
        removal("fetch"),
        text(""),
        text("search replaces fetch"),
    ]);
    assert_eq!(
        body(vec![
            RequestMessage::Message(user("hello")),
            RequestMessage::Message(changes.clone()),
            RequestMessage::Message(assistant(vec![text("ok")])),
        ])["messages"],
        json!([
            { "role": "user", "content": [{ "type": "text", "text": "hello" }] },
            { "role": "system", "content": [
                { "type": "tool_addition", "tool": { "type": "tool_reference", "name": "search" } },
                { "type": "tool_removal", "tool": { "type": "tool_reference", "name": "fetch" } },
                { "type": "text", "text": "search replaces fetch" },
            ] },
            { "role": "assistant", "content": [{ "type": "text", "text": "ok" }] },
        ])
    );
    // 只有空文本块的 developer 消息不产生系统更新。
    assert_eq!(
        body(vec![
            RequestMessage::Message(user("hello")),
            RequestMessage::Message(developer(vec![text("")])),
        ])["messages"],
        json!([{ "role": "user", "content": [{ "type": "text", "text": "hello" }] }])
    );
    // 更新在 user 之前：等 flush 到末尾，前面是 user 轮 ⇒ ['user', 'system']。
    assert_eq!(
        roles(&body(vec![
            RequestMessage::Message(changes.clone()),
            RequestMessage::Message(user("hello")),
        ])),
        vec!["user", "system"]
    );
    // [user, developer, user]：两个 user 轮先合并，刷新的系统更新落在它之后（与上游 serialize.ts 同语义）。
    let body_between = body(vec![
        RequestMessage::Message(user("first")),
        RequestMessage::Message(changes.clone()),
        RequestMessage::Message(user("second")),
    ]);
    assert_eq!(roles(&body_between), vec!["user", "system"]);
    assert_eq!(
        body_between["messages"][0]["content"],
        json!([
            { "type": "text", "text": "first" },
            { "type": "text", "text": "second" }
        ])
    );
}
#[test]
fn p103_b25_serialize_request_system_updates() {
    // ---- 10 顶层提示词与缓存前缀不动，原生系统更新只往后追加 ----
    let head = system("original");
    let first = vec![
        RequestMessage::Message(system("original")),
        RequestMessage::Message(user("first")),
    ];
    let update = system("updated");
    let second = vec![
        RequestMessage::Message(head),
        RequestMessage::Message(user("first")),
        RequestMessage::Message(assistant(vec![text("one")])),
        RequestMessage::Message(update),
        RequestMessage::Message(user("second")),
    ];
    let before = body_of(&request(first.clone()), &capable_connection());
    let after = body_of(&request(second.clone()), &capable_connection());
    assert_eq!(after["system"], before["system"]);
    let before_messages = before["messages"].as_array().unwrap();
    let after_messages = after["messages"].as_array().unwrap();
    assert_eq!(
        &after_messages[..before_messages.len()],
        &before_messages[..],
        "已发出去的前缀不变"
    );
    assert_eq!(
        &after_messages[after_messages.len() - 2..],
        &[
            json!({ "role": "user", "content": [{ "type": "text", "text": "second" }] }),
            json!({ "role": "system", "content": [{ "type": "text", "text": "updated" }] }),
        ]
    );
    let third = body_of(
        &request(
            [
                second.clone(),
                vec![
                    RequestMessage::Message(assistant(vec![text("two")])),
                    RequestMessage::Message(user("third")),
                ],
            ]
            .concat(),
        ),
        &capable_connection(),
    );
    let third_messages = third["messages"].as_array().unwrap();
    assert_eq!(
        &third_messages[..after_messages.len()],
        &after_messages[..],
        "第二轮之后的前缀同样不变"
    );

    // ---- 11 系统更新落成：并行 tool 结果之后、下一条 assistant 之前 ----
    let history = vec![
        system("original"),
        user("hello"),
        assistant(vec![call("a"), call("b")]),
        system("first update"),
        tool_result("a", vec![text("result")], Some(false)),
        system("second update"),
        tool_result("b", vec![text("result")], Some(false)),
        user("more input"),
        assistant(vec![text("done")]),
    ];
    let request_body = native_body(history);
    assert_eq!(
        roles(&request_body),
        vec!["user", "assistant", "user", "system", "system", "assistant"]
    );
    let block_types: Vec<String> = request_body["messages"][2]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["type"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(block_types, vec!["tool_result", "tool_result", "text"]);
    assert_eq!(
        request_body["messages"][3]["content"],
        json!([{ "type": "text", "text": "first update" }])
    );
    assert_eq!(
        request_body["messages"][4]["content"],
        json!([{ "type": "text", "text": "second update" }])
    );

    // ---- 12 末尾的原生更新（顶层没提示词）能发；空系统快照不影响结果 ----
    let trailing = native_body(vec![user("hello"), system("update")]);
    assert_eq!(
        trailing["messages"],
        json!([
            { "role": "user", "content": [{ "type": "text", "text": "hello" }] },
            { "role": "system", "content": [{ "type": "text", "text": "update" }] },
        ])
    );
    assert!(trailing.get("system").is_none());
    assert_eq!(
        native_body(vec![user("hello"), system_content(vec![])])["messages"],
        native_body(vec![user("hello")])["messages"]
    );

    // ---- 14 被省略的用户输入旁边有可保留的文本 / tool 结果时，系统更新照落 ----
    let empty_with_reasoning = user_content(vec![reasoning("child reasoning")]);
    let update = system("updated");
    for (previous, retained, expected) in [
        (
            assistant(vec![text("answer")]),
            user("continue"),
            json!([{ "type": "text", "text": "continue" }]),
        ),
        (
            assistant(vec![call("a")]),
            tool_result("a", vec![reasoning("child reasoning")], Some(false)),
            json!([{ "type": "tool_result", "tool_use_id": "a", "content": [], "is_error": false }]),
        ),
    ] {
        let history = vec![
            user("hello"),
            previous,
            update.clone(),
            empty_with_reasoning.clone(),
            retained,
            assistant(vec![text("done")]),
        ];
        let request_body = native_body(history);
        assert_eq!(
            roles(&request_body),
            vec!["user", "assistant", "user", "system", "assistant"]
        );
        assert_eq!(request_body["messages"][2]["content"], expected);
        assert_eq!(
            request_body["messages"][3]["content"],
            json!([{ "type": "text", "text": "updated" }])
        );
    }
}
#[test]
fn p103_b25_serialize_request_tool_history() {
    // ---- 15 并行结果成组在前、普通文本在后；tool 失败内容保留 ----
    let messages = vec![
        RequestMessage::Message(user("hello")),
        RequestMessage::Message(assistant(vec![call("a"), call("b")])),
        RequestMessage::Message(user("follow-up")),
        RequestMessage::Message(tool_result("a", vec![text("result")], Some(false))),
        RequestMessage::Message(tool_result(
            "b",
            vec![text("permission denied")],
            Some(true),
        )),
    ];
    assert_eq!(
        body(messages)["messages"],
        json!([
            { "role": "user", "content": [{ "type": "text", "text": "hello" }] },
            { "role": "assistant", "content": [
                { "type": "tool_use", "id": "a", "name": "read", "input": { "path": "a" } },
                { "type": "tool_use", "id": "b", "name": "read", "input": { "path": "a" } },
            ] },
            { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "a", "content": [{ "type": "text", "text": "result" }], "is_error": false },
                { "type": "tool_result", "tool_use_id": "b", "content": [{ "type": "text", "text": "permission denied" }], "is_error": true },
                { "type": "text", "text": "follow-up" },
            ] },
        ])
    );

    // ---- 16 空结果照发，不发明模型可见输出 ----
    let empty = body(vec![
        RequestMessage::Message(user("hello")),
        RequestMessage::Message(assistant(vec![call("a")])),
        RequestMessage::Message(tool_result("a", vec![], Some(false))),
    ]);
    assert_eq!(empty["messages"][2]["content"][0]["content"], json!([]));
    let minimal = body(vec![
        RequestMessage::Message(assistant(vec![call("a")])),
        RequestMessage::Message(tool_result("a", vec![text("")], None)),
    ]);
    assert_eq!(
        minimal["messages"][1]["content"][0],
        json!({ "type": "tool_result", "tool_use_id": "a", "content": [] })
    );

    // ---- 17 user 输入里的 assistant-only 块被省略，文本与 durable 内容保留 ----
    let history = vec![RequestMessage::Message(user_content(vec![
        text("Background subagent finished.\n"),
        reasoning("child reasoning"),
        call("child-call"),
        text("  child answer  "),
    ]))];
    assert_eq!(
        body(history)["messages"],
        json!([{ "role": "user", "content": [
            { "type": "text", "text": "Background subagent finished.\n" },
            { "type": "text", "text": "  child answer  " },
        ] }])
    );

    // ---- 18 tool 结果里的 assistant-only 块同样省略，调用 / 错误 / 空结果都保留 ----
    let history = vec![
        RequestMessage::Message(assistant(vec![
            reasoning("tool reasoning"),
            call("a"),
            call("b"),
        ])),
        RequestMessage::Message(tool_result(
            "a",
            vec![
                reasoning("tool reasoning"),
                call("nested-call"),
                text("  result\n"),
            ],
            Some(true),
        )),
        RequestMessage::Message(tool_result(
            "b",
            vec![reasoning("tool reasoning"), call("another-nested-call")],
            Some(false),
        )),
    ];
    assert_eq!(
        body(history)["messages"],
        json!([
            { "role": "assistant", "content": [
                { "type": "thinking", "thinking": "tool reasoning" },
                { "type": "tool_use", "id": "a", "name": "read", "input": { "path": "a" } },
                { "type": "tool_use", "id": "b", "name": "read", "input": { "path": "a" } },
            ] },
            { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "a", "content": [{ "type": "text", "text": "  result\n" }], "is_error": true },
                { "type": "tool_result", "tool_use_id": "b", "content": [], "is_error": false },
            ] },
        ])
    );

    // ---- 19 转换后为空的 user 输入被省略 ----
    for content in [
        vec![],
        vec![reasoning("child reasoning")],
        vec![call("child-call")],
    ] {
        let empty = RequestMessage::Message(user_content(content));
        assert_eq!(
            body(vec![
                empty.clone(),
                RequestMessage::Message(user("hello")),
                RequestMessage::Message(assistant(vec![text("answer")])),
                empty,
            ])["messages"],
            json!([
                { "role": "user", "content": [{ "type": "text", "text": "hello" }] },
                { "role": "assistant", "content": [{ "type": "text", "text": "answer" }] },
            ])
        );
    }

    // ---- 29 历史里坏掉 / 不是对象的 tool 参数一律退成空对象，durable 内容不改 ----
    for arguments in [
        "{",
        "",
        "[]",
        "null",
        "42",
        "true",
        "\"text\"",
        "{\"description\":\"最快，但\"某个说法\"没有证据。\"}",
    ] {
        let message = assistant(vec![call_with("a", arguments)]);
        let history = vec![
            RequestMessage::Message(user("hello")),
            RequestMessage::Message(message),
            RequestMessage::Message(tool_result(
                "a",
                vec![text("Invalid arguments")],
                Some(true),
            )),
            RequestMessage::Message(user("Continue")),
        ];
        assert_eq!(
            body(history)["messages"],
            json!([
                { "role": "user", "content": [{ "type": "text", "text": "hello" }] },
                { "role": "assistant", "content": [
                    { "type": "tool_use", "id": "a", "name": "read", "input": {} },
                ] },
                { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "a", "content": [{ "type": "text", "text": "Invalid arguments" }], "is_error": true },
                    { "type": "text", "text": "Continue" },
                ] },
            ]),
            "arguments {arguments:?} 应退成空对象"
        );
    }
}
#[test]
fn p103_b25_serialize_request_prompt_and_effort() {
    let plain = connection();

    // ---- 20 收集开头的系统文本，工具 / 停止序列 / 显式输出上限都映射 ----
    let mut explicit = request(vec![
        RequestMessage::Message(system("instructions")),
        RequestMessage::Message(user("hello")),
    ]);
    explicit.system = Some("top".to_string());
    explicit.max_tokens = Some(123);
    explicit.stop = Some(vec!["END".to_string()]);
    explicit.tools = Some(vec![ToolSchema {
        defer_loading: None,
        name: "read".to_string(),
        description: Some("Read a file".to_string()),
        parameters: Some(json!({ "type": "object" })),
        extra: Default::default(),
    }]);
    let serialized = body_of(&explicit, &plain);
    assert_eq!(serialized["system"], "top\n\ninstructions");
    assert_eq!(serialized["max_tokens"], 123);
    assert_eq!(serialized["stop_sequences"], json!(["END"]));
    assert_eq!(
        serialized["tools"],
        json!([{ "name": "read", "description": "Read a file", "input_schema": { "type": "object" } }])
    );
    let trailing_system = body(vec![
        RequestMessage::Message(user("hello")),
        RequestMessage::Message(system("instructions")),
    ]);
    assert_eq!(trailing_system["system"], "instructions");

    // ---- 21 所有系统补充都收进 system，工具历史与 durable 消息不变 ----
    let conversation = vec![
        RequestMessage::Message(user("hello")),
        RequestMessage::Message(assistant(vec![call("a")])),
        RequestMessage::Message(tool_result("a", vec![text("result")], Some(false))),
        RequestMessage::Message(assistant(vec![text("done")])),
        RequestMessage::Message(user("continue")),
    ];
    let history = vec![
        RequestMessage::Message(system("obsolete")),
        conversation[0].clone(),
        conversation[1].clone(),
        RequestMessage::Message(system("intermediate")),
        conversation[2].clone(),
        conversation[3].clone(),
        RequestMessage::Message(system("current")),
        conversation[4].clone(),
    ];
    let with_history = body(history.clone());
    let mut expected = body(conversation.clone());
    expected["system"] = json!("obsolete\n\nintermediate\n\ncurrent");
    assert_eq!(with_history, expected);
    let mut one_shot = request(history);
    one_shot.system = Some("one-shot prefix".to_string());
    assert_eq!(
        body_of(&one_shot, &plain)["system"],
        "one-shot prefix\n\nobsolete\n\nintermediate\n\ncurrent"
    );

    // ---- 22 相邻的系统补充各自成节（块文本按空行拼） ----
    let latest = system_content(vec![text("part one"), text(" and part two")]);
    assert_eq!(
        body(vec![
            RequestMessage::Message(system("old")),
            RequestMessage::Message(latest),
            RequestMessage::Message(user("hello")),
        ])["system"],
        "old\n\npart one\n\nand part two"
    );

    // ---- 23 系统分节的空行由适配器出（两种历史分隔符形态都一样） ----
    for legacy in [false, true] {
        let mut content = vec![text(" First. ")];
        if legacy {
            content.push(text("\n\n"));
        }
        content.push(text("Second."));
        let sections = system_content(content);
        assert_eq!(
            body(vec![
                RequestMessage::Message(sections.clone()),
                RequestMessage::Message(user("hello")),
            ])["system"],
            "First.\n\nSecond.",
            "legacy separators = {legacy}"
        );
        assert_eq!(
            native_body(vec![user("hello"), sections])["messages"],
            json!([
                { "role": "user", "content": [{ "type": "text", "text": "hello" }] },
                { "role": "system", "content": [{ "type": "text", "text": "First.\n\nSecond." }] },
            ]),
            "legacy separators = {legacy}（in-history：分节落成系统更新）"
        );
    }

    // ---- 24 空的消息不清掉之前的系统补充 ----
    for content in [vec![], vec![text("")]] {
        let cleared = system_content(content);
        let history = vec![
            RequestMessage::Message(system("old")),
            RequestMessage::Message(user("hello")),
            RequestMessage::Message(cleared),
        ];
        assert_eq!(body(history.clone())["system"], "old");
        let mut with_prefix = request(history.clone());
        with_prefix.system = Some("one-shot prefix".to_string());
        assert_eq!(
            body_of(&with_prefix, &plain)["system"],
            "one-shot prefix\n\nold"
        );
        let mut with_empty = request(history);
        with_empty.system = Some(String::new());
        assert_eq!(body_of(&with_empty, &plain)["system"], "old");
    }

    // ---- 26 四档推理档位：off 关 thinking 且不带 output_config ----
    for effort in ["off", "low", "high", "max"] {
        let mut request_body = request(vec![RequestMessage::Message(user("hello"))]);
        request_body.reasoning_effort = Some(effort.to_string());
        let serialized = body_of(&request_body, &plain);
        assert_eq!(
            serialized["thinking"]["type"],
            if effort == "off" {
                "disabled"
            } else {
                "enabled"
            },
            "effort {effort}"
        );
        if effort == "off" {
            assert!(
                serialized.get("output_config").is_none(),
                "off 不带 output_config"
            );
        } else {
            assert_eq!(serialized["output_config"], json!({ "effort": effort }));
        }
    }

    // ---- 27 off 关 thinking、temperature 与 thinking 并存、模型目录的输出上限回落 ----
    let mut off_with_temperature = request(vec![RequestMessage::Message(user("hello"))]);
    off_with_temperature.reasoning_effort = Some("off".to_string());
    off_with_temperature.temperature = Some(0.0);
    let serialized = body_of(&off_with_temperature, &plain);
    assert_eq!(serialized["thinking"], json!({ "type": "disabled" }));
    assert_eq!(serialized["temperature"].as_f64(), Some(0.0));
    let mut with_temperature = request(vec![RequestMessage::Message(user("hello"))]);
    with_temperature.temperature = Some(0.0);
    let serialized = body_of(&with_temperature, &plain);
    assert_eq!(serialized["thinking"], json!({ "type": "enabled" }));
    assert_eq!(serialized["temperature"].as_f64(), Some(0.0));
    let disabled = resolve_options(&DeepSeekOptions {
        thinking: Some(ThinkingMode::Disabled),
        ..DeepSeekOptions::default()
    })
    .expect("disabled connection");
    assert_eq!(
        body_of(
            &request(vec![RequestMessage::Message(user("hello"))]),
            &disabled
        )["thinking"],
        json!({ "type": "disabled" })
    );
    let capped = connection_with_model(DeepSeekCatalogModel {
        id: MODEL.to_string(),
        name: None,
        description: None,
        context_window: None,
        max_tokens: Some(321),
        system_prompt_update: None,
        tool_update: None,
    });
    assert_eq!(
        body_of(
            &request(vec![RequestMessage::Message(user("hello"))]),
            &capped
        )["max_tokens"],
        321
    );
}

#[test]
fn p103_b25_serialize_request_replay_metadata() {
    let plain = connection();

    // ---- 30 自己的签名照发、没有签名就不带、跨模型与外来历史静悄悄 ----
    let message = assistant_with_replay(
        vec![reasoning(""), text("answer")],
        Some(replay_of(
            MODEL,
            &[("reasoning", Some("signed")), ("text", None)],
        )),
    );
    assert_eq!(
        body(vec![
            RequestMessage::Message(user("hello")),
            RequestMessage::Message(message.clone()),
            RequestMessage::Message(user("again")),
        ])["messages"][1]["content"],
        json!([
            { "type": "thinking", "thinking": "", "signature": "signed" },
            { "type": "text", "text": "answer" },
        ])
    );
    assert_eq!(
        body(vec![RequestMessage::Message(assistant(vec![reasoning(
            "foreign thought"
        )]))])["messages"][0]["content"],
        json!([{ "type": "thinking", "thinking": "foreign thought" }])
    );
    assert!(read_replay(&message, "different-model", &mut |_| {}).is_none());
    assert!(read_replay(&user("hello"), MODEL, &mut |_| {}).is_none());

    // ---- 32 replay 降级时 durable 内容照发（同模型与跨模型各一次） ----
    for model in [MODEL, "different-model"] {
        let message = assistant_with_replay(
            vec![reasoning("Read the file."), text("Checking a."), call("a")],
            Some(replay_of(
                MODEL,
                &[
                    ("reasoning", Some("do-not-send")),
                    ("text", Some("invalid-for-text")),
                    ("tool-call", None),
                ],
            )),
        );
        let mut request_body = request(durable(vec![
            user("hello"),
            message,
            tool_result("a", vec![text("result")], Some(false)),
        ]));
        request_body.model = model.to_string();
        let (serialized, degrades) = body_with_degrades(&request_body, &plain);
        assert_eq!(
            degrades,
            vec!["DeepSeek Messages replay: invalid signature".to_string()],
            "model = {model}"
        );
        assert_eq!(
            serialized["messages"][1]["content"],
            json!([
                { "type": "thinking", "thinking": "Read the file." },
                { "type": "text", "text": "Checking a." },
                { "type": "tool_use", "id": "a", "name": "read", "input": { "path": "a" } },
            ]),
            "model = {model}"
        );
    }

    // ---- 33 可用的跨模型 / 外来历史不报警，空签名也算可用 ----
    let mut degradations: Vec<String> = Vec::new();
    let message = assistant_with_replay(
        vec![reasoning("think")],
        Some(replay_of(MODEL, &[("reasoning", Some(""))])),
    );
    assert_eq!(
        read_replay(&message, MODEL, &mut |reason| degradations
            .push(reason.to_string())),
        Some(vec![ReplayBlock {
            block_type: "reasoning".to_string(),
            signature: Some(String::new()),
        }])
    );
    assert!(
        read_replay(&message, "different-model", &mut |reason| degradations
            .push(reason.to_string()))
        .is_none()
    );
    assert!(
        read_replay(&assistant(vec![text("foreign")]), MODEL, &mut |reason| {
            degradations.push(reason.to_string())
        })
        .is_none()
    );
    assert!(degradations.is_empty(), "不该有降级诊断: {degradations:?}");

    // ---- 34 历史参数退成空对象时，replay 版本 1 不降级、版本 2 降级 ----
    for (version, expected_degrades) in [(1, 0usize), (2, 1usize)] {
        let message = assistant_with_replay(
            vec![call_with("a", "{")],
            Some(json!({
                "response": { "kind": "deepseek-messages", "version": version, "model": MODEL },
                "blocks": [{ "type": "tool-call" }],
            })),
        );
        let (serialized, degrades) = body_with_degrades(
            &request(durable(vec![
                message,
                tool_result("a", vec![text("result")], Some(false)),
            ])),
            &plain,
        );
        assert_eq!(
            serialized["messages"][0]["content"],
            json!([{ "type": "tool_use", "id": "a", "name": "read", "input": {} }])
        );
        assert_eq!(degrades.len(), expected_degrades, "version = {version}");
    }

    // replay_state 的形状与 ReplayBlock 的 JSON 键集（B24 之外的形状断言）。
    let envelope = replay_state(
        MODEL,
        &[
            ReplayBlock::new("text"),
            ReplayBlock {
                block_type: "reasoning".to_string(),
                signature: Some("sig".to_string()),
            },
        ],
    );
    assert_eq!(
        serde_json::to_value(&envelope).unwrap(),
        json!({
            "response": { "kind": "deepseek-messages", "version": 1, "model": MODEL },
            "blocks": [{ "type": "text" }, { "type": "reasoning", "signature": "sig" }],
        })
    );
}
#[test]
fn p103_b26_serialize_rejects() {
    let plain = connection();

    // ---- 不认识的块（插件内容）不去解释它的载荷 ----
    let error = body_rejects(
        &request(vec![RequestMessage::Message(user_content(vec![
            unknown_block("plugin:text"),
        ]))]),
        &plain,
    );
    assert_eq!(error.code(), &LlmFailureCode::UnsupportedContent);
    assert!(error
        .message()
        .contains("user/tool-result content plugin:text"));

    // ---- tool 变更块只许出现在 developer 消息里（四种 role 各一条） ----
    for change in [addition("search"), removal("search")] {
        for message in [
            user_content(vec![change.clone()]),
            system_content(vec![change.clone()]),
            assistant(vec![change.clone()]),
            tool_result("invalid", vec![change.clone()], None),
        ] {
            let error = body_rejects(&request(vec![RequestMessage::Message(message)]), &plain);
            assert_eq!(
                error.code(),
                &LlmFailureCode::UnsupportedContent,
                "{}",
                error.message()
            );
            assert!(
                error
                    .message()
                    .contains("tool-change blocks outside developer messages"),
                "{}",
                error.message()
            );
        }
    }

    // ---- image / file / 未知块：本期一律 UNSUPPORTED_CONTENT（含位置不对的负例） ----
    for block in [image(), file()] {
        let block_type = block.block_type().to_string();
        for message in [
            tool_result("a", vec![block.clone()], Some(false)),
            user_content(vec![block.clone()]),
            assistant(vec![block.clone()]),
        ] {
            let error = body_rejects(&request(vec![RequestMessage::Message(message)]), &plain);
            assert_eq!(error.code(), &LlmFailureCode::UnsupportedContent);
            assert!(
                error.message().contains(&block_type),
                "消息要点名块类型 {block_type}：{}",
                error.message()
            );
        }
    }
    // developer 里的未知块同样拒。
    let error = body_rejects(
        &request(vec![
            RequestMessage::Message(user("hello")),
            RequestMessage::Message(developer(vec![unknown_block("plugin:note")])),
        ]),
        &plain,
    );
    assert_eq!(error.code(), &LlmFailureCode::UnsupportedContent);
    assert!(error.message().contains("developer content plugin:note"));
    // 嵌套的 tool-result 块（provider 不该给的回形块）也拒。
    let error = body_rejects(
        &request(vec![RequestMessage::Message(tool_result(
            "a",
            vec![unknown_block("tool-result")],
            Some(false),
        ))]),
        &plain,
    );
    assert_eq!(error.code(), &LlmFailureCode::UnsupportedContent);
    assert!(error
        .message()
        .contains("user/tool-result content tool-result"));

    // ---- 位置不对：没有前一个 user 轮就带系统更新 ----
    let changes = developer(vec![addition("search")]);
    let error = body_rejects(
        &request(vec![RequestMessage::Message(changes.clone())]),
        &plain,
    );
    assert_eq!(error.code(), &LlmFailureCode::UnsupportedContent);
    let error = body_rejects(
        &request(durable(vec![
            user("hello"),
            assistant(vec![text("done")]),
            system("update"),
        ])),
        &capable_connection(),
    );
    assert_eq!(error.code(), &LlmFailureCode::UnsupportedContent);
    assert!(
        error.message().contains("preceding user"),
        "{}",
        error.message()
    );

    // ---- 8 原生系统更新旁边没有任何可保留的 user 输入 ----
    for content in [
        vec![],
        vec![reasoning("child reasoning")],
        vec![call("child-call")],
    ] {
        let empty = user_content(content);
        let history = vec![
            user("hello"),
            assistant(vec![text("answer")]),
            system("updated"),
        ];
        for extra in [Vec::new(), vec![assistant(vec![text("next answer")])]] {
            let mut messages = history.clone();
            messages.push(empty.clone());
            messages.extend(extra);
            let error = body_rejects(&request(durable(messages)), &capable_connection());
            assert_eq!(error.code(), &LlmFailureCode::UnsupportedContent);
            assert_eq!(
                error.message(),
                "DeepSeek Messages cannot represent system update without a preceding user or tool-result turn"
            );
        }
    }

    // ---- 非文本 system 消息在后来的快照出现时照样拒 ----
    let error = body_rejects(
        &request(durable(vec![
            system_content(vec![reasoning("bad")]),
            user("hello"),
            system("current"),
        ])),
        &plain,
    );
    assert_eq!(error.code(), &LlmFailureCode::UnsupportedContent);
    assert!(
        error.message().contains("non-text system"),
        "{}",
        error.message()
    );

    // ---- 推理档位：不支持的档位、或 thinking disabled 下的非 off 档位 ----
    let mut medium = request(vec![RequestMessage::Message(user("hello"))]);
    medium.reasoning_effort = Some("medium".to_string());
    let error = body_rejects(&medium, &plain);
    assert_eq!(error.code(), &LlmFailureCode::UnsupportedReasoningEffort);
    assert!(error.message().contains("effort"), "{}", error.message());
    let disabled = resolve_options(&DeepSeekOptions {
        thinking: Some(ThinkingMode::Disabled),
        ..DeepSeekOptions::default()
    })
    .expect("disabled connection");
    let mut high = request(vec![RequestMessage::Message(user("hello"))]);
    high.reasoning_effort = Some("high".to_string());
    let error = body_rejects(&high, &disabled);
    assert_eq!(error.code(), &LlmFailureCode::UnsupportedReasoningEffort);
    assert!(error.message().contains("effort"), "{}", error.message());

    // ---- tool 配对：五条历史各一条（重复 id / 没结果 / 结果找不到调用 / 重复结果 / 历史以未完成调用结尾） ----
    let cases: Vec<Vec<RequestMessage>> = vec![
        durable(vec![tool_result("a", vec![text("result")], Some(false))]),
        durable(vec![assistant(vec![call("a")])]),
        durable(vec![assistant(vec![call("a")]), user("hello")]),
        durable(vec![assistant(vec![call("a"), call("a")])]),
        durable(vec![
            assistant(vec![call("a")]),
            tool_result("a", vec![text("result")], Some(false)),
            tool_result("a", vec![text("result")], Some(false)),
        ]),
        durable(vec![
            user("hello"),
            assistant(vec![call("a"), call("b")]),
            system("update"),
            tool_result("a", vec![text("result")], Some(false)),
        ]),
    ];
    for messages in cases {
        let error = body_rejects(&request(messages), &capable_connection());
        assert_eq!(
            error.code(),
            &LlmFailureCode::InvalidRequest,
            "{}",
            error.message()
        );
        assert!(error.message().contains("tool"), "{}", error.message());
    }
}

#[test]
fn deepseek_config_rejects_invalid_composition() {
    let rejects = |options: DeepSeekOptions| -> LlmError {
        match resolve_options(&options) {
            Ok(connection) => panic!("expected a rejection, got: {connection:?}"),
            Err(err) => err,
        }
    };
    let model = |id: &str| DeepSeekCatalogModel {
        id: id.to_string(),
        name: None,
        description: None,
        context_window: None,
        max_tokens: None,
        system_prompt_update: None,
        tool_update: None,
    };

    // thinking 关掉时档位只能 off。
    let error = rejects(DeepSeekOptions {
        thinking: Some(ThinkingMode::Disabled),
        reasoning_effort: Some("high".to_string()),
        ..DeepSeekOptions::default()
    });
    assert_eq!(error.code(), &LlmFailureCode::InvalidConfig);
    // 档位不在四值里。
    let error = rejects(DeepSeekOptions {
        reasoning_effort: Some("medium".to_string()),
        ..DeepSeekOptions::default()
    });
    assert_eq!(error.code(), &LlmFailureCode::InvalidConfig);
    // 目录：空 id / 重复 id / 空 name / 不认识的两种中途更新模式。
    for options in [
        DeepSeekOptions {
            models: Some(vec![model("")]),
            ..DeepSeekOptions::default()
        },
        DeepSeekOptions {
            models: Some(vec![model("a"), model("a")]),
            ..DeepSeekOptions::default()
        },
        DeepSeekOptions {
            models: Some(vec![DeepSeekCatalogModel {
                name: Some(String::new()),
                ..model("a")
            }]),
            ..DeepSeekOptions::default()
        },
        DeepSeekOptions {
            models: Some(vec![DeepSeekCatalogModel {
                system_prompt_update: Some("unsupported".to_string()),
                ..model(MODEL)
            }]),
            ..DeepSeekOptions::default()
        },
        DeepSeekOptions {
            models: Some(vec![DeepSeekCatalogModel {
                tool_update: Some("unsupported".to_string()),
                ..model(MODEL)
            }]),
            ..DeepSeekOptions::default()
        },
    ] {
        let error = rejects(options);
        assert_eq!(error.code(), &LlmFailureCode::InvalidConfig);
        assert!(
            error.message().contains("llm-deepseek"),
            "{}",
            error.message()
        );
    }
    // 数值必须为正。
    let error = rejects(DeepSeekOptions {
        max_tokens: Some(0),
        ..DeepSeekOptions::default()
    });
    assert_eq!(error.code(), &LlmFailureCode::InvalidConfig);
    let error = rejects(DeepSeekOptions {
        stream_idle_timeout_ms: Some(0),
        ..DeepSeekOptions::default()
    });
    assert_eq!(error.code(), &LlmFailureCode::InvalidConfig);
    // 空闲预算小于传输的建连预算（10 s）：慢建连会被报成空闲超时（TIMEOUT），配置期就拒。
    let error = rejects(DeepSeekOptions {
        stream_idle_timeout_ms: Some(5_000),
        ..DeepSeekOptions::default()
    });
    assert_eq!(error.code(), &LlmFailureCode::InvalidConfig);
    assert!(
        error.message().contains("connect budget"),
        "{}",
        error.message()
    );
    // 等于建连预算是最小的合法值。
    let at_budget = resolve_options(&DeepSeekOptions {
        stream_idle_timeout_ms: Some(10_000),
        ..DeepSeekOptions::default()
    })
    .expect("idle budget at the connect budget");
    assert_eq!(at_budget.stream_idle_timeout_ms, 10_000);
    let error = rejects(DeepSeekOptions {
        default_context_window: Some(0),
        ..DeepSeekOptions::default()
    });
    assert_eq!(error.code(), &LlmFailureCode::InvalidConfig);

    // 端点：协议 / 用户名口令 / 查询串 / 片段都拒；http 缺省拒、显式放行才过。
    for base_url in [
        "ftp://example.com",
        "https://user:pass@example.com",
        "https://example.com/?key=x",
        "https://example.com/#x",
        "http://127.0.0.1:8080/anthropic",
        "https://",
    ] {
        let error = rejects(DeepSeekOptions::default().with_base_url(base_url));
        assert_eq!(
            error.code(),
            &LlmFailureCode::InvalidConfig,
            "baseURL {base_url}"
        );
    }
    // 尾斜杠原样保留（端点根补 /v1 时才处理）。
    let preserved = resolve_options(
        &DeepSeekOptions::default().with_base_url("https://example.com/anthropic///"),
    )
    .expect("preserved base url");
    assert_eq!(preserved.base_url, "https://example.com/anthropic///");
    assert_eq!(
        dsh_core::llm_deepseek::messages_api_root(&preserved.base_url),
        "https://example.com/anthropic/v1"
    );
    // 显式放行后回环端点能过（回环用例走这条）。
    let loopback = resolve_options(
        &DeepSeekOptions::default()
            .with_base_url("http://127.0.0.1:8080/anthropic")
            .with_allow_insecure_http(true),
    )
    .expect("loopback base url");
    assert_eq!(loopback.base_url, "http://127.0.0.1:8080/anthropic");
    assert_eq!(
        dsh_core::llm_deepseek::messages_url(&loopback.base_url),
        "http://127.0.0.1:8080/anthropic/v1/messages"
    );
    // 已经以 /v1 结尾的端点根不再补一层。
    assert_eq!(
        dsh_core::llm_deepseek::messages_url("https://api.deepseek.com/v1/"),
        "https://api.deepseek.com/v1/messages"
    );
}

/// 一个未知块（不是 7 个已知块之一，按 `ContentBlock::Other` 原样保留）。
fn unknown_block(block_type: &str) -> ContentBlock {
    ContentBlock::Other(json!({ "type": block_type, "text": "opaque" }))
}
