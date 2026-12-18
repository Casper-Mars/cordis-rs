//! # hello plugin 示例（M1 卡 5；AC9「hello plugin 示例」）
//!
//! M1 的退出条件之一是「能写出一个 hello plugin 示例：声明依赖、提供服务、监听事件、卸载时
//! 清理」。这四件事各落在哪一段代码：
//!
//! | 四件事 | 在哪儿 | 怎么观察 |
//! | --- | --- | --- |
//! | 声明依赖 | [`HelloPlugin::inject`] 返回 `Inject::of(&["hello.formatter"])` | 依赖没到位时 fiber 停在 `Pending`，宿主补上依赖后自动收敛到 `Active` |
//! | 提供服务 | `apply` 里的 `ctx.provide(GREETER, ..)`（API-2） | 宿主 `root.get(&GREETER)` 读得到；卸载后读不到 |
//! | 监听事件 | `apply` 里的 `ctx.on(hello_ping(), Hook::plain(..))`（API-5） | `root.emit(..)` 之后 greeter 的计数 +1；卸载后 `event_hook_count_of(uid) == 0` |
//! | 卸载清理 | `apply` 里的 `ctx.effect("hello/transcript", ..)`（API-4）；`provide` 自己也是一条 effect | 卸载后 `fiber.effects()` 清空、清理闭包写下日志 |
//!
//! ## 怎么装载、怎么卸载、清理完了没
//!
//! 一条线走完（[`run`] 就是它，断言在 `crates/cordis-runtime/tests/hello.rs`）：
//!
//! 1. **建 Runtime**（API-9）：`Runtime::builder(RuntimeConfig::default()).build()` —— 一个
//!    tokio `current_thread` + 一个 `LocalSet`；`root_context()` 拿根上下文（它已经带着执行器
//!    注入点），`install_log_sink(..)` 装宿主自己的 sink（API-8 / API-11）。
//! 2. **装载**（API-3）：`root.plugin(HelloPlugin, ..)` 返回 `Fiber` 句柄并排好一次激活转移。
//!    转移跑在 Runtime 的 `LocalSet` 上，要靠 `handle.block_on(..)` 驱动 ——
//!    `handle.block_on(hello.await_settled())` 就是「等到这次激活收敛」。此刻依赖还没人提供，
//!    所以收敛到 `Pending`。
//! 3. **补依赖**：宿主 `root.provide(FORMATTER, ..)`（它本身是根 fiber 的一条 effect）→ 服务表
//!    通知 → hello 的 epoch 重算 → `handle.block_on(hello.await_settled())` 等到 `Active`。
//! 4. **触发一次事件**：`root.emit(&hello_ping(), Ping { who }, EventScope::Unfiltered)`（同步
//!    派发，监听挂着就立刻跑）。
//! 5. **卸载**（API-6）：`hello.dispose()` 是**异步清理** —— 先关注册门、再 LIFO 跑 effect 的
//!    清理、等异步清理跑完才就绪，所以同样要 `handle.block_on(hello.dispose())` 等它完成。
//! 6. **清理完了没**（[`Observation`] 里的三个判据）：
//!    - 事件监听：`root.event_hook_count_of(uid) == 0`（这个 fiber 名下的 hook 全摘了）；
//!    - effect：`fiber.effects()` 是空的（诊断树清空）**且**清理闭包真的写了日志
//!      （`hello/transcript cleaned`）—— 只看「树空了」证不清清理函数跑过；
//!    - 服务：`root.get(&GREETER).is_none()`（`ctx.provide` 的 disposer 把服务退出服务表）。
//!
//!    `uid` 要**卸载前**记下来：`Fiber::uid()` 在 dispose 之后就是 `None`（状态判定的第一条）。
//! 7. **关 Runtime**：`handle.block_on(handle.shutdown())` —— 根 fiber 的 effect 逆序卸载（宿主
//!    自己的 `hello.formatter` 也在这时被撤），返回时清理已经全部完成。
//!
//! 跑一下：`cargo run -p cordis-runtime --example hello`；断言：`cargo test -p cordis-runtime`。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::{
    Context, CordisError, Disposer, ErrorCode, Event, EventScope, FiberState, Hook, Inject,
    LocalBoxFuture, LogRecord, LogSink, Plugin, ServiceKey,
};
use cordis_runtime::{Runtime, RuntimeConfig};
use serde_json::Value;

/// 宿主提供的格式化服务：hello plugin 声明的依赖就是它（`hello.formatter`）。
#[derive(Debug)]
pub struct Formatter {
    /// 问候语的前缀。
    prefix: String,
}

