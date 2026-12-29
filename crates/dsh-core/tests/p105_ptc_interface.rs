//! P1-05 / T5 的 PTC 接口面用例（方案 §6.12 / §9.1 / 附录 A：P105-B32；AC5）。
//!
//! 两个用例名逐字是账本与 AC 的用例列（T6 登记账本时按名比对）：
//! `p105_b32_ptc_interface_stub` 与 `p1_05_ac5_ptc_interface_returns_not_implemented`。
//!
//! 判据（方案 §2 的 P1-05-AC5 行 / T5 卡的可判定条目）：
//!
//! 1. `PtcToolRegistry::new(options)` 可构造，`program_entry()` ⇒ `Err(PtcNotImplemented)`；
//! 2. `json_schema_to_ts` / `render_tools_sdk` ⇒ `Err(PtcNotImplemented)`；
//! 3. `PtcNotImplemented::into_tool_failure()` 的 `info.code == "CODE_RUN_UNAVAILABLE"`、
//!    `info.name == "CodeRunError"`（`Display` + `std::error::Error` 都在）；
//! 4. `RUN_CODE_NAME == "run_code"` 且 `tools` 的 `restrict` 拒这个名字 —— **两处同一条常量**
//!    （`tool_registry_ptc` 只 `pub use` 转出 `tools` 的常量，源码断言 + 行为断言各一道）。
//!
//! 本文件**不写** `reject` 的用例：端口 `ToolExecutionSource::reject` 本期恒 `None` ⇒ §6.5 的 0c
//! 「根拒绝」不可达（D-P1-05-28 / 账本 §10 例外 E9）。

mod support;

use std::fs;
use std::path::PathBuf;

use cordis_core::LocalBoxFuture;
use dsh_core::scope::{create_scope, CreateScopeOptions, ScopeKey};
use dsh_core::tool_registry_ptc::{
    json_schema_to_ts, render_tools_sdk, CodeRunErrorCode, PtcConfig, PtcDispatchEventData,
    PtcDispatchOutcome, PtcDispatchRequest, PtcDispatchStartEventData, PtcNotImplemented,
    PtcProgramRuntime, PtcToolRegistry, PtcToolRegistryOptions, PTC_DISPATCH_LOG_EVENT,
    RUN_CODE_NAME,
};
use dsh_core::tools::result::{CODE_RUN_ERROR_NAME, OUTPUT_ERROR_NAME};
use dsh_core::tools::{
    CompositionFault, ToolErrorCode, ToolFailure, ToolFault, ToolRestriction,
    RUN_CODE_NAME as TOOLS_RUN_CODE_NAME,
};
use dsh_core::values::{ToolCallId, ToolSchema};
use serde_json::json;
use support::runtime::block_on;
use support::tools::tools_harness;

/// `tool_registry_ptc` 的源码（「同一常量」的源码断言读它）。
fn ptc_source() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/tool_registry_ptc/mod.rs");
    fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {path:?}: {err}"))
}

/// 一份 PTC 注册表选项（入口名用 `tool_registry_ptc` 转出的 `RUN_CODE_NAME`）。
fn ptc_options() -> PtcToolRegistryOptions {
    PtcToolRegistryOptions {
        name: RUN_CODE_NAME.to_string(),
        description: Some("PTC program entry".to_string()),
        config: PtcConfig::default(),
    }
}

// ---- P105-B32：PTC 注册表的接口面（接口期：只接口 + 一条用例） ----

