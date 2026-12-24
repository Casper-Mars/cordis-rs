//! 命令分发表（M5 方案 §7.1）：**唯一一张表**。
//!
//! 拆解计划 §4 第 1 条：这张表由 T2 建，T3–T10 各自在 [`dispatch`] 里把自己的那一支换成实现，
//! **只追加、不重排、不改别人的分支**；合的顺序按 T 号。`COMMAND_TABLE` 是 §7.1 命令面的对账表
//! （用例按它逐条走一遍），改表要连同用例一起改。
//!
//! 未接实现的分支返回 `plugin.usage`（退出 2）：不静默成功，也不 panic。T3 起 `Host` 那一支接上了
//! 宿主接线（[crate::host::run]：无子命令起宿主，§5.5 的十步）。

use std::ffi::OsString;

use crate::cli::{Cli, Command, PluginCommand};
use crate::error::{self, CliError};

/// §7.1 命令面的稳定标识（表里的行）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandId {
    /// `rscordis`（无子命令）：起宿主（§5.5，T3 接线）。
    Host,
    /// `rscordis plugin add <spec>`（七条必需之一）。
    PluginAdd,
    /// `rscordis plugin remove <name>[@<ver>]`（七条必需之一）。
    PluginRemove,
    /// `rscordis plugin upgrade <name>[@<ver>]`（七条必需之一）。
    PluginUpgrade,
    /// `rscordis plugin list`（七条必需之一）。
    PluginList,
    /// `rscordis plugin enable <name>`（七条必需之一）。
    PluginEnable,
    /// `rscordis plugin disable <name>`（七条必需之一）。
    PluginDisable,
    /// `rscordis plugin doctor [--fast]`（七条必需之一）。
    PluginDoctor,
    /// `rscordis plugin search <query>`（支撑：索引读取入口）。
    PluginSearch,
    /// `rscordis plugin info <name>[@<ver>]`（支撑）。
    PluginInfo,
    /// `rscordis plugin index add <url> [--name <id>]`（支撑：索引源管理）。
    IndexAdd,
    /// `rscordis plugin index remove <id>`（支撑：索引源管理）。
    IndexRemove,
    /// `rscordis plugin index list`（支撑：索引源管理）。
    IndexList,
    /// `rscordis plugin pack <dir> -o <file>`（支撑：发布侧）。
    Pack,
    /// `rscordis plugin publish <dir|file> --ref <ref>`（支撑：发布侧）。
    Publish,
}

/// 一条 §7.1 命令：名字、`--json` 外壳里的 `command` 字段、正确用法一行、是不是七条必需之一。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandEntry {
    /// 稳定标识。
    pub id: CommandId,
    /// 人读的命令名（`plugin add` / `rscordis` / `plugin index add` …）。
    pub name: &'static str,
    /// `--json` 外壳的 `command` 字段（§7.2 的命令名：`add` / `list` / `index add` …）。
    pub command: &'static str,
    /// 正确用法一行（`plugin.usage` 的消息里带它）。
    pub usage: &'static str,
    /// 是否七条必需子命令之一（`add / remove / upgrade / list / enable / disable / doctor`）。
    pub required: bool,
}

/// §7.1 的命令面（宿主 + 七条必需 + 五条支撑面，共 15 行）。**只追加、不重排**。
pub const COMMAND_TABLE: &[CommandEntry] = &[
    CommandEntry {
        id: CommandId::Host,
        name: "rscordis",
        command: "host",
        usage: "rscordis [--home <dir>] [--json] [--offline] [--verbose]",
        required: false,
    },
    CommandEntry {
        id: CommandId::PluginAdd,
        name: "plugin add",
        command: "add",
        usage: "rscordis plugin add <spec> [--source <ref|path>] [--registry <host>] [--vendor] [--yes] [--no-probe]",
        required: true,
    },
    CommandEntry {
        id: CommandId::PluginRemove,
        name: "plugin remove",
        command: "remove",
        usage: "rscordis plugin remove <name>[@<version>] [--force]",
        required: true,
    },
    CommandEntry {
        id: CommandId::PluginUpgrade,
        name: "plugin upgrade",
        command: "upgrade",
        usage: "rscordis plugin upgrade <name>[@<version>] [--rollback] [--source <ref|path>] [--registry <host>] [--vendor] [--yes] [--no-probe]",
        required: true,
    },
    CommandEntry {
        id: CommandId::PluginList,
        name: "plugin list",
        command: "list",
        usage: "rscordis plugin list",
        required: true,
    },
    CommandEntry {
        id: CommandId::PluginEnable,
        name: "plugin enable",
        command: "enable",
        usage: "rscordis plugin enable <name>",
        required: true,
    },
    CommandEntry {
        id: CommandId::PluginDisable,
        name: "plugin disable",
        command: "disable",
        usage: "rscordis plugin disable <name>",
        required: true,
    },
    CommandEntry {
        id: CommandId::PluginDoctor,
        name: "plugin doctor",
        command: "doctor",
        usage: "rscordis plugin doctor [--fast]",
        required: true,
    },
    CommandEntry {
        id: CommandId::PluginSearch,
        name: "plugin search",
        command: "search",
        usage: "rscordis plugin search <query>",
        required: false,
    },
    CommandEntry {
        id: CommandId::PluginInfo,
        name: "plugin info",
        command: "info",
        usage: "rscordis plugin info <name>[@<version>]",
        required: false,
    },
    CommandEntry {
        id: CommandId::IndexAdd,
        name: "plugin index add",
        command: "index add",
        usage: "rscordis plugin index add <url> [--name <id>] [--insecure-http]",
        required: false,
    },
    CommandEntry {
        id: CommandId::IndexRemove,
        name: "plugin index remove",
        command: "index remove",
        usage: "rscordis plugin index remove <id>",
        required: false,
    },
    CommandEntry {
        id: CommandId::IndexList,
        name: "plugin index list",
        command: "index list",
        usage: "rscordis plugin index list",
        required: false,
    },
    CommandEntry {
        id: CommandId::Pack,
        name: "plugin pack",
        command: "pack",
        usage: "rscordis plugin pack <dir> -o <file>",
        required: false,
    },
    CommandEntry {
        id: CommandId::Publish,
        name: "plugin publish",
        command: "publish",
        usage: "rscordis plugin publish <dir|file> --ref <ref>",
        required: false,
    },
];

