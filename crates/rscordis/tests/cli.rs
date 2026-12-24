//! CLI 骨架的黑盒用例（起真二进制）：`--help` / `--version` 退出 0、§7.1 每条命令给
//! `plugin.usage`（退出 2）、全局开关任意位置都认、`--json` 外壳（schema 1）。

mod support;

use std::process::Command;

use rscordis::commands::{CommandId, COMMAND_TABLE, REQUIRED_COMMANDS};
use rscordis::output::SCHEMA_VERSION;

/// 起一次真二进制的结论。
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(args: &[&str]) -> Run {
    let output = Command::new(env!("CARGO_BIN_EXE_rscordis"))
        .args(args)
        .output()
        .expect("spawn rscordis");
    Run {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// §7.1 每一行对应的 argv（按 `COMMAND_TABLE` 的对账顺序走一遍）。
fn argv_for(id: CommandId) -> Vec<&'static str> {
    match id {
        // Host 那一行被 `every_plugin_command_in_the_table_answers_plugin_usage_exit_2` 跳过
        // （无子命令是起宿主，不是用法错）；这里留着是为了让匹配保持穷尽。
        CommandId::Host => vec![],
        CommandId::PluginAdd => vec!["plugin", "add", "helloworld"],
        CommandId::PluginRemove => vec!["plugin", "remove", "helloworld"],
        CommandId::PluginUpgrade => vec!["plugin", "upgrade", "helloworld"],
        CommandId::PluginList => vec!["plugin", "list"],
        CommandId::PluginEnable => vec!["plugin", "enable", "helloworld"],
        CommandId::PluginDisable => vec!["plugin", "disable", "helloworld"],
        CommandId::PluginDoctor => vec!["plugin", "doctor"],
        CommandId::PluginSearch => vec!["plugin", "search", "hello"],
        CommandId::PluginInfo => vec!["plugin", "info", "helloworld"],
        CommandId::IndexAdd => vec![
            "plugin",
            "index",
            "add",
            "https://example.com/cordis/index.json",
            "--name",
            "casper-mars",
        ],
        CommandId::IndexRemove => vec!["plugin", "index", "remove", "casper-mars"],
        CommandId::IndexList => vec!["plugin", "index", "list"],
        CommandId::Pack => vec!["plugin", "pack", "plugin-dir", "-o", "out.wasm"],
        CommandId::Publish => vec![
            "plugin",
            "publish",
            "plugin-dir",
            "--ref",
            "ghcr.io/casper-mars/helloworld:0.1.0",
        ],
    }
}

// T2 ①：`rscordis --help` / `--version` 可用（退出 0）。

#[test]
fn help_exits_zero_and_lists_the_command_surface() {
    let result = run(&["--help"]);
    assert_eq!(result.code, 0, "stderr: {}", result.stderr);
    assert!(
        result.stdout.contains("Usage: rscordis"),
        "{}",
        result.stdout
    );
    assert!(result.stdout.contains("plugin"), "{}", result.stdout);
    assert!(result.stdout.contains("--home"), "{}", result.stdout);
    assert!(result.stdout.contains("--json"), "{}", result.stdout);
    assert!(result.stdout.contains("--offline"), "{}", result.stdout);
    assert!(result.stdout.contains("--verbose"), "{}", result.stdout);
    assert!(result.stdout.contains("--version"), "{}", result.stdout);

    // `plugin --help` 列出七条必需子命令。
    let plugin_help = run(&["plugin", "--help"]);
    assert_eq!(plugin_help.code, 0, "stderr: {}", plugin_help.stderr);
    for name in [
        "add", "remove", "upgrade", "list", "enable", "disable", "doctor",
    ] {
        assert!(
            plugin_help.stdout.contains(name),
            "plugin --help 缺 {name}: {}",
            plugin_help.stdout
        );
    }
}

#[test]
fn version_exits_zero_and_is_global() {
    let version = env!("CARGO_PKG_VERSION");

    for args in [
        vec!["--version"],
        vec!["plugin", "--version"],
        vec!["plugin", "list", "--version"],
    ] {
        let result = run(&args);
        assert_eq!(result.code, 0, "{args:?} → stderr: {}", result.stderr);
        assert!(
            result.stdout.contains(version),
            "{args:?} → stdout: {}",
            result.stdout
        );
    }

    let root = run(&["--version"]);
    assert!(
        root.stdout.starts_with("rscordis "),
        "stdout: {}",
        root.stdout
    );
}

// T2 ②：命令分发表——§7.1 的每一行都在表里；还没接实现的子命令给 plugin.usage（退出 2），
// 不静默成功、不 panic。Host 那一行（T3 起接上宿主接线）不在本条里，见 tests/host.rs。

#[test]
fn command_table_covers_the_seven_required_commands() {
    assert_eq!(REQUIRED_COMMANDS.len(), 7);
    for id in REQUIRED_COMMANDS {
        let entry = rscordis::commands::entry_of(*id);
        assert!(entry.required, "{} 应标成七条必需之一", entry.name);
    }
    let names: Vec<&str> = REQUIRED_COMMANDS
        .iter()
        .map(|id| rscordis::commands::entry_of(*id).name)
        .collect();
    assert_eq!(
        names,
        vec![
            "plugin add",
            "plugin remove",
            "plugin upgrade",
            "plugin list",
            "plugin enable",
            "plugin disable",
            "plugin doctor",
        ]
    );
    // 表里 15 行：宿主 1 + 七条必需 7 + 支撑面 7。
    assert_eq!(COMMAND_TABLE.len(), 15);
    let mut seen: Vec<&str> = COMMAND_TABLE.iter().map(|entry| entry.name).collect();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), COMMAND_TABLE.len(), "命令名不能重复");
}

