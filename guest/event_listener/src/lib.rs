//! # event_listener —— M4 / T7 的事件桥示例插件（只订阅、不发事件）
//!
//! 清单 `subscribe: [hello/ping, hello/pong]`、`capabilities: [log]`（没有 `event` 能力 ⇒ 不 import
//! `events-in`，只 export `on-events`）。`start` 里登记两个静态订阅：收到 `hello/ping(v)` 写
//! `ping v [tag]`、收到 `hello/pong(text)` 写 `pong text [tag]`。
//!
//! 它在用例里是「**另一个 guest 监听者**」（W-07：guest 发的事件，宿主监听者与另一个 guest 监听者
//! 各收到一条）与「注册序」的第二位（W-06）。

use cordis_plugin_sdk::{Config, Ctx, HelloPing, HelloPong, Plugin};

/// 从配置的 JSON 文本里读 `tag` 字符串字段（不引 serde；同 event_guest 的写法）。
fn tag_of(config: &Config) -> String {
    let raw = config.raw();
    let needle = "\"tag\"";
    let Some(start) = raw.find(needle) else {
        return "event-listener".to_owned();
    };
    let rest = &raw[start + needle.len()..];
    let Some(colon) = rest.find(':') else {
        return "event-listener".to_owned();
    };
    let rest = rest[colon + 1..].trim_start();
    let Some(rest) = rest.strip_prefix('"') else {
        return "event-listener".to_owned();
    };
    match rest.find('"') {
        Some(end) => rest[..end].to_owned(),
        None => "event-listener".to_owned(),
    }
}

/// 事件监听示例插件本体（两个宿主事件的订阅者）。
#[derive(Debug, Default)]
pub struct EventListener {
    /// 日志里的标签（用例区分多个实例）。
    tag: String,
}

impl Plugin for EventListener {
    /// 解析配置（可选 JSON 对象：`tag`）。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        self.tag = tag_of(&config);
        ctx.log("event-listener")
            .info(&format!("phase configure [{}]", self.tag));
        Ok(())
    }

    /// 启动：登记两个静态订阅（激活期；清单里声明过才收得到）。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        let ctx = *ctx;
        ctx.log("event-listener")
            .info(&format!("phase start [{}]", self.tag));
        let tag = self.tag.clone();
        ctx.on::<HelloPing>(move |value: u32| {
            ctx.log("event-listener")
                .info(&format!("ping {value} [{tag}]"));
        })?;
        let tag = self.tag.clone();
        ctx.on::<HelloPong>(move |text: String| {
            ctx.log("event-listener")
                .info(&format!("pong {text} [{tag}]"));
        })?;
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("event-listener")
            .info(&format!("phase stop [{}]", self.tag));
    }
}

cordis_plugin_sdk::export_plugin!(EventListener);