impl CommandId {
    /// **全部**命令标识（表要把它逐条覆盖掉、每条恰好一行：`COMMAND_TABLE.len() == CommandId::ALL.len()`
    /// 且每个 id 在表里出现一次；用例 `command_table_covers_every_command_id_exactly_once` 断这条）。
    ///
    /// 新增命令时两处一起加（枚举变体 + 这里的列表 + `COMMAND_TABLE` 一行）。
    pub const ALL: &'static [CommandId] = &[
        CommandId::Host,
        CommandId::PluginAdd,
        CommandId::PluginRemove,
        CommandId::PluginUpgrade,
        CommandId::PluginList,
        CommandId::PluginEnable,
        CommandId::PluginDisable,
        CommandId::PluginDoctor,
        CommandId::PluginSearch,
        CommandId::PluginInfo,
        CommandId::IndexAdd,
        CommandId::IndexRemove,
        CommandId::IndexList,
        CommandId::Pack,
        CommandId::Publish,
    ];
}

/// 七条必需子命令的标识（需求第 2 章：`add / remove / upgrade / list / enable / disable / doctor`）。
pub const REQUIRED_COMMANDS: &[CommandId] = &[
    CommandId::PluginAdd,
    CommandId::PluginRemove,
    CommandId::PluginUpgrade,
    CommandId::PluginList,
    CommandId::PluginEnable,
    CommandId::PluginDisable,
    CommandId::PluginDoctor,
];

/// 按标识取表里的那一行。
///
/// 表的覆盖由用例 `command_table_covers_every_command_id_exactly_once` 兜住（[CommandId::ALL] 的每个 id
/// 在表里恰好一行），所以 `find` 不会落空；落空时退回第一行只是为了不 panic（不是行为承诺）。
pub fn entry_of(id: CommandId) -> &'static CommandEntry {
    COMMAND_TABLE
        .iter()
        .find(|entry| entry.id == id)
        .unwrap_or(&COMMAND_TABLE[0])
}

/// 解析后的 CLI → 表里的那一行。
pub fn command_of(cli: &Cli) -> &'static CommandEntry {
    entry_of(command_id_of(cli))
}

fn command_id_of(cli: &Cli) -> CommandId {
    match &cli.command {
        None => CommandId::Host,
        Some(Command::Plugin(plugin)) => match &plugin.command {
            PluginCommand::Add(_) => CommandId::PluginAdd,
            PluginCommand::Remove(_) => CommandId::PluginRemove,
            PluginCommand::Upgrade(_) => CommandId::PluginUpgrade,
            PluginCommand::List => CommandId::PluginList,
            PluginCommand::Enable(_) => CommandId::PluginEnable,
            PluginCommand::Disable(_) => CommandId::PluginDisable,
            PluginCommand::Doctor(_) => CommandId::PluginDoctor,
            PluginCommand::Search(_) => CommandId::PluginSearch,
            PluginCommand::Info(_) => CommandId::PluginInfo,
            PluginCommand::Index(index) => match &index.command {
                crate::cli::IndexCommand::Add { .. } => CommandId::IndexAdd,
                crate::cli::IndexCommand::Remove { .. } => CommandId::IndexRemove,
                crate::cli::IndexCommand::List => CommandId::IndexList,
            },
            PluginCommand::Pack(_) => CommandId::Pack,
            PluginCommand::Publish(_) => CommandId::Publish,
        },
    }
}

