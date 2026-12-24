//! §7.3 的码表与退出码映射、消息里「必须包含」的东西、`StoreError` 的转译。

use cordis_plugin_store::StoreError;

use rscordis::error::{self, CliError};

#[test]
fn every_code_in_the_section_7_3_table_maps_to_its_fixed_exit_code() {
    let table: &[(&str, u8)] = &[
        (error::USAGE, 2),
        (error::VERSION_REQUIRED, 2),
        (error::SOURCE_UNRESOLVED, 2),
        (error::NOT_INSTALLED, 3),
        (error::VERSION_NOT_INSTALLED, 3),
        (error::DIGEST_MISMATCH, 4),
        (error::MANIFEST_MISMATCH, 4),
        (error::PACKAGE_INVALID, 4),
        (error::NAME_RESERVED, 4),
        (error::SOURCE_UNREACHABLE, 5),
        (error::INDEX_UNREACHABLE, 5),
        (error::INDEX_INVALID, 5),
        (error::TOOL_MISSING, 5),
        (error::TOOL_VERSION, 5),
        (error::TOOL_FAILED, 5),
        (error::ACTIVATION_FAILED, 6),
        (error::PROBE_TIMEOUT, 6),
        (error::STATE_CONFLICT, 7),
        (error::DIGEST_CONFLICT, 7),
        (error::LOCK_BROKEN, 7),
        (error::ENTRIES_BROKEN, 7),
        (error::STORE_MISSING, 8),
        (error::STORE_ORPHAN, 8),
        (error::ENTRY_BROKEN, 8),
        (error::VENDOR_MISMATCH, 8),
        (error::INTERNAL, 1),
    ];
    for (code, expected) in table {
        assert_eq!(error::exit_code_for(code), *expected, "{code}");
    }
    // M4 的 wasm.* 码原样透出、归 4；未知码兜底归 1（不 panic）。
    assert_eq!(error::exit_code_for("wasm.manifest"), 4);
    assert_eq!(error::exit_code_for("wasm.trap"), 4);
    assert_eq!(error::exit_code_for("plugin.not_a_real_code"), 1);
}

#[test]
fn all_codes_list_is_complete_and_unique() {
    // 表里 26 条 plugin.* 码（全量、不重复）。
    assert_eq!(error::ALL_CODES.len(), 26);
    let mut sorted = error::ALL_CODES.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), error::ALL_CODES.len(), "码不能重复");
    for code in error::ALL_CODES {
        assert!(code.starts_with("plugin."), "{code}");
    }
    // 码表里的码不是 cordis-core 的 ErrorCode：直接比对字符串，不经过内核码类型。
    assert_eq!(error::USAGE, "plugin.usage");
    assert_eq!(error::PACKAGE_INVALID, "plugin.package_invalid");
}

#[test]
fn usage_messages_carry_a_correct_usage_line() {
    let error = error::usage_error("rscordis plugin list", "something is off");
    assert_eq!(error.code(), error::USAGE);
    assert_eq!(error.exit_code(), 2);
    assert!(
        error.message().contains("something is off"),
        "{}",
        error.message()
    );
    assert!(
        error.message().contains("usage: rscordis plugin list"),
        "{}",
        error.message()
    );

    let stub = error::not_implemented("rscordis plugin doctor [--fast]", "plugin doctor");
    assert_eq!(stub.code(), error::USAGE);
    assert!(stub
        .message()
        .contains("usage: rscordis plugin doctor [--fast]"));
    assert!(stub.message().contains("plugin doctor"));
}

/// `plugin.probe_timeout`（退出 6）：消息带版本 + 超时秒数 + 后果（`add` / `enable` 的 `Timeout` 分支用它）。
#[test]
fn probe_timeout_message_carries_version_timeout_and_consequence() {
    let error = error::probe_timeout(
        "0.1.0",
        std::time::Duration::from_secs(30),
        "installed but not enabled",
    );
    assert_eq!(error.code(), error::PROBE_TIMEOUT);
    assert_eq!(error.exit_code(), 6);
    assert!(error.message().contains("0.1.0"), "{}", error.message());
    assert!(error.message().contains("30s"), "{}", error.message());
    assert!(
        error.message().contains("installed but not enabled"),
        "{}",
        error.message()
    );
}

#[test]
fn version_required_and_source_unresolved_carry_the_required_hints() {
    let required = error::version_required("helloworld");
    assert_eq!(required.code(), error::VERSION_REQUIRED);
    assert_eq!(required.exit_code(), 2);
    assert!(
        required.message().contains("helloworld@"),
        "{}",
        required.message()
    );
    assert!(
        required.message().contains("--source"),
        "{}",
        required.message()
    );

    let unresolved = error::source_unresolved("helloworld", "0.1.0");
    assert_eq!(unresolved.code(), error::SOURCE_UNRESOLVED);
    assert_eq!(unresolved.exit_code(), 2);
    let message = unresolved.message();
    for entry in ["--source", "--registry", "index"] {
        assert!(
            message
                .lines()
                .any(|line| line.trim_start().starts_with(entry)),
            "缺来源入口 {entry}：{message}"
        );
    }
}