/// P105-B32：接口符号可编译；注册表可构造；三条调用（`program_entry` / `json_schema_to_ts` /
/// `render_tools_sdk`）都回 `Err(PtcNotImplemented)`；`into_tool_failure()` 的码 =
/// `CODE_RUN_UNAVAILABLE`、`name = CodeRunError`；`Display` + `std::error::Error` 都在；
/// 两个持久载荷与 `CodeRunErrorCode` 的形状逐项；端口可被实现（批次 2 的实现方吃这组签名）。
#[test]
fn p105_b32_ptc_interface_stub() {
    // 缺省限额：1024 / 10（方案 §6.12）。
    let config = PtcConfig::default();
    assert_eq!(config.max_sub_calls_per_minute, 1024);
    assert_eq!(config.max_parallel_sub_calls, 10);

    // 可构造；options() 原样回；入口名用的是 tools 的保留名。
    let options = ptc_options();
    let registry = PtcToolRegistry::new(options.clone());
    assert_eq!(registry.options(), &options);
    assert_eq!(registry.options().name, "run_code");
    assert_eq!(RUN_CODE_NAME, "run_code");

    // 三条调用全回 Err(PtcNotImplemented)。
    let entry_err = registry
        .program_entry()
        .expect_err("program_entry() is not implemented in this unit");
    assert_eq!(entry_err, PtcNotImplemented);
    let ts_err = json_schema_to_ts(&json!({"type": "object", "properties": {}}))
        .expect_err("json_schema_to_ts() is not implemented in this unit");
    assert_eq!(ts_err, PtcNotImplemented);
    let sdk_err = render_tools_sdk(&[ToolSchema {
        defer_loading: None,
        name: "echo".to_string(),
        description: Some("Echo tool".to_string()),
        parameters: Some(json!({"type": "object", "properties": {}})),
        extra: Default::default(),
    }])
    .expect_err("render_tools_sdk() is not implemented in this unit");
    assert_eq!(sdk_err, PtcNotImplemented);

    // into_tool_failure()：码 = CODE_RUN_UNAVAILABLE、name = CodeRunError（§5.5 的表）。
    let failure = PtcNotImplemented.into_tool_failure();
    let info = failure.info.as_ref().expect("failure carries error info");
    assert_eq!(info.code, "CODE_RUN_UNAVAILABLE");
    assert_eq!(info.code, ToolErrorCode::CodeRunUnavailable.as_str());
    assert_eq!(info.name, "CodeRunError");
    assert_eq!(info.name, CODE_RUN_ERROR_NAME);
    assert_eq!(info.reason, None);
    assert!(
        failure.message.contains("not implemented"),
        "the message says the interface is not implemented: {}",
        failure.message
    );
    assert!(
        !failure.message.starts_with("Error: "),
        "ToolFailure.message never carries the Error: prefix"
    );

    // Display + std::error::Error 都在（消息非空且与 failure 的消息同一句）。
    let err = PtcNotImplemented;
    let text = err.to_string();
    assert_eq!(text, failure.message);
    let as_error: &dyn std::error::Error = &err;
    assert_eq!(as_error.to_string(), text);
    assert!(as_error.source().is_none());
    let boxed: Box<dyn std::error::Error> = Box::new(err);
    assert_eq!(boxed.to_string(), text);

    // CodeRunErrorCode：两个码，逐字同上游。
    assert_eq!(CodeRunErrorCode::ALL.len(), 2);
    assert_eq!(CodeRunErrorCode::CodeRunFailed.as_str(), "CODE_RUN_FAILED");
    assert_eq!(
        CodeRunErrorCode::CodeRunUnavailable.as_str(),
        "CODE_RUN_UNAVAILABLE"
    );
    assert_eq!(
        CodeRunErrorCode::CodeRunUnavailable.to_string(),
        "CODE_RUN_UNAVAILABLE"
    );
    assert_eq!(
        info.code,
        CodeRunErrorCode::CodeRunUnavailable.as_str(),
        "into_tool_failure() reports the CODE_RUN_UNAVAILABLE machine code"
    );
    // 两个 PTC 码是 ToolErrorCode 里的同两条（工具侧第三个族，不新造码）。
    assert!(ToolErrorCode::ALL
        .iter()
        .any(|code| code.as_str() == CodeRunErrorCode::CodeRunFailed.as_str()));
    assert!(ToolErrorCode::ALL
        .iter()
        .any(|code| code.as_str() == CodeRunErrorCode::CodeRunUnavailable.as_str()));

    // 两个 dispatch 持久载荷（只落类型，值与上游同形）+ 事件名常量。
    let root_call_id = ToolCallId::new("call-root").expect("root call id");
    let parent_call_id = ToolCallId::new("call-root").expect("parent call id");
    let sub_call_id = ToolCallId::new("call-root:ptc:1").expect("sub call id");
    let arguments = json!({"text": "hi"});
    let start = PtcDispatchStartEventData {
        root_call_id: root_call_id.clone(),
        parent_call_id: parent_call_id.clone(),
        sub_call_id: sub_call_id.clone(),
        name: "echo".to_string(),
        arguments: arguments.clone(),
    };
    assert_eq!(start.root_call_id, root_call_id);
    assert_eq!(start.parent_call_id, parent_call_id);
    assert_eq!(start.sub_call_id, sub_call_id);
    assert_eq!(start.name, "echo");
    assert_eq!(start.arguments, json!({"text": "hi"}));
    let settled = PtcDispatchEventData {
        root_call_id: start.root_call_id.clone(),
        parent_call_id: start.parent_call_id.clone(),
        sub_call_id: start.sub_call_id.clone(),
        name: start.name.clone(),
        arguments: start.arguments.clone(),
        is_error: true,
        content: Vec::new(),
        meta: None,
        error: Some(info.clone()),
    };
    assert_eq!(settled.root_call_id, start.root_call_id);
    assert_eq!(settled.parent_call_id, start.parent_call_id);
    assert_eq!(settled.sub_call_id, start.sub_call_id);
    assert_eq!(settled.name, start.name);
    assert_eq!(settled.arguments, start.arguments);
    assert!(settled.is_error);
    assert!(settled.content.is_empty());
    assert_eq!(settled.meta, None);
    assert_eq!(settled.error.as_ref(), Some(info));
    assert_eq!(PTC_DISPATCH_LOG_EVENT, "tools/ptc-dispatch-log");

    // 端口只有 trait：批次 2 的实现方按这组签名接线（这里用桩证明可实现 + 可 await）。
    struct StubRuntime;
    impl PtcProgramRuntime for StubRuntime {
        fn dispatch(
            &self,
            request: PtcDispatchRequest,
        ) -> LocalBoxFuture<'static, Result<PtcDispatchOutcome, ToolFailure>> {
            let _ = request;
            Box::pin(async { Ok(PtcDispatchOutcome::default()) })
        }
    }
    let runtime = StubRuntime;
    let outcome = block_on(runtime.dispatch(PtcDispatchRequest::default()))
        .expect("the stub runtime dispatches");
    assert_eq!(outcome, PtcDispatchOutcome::default());
}

