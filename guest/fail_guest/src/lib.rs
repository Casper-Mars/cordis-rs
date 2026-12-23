//! # fail_guest —— M4 / T8 的四类失败夹具（W-M4-06 / W-M4-07 / AC-05 / AC-06 / AC-07）
//!
//! 一个组件、按配置（宿主 entry 的原始值，JSON）驱动几种会失败的行为 —— 四类失败里的「超限」与
//! 「崩溃」都从这里出：
//!
//! | 配置 | 行为 | 宿主观测到的码 |
//! | --- | --- | --- |
//! | 空 / `{}` | 健康：登记一条清理、订阅两个示例事件、排一条远期定时器 | — |
//! | `{"trap":"start"}` | `start` 里 panic | `wasm.trap`（激活期） |
//! | `{"trap":"timer"}` | 周期回调（`on-timer`）里 panic | `wasm.trap`（运行期，§8.5） |
//! | `{"trap":"event"}` | 两个示例事件的回调（`on-event`）里 panic（**并排一条每 100ms 的定时器**：
//!   「故障之后那个 every 有没有被取消」的用例要靠它） | `wasm.trap`（运行期，§8.5） |
//! | `{"emit":"pong"}` | 收到 `hello/ping` 就回发一条 `hello/pong`（**guest → guest 嵌套派发**：宿主 → guest A →
//!   A 的 `events-in::emit` → guest B 的 `on-event`） | — |
//! | `{"spin":N}` | `start` 里打 N 条日志再返回（烧 fuel / 等 epoch） | `wasm.limit_fuel` / `wasm.limit_time` |
//! | `{"alloc":N}` | `start` 里分配 N 字节（线性内存涨过限额） | `wasm.limit_memory` |
//!
//! 配置的读法是最简字符串匹配（与 `timer_guest` 的 `trap_every`、`dyn_provider` 的 `trap` 同一个写法）：
//! 本夹具的 JSON 形状只有这几种，不值得为它引一个 serde 派生。

use std::cell::Cell;

use cordis_plugin_sdk::{Config, Ctx, HelloPing, HelloPong, Plugin};

thread_local! {
    /// `on-timer` 回调里要不要 trap（运行期定时器故障的开关）。
    static TIMER_TRAP: Cell<bool> = const { Cell::new(false) };
    /// `on-event` 回调里要不要 trap（运行期事件故障的开关）。
    static EVENT_TRAP: Cell<bool> = const { Cell::new(false) };
    /// 收到 `hello/ping` 时要不要回发 `hello/pong`（嵌套派发那一发）。
    static EMIT_PONG: Cell<bool> = const { Cell::new(false) };
}

/// 配置选出来的那一种行为。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Behaviour {
    /// 健康：登记清理、订阅事件、排一条 60s 的远期定时器（卸载残留用例的正面）。
    #[default]
    Healthy,
    /// `start` 里 panic（激活期的崩溃）。
    TrapStart,
    /// 周期回调里 panic（运行期 `on-timer` 的崩溃）。
    TrapTimer,
    /// 事件回调里 panic（运行期 `on-event` 的崩溃；另排一条 every 供「故障后有没有取消」的断言）。
    TrapEvent,
    /// 收到 `hello/ping` 就回发 `hello/pong`（嵌套派发：别的 guest 在它的回调里再派发一次）。
    EmitPong,
    /// `start` 里打 N 条日志（烧 fuel / 等 epoch 到期的载荷）。
    Spin(u64),
    /// `start` 里分配 N 字节（线性内存涨过限额）。
    Alloc(u64),
}

/// 从配置正文挑出行为（最简匹配；空 / `null` → 健康）。
fn behaviour(raw: &str) -> Behaviour {
    let flat = raw.replace(' ', "");
    if flat.contains("\"trap\":\"start\"") {
        return Behaviour::TrapStart;
    }
    if flat.contains("\"trap\":\"timer\"") {
        return Behaviour::TrapTimer;
    }
    if flat.contains("\"trap\":\"event\"") {
        return Behaviour::TrapEvent;
    }
    if flat.contains("\"emit\":\"pong\"") {
        return Behaviour::EmitPong;
    }
    if let Some(count) = number(&flat, "spin") {
        return Behaviour::Spin(count);
    }
    if let Some(bytes) = number(&flat, "alloc") {
        return Behaviour::Alloc(bytes);
    }
    Behaviour::Healthy
}