#[test]
fn every_plugin_command_in_the_table_answers_plugin_usage_exit_2() {
    for entry in COMMAND_TABLE {
        // Host（T3）：无子命令**起宿主**（§5.5 的十步），不是用法错 —— 宿主自己的用例在
        // tests/host.rs / tests/host_contract.rs / tests/host_signals.rs。
        if entry.id == CommandId::Host {
            continue;
        }
        // T4：本地生命周期（add / remove / list / enable / disable）已接实现 —— 自己的用例在
        // tests/local_install.rs / tests/verify.rs；T5：upgrade / --rollback 已接实现 —— 自己的用例在
        // tests/upgrade.rs；T6：doctor 已接实现 —— 自己的用例在 tests/doctor.rs；T8：search / info /
        // index add|remove|list 已接实现 —— 自己的用例在 tests/index_search.rs（这里只验还没接实现的那
        // 几条给 plugin.usage：pack / publish，T10）。
        if matches!(
            entry.id,
            CommandId::PluginAdd
                | CommandId::PluginRemove
                | CommandId::PluginUpgrade
                | CommandId::PluginList
                | CommandId::PluginEnable
                | CommandId::PluginDisable
                | CommandId::PluginDoctor
                | CommandId::PluginSearch
                | CommandId::PluginInfo
                | CommandId::IndexAdd
                | CommandId::IndexRemove
                | CommandId::IndexList
        ) {
            continue;
        }
        let argv = argv_for(entry.id);
        let result = run(&argv);
        assert_eq!(
            result.code, 2,
            "{:?}（{}）应退 2，实际 {}；stdout: {}，stderr: {}",
            argv, entry.name, result.code, result.stdout, result.stderr
        );
        assert!(
            result.stderr.contains("plugin.usage"),
            "{:?} 缺 plugin.usage：{}",
            argv,
            result.stderr
        );
        assert!(
            result.stderr.contains(entry.usage),
            "{:?} 的消息缺正确用法一行 {}：{}",
            argv,
            entry.usage,
            result.stderr
        );
        assert!(
            result.stderr.contains(entry.name),
            "{:?} 的消息缺命令名 {}：{}",
            argv,
            entry.name,
            result.stderr
        );
        assert!(result.stdout.is_empty(), "{:?} 人读模式不该写 stdout", argv);
    }
}