impl Formatter {
    /// 造一个带前缀的格式化器。
    pub fn new(prefix: &str) -> Self {
        Self {
            prefix: prefix.to_owned(),
        }
    }

    /// 把一个人名变成一句问候。
    pub fn greet(&self, who: &str) -> String {
        format!("{prefix} {who}", prefix = self.prefix)
    }
}
/// `hello.formatter` 的服务键（API-2 的类型化服务键；名字是插件 ABI 的一部分）。
pub const FORMATTER: ServiceKey<Formatter> = ServiceKey::new("hello.formatter");

/// hello plugin 提供的服务：借宿主的 [Formatter] 问候，并记下问候过几次。
#[derive(Debug)]
pub struct Greeter {
    /// 宿主提供的格式化器（依赖到位才拿得到）。
    formatter: Rc<Formatter>,
    /// 已经问候过几次。
    greeted: Cell<u32>,
}

impl Greeter {
    /// 用宿主给的格式化器问候一个人，并记一次数。
    pub fn greet(&self, who: &str) -> String {
        self.greeted.set(self.greeted.get() + 1);
        self.formatter.greet(who)
    }

    /// 到目前为止问候了几次。
    pub fn greeted(&self) -> u32 {
        self.greeted.get()
    }
}

/// `hello.greeter` 的服务键。
pub const GREETER: ServiceKey<Greeter> = ServiceKey::new("hello.greeter");

/// 「问好」事件的载荷（事件名与参数类型一起构成插件的 ABI）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ping {
    /// 被问好的人。
    pub who: String,
}

/// 「问好」事件（Event<T> 是 Copy 的轻量描述符，用的时候现造一个）。
pub fn hello_ping() -> Event<Ping> {
    Event::new("hello/ping")
}
/// hello plugin：声明依赖、提供服务、监听事件、卸载清理（AC9）。
///
/// 配置类型取 Value（M1 的插件配置原文）；本示例不读配置项。
#[derive(Debug)]
pub struct HelloPlugin;

impl Plugin for HelloPlugin {
    type Config = Value;

    /// 插件身份（K7：按它复用运行记录；也是 `internal/plugin` 的名字）。
    fn name(&self) -> &str {
        "hello"
    }

    /// ① **声明依赖**：`hello.formatter` 没到位就不激活（停在 Pending，K3）。
    fn inject(&self) -> Inject {
        Inject::of(&["hello.formatter"])
    }

    /// 激活：取依赖 → 注册清理 effect → 提供服务 → 监听事件。
    ///
    /// 顺序是有意的：清理 effect 先注册，卸载时按 LIFO 它**最后**跑（那时服务与监听都已经退了）。
    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            // 依赖已经就绪（不到位不会走到 apply），但现在取不到就说明「声明的依赖」与实际不符 ——
            // 报出来，不静默半启动。
            let formatter = ctx.get(&FORMATTER).ok_or_else(|| {
                CordisError::new(
                    ErrorCode::Internal,
                    "hello: 声明的依赖 hello.formatter 在激活期取不到",
                )
            })?;
            let logger = ctx.logger("hello");

            // ④ **卸载清理**：这条 effect 的 disposer 在 fiber 卸载时逆序跑（K5）。
            //    清理闭包只强持 Logger（不是 Context / Fiber），不会凑出强环。
            let cleanup_logger = logger.clone();
            ctx.effect("hello/transcript", move |_scope| {
                Ok(Disposer::from_fn(move || {
                    cleanup_logger.info("effect hello/transcript cleaned");
                }))
            })?;

            // ② **提供服务**：provide 自己就是一条 effect —— 卸载时内核会把它从服务表里撤掉
            //    （并等依赖方清完）。返回的 disposer 直接丢掉即可：`Disposer` 没有 `impl Drop`，
            //    留着与丢掉都不改变退役时机（退役只由 fiber 卸载或主动 `dispose()` 触发）。
            let greeter = Rc::new(Greeter {
                formatter,
                greeted: Cell::new(0),
            });
            ctx.provide(GREETER, greeter.clone())?;

            // ③ **监听事件**：注册即一条 effect，dispose 之后总线里不留它（K9 的归属）。
            let listener_logger = logger.clone();
            let listener_greeter = greeter.clone();
            ctx.on(
                hello_ping(),
                Hook::plain(move |payload: &Ping| {
                    let line = listener_greeter.greet(&payload.who);
                    listener_logger.info(format!("event hello/ping -> {line}"));
                    Ok(())
                }),
            )?;

