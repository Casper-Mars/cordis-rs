//! # rscordis
//!
//! Cordis V4 的**插件分发与市场链路**（M5）的宿主与插件管理 CLI：既是宿主二进制（`rscordis` 无子命令，
//! §5.5 / T3 接线），也带插件管理子命令（`rscordis plugin …`，§7.1）。
//!
//! 本 crate 落地的面：
//!
//! - [`cli`]：命令面骨架（全局开关 `--home` / `--json` / `--offline` / `--verbose` / `--version`，
//!   `plugin` 子命令组的参数表按 §7.1 / §7.2 一次列全）；
//! - [`commands`]：**唯一一张命令分发表**（[`commands::COMMAND_TABLE`] + [`commands::dispatch`]）——
//!   拆解计划 §4 第 1 条：T3–T10 只往表里追加分支、不重排；十五行在 T10 合入后全部接上了实现；
//! - [`host`]：**宿主接线**（T3 / §5.5 的启动十步）——`rscordis` 无子命令起宿主：两条 `cordis:include`
//!   根（`user` → `cordis.yaml`、`managed` → `plugins.yaml`）、`StoreResolver` 按名解析（§5.4）、
//!   契约面（D-M5-17：空事件表、无服务绑定表、`dynamic_services = false`、`auto_tick = Some(5ms)`、
//!   `label = "wasm"`）、启动清单日志、信号关停（`shutdown_timeout(5s)`）、坏 entry 隔离；
//! - [`error`]：§7.3 的 `plugin.*` 码表与退出码映射（**不进** `cordis_core::ErrorCode`，D-M5-20），
//!   `StoreError` 原样转译；消息里「必须包含」的东西由构造函数兜住；
//! - [`tools`]：`wkg` 适配器（§7.4）——[`tools::Transport`]（`pull` / `push`）、[`tools::ToolError`]
//!   （`Missing` / `VersionUnsupported` / `Failed` / `Timeout`）与 §7.3 转译表；工具查找走
//!   `CORDIS_WKG`（绝对路径）否则 `PATH`，**不下载、不捆绑**工具；超时 120 s 默认、可注入；
//! - [`resolve`]：`<spec>` 的来源解析顺序（§7.1 表 1–10 行，逐行实现与用例），结果带来源 kind
//!   （`local` / `vendor` / `registry`）与 `offline` 标记位；
//! - [`index`]：索引查询接缝（`IndexLookup` / `LocalIndex`）与读取管线 `load_indexes`（抓取 / 缓存 /
//!   `stale` / `plugin.index_invalid` 报码；`digest` 只做预检）；
//! - [`index_fetch`]：索引抓取（`ureq` + rustls 的 https、`file://` 与本地路径；`http://` 需
//!   `--insecure-http`；超时 10 s、重试 1 次；URL → 源 id 派生）；
//! - [`index_cli`]：`search` / `info` / `index add|remove|list`（§8.7；人读 + `--json`）；
//! - [`doctor`]：`doctor` 自查（T6 / §8.6 / §10.3）—— D1–D16 全量、只报不改、不启动插件；`--fast` 跳 D6
//!   的逐个编译；`--json` 的 `data` 按 §7.2（`home / findings[] / tools{wkg} / lock_version`）；`ok` =
//!   退出码 0；有错误级 finding → 退出码 8；空数据报「无可检查项」退出 0；
//! - [`output`]：`--json` 外壳（schema 1）的失败形态与 `doctor` 的 `findings` 外壳；
//! - [`publish`]：发布侧（T10 / §8.8）——`pack`（读目录 → 载荷摘要 → 静态校验 → 末尾纯追加
//!   `cordis.manifest` 段 → 单个 `.wasm`）与 `publish`（`wkg oci push` + 打印可直接贴进索引的
//!   `index_entry`；**索引登记是发布者的事**，本命令不上传索引、没有 `--sign`）。
//!
//! ## 边界（T3 不做的事）
//!
//! - 安装事务 / 写 entries / 探针在 T4（[crate::lifecycle]）；registry 来源的拉包在 T7 的 `add` 里经
//!   `wkg oci pull`（[crate::tools]）完成；索引抓取在 T8（[crate::index_fetch] / [crate::index]）；
//!   自查在 T6（[crate::doctor]：D1–D16 只报不改、不自动修复、不启动插件）；发布侧在 T10（[crate::publish]）；
//!   vendored 来源在 T9（`--vendor` + `<home>/vendor/vendor.lock`，整文件摘要与载荷摘要两侧校验）；
//!   本 crate 不实现 OCI 协议、不读凭据；`--offline` 下不碰任何需要网络的路径（也不抓索引）。
//! - **不加事件表 / 服务绑定**：本期 `rscordis` 不提供任何宿主事件与宿主自定义服务（D-M5-17）。
//! - 数据层（home 布局 / 锁 / 条目 / 包段 / 摘要 / 结构检查）只有一份实现，在 `cordis-plugin-store`；
//!   本 crate 只消费，不在别处另开一份。
//! - 索引数据面（`index.json` v1 容错解析、`index-sources.yaml` 读写、缓存读写与年龄）只有一份实现，
//!   在 `cordis-plugin-store::index`；本 crate 只做抓取与编排，不另开一份解析。
//! - **凭证**：不读、不存、不打印 `wkg` 的配置（`wkg config` / docker config 归 `wkg`）。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
// 命令面只做参数解析与分发，不碰裸指针。
#![forbid(unsafe_code)]

