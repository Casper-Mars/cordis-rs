//! # hello —— M4 的最小垂直切片示例插件（AC-12 的底本）
//!
//! 只依赖 `cordis-plugin-sdk`（AC-10）。它做三件事，正好对应本卡的三条判定：
//!
//! | 做什么 | 落点 | 判定 |
//! | --- | --- | --- |
//! | **四阶段 + 记录**：四个阶段各写一条日志（`phase init` / `phase configure` / `phase start` / `phase stop`） | 四个 trait 方法 | AC-01（W-M4-01） |
//! | **日志走宿主**：`start` 里的 helloworld 经 `cordis:plugin/logs` 发出去 | `ctx.log("hello").info("helloworld")` | AC-12（W-M4-12） |
//! | **三条清理**：`start` 里登记 a / b / c，卸载时逆注册序各跑一次 | 三次 `ctx.effect(..)` | AC-04（W-M4-04） |
//!
//! 配置是空的：`configure` 里 `config.parse::<()>()` 把宿主 entry 的空配置（JSON null）解析成 `()`，
//! 解析失败会让宿主把它判成 `Failed`（W-03 的另一半在 `guest/fail_configure`）。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// 三条清理的标签（注册序 a → b → c；卸载时按内核 LIFO 跑 c → b → a）。
const CLEANUP_LABELS: [(&str, &str); 3] = [
    ("hello/a", "cleanup a"),
    ("hello/b", "cleanup b"),
    ("hello/c", "cleanup c"),
];

/// hello 插件本体（无状态；阶段记录与清理都写到宿主日志里）。
#[derive(Debug, Default)]
pub struct Hello;

impl Plugin for Hello {
    /// 第一段：实例化之后立刻调，记一条 `phase init`。
    fn init(&mut self, ctx: &Ctx) {
        ctx.log("hello").info("phase init");
    }

    /// 第二段：解析空配置（宿主 entry 没写 config → JSON null → `()`），记一条 `phase configure`。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;
        ctx.log("hello").info("phase configure");
        Ok(())
    }

    /// 第三段：记 `phase start`、输出 helloworld、登记三条清理（a → b → c）。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("hello").info("phase start");
        ctx.log("hello").info("helloworld");
        for (label, tag) in CLEANUP_LABELS {
            let ctx = *ctx;
            ctx.effect(label, move || {
                ctx.log("hello").info(tag);
            });
        }
        Ok(())
    }

    /// 第四段：卸载时记 `phase stop`（宿主先调 guest 的 stop，再逐条跑清理回调）。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("hello").info("phase stop");
    }
}

// 把四阶段接到 `cordis:plugin` 的导出上（world 与胶水由 build.rs 按清单 capabilities 生成）。
cordis_plugin_sdk::export_plugin!(Hello);