            logger.info("hello plugin applied");
            Ok(())
        })
    }
}
// ---------- 宿主侧的日志 sink ----------

/// 记录日志的 sink（宿主侧，API-8 的消费端）：示例用它把门面写下的消息收起来。
///
/// 生产宿主会换成自己的 exporter（M3）；M1 只有一个 sink，由 `Runtime::install_log_sink` 装
/// （它前面还有一道 `RuntimeConfig.log_level` 阈值）。
///
/// **这是仓库里第三份同类实现，是有意不复用**（不是漏看）：另外两份在
/// `crates/cordis-core/tests/support/mod.rs`（`RecordingSink`）与
/// `crates/cordis-runtime/tests/support/mod.rs`（`RecordingSink`）—— 它们是各 crate 的**测试脚手架**，
/// 只有 `#[cfg(test)]` 的测试 crate 看得见；示例是独立 crate，看不见 `tests/support`，也不该把
/// 测试脚手架从库里导出。示例要的是「宿主侧的消费端长什么样」，自带十几行更清楚。
#[derive(Debug, Default)]
pub struct RecordingSink {
    /// 收到的记录（按先后顺序）。
    records: RefCell<Vec<LogRecord>>,
}

impl RecordingSink {
    /// 造一个空 sink（放进 Rc 里，方便既交给 Runtime 又留给宿主自己读）。
    pub fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    /// 收到过的消息（按先后顺序）。
    pub fn messages(&self) -> Vec<String> {
        self.records
            .borrow()
            .iter()
            .map(|record| record.message.clone())
            .collect()
    }
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
    }
}
// ---------- 一次完整演示：装载 → 触发 → 卸载 → 观察 ----------