use std::ffi::OsString;

pub mod cli;
pub mod commands;
pub mod doctor;
pub mod error;
pub mod host;
pub mod index;
pub mod index_cli;
pub mod index_fetch;
pub mod lifecycle;
pub mod output;
pub mod probe;
pub mod publish;
pub mod resolve;
pub mod tools;

pub use error::CliError;

use cli::GlobalFlags;

/// 跑一次 CLI：返回进程退出码（§7.3 的固定表）。
///
/// - `--help` / `--version`：文本写 stdout，退出 0；
/// - 用法错（未知子命令 / 缺必填参数）：`plugin.usage`，退出 2（`--json` 时 stdout 给 schema 1 的外壳）；
/// - 其余错误：按码查表（[`error::exit_code_for`]）。
pub fn run_cli<I, T>(args: I) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    // 解析失败时还拿不到 Cli，先在原始 argv 里看有没有 --json / --verbose（外层退出码与外壳要一致）。
    let wants_json = args.iter().any(|arg| arg.as_os_str() == "--json");
    let wants_verbose = args.iter().any(|arg| arg.as_os_str() == "--verbose");
    match cli::parse_args(&args) {
        Ok(cli::ParseOutcome::Info(text)) => {
            print!("{text}");
            0
        }
        Ok(cli::ParseOutcome::Parsed(cli)) => match commands::dispatch(&cli) {
            // 成功返回这一条命令该给的退出码（一般 0；用户取消确认时是 1，§7.2）。
            Ok(code) => code,
            Err(error) => {
                let command = commands::command_of(&cli).command;
                report(&cli.global, command, &error);
                error.exit_code()
            }
        },
        Err(error) => {
            // 解析失败时按已认出来的命令给 JSON 外壳的 command 字段（认不出是 unknown）；
            // usage 行已在 cli::parse_args 里用同一条匹配选好。
            let command = commands::match_invocation(&args)
                .map(|entry| entry.command)
                .unwrap_or("unknown");
            report_raw(wants_json, wants_verbose, command, &error);
            error.exit_code()
        }
    }
}

/// 按全局开关报告一个错误：`--json` 走 stdout 外壳，否则写 stderr（`--verbose` 加原始输出）。
fn report(global: &GlobalFlags, command: &str, error: &CliError) {
    report_raw(global.json, global.verbose, command, error);
}

fn report_raw(json: bool, verbose: bool, command: &str, error: &CliError) {
    if json {
        println!("{}", output::json_error(command, error));
        return;
    }
    eprintln!("[error] {}: {}", error.code(), error.message());
    if verbose {
        if let Some(detail) = error.detail() {
            eprintln!("{detail}");
        }
    }
}