/// 取 `"<key>":<十进制整数>` 里的那个数；没有 / 不是数字回 `None`。
fn number(flat: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\":");
    let start = flat.find(&needle)? + needle.len();
    let digits: String = flat[start..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// 四类失败夹具插件本体。
#[derive(Debug, Default)]
pub struct FailGuest {
    /// 配置选出来的行为（`configure` 记下、`start` 用）。
    behaviour: Behaviour,
}

impl Plugin for FailGuest {
    /// 解析配置：选行为、把几个开关落进回调表要读的地方。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        self.behaviour = behaviour(config.raw());
        EVENT_TRAP.with(|flag| flag.set(self.behaviour == Behaviour::TrapEvent));
        TIMER_TRAP.with(|flag| flag.set(self.behaviour == Behaviour::TrapTimer));
        EMIT_PONG.with(|flag| flag.set(self.behaviour == Behaviour::EmitPong));
        ctx.log("fail-guest").info("phase configure");
        Ok(())
    }

    /// 启动：先登记可观察的东西（一条清理 / 两条事件订阅），再按行为做那件会失败的事。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("fail-guest").info("phase start");
        let ctx = *ctx;
        ctx.effect("fail-guest/cleanup", move || {
            ctx.log("fail-guest").info("cleanup ran");
        });

        // hello/ping：`{"trap":"event"}` 时 panic；`{"emit":"pong"}` 时回发一条 hello/pong。
        let ping_ctx = ctx;
        ctx.on::<HelloPing>(move |value: u32| {
            if EVENT_TRAP.with(Cell::get) {
                panic!("fail-guest on-event trapped on purpose");
            }
            if EMIT_PONG.with(Cell::get) {
                let _ = ping_ctx.emit::<HelloPong>(format!("pong-{value}"));
            }
            ping_ctx
                .log("fail-guest")
                .info(&format!("event hello/ping {value}"));
        })?;

        // hello/pong：`{"trap":"event"}` 时 panic（**嵌套派发**就落在这一支上）。
        let pong_ctx = ctx;
        ctx.on::<HelloPong>(move |text: String| {
            if EVENT_TRAP.with(Cell::get) {
                panic!("fail-guest on-event trapped on purpose");
            }
            pong_ctx
                .log("fail-guest")
                .info(&format!("event hello/pong {text}"));
        })?;

        match self.behaviour {
            Behaviour::Healthy => {
                ctx.timer().after(60_000, || {});
                ctx.log("fail-guest").info("healthy");
            }
            Behaviour::TrapStart => {
                panic!("fail-guest trapped on purpose in start");
            }
            Behaviour::TrapTimer => {
                ctx.timer().every(100, || {
                    if TIMER_TRAP.with(Cell::get) {
                        panic!("fail-guest on-timer trapped on purpose");
                    }
                });
                ctx.log("fail-guest").info("armed timer trap");
            }
            Behaviour::TrapEvent => {
                // 事件回调里会 panic；**同时排一条每 100ms 的定时器** —— 故障之后它必须被摘表 / 取消
                // （否则 every 会往一个进不去的实例上每周期空转）。
                ctx.timer().every(100, || {});
                ctx.log("fail-guest").info("armed event trap");
            }
            Behaviour::EmitPong => {
                ctx.log("fail-guest").info("armed pong reply");
            }
            Behaviour::Spin(count) => {
                for index in 0..count {
                    ctx.log("fail-guest").info(&format!("spin i={index}"));
                }
                ctx.log("fail-guest").info("spin done");
            }
            Behaviour::Alloc(bytes) => {
                let mut buffer = vec![0u8; bytes as usize];
                for byte in buffer.iter_mut() {
                    *byte = 1;
                }
                ctx.log("fail-guest")
                    .info(&format!("allocated {} bytes", buffer.len()));
            }
        }
        Ok(())
    }

    /// 卸载：记一条阶段记录。
    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("fail-guest").info("phase stop");
    }
}

cordis_plugin_sdk::export_plugin!(FailGuest);