#[test]
fn unknown_subcommands_and_missing_args_are_plugin_usage_exit_2() {
    for argv in [
        vec!["frobnicate"],
        vec!["plugin", "frobnicate"],
        vec!["plugin"],
        vec!["plugin", "add"],
        vec!["plugin", "remove"],
        vec!["plugin", "index"],
        vec!["plugin", "publish", "plugin-dir"],
        // §7.2 的 --no-probe 只属 add / upgrade：enable 不收这个开关（命令面是共用契约）。
        vec!["plugin", "enable", "helloworld", "--no-probe"],
    ] {
        let result = run(&argv);
        assert_eq!(result.code, 2, "{argv:?} → stderr: {}", result.stderr);
        assert!(
            result.stderr.contains("plugin.usage"),
            "{argv:?} 缺 plugin.usage：{}",
            result.stderr
        );
        assert!(
            result.stderr.contains("usage: rscordis"),
            "{argv:?} 的消息缺正确用法一行：{}",
            result.stderr
        );
    }
}

// 全局开关写在 `plugin` 之前或任意位置都认（clap 的 global）。

#[test]
fn global_switches_work_before_and_after_the_subcommand() {
    let temp = support::TempDir::new("cli-global");
    let home = temp.path().to_str().expect("utf8 temp path").to_owned();

    // 用还没接实现的 `plugin pack` 验开关位置（T4 起 `plugin list` 已实现、T6 起 `doctor` 已实现）。
    for argv in [
        vec![
            "--home",
            &home,
            "--json",
            "--offline",
            "--verbose",
            "plugin",
            "pack",
            "plugin-dir",
            "-o",
            "out.wasm",
        ],
        vec![
            "plugin",
            "pack",
            "plugin-dir",
            "-o",
            "out.wasm",
            "--home",
            &home,
            "--json",
            "--offline",
            "--verbose",
        ],
    ] {
        let result = run(&argv);
        assert_eq!(result.code, 2, "{argv:?} → stderr: {}", result.stderr);
        // `--json` 生效：失败写 stdout 的 schema 1 外壳，stderr 留空。
        assert!(
            result.stderr.is_empty(),
            "{argv:?} 的 --json 模式不该写 stderr：{}",
            result.stderr
        );
        let value: serde_json::Value =
            serde_json::from_str(&result.stdout).expect("stdout is a json envelope");
        assert_eq!(value["schema"], SCHEMA_VERSION);
        assert_eq!(value["command"], "pack");
        assert_eq!(value["ok"], false);
        assert_eq!(value["errors"][0]["code"], "plugin.usage");
        assert!(value["data"].is_object());
        assert!(value["findings"].is_array());
    }
}

#[test]
fn json_error_envelope_carries_schema_command_and_code() {
    let result = run(&["--json", "plugin", "pack", "plugin-dir", "-o", "out.wasm"]);
    assert_eq!(result.code, 2);
    assert!(result.stderr.is_empty(), "stderr: {}", result.stderr);
    let value: serde_json::Value = serde_json::from_str(&result.stdout).expect("json envelope");
    assert_eq!(value["schema"], SCHEMA_VERSION);
    assert_eq!(value["command"], "pack");
    assert_eq!(value["ok"], false);
    assert_eq!(value["errors"][0]["code"], "plugin.usage");
    let message = value["errors"][0]["message"]
        .as_str()
        .expect("message string");
    assert!(message.contains("usage: rscordis plugin pack"), "{message}");

    // 解析阶段就失败（未知子命令）也走同一张外壳，`command` 是 unknown。
    let unknown = run(&["--json", "frobnicate"]);
    assert_eq!(unknown.code, 2);
    let value: serde_json::Value = serde_json::from_str(&unknown.stdout).expect("json envelope");
    assert_eq!(value["schema"], SCHEMA_VERSION);
    assert_eq!(value["command"], "unknown");
    assert_eq!(value["errors"][0]["code"], "plugin.usage");
}