#[test]
fn tool_messages_carry_tool_name_version_line_and_first_three_stderr_lines() {
    let missing = error::tool_missing("0.16.x", "wkg was not found on PATH");
    assert_eq!(missing.code(), error::TOOL_MISSING);
    assert_eq!(missing.exit_code(), 5);
    assert!(missing.message().contains("wkg"), "{}", missing.message());
    assert!(
        missing.message().contains("0.16.x"),
        "{}",
        missing.message()
    );

    let version = error::tool_version("1.2.3", "0.16.x");
    assert_eq!(version.code(), error::TOOL_VERSION);
    assert_eq!(version.exit_code(), 5);
    assert!(version.message().contains("1.2.3"), "{}", version.message());
    assert!(
        version.message().contains("0.16.x"),
        "{}",
        version.message()
    );

    let stderr = "first\nsecond\nthird\nfourth\nfifth\n";
    let failed = error::tool_failed(
        "wkg oci push ghcr.io/x/y:0.1.0",
        Some(2),
        stderr,
        Some(stderr.to_owned()),
    );
    assert_eq!(failed.code(), error::TOOL_FAILED);
    assert_eq!(failed.exit_code(), 5);
    let message = failed.message();
    assert!(message.contains("wkg"), "{message}");
    assert!(message.contains("exit code 2"), "{message}");
    for line in ["first", "second", "third"] {
        assert!(message.contains(line), "{message}");
    }
    assert!(!message.contains("fourth"), "消息只带前 3 行：{message}");
    assert!(failed.detail().expect("verbose detail").contains("fifth"));

    let pull = error::pull_failed("ghcr.io/x/y:0.1.0", Some(1), stderr, None);
    assert_eq!(pull.code(), error::SOURCE_UNREACHABLE);
    assert_eq!(pull.exit_code(), 5);
    let message = pull.message();
    assert!(message.contains("ghcr.io/x/y:0.1.0"), "{message}");
    assert!(message.contains("third"), "{message}");
    assert!(!message.contains("fourth"), "{message}");
    assert!(message.contains("offline"), "{message}");
    assert!(pull.detail().is_none());
}

#[test]
fn timeouts_carry_the_timeout_seconds_and_map_to_exit_5() {
    let pull = error::tool_timed_out(
        "pull",
        Some("ghcr.io/x/y:0.1.0"),
        std::time::Duration::from_secs(120),
        "",
    );
    assert_eq!(pull.code(), error::SOURCE_UNREACHABLE);
    assert_eq!(pull.exit_code(), 5);
    assert!(
        pull.message().contains("timed out after 120s"),
        "{}",
        pull.message()
    );
    assert!(
        pull.message().contains("ghcr.io/x/y:0.1.0"),
        "{}",
        pull.message()
    );
    assert!(pull.message().contains("offline"), "{}", pull.message());

    let push = error::tool_timed_out(
        "push",
        Some("ghcr.io/x/y:0.1.0"),
        std::time::Duration::from_secs(120),
        "stderr text",
    );
    assert_eq!(push.code(), error::TOOL_FAILED);
    assert_eq!(push.exit_code(), 5);
    assert!(
        push.message().contains("timed out after 120s"),
        "{}",
        push.message()
    );
    assert!(
        push.message().contains("wkg oci push"),
        "{}",
        push.message()
    );

    // 不足一秒的注入超时按毫秒写（不写「0s」）。
    let quick = error::tool_timed_out("pull", None, std::time::Duration::from_millis(250), "");
    assert!(
        quick.message().contains("timed out after 250ms"),
        "{}",
        quick.message()
    );
}

#[test]
fn pull_artifact_count_carries_the_expected_single_wasm() {
    let dir = std::path::Path::new("/tmp/whatever");
    let none = error::pull_artifact_count("ghcr.io/x/y:0.1.0", dir, &[], None);
    assert_eq!(none.code(), error::PACKAGE_INVALID);
    assert_eq!(none.exit_code(), 4);
    assert!(
        none.message().contains("expected exactly one `.wasm`"),
        "{}",
        none.message()
    );
    assert!(none.message().contains("0 `.wasm`"), "{}", none.message());
    assert!(none.detail().is_none());

    let two = error::pull_artifact_count(
        "ghcr.io/x/y:0.1.0",
        dir,
        &["a.wasm".to_owned(), "b.wasm".to_owned()],
        Some("directory list".to_owned()),
    );
    assert!(two.message().contains("2 `.wasm`"), "{}", two.message());
    assert!(
        two.message().contains("a.wasm, b.wasm"),
        "{}",
        two.message()
    );
    assert_eq!(two.detail(), Some("directory list"));
}

#[test]
fn store_errors_are_translated_with_the_same_code_and_table_exit() {
    let store = StoreError::new(cordis_plugin_store::codes::LOCK_BROKEN, "cordis.lock: bad");
    let cli: CliError = store.into();
    assert_eq!(cli.code(), error::LOCK_BROKEN);
    assert_eq!(cli.code(), "plugin.lock_broken");
    assert_eq!(cli.exit_code(), 7);
    assert_eq!(cli.message(), "cordis.lock: bad");

    let package: CliError = StoreError::new(
        cordis_plugin_store::codes::PACKAGE_INVALID,
        "no manifest section",
    )
    .into();
    assert_eq!(package.exit_code(), 4);
    let internal: CliError =
        StoreError::new(cordis_plugin_store::codes::INTERNAL, "disk full").into();
    assert_eq!(internal.exit_code(), 1);
    let usage: CliError = StoreError::new(cordis_plugin_store::codes::USAGE, "bad home").into();
    assert_eq!(usage.exit_code(), 2);
}

#[test]
fn exit_codes_are_within_the_fixed_range() {
    for code in error::ALL_CODES {
        let exit = error::exit_code_for(code);
        assert!(exit <= 8, "{code} → {exit}");
    }
    // 0 只给成功；1–8 是表里的固定含义。
    let cli = CliError::new(error::INTERNAL, "boom");
    assert_eq!(cli.exit_code(), 1);
    assert!(cli.to_string().contains("plugin.internal"));
}
