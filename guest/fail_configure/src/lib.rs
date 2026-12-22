//! # fail_configure —— 最小的失败插件（W-03）
//!
//! `configure` 返回 `Err`：宿主在 `apply` 的第二段拿到 guest 给的错误 → `apply` 返回 `Err` →
//! fiber 落 `Failed`，`fiber.error()` 可读（消息里带 guest 给的那句话与插件名）。
//!
//! 它不登记清理：这一份只是把「配置非法」这条路走到头。

use cordis_plugin_sdk::{Config, Ctx, Plugin};

/// configure 永远失败的那个最小插件。
#[derive(Debug, Default)]
pub struct FailConfigure;

impl Plugin for FailConfigure {
    /// 第一段照常走一遍（宿主侧能观察到 init 到了）。
    fn init(&mut self, ctx: &Ctx) {
        ctx.log("fail-configure").info("phase init");
    }

    /// 第二段：永远返回配置非法（宿主把它带到 `Failed` 与 `fiber.error()`）。
    fn configure(&mut self, ctx: &Ctx, _config: Config) -> Result<(), String> {
        ctx.log("fail-configure").info("phase configure");
        Err("config is never valid for fail-configure".to_owned())
    }

    /// 第三段：走不到（第二段已经失败）。
    fn start(&mut self, _ctx: &Ctx) -> Result<(), String> {
        Ok(())
    }
}

cordis_plugin_sdk::export_plugin!(FailConfigure);
