//! # event_guest —— M4 / T7 的事件桥示例插件（插件 → 宿主 / 宿主 → 插件两个方向）
//!
//! 清单：`subscribe: [hello/ping]`（宿主事件 → guest）、`emit: [hello/pong]`（guest → 宿主总线）、
//! `capabilities: [log, event]`（`event` → world import `events-in`，`subscribe` 非空 → export `on-events`）。
//!
//! | 做什么 | 驱动用例（`crates/cordis-wasm/tests/events.rs`） |
//! | --- | --- |
//! | 收到 `hello/ping(v)` 写一条日志 `ping v [tag]`（宿主事件 → guest，W-06） | `w_m4_03_host_event_reaches_guests_in_registration_order_...` |
//! | 配置 `reply: true`：收到 ping 后 `Ctx::emit::<HelloPong>` 回一条 `reply-{v}`（guest → 宿主，W-07） | 同上 + W-08 的同实例重入用例 |
//! | 配置 `emit_on_start: "…"`：`start` 里就发一条 `hello/pong`（guest 主动发事件） | W-07 / guest emit 的错误路径用例 |
//! | 配置 `runtime_subscribe: true`：收到事件后在运行期调 `Ctx::on`，把返回的「需重新激活」写进日志 | `w_m4_03_runtime_subscription_is_rejected_with_reactivation_error` |
//!
//! 只依赖 `cordis-plugin-sdk`（AC-10）：配置是宿主 entry 的原始 JSON 文本，这里用最朴素的字符串
//! 读法（不引 `serde`；`Config::parse` 需要 serde 派生时由插件作者自己加依赖）。

use cordis_plugin_sdk::{Config, Ctx, HelloPing, HelloPong, Plugin};

/// 从配置的 JSON 文本里读一个字符串字段（`{"tag": "A"}` → `"A"`）。
fn json_string(config: &Config, key: &str) -> Option<String> {
    let raw = config.raw();
    let needle = format!("\"{key}\"");
    let start = raw.find(&needle)? + needle.len();
    let rest = &raw[start..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

/// 从配置的 JSON 文本里读一个布尔字段（缺省 / 不是 `true` 都算 false）。
fn json_bool(config: &Config, key: &str) -> bool {
    let raw = config.raw();
    let needle = format!("\"{key}\"");
    let Some(start) = raw.find(&needle) else {
        return false;
    };
    let rest = &raw[start + needle.len()..];
    let Some(colon) = rest.find(':') else {
        return false;
    };
    rest[colon + 1..].trim_start().starts_with("true")
}

/// 事件桥示例插件本体（`hello/ping` 的订阅者 + `hello/pong` 的发送者）。
#[derive(Debug, Default)]
pub struct EventGuest {
    /// 日志里的标签（用例区分多个实例：`[A]` / `[B]`）。
    tag: String,
    /// 收到 ping 就发一条 `reply-{v}` 的 pong（W-07 / W-08 的驱动）。
    reply: bool,
    /// 收到事件后在**运行期**试一次 `Ctx::on`（应当被拒、记下错误串：AC3 / 不做运行期动态订阅）。
    runtime_subscribe: bool,
    /// `start` 里就发一条 pong（guest 主动发事件）。
    emit_on_start: Option<String>,
}

impl Plugin for EventGuest {
    /// 解析配置（可选 JSON 对象：`tag` / `reply` / `runtime_subscribe` / `emit_on_start`）。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        self.tag = json_string(&config, "tag").unwrap_or_else(|| "event-guest".to_owned());
        self.reply = json_bool(&config, "reply");
        self.runtime_subscribe = json_bool(&config, "runtime_subscribe");
        self.emit_on_start = json_string(&config, "emit_on_start");
        ctx.log("event-guest")
            .info(&format!("phase configure [{}]", self.tag));
        Ok(())
    }

    /// 启动：先可选地发一条 pong（`emit_on_start`），再登记 `hello/ping` 的静态订阅（激活期）。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        let ctx = *ctx;
        ctx.log("event-guest")
            .info(&format!("phase start [{}]", self.tag));
        if let Some(text) = self.emit_on_start.clone() {
            match ctx.emit::<HelloPong>(text.clone()) {
                Ok(()) => ctx
                    .log("event-guest")
                    .info(&format!("emitted on start: {text} [{}]", self.tag)),
                Err(error) => ctx
                    .log("event-guest")
                    .error(&format!("emit failed: {error} [{}]", self.tag)),
            }
        }

        let tag = self.tag.clone();
        let reply = self.reply;
        let runtime_subscribe = self.runtime_subscribe;
        ctx.on::<HelloPing>(move |value: u32| {
            ctx.log("event-guest")
                .info(&format!("ping {value} [{tag}]"));
            if reply {
                let text = format!("reply-{value}");
                match ctx.emit::<HelloPong>(text) {
                    Ok(()) => ctx
                        .log("event-guest")
                        .info(&format!("replied {value} [{tag}]")),
                    Err(error) => ctx
                        .log("event-guest")
                        .error(&format!("emit failed: {error} [{tag}]")),
                }
            }
            if runtime_subscribe {
                // 运行期订阅（不做动态订阅）：返回「需重新激活」的错误，不 panic、不静默。
                match ctx.on::<HelloPing>(|_| {}) {
                    Ok(()) => ctx
                        .log("event-guest")
                        .info(&format!("runtime subscribe accepted [{tag}]")),
                    Err(error) => ctx
                        .log("event-guest")
                        .info(&format!("runtime subscribe rejected: {error} [{tag}]")),
                }
            }
        })?;
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("event-guest")
            .info(&format!("phase stop [{}]", self.tag));
    }
}

cordis_plugin_sdk::export_plugin!(EventGuest);