/// 分发：把解析出来的 CLI 送到表里对应的分支；成功时返回这条命令该给的退出码（一般 0；
/// 用户取消确认时是 1，§7.2）。
///
/// 还没接实现的分支返回 `plugin.usage`（退出 2，消息带正确用法一行并说明还没实现）——
/// 不静默成功、不 panic。后续卡只把自己的那一支换成实现（读 `cli` 的参数、拿 `cli.global` 的开关），
/// **不重排、不改别人的分支**。`Host` 那一支（T3）已接上 [crate::host::run]；
/// T4 接上 `add` / `remove` / `enable` / `disable` / `list`（[crate::lifecycle]）；
/// T5 接上 `upgrade` / `upgrade --rollback`（[crate::lifecycle::upgrade]）；
/// T8 接上 `search` / `info` / `index add|remove|list`（[crate::index_cli]）；
/// T10 接上 `pack` / `publish`（[crate::publish]）。
pub fn dispatch(cli: &Cli) -> Result<u8, CliError> {
    match &cli.command {
        None => {
            // T3：宿主接线（无子命令起宿主，§5.5）：按启动十步起宿主、等信号关停。
            crate::host::run(&cli.global).map(|()| 0)
        }
        Some(Command::Plugin(plugin)) => match &plugin.command {
            // T4：本地生命周期（§8.1 / §8.3 / §8.4 / §8.5）。
            PluginCommand::Add(args) => crate::lifecycle::add::run(&cli.global, args),
            PluginCommand::Remove(args) => crate::lifecycle::remove::run(&cli.global, args),
            PluginCommand::List => crate::lifecycle::list::run(&cli.global),
            PluginCommand::Enable(args) => crate::lifecycle::enable::run(&cli.global, args),
            PluginCommand::Disable(args) => crate::lifecycle::disable::run(&cli.global, args),
            // T5：升级与回滚（§8.2 / §6.6）。
            PluginCommand::Upgrade(args) => crate::lifecycle::upgrade::run(&cli.global, args),
            // T8：索引与检索（§6.4 / §8.7）：index add/remove/list、search、info。
            PluginCommand::Search(args) => crate::index_cli::run_search(&cli.global, args),
            PluginCommand::Info(args) => crate::index_cli::run_info(&cli.global, args),
            PluginCommand::Index(args) => crate::index_cli::run_index(&cli.global, args),
            // T10：发布侧（§8.8）——把清单嵌进组件产出单个 .wasm；wkg oci push 推组件并打印索引条目。
            PluginCommand::Pack(args) => crate::publish::run_pack(&cli.global, args),
            PluginCommand::Publish(args) => crate::publish::run_publish(&cli.global, args),
            // 还没接实现的分支（T6）。
            PluginCommand::Doctor(_) => not_yet(command_of(cli)),
        },
    }
}

/// 「这条命令还没实现」：`plugin.usage`（退出 2），消息里带正确用法一行。
fn not_yet(entry: &CommandEntry) -> Result<u8, CliError> {
    Err(error::not_implemented(entry.usage, entry.name))
}

/// 从原始 argv 里认「用户想调的那条命令」：**解析失败时**用它挑那条命令自己的 usage 行与 `--json`
/// 外壳的 `command` 字段（认不出返回 `None`，调用方退回根用法行 / `"unknown"`）。
///
/// 启发式（只看 token，不重新解析参数）：找 `plugin` 之后的第一个子命令词；`index` 再找它的子命令词。
/// 旗标的取值（如 `--home dir` 的 `dir`）若冒出来当子命令词、认不出就返回 `None`——宁可退回根用法行，
/// 也不猜错命令。
pub fn match_invocation(args: &[OsString]) -> Option<&'static CommandEntry> {
    let position = args.iter().position(|arg| arg.as_os_str() == "plugin")?;
    let mut tokens = args[position + 1..]
        .iter()
        .filter(|arg| !arg.to_string_lossy().starts_with('-'))
        .map(|arg| arg.to_string_lossy().into_owned());
    let first = tokens.next()?;
    let id = match first.as_str() {
        "add" => CommandId::PluginAdd,
        "remove" => CommandId::PluginRemove,
        "upgrade" => CommandId::PluginUpgrade,
        "list" => CommandId::PluginList,
        "enable" => CommandId::PluginEnable,
        "disable" => CommandId::PluginDisable,
        "doctor" => CommandId::PluginDoctor,
        "search" => CommandId::PluginSearch,
        "info" => CommandId::PluginInfo,
        "pack" => CommandId::Pack,
        "publish" => CommandId::Publish,
        "index" => match tokens.next()?.as_str() {
            "add" => CommandId::IndexAdd,
            "remove" => CommandId::IndexRemove,
            "list" => CommandId::IndexList,
            _ => return None,
        },
        _ => return None,
    };
    Some(entry_of(id))
}
