//! 命令面（M5 方案 §7.1 / §7.2）：全局开关 + `plugin` 子命令组。
//!
//! T2 **只定形骨架**：参数表按 §7.1 / §7.2 一次列全（后续卡往自己的分支里加参数与实现），
//! 分发在 [crate::commands] 那一张表里。全局开关按 clap 的 `global` 写，放在 `plugin` 之前或任意
//! 位置都认：`--home <dir>`、`--json`、`--offline`、`--verbose`、`--version`（T8 加 `--insecure-http`：
//! 放行 `http://` 索引源，内网用，§5.7）。

use std::ffi::OsString;
use std::path::PathBuf;

use clap::error::ErrorKind;
use clap::{Args, Parser, Subcommand};

use crate::error::{self, CliError};

/// 根用法一行（`plugin.usage` 的消息里带它）。
pub const ROOT_USAGE: &str =
    "rscordis [--home <dir>] [--json] [--offline] [--verbose] [--version] <plugin <command> ...>";

/// `rscordis`：宿主 + 插件管理 CLI（M5）。不带子命令 = 起宿主（T3 接线）。
#[derive(Debug, Parser)]
#[command(
    name = "rscordis",
    version,
    about = "Cordis V4 插件分发与市场链路（M5）的宿主与插件管理 CLI",
    propagate_version = true
)]
pub struct Cli {
    /// 全局开关（写在 `plugin` 之前或任意位置都认）。
    #[command(flatten)]
    pub global: GlobalFlags,
    /// 子命令；不给就是起宿主（`rscordis` 无子命令，§7.1）。
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// 全局开关（§7.1；clap 的 `global`，任意位置都认）。
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct GlobalFlags {
    /// 宿主 home 目录（`--home` > `CORDIS_HOME` > `$HOME/.cordis`）。
    #[arg(long, global = true, value_name = "DIR")]
    pub home: Option<PathBuf>,
    /// 机器面输出：stdout 走 JSON 外壳（schema 1，§7.2）。
    #[arg(long, global = true)]
    pub json: bool,
    /// 禁止一切网络动作（不调 `wkg` 拉包、不抓索引）。
    #[arg(long, global = true)]
    pub offline: bool,
    /// 打印工具原始输出与文件路径细节（§10.1）。
    #[arg(long, global = true)]
    pub verbose: bool,
    /// 放行 `http://` 索引源（内网用；默认拒，§5.7）。
    #[arg(long, global = true)]
    pub insecure_http: bool,
}

/// 顶层子命令。
#[derive(Debug, Subcommand)]
pub enum Command {
    /// 插件管理子命令组（`rscordis plugin <command>`）。
    Plugin(PluginArgs),
}

/// `plugin` 子命令组。
#[derive(Debug, Args)]
pub struct PluginArgs {
    /// 具体子命令（§7.1 的命令面）。
    #[command(subcommand)]
    pub command: PluginCommand,
}

/// `rscordis plugin <command>` 的十二条（七条必需 + 五条支撑面）。
#[derive(Debug, Subcommand)]
pub enum PluginCommand {
    /// 装 + 校验 + 落盘 + 探针 + 启用（§8.1）。
    Add(AddArgs),
    /// 卸载（三处清干净，§8.3）。
    Remove(RemoveArgs),
    /// 升级 / 换版本 / `--rollback`（§8.2）。
    Upgrade(UpgradeArgs),
    /// 列已装、当前版本、启停、失败原因（§8.5）。
    List,
    /// 启用（探针后写 entry，§8.4）。
    Enable(EnableArgs),
    /// 停用（改 entry 的 `disabled`，§8.4）。
    Disable(DisableArgs),
    /// 自查（只报不改；`--fast` 跳 D6 的逐个编译，§8.6）。
    Doctor(DoctorArgs),
    /// 索引检索（§8.7）。
    Search(SearchArgs),
    /// 元数据 / 版本列表 / 来源 / 兼容范围（§8.7）。
    Info(InfoArgs),
    /// 索引源管理（`add` / `remove` / `list`，§8.7）。
    Index(IndexArgs),
    /// 把清单嵌进组件，产出单个 `.wasm`（§8.8）。
    Pack(PackArgs),
    /// `wkg oci push` 推组件；打印索引条目（§8.8）。
    Publish(PublishArgs),
}

/// `plugin add <spec>` 的参数（§7.2）。
#[derive(Debug, Args)]
pub struct AddArgs {
    /// 来源规格：本地路径 / `file:<path>` / OCI ref / `<name>[@<version>]`（§7.1 的解析顺序）。
    pub spec: String,
    /// 显式来源（OCI ref 或本地路径）。
    #[arg(long, value_name = "REF|PATH")]
    pub source: Option<String>,
    /// 缺省 registry（覆盖 `host.yaml` 的默认 registry）。
    #[arg(long, value_name = "HOST")]
    pub registry: Option<String>,
    /// 从 `<home>/vendor` 装。
    #[arg(long)]
    pub vendor: bool,
    /// 跳过确认（非 TTY 下的唯一合法方式）。
    #[arg(long)]
    pub yes: bool,
    /// 跳过探针（仍做静态校验）。
    #[arg(long)]
    pub no_probe: bool,
}

/// `plugin remove <name>[@<version>]` 的参数（§7.1 / §8.3）。
#[derive(Debug, Args)]
pub struct RemoveArgs {
    /// 插件名（可带 `@<version>`）。
    pub name: String,
    /// 删 `active` 那个版本时要带它（`active` 退到 `previous` 或清空；§8.3）。
    #[arg(long)]
    pub force: bool,
}

/// `plugin upgrade <name>[@<version>]` 的参数（§7.2）。
#[derive(Debug, Args)]
pub struct UpgradeArgs {
    /// 插件名（可带 `@<version>`）。
    pub name: String,
    /// 回滚到上一版（`previous` 指针，§8.2）。
    #[arg(long)]
    pub rollback: bool,
    /// 显式来源（OCI ref 或本地路径）。
    #[arg(long, value_name = "REF|PATH")]
    pub source: Option<String>,
    /// 缺省 registry（覆盖 `host.yaml` 的默认 registry）。
    #[arg(long, value_name = "HOST")]
    pub registry: Option<String>,
    /// 从 `<home>/vendor` 装。
    #[arg(long)]
    pub vendor: bool,
    /// 跳过确认。
    #[arg(long)]
    pub yes: bool,
    /// 跳过探针（仍做静态校验）。
    #[arg(long)]
    pub no_probe: bool,
}

/// `plugin enable <name>` 的参数（§8.4）。
///
/// **没有** `--no-probe`：§7.2 的 `--no-probe` 只属 `add` / `upgrade`；`enable` 先探针、失败退出 6
/// （D-M5-07）。命令面是 T3–T10 共用的契约，不留非规格开关。
#[derive(Debug, Args)]
pub struct EnableArgs {
    /// 插件名。
    pub name: String,
}

/// `plugin disable <name>` 的参数（§8.4）。
#[derive(Debug, Args)]
pub struct DisableArgs {
    /// 插件名。
    pub name: String,
}

/// `plugin doctor [--fast]` 的参数（§8.6）。
#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// 跳过 D6 的逐个编译（只做结构、摘要与条目检查）。
    #[arg(long)]
    pub fast: bool,
}