// ---- P1-05-AC5：ptc 注册表只有接口（可编译、调用返回未实现） ----

/// P1-05-AC5：接口可编译、调用返回未实现；`RUN_CODE_NAME` 与 `tools` 的保留名**同一条常量**
/// （源码断言：`tool_registry_ptc` 只有 `pub use crate::tools::RUN_CODE_NAME;`、不自写常量 / 字面量），
/// 且 `tools` 的 `restrict` 在 `allow` / `deny` 里都拒这个名字（`ReservedName`）；三条调用回
/// `Err(PtcNotImplemented)`，落成失败时码是 `CODE_RUN_UNAVAILABLE`。
#[test]
fn p1_05_ac5_ptc_interface_returns_not_implemented() {
    // ---- 同一常量：源码断言（T2 口径裁定：RUN_CODE_NAME 不由本模块声明） ----
    let source = ptc_source();
    assert!(
        source.contains("pub use crate::tools::RUN_CODE_NAME;"),
        "tool_registry_ptc re-exports the one RUN_CODE_NAME constant from tools"
    );
    assert!(
        !source.contains("const RUN_CODE_NAME"),
        "tool_registry_ptc must not declare its own RUN_CODE_NAME"
    );
    assert!(
        !source.contains("\"run_code\""),
        "tool_registry_ptc must not repeat the run_code literal"
    );

    // 两个导出名逐字相等（行为面：同一个保留名）。
    assert_eq!(RUN_CODE_NAME, "run_code");
    assert_eq!(RUN_CODE_NAME, TOOLS_RUN_CODE_NAME);

    // ---- tools 的 restrict 拒这个名字（allow 与 deny 都拒），两处共用一条常量 ----
    let h = tools_harness();
    let root = h.root.clone();
    let service = h.tools.clone();
    let key = ScopeKey::new();
    let scope = create_scope(&root, key.clone(), &CreateScopeOptions::default()).expect("scope");
    let reserved_allow = service
        .restrict(
            scope.ctx(),
            ToolRestriction {
                allow: Some(vec![RUN_CODE_NAME.to_string()]),
                deny: None,
            },
        )
        .expect_err("tools.restrict rejects the reserved PTC program entry name in allow");
    assert_eq!(
        reserved_allow,
        ToolFault::Composition(CompositionFault::ReservedName {
            name: "run_code".to_string()
        }),
        "the reserved name rejected by tools.restrict is the PTC program entry name"
    );
    let reserved_deny = service
        .restrict(
            scope.ctx(),
            ToolRestriction {
                allow: None,
                deny: Some(vec![RUN_CODE_NAME.to_string()]),
            },
        )
        .expect_err("tools.restrict rejects the reserved PTC program entry name in deny");
    assert_eq!(
        reserved_deny,
        ToolFault::Composition(CompositionFault::ReservedName {
            name: RUN_CODE_NAME.to_string()
        })
    );

    // ---- 调用返回未实现：接口可编译 + 三条调用各回 Err(PtcNotImplemented) 并落 CODE_RUN_UNAVAILABLE ----
    let registry = PtcToolRegistry::new(ptc_options());
    let entry_err = registry
        .program_entry()
        .expect_err("program_entry() returns not implemented");
    let ts_err = json_schema_to_ts(&json!({"type": "string"}))
        .expect_err("json_schema_to_ts() returns not implemented");
    let sdk_err = render_tools_sdk(&[]).expect_err("render_tools_sdk() returns not implemented");
    for err in [entry_err, ts_err, sdk_err] {
        assert_eq!(err, PtcNotImplemented);
        let failure = err.into_tool_failure();
        let info = failure.info.expect("not-implemented failure carries info");
        assert_eq!(info.code, "CODE_RUN_UNAVAILABLE");
        assert_eq!(info.name, "CodeRunError");
        assert_eq!(info.name, CODE_RUN_ERROR_NAME);
        // 失败面不是别的错误族（不串到输出违约 / 未知工具）。
        assert_ne!(info.name, OUTPUT_ERROR_NAME);
    }
}