/// 一次演示跑完之后可观察到的结果：示例打印它，`tests/hello.rs` 断言它。
#[derive(Debug, PartialEq, Eq)]
pub struct Observation {
    /// 依赖没到位时 hello fiber 的状态（应为 Pending）。
    pub state_before_dependency: FiberState,
    /// 宿主补上依赖之后的状态（应为 Active）。
    pub state_after_dependency: FiberState,
    /// 激活期间这个 fiber 名下的 effect 条数（清理 effect + provide + 事件监听，共三条）。
    pub effects_while_active: usize,
    /// 激活期间这个 fiber 名下的事件监听数（只挂了一条 `hello/ping`）。
    pub hooks_while_active: usize,
    /// 触发一次事件之后 greeter 记下的问候次数（事件监听跑到一次就是 1）。
    pub greeted_after_emit: u32,
    /// 卸载之后 fiber 的状态（应为 Disposed）。
    pub state_after_dispose: FiberState,
    /// 卸载之后这个 fiber 名下的事件监听数（应为 0）。
    pub hooks_after_dispose: usize,
    /// 卸载之后的 effect 诊断树条目数（应为 0）。
    pub effects_after_dispose: usize,
    /// 卸载之后宿主提供的 `hello.formatter` 还在不在（应为 true：卸载只清 hello 自己的）。
    pub formatter_after_dispose: bool,
    /// 卸载之后 `hello.greeter` 还在不在服务表里（应为 false：provide 的 disposer 撤了它）。
    pub greeter_after_dispose: bool,
    /// 关掉 Runtime 之后 `hello.formatter` 还在不在（应为 false：根 fiber 的 effect 也逆序卸了）。
    pub formatter_after_shutdown: bool,
    /// 日志 sink 收到的全部消息（顺序即先后：装载 / 事件 / 清理）。
    pub log: Vec<String>,
}
/// 跑一次完整演示：建 Runtime → 装 hello plugin → 补依赖 → 触发事件 → 卸载 → 关 Runtime。
///
/// 返回的 [`Observation`] 是这次跑完的观察面；**断言写在 `tests/hello.rs`**，这里只走流程。
///
/// # Errors
///
/// 任一内核调用失败（`ctx.plugin` / `provide` / `emit` / `block_on`）在这里原样上抛；示例的
/// 两条硬前提「收敛的 fiber 一定有 uid」「激活后一定读得到它自己提供的服务」不成立时也报错。
pub fn run() -> Result<Observation, CordisError> {
    // 1) 建 Runtime（API-9）：单线程执行器 + 根上下文；日志 sink 装到 Runtime 上（API-8）。
    let runtime = Runtime::builder(RuntimeConfig::default()).build()?;
    let handle = runtime.handle();
    let root = runtime.root_context();
    let sink = RecordingSink::new();
    runtime.install_log_sink(sink.clone());

    // 2) 装载 hello plugin（API-3）：它声明了 hello.formatter，此刻还没人提供 → Pending。
    let hello = root.plugin(HelloPlugin, Value::Null)?;
    // 两个 `?`：外层是「驱动失败」（错线程 / Runtime 已经没了），内层是「这次激活自己失败」
    // （`await_settled` 重抛 fiber 的 error，K4）。
    handle.block_on(hello.await_settled())??;
    let state_before_dependency = hello.state();

    // 3) 宿主补上依赖服务（它也是根 fiber 的一条 effect）：DI 收敛 → hello 自动激活。
    //    返回的 Disposer 直接丢掉即可：`Disposer` 没有 `impl Drop`，丢弃它**不会**撤掉服务 ——
    //    只有主动 `dispose()` 才退役（`crates/cordis-core/src/effect.rs`）。宿主这里不主动撤，
    //    是要让 `shutdown()` 逆序清根 fiber 的 effect 时一起撤（见第 6 步的观察面）。
    let formatter = Rc::new(Formatter::new("hello"));
    let _ = root.provide(FORMATTER, formatter.clone())?;
    handle.block_on(hello.await_settled())??;
    let state_after_dependency = hello.state();

    // 观察面要先取下来：fiber 一 dispose，`uid()` 就变 None（状态判定的第一条）。
    let Some(uid) = hello.uid() else {
        return Err(CordisError::new(
            ErrorCode::Internal,
            "hello: 收敛之后 fiber 还没有 uid",
        ));
    };
    let effects_while_active = hello.effects().len();
    let hooks_while_active = root.event_hook_count_of(uid);

    // 4) 触发一次事件：监听挂着就立刻跑（emit 是同步派发，K8）。
    let greeter = root.get(&GREETER).ok_or_else(|| {
        CordisError::new(
            ErrorCode::Internal,
            "hello: 激活之后读不到它自己提供的 hello.greeter",
        )
    })?;
    root.emit(
        &hello_ping(),
        Ping {
            who: "world".to_owned(),
        },
        EventScope::Unfiltered,
    )?;
    let greeted_after_emit = greeter.greeted();
    drop(greeter);

    // 5) 卸载（API-6）：dispose() 等异步清理跑完才就绪，所以要 block_on 驱动。
    handle.block_on(hello.dispose())?;
    let state_after_dispose = hello.state();
    let hooks_after_dispose = root.event_hook_count_of(uid);
    let effects_after_dispose = hello.effects().len();
    let formatter_after_dispose = root.get(&FORMATTER).is_some();
    let greeter_after_dispose = root.get(&GREETER).is_some();

    // 6) 关 Runtime（API-9）：根 fiber 的 effect 逆序卸载，返回时清理已经全部完成。
    handle.block_on(handle.shutdown())?;
    let formatter_after_shutdown = root.get(&FORMATTER).is_some();
    let log = sink.messages();

    Ok(Observation {
        state_before_dependency,
        state_after_dependency,
        effects_while_active,
        hooks_while_active,
        greeted_after_emit,
        state_after_dispose,
        hooks_after_dispose,
        effects_after_dispose,
        formatter_after_dispose,
        greeter_after_dispose,
        formatter_after_shutdown,
        log,
    })
}

fn main() -> Result<(), CordisError> {
    let observed = run()?;
    println!("== hello plugin 示例 ==");
    println!(
        "依赖没到位 -> {:?}；宿主补上依赖 -> {:?}",
        observed.state_before_dependency, observed.state_after_dependency
    );
    println!(
        "激活期：effect {} 条、事件监听 {} 条；触发一次事件 -> 问候 {} 次",
        observed.effects_while_active, observed.hooks_while_active, observed.greeted_after_emit
    );
    println!(
        "卸载后 -> {:?}：effect {} 条、事件监听 {} 条；hello.greeter 还在={}",
        observed.state_after_dispose,
        observed.effects_after_dispose,
        observed.hooks_after_dispose,
        observed.greeter_after_dispose
    );
    println!(
        "卸载后 hello.formatter 还在={}；关掉 Runtime 之后 hello.formatter 还在={}",
        observed.formatter_after_dispose, observed.formatter_after_shutdown
    );
    println!("日志 sink 收到 {} 条：", observed.log.len());
    for line in &observed.log {
        println!("  - {line}");
    }
    Ok(())
}
