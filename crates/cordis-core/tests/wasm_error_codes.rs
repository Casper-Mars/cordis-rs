//! M4 方案 §7.5 的码表：`wasm.*` 十四个码是 `cordis-core::ErrorCode` 的**加性**变体（D-M4-16）。
//!
//! 判据三条：① 十四个码的 `as_str()` 各返回码表左列的稳定字符串、`Display` 与它同步、彼此不撞；
//! ② 既有码（M1 内核码 / M2 loader 族 / M3 的 `timer.disposed` 与 `hmr.*`）的字符串一个字不改；
//! ③ 外部（本文件就是 crate 外）`match` 留 `_` 分支仍能编译 —— 与 M3 加 `hmr.*` 同口径。

use cordis_core::ErrorCode;

/// §7.5 的十四个码（左列是 `as_str()` 的稳定字符串）。
const WASM_CODES: [(ErrorCode, &str); 14] = [
    (ErrorCode::WasmManifest, "wasm.manifest"),
    (ErrorCode::WasmArtifact, "wasm.artifact"),
    (ErrorCode::WasmApiVersion, "wasm.api_version"),
    (ErrorCode::WasmInterfaceMissing, "wasm.interface_missing"),
    (ErrorCode::WasmInterfaceMismatch, "wasm.interface_mismatch"),
    (
        ErrorCode::WasmInterfaceUnsupported,
        "wasm.interface_unsupported",
    ),
    (ErrorCode::WasmCapabilityDenied, "wasm.capability_denied"),
    (ErrorCode::WasmServiceDenied, "wasm.service_denied"),
    (ErrorCode::WasmTrap, "wasm.trap"),
    (ErrorCode::WasmLimitTime, "wasm.limit_time"),
    (ErrorCode::WasmLimitMemory, "wasm.limit_memory"),
    (ErrorCode::WasmLimitFuel, "wasm.limit_fuel"),
    (ErrorCode::WasmStopped, "wasm.stopped"),
    (ErrorCode::WasmReload, "wasm.reload"),
];

/// 十四个码的机读字符串就是码表左列；`Display` 跟它走同一份字符串；十四个各不相同。
#[test]
fn wasm_codes_use_the_design_strings() {
    for (code, text) in WASM_CODES {
        assert_eq!(code.as_str(), text, "as_str 是码表左列");
        assert_eq!(code.to_string(), text, "Display 跟 as_str 走同一份字符串");
        assert!(text.starts_with("wasm."), "十四个码都在 wasm. 族下：{text}");
    }
    for (index, (code, text)) in WASM_CODES.iter().enumerate() {
        for (other, other_text) in WASM_CODES.iter().skip(index + 1) {
            assert_ne!(code.as_str(), other.as_str(), "{text} 与 {other_text} 撞了");
            assert_ne!(code, other, "两个不同的码变体不该相等");
        }
    }
}

/// 既有码的字符串一个字不改（加性是往表里添，不是动老条目）：M4 之前的 **20 个变体全覆盖**。
#[test]
fn existing_error_codes_keep_their_strings() {
    let untouched = [
        (
            ErrorCode::LifecycleInactiveEffect,
            "lifecycle.inactive_effect",
        ),
        (
            ErrorCode::LifecycleInactiveContext,
            "lifecycle.inactive_context",
        ),
        (
            ErrorCode::LifecycleServiceConflict,
            "lifecycle.service_conflict",
        ),
        (
            ErrorCode::LifecycleEventSignatureConflict,
            "lifecycle.event_signature_conflict",
        ),
        (
            ErrorCode::LifecycleEventSignatureMismatch,
            "lifecycle.event_signature_mismatch",
        ),
        (ErrorCode::LifecycleWrongThread, "lifecycle.wrong_thread"),
        (ErrorCode::PluginInvalid, "plugin.invalid"),
        (ErrorCode::PluginPanicked, "plugin.panicked"),
        (ErrorCode::ConfigInvalid, "config.invalid"),
        (ErrorCode::LoaderModuleNotFound, "loader.module_not_found"),
        (ErrorCode::LoaderEntryInvalid, "loader.entry_invalid"),
        (ErrorCode::LoaderConfigFile, "loader.config_file"),
        (
            ErrorCode::ConfigExpressionUnsupported,
            "config.expression_unsupported",
        ),
        (ErrorCode::LoaderPersistence, "loader.persistence"),
        (ErrorCode::TimerDisposed, "timer.disposed"),
        (ErrorCode::LoaderComposeCycle, "loader.compose_cycle"),
        (ErrorCode::HmrWatch, "hmr.watch"),
        (ErrorCode::HmrArtifact, "hmr.artifact"),
        (ErrorCode::HmrReload, "hmr.reload"),
        (ErrorCode::Internal, "internal"),
    ];
    assert_eq!(
        untouched.len(),
        20,
        "M4 之前的既有变体正好二十个（漏一个就等于这条断言没覆盖到）"
    );
    for (code, text) in untouched {
        assert_eq!(code.as_str(), text, "既有码的字符串不变");
        assert_eq!(code.to_string(), text);
    }
}

/// 外部匹配留 `_` 分支仍能编译（`ErrorCode` 是 `#[non_exhaustive]`）：新变体进来不破坏调用方。
#[test]
fn external_match_with_a_wildcard_arm_still_compiles() {
    fn family(code: ErrorCode) -> &'static str {
        match code {
            ErrorCode::LifecycleServiceConflict => "lifecycle",
            ErrorCode::WasmManifest | ErrorCode::WasmArtifact => "wasm",
            ErrorCode::HmrWatch => "hmr",
            _ => "other",
        }
    }
    assert_eq!(family(ErrorCode::WasmManifest), "wasm");
    assert_eq!(family(ErrorCode::WasmArtifact), "wasm");
    assert_eq!(family(ErrorCode::HmrWatch), "hmr");
    assert_eq!(family(ErrorCode::WasmTrap), "other");
    assert_eq!(family(ErrorCode::Internal), "other");
}