// 未实现的子命令在 T2 是「明确的 plugin.usage + 提示」，不是 panic 也不是静默成功。

#[test]
fn unimplemented_command_is_a_clear_usage_error_not_a_panic() {
    // T4 起 add / list / … 已实现、T5 upgrade、T6 doctor、T8 索引；还没接实现的是 pack / publish
    // （T10），拿它验「明确的 plugin.usage + 提示」。
    let result = run(&["plugin", "pack", "plugin-dir", "-o", "out.wasm"]);
    assert_eq!(result.code, 2);
    assert!(result.stderr.contains("plugin.usage"), "{}", result.stderr);
    assert!(
        result.stderr.contains("not available yet"),
        "{}",
        result.stderr
    );
    assert!(
        result
            .stderr
            .contains("usage: rscordis plugin pack <dir> -o <file>"),
        "{}",
        result.stderr
    );
    assert!(!result.stderr.contains("panicked"), "{}", result.stderr);
}

#[test]
fn command_table_covers_every_command_id_exactly_once() {
    assert_eq!(COMMAND_TABLE.len(), CommandId::ALL.len());
    for id in CommandId::ALL {
        let rows = COMMAND_TABLE.iter().filter(|entry| entry.id == *id).count();
        assert_eq!(rows, 1, "{id:?} 在 COMMAND_TABLE 里应恰好一行");
    }
    for id in REQUIRED_COMMANDS {
        assert!(CommandId::ALL.contains(id), "{id:?} 不在 CommandId::ALL 里");
    }
}

#[test]
fn parse_failures_pick_the_recognised_command_usage_line() {
    // 已知子命令缺必填参数：用该命令自己的 usage 行（不是根用法行）。
    let add = run(&["plugin", "add"]);
    assert_eq!(add.code, 2);
    assert!(add.stderr.contains("plugin.usage"), "{}", add.stderr);
    assert!(
        add.stderr
            .contains("usage: rscordis plugin add <spec> [--source <ref|path>]"),
        "{}",
        add.stderr
    );
    assert!(
        !add.stderr.contains("usage: rscordis [--home"),
        "不是根用法行：{}",
        add.stderr
    );

    let index_add = run(&["plugin", "index", "add"]);
    assert_eq!(index_add.code, 2);
    assert!(
        index_add
            .stderr
            .contains("usage: rscordis plugin index add <url> [--name <id>]"),
        "{}",
        index_add.stderr
    );

    let publish = run(&["plugin", "publish", "plugin-dir"]);
    assert_eq!(publish.code, 2);
    assert!(
        publish
            .stderr
            .contains("usage: rscordis plugin publish <dir|file> --ref <ref>"),
        "{}",
        publish.stderr
    );

    // --json 外壳的 command 字段同样按认出来的命令给。
    let json = run(&["--json", "plugin", "upgrade"]);
    assert_eq!(json.code, 2);
    let value: serde_json::Value = serde_json::from_str(&json.stdout).expect("json envelope");
    assert_eq!(value["command"], "upgrade");
    assert_eq!(value["errors"][0]["code"], "plugin.usage");
    let message = value["errors"][0]["message"]
        .as_str()
        .expect("message string");
    assert!(
        message.contains("usage: rscordis plugin upgrade"),
        "{message}"
    );

    // 认不出来的（未知子命令）仍退回根用法行。
    let unknown = run(&["plugin", "frobnicate"]);
    assert_eq!(unknown.code, 2);
    assert!(
        unknown.stderr.contains("usage: rscordis [--home"),
        "{}",
        unknown.stderr
    );
}