/// `plugin search <query>` 的参数（§8.7）。
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// 检索词（名字 / 描述子串）。
    pub query: String,
}

/// `plugin info <name>[@<version>]` 的参数（§8.7）。
#[derive(Debug, Args)]
pub struct InfoArgs {
    /// 插件名（可带 `@<version>`）。
    pub name: String,
}

/// `plugin index add|remove|list` 的参数（§8.7）。
#[derive(Debug, Args)]
pub struct IndexArgs {
    /// 索引源动作。
    #[command(subcommand)]
    pub command: IndexCommand,
}

/// 索引源动作（§8.7）。
#[derive(Debug, Subcommand)]
pub enum IndexCommand {
    /// 加一个索引源（写 `index-sources.yaml`）。
    Add {
        /// 索引地址（`https://`、`file://` 或本地路径）。
        url: String,
        /// 索引源 id（缺省从 URL 派生）。
        #[arg(long, value_name = "ID")]
        name: Option<String>,
    },
    /// 删一个索引源。
    Remove {
        /// 索引源 id。
        id: String,
    },
    /// 列索引源。
    List,
}

/// `plugin pack <dir> -o <file>` 的参数（§8.8）。
#[derive(Debug, Args)]
pub struct PackArgs {
    /// 插件目录（含清单与组件）。
    pub dir: PathBuf,
    /// 产出的单个 `.wasm` 组件。
    #[arg(short = 'o', long = "output", value_name = "FILE")]
    pub output: PathBuf,
}

/// `plugin publish <dir|file> --ref <ref>` 的参数（§8.8）。
#[derive(Debug, Args)]
pub struct PublishArgs {
    /// 插件目录或打包好的单文件组件。
    pub path: String,
    /// 推到的 OCI ref。
    #[arg(long = "ref", value_name = "REF")]
    pub reference: String,
}

/// 解析命令行之后的两条出路：真命令，或 `--help` / `--version` 的文本。
#[derive(Debug)]
pub enum ParseOutcome {
    /// 要执行的命令。
    Parsed(Cli),
    /// `--help` / `--version` 的文本（写 stdout，退出 0）。
    Info(String),
}

/// 解析 argv：`--help` / `--version` 走 [`ParseOutcome::Info`]（退出 0）；
/// 其余解析错（未知子命令、缺必填参数……）一律 `plugin.usage`（退出 2）。
///
/// 解析失败时按已认出来的前几个 token 选那条命令**自己的** usage 行（[crate::commands::match_invocation]），
/// 认不出才退回 [`ROOT_USAGE`]。
pub fn parse_args(args: &[OsString]) -> Result<ParseOutcome, CliError> {
    match Cli::try_parse_from(args.iter().cloned()) {
        Ok(cli) => Ok(ParseOutcome::Parsed(cli)),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            Ok(ParseOutcome::Info(error.render().to_string()))
        }
        Err(error) => {
            let usage = crate::commands::match_invocation(args)
                .map(|entry| entry.usage)
                .unwrap_or(ROOT_USAGE);
            Err(error::usage_error(usage, error.render().to_string()))
        }
    }
}
