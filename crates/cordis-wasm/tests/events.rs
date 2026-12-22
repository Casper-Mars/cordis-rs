//! M4 / T7 的事件双向桥用例（W-M4-03 / W-06 / W-07 / W-08 / W-09 / AC-03 / AC-04）。
//!
//! | 用例 | 判定（AC / W 行） | 判据 |
//! | --- | --- | --- |
//! | `w_m4_03_host_event_reaches_guests_in_registration_order_and_guest_emit_reaches_host_and_another_guest` | AC1（W-06 / W-07 / W-09） | 宿主 `emit(hello/ping 7)` → 宿主监听者（注册在前 / 在后各一条）与两个 guest 监听者按**注册序**各收到一次：`host ping → guest A ping → host pong（A 收到 ping 后回发的 reply-7）→ guest B pong → guest A replied → guest B ping → 后注册的宿主监听者`；guest 的 `emit` → 宿主监听者与**另一个 guest 监听者**各收到一条；卸载后 guest 不再收到 |
//! | `w_m4_03_guest_listeners_are_plain_and_do_not_join_serial_bail_or_waterfall` | AC1 的边界（W-07：只支持 plain 监听） | guest 的 hook 是 plain：`emit` 到得了 guest；`bail` / `serial` 返回 `None`、`waterfall` 返回终端值，三者都**不**把事件送进 guest（不参与返回值协商，不是 bug） |
//! | `w_m4_03_runtime_subscription_is_rejected_with_a_reactivation_error` | AC3（不做运行期动态订阅） | guest 在事件回调（运行期）里调 `Ctx::on` → 返回错误串（含事件名与 `reactivate the plugin`），没有注册成功；再 emit 一次原 handler 仍只跑一次 |
//! | `w_m4_03_same_instance_reentry_is_queued_fifo_and_drained_before_the_outermost_bridge_returns` | AC4（W-08 / D-M4-04） | 宿主监听者（hello/pong）回头再发两条 hello/ping（目标 guest 此刻正在 on-event 调用里）→ 不嵌套：ping 7 的 `replied 7` 之后才轮到 ping 8；FIFO：8 在 9 前；且宿主这一次 `emit` 返回时 8 / 9 都已跑完（最外层桥接返回前 drain） |
//! | `w_m4_03_manifest_and_component_checks_reject_before_load` | AC2（装载前校验） | 订阅名不在事件表 / 事件表为空 → 加载前拒（`wasm.interface_missing`）；`subscribe` 非空但没导出 `on-events` → 拒；`emit` 非空但没 import `events-in` → 拒；两份事件夹具正面对照能装 |
//! | `w_m4_03_guest_emit_errors_are_returned_to_the_guest` | AC1 的错误路径（W-07 的 `result<_, string>`） | 事件表行没带载荷类型 / 变体不在事件表 → guest 的 `Ctx::emit` 拿到 `Err(String)`（含 `wasm.interface_missing` 与事件名），guest 把它写进日志 |
//! | `w_m4_03_misbound_event_table_row_is_rejected_before_load` | major 1（`HostPayload::VARIANT`） | `u32` 绑到声明为 `hello-zap` 的行上（`u32` 只会编出 `hello-ping`）→ 加载前拒 `wasm.interface_missing`（消息给事件名、声明的分支、载荷类型实际编出的分支）；修前这张表能过 `load`、订阅后会静默把 `HelloPing` 投到 `hello-ping` |
//! | `w_m4_03_event_drain_stops_at_the_limit_and_drops_the_rest` | major 2（drain 上限 `MAX_EVENT_DRAIN`） | 自触发环（guest `reply: true` + 无条件回发 `hello/ping` 的宿主 `hello/pong` 监听者）：宿主一次 `emit` 返回、guest 收到 1 + `MAX_EVENT_DRAIN` 条 ping、记一条 `drain_limit=64 dropped=1` 的 error、超限后的 ping 不投递；修前这个环不终止 |
//! | `w_m4_03_duplicate_manifest_events_are_rejected_as_manifest_error` | minor 2（清单去重） | `subscribe: [hello/ping, hello/ping]` / `emit: [hello/pong, hello/pong]` → 加载前拒 `wasm.manifest`（消息指出字段与事件名、`more than once`）；修前会挂两条 hook、guest 的 `on-event` 被调两次 |
//! | `w_m4_03_duplicate_variant_rows_are_rejected_before_load` | 复审 minor 1（①′ 整表变体唯一） | 两行**各自自洽**却绑到同一分支 `hello-pong`（`hello/pong` 与 `hello/pong2` 都 `String`）→ 加载前拒 `wasm.interface_missing`（消息列出两个事件名与分支名）；修前能过 `load`、宿主 → guest 会把 `hello-pong` 静默投进 guest |
//! | `w_m4_03_ambiguous_variant_in_event_table_is_reported_to_the_guest` | minor 1（变体歧义，绕过校验的入口） | 两行绑到同一分支：`event_by_variant` 回 `None`（不再静默取字典序第一行）、`events_for_variant` 回两行；走 `load` 在加载前就被拒；走 `WasmHost::factory`（绕过校验）时 guest 的 `emit` 拿到 `ErrorCode::Internal` 前缀的歧义错误串（列出候选事件名） |
//! | `w_m4_03_event_queue_full_drops_new_events_with_one_error` | 复审 minor 2（队列上限 `queue_limit`） | 宿主 `hello/pong` 监听者一次回发 `MAX_EVENT_DRAIN + 1` 条 `hello/ping`（比待投队列上限多 1）：前 64 条排队、第 65 条丢弃并**只记一条** `queue_limit=64` 的 error；宿主 `emit` 返回 `Ok`；guest 收到 1 + 64 条 ping（被丢的那条没进 guest） |
//! | `w_m4_03_event_table_binds_the_two_example_events_with_payload_types` | AC5（§6.4 / §7.1 的事件表） | `bind_event!` 带载荷类型的两行：名字 ↔ 变体分支 ↔ `EventPayload` 双向；`Contract::event_by_variant` 按分支查回；没带载荷类型的行 → 订阅时（激活期）拒 `wasm.interface_missing` |
//!
//! 被测件是真组件：`guest/event_guest`（`subscribe: [hello/ping]`、`emit: [hello/pong]`、`capabilities: [log, event]`）
//! 与 `guest/event_listener`（`subscribe: [hello/ping, hello/pong]`、`emit: []`、`capabilities: [log]`），按
//! `wasm32-wasip2` 编出来的 wasm；fixture 取 `crates/cordis-wasm/tests/fixtures/{event-guest,event-listener}/`。
//! 宿主侧事件表用 `bind_event!` 的两行示例事件（`hello/ping` ↔ `hello-ping` ↔ `u32`；`hello/pong` ↔
//! `hello-pong` ↔ `String`）；宿主监听者经内核 `ctx.on` / `ctx.emit` 注册与派发（原生口径，W-06）。

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{
    Context, CordisError, ErrorCode, Event, EventScope, Fiber, FiberState, Hook, LogRecord, LogSink,
};
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::resolve::PluginFactory;
use cordis_wasm::{
    bind_event, Contract, EventPayload, HostEvent, Manifest, WasmConfig, WasmHost, WasmResolver,
    MAX_EVENT_DRAIN,
};
use serde_json::Value;

// 事件表的两行示例事件（§6.4 / §7.1）：事件名 ↔ WIT 变体分支 ↔ 宿主载荷类型。
bind_event!(pub HELLO_PING: "hello/ping" => "hello-ping": u32);
bind_event!(pub HELLO_PONG: "hello/pong" => "hello-pong": String);

/// `guest/event_guest`：订阅 hello/ping、发 hello/pong（发）。
const EVENT_GUEST_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/event-guest/manifest.yaml"
));
const EVENT_GUEST_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/event-guest/event_guest.wasm"
));

/// `guest/event_listener`：只订阅两个事件（听；另一个 guest 监听者）。
const EVENT_LISTENER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/event-listener/manifest.yaml"
));
const EVENT_LISTENER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/event-listener/event_listener.wasm"
));

/// `guest/hello`：只 import logs / effects、不导出 on-events、不 import events-in（装载前校验的负例）。
const HELLO_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/hello/manifest.yaml"
));
const HELLO_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/hello/hello.wasm"
));

/// `hello/ping` 的内核事件描述符（宿主载荷 u32）。
fn ping() -> Event<u32> {
    Event::new("hello/ping")
}

/// `hello/pong` 的内核事件描述符（宿主载荷 String）。
fn pong() -> Event<String> {
    Event::new("hello/pong")
}

/// 最小的单线程驱动（同 timers.rs 的写法）。
fn block_on<F: Future>(fut: F) -> F::Output {
    let waker: &Waker = Waker::noop();
    let mut cx = TaskContext::from_waker(waker);
    let mut fut = Box::pin(fut);
    for _ in 0..10_000 {
        if let Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
            return value;
        }
    }
    panic!("block_on: the future did not settle within 10000 polls");
}

/// 内存日志 sink（guest 回调与宿主监听者都写它，按记录顺序断言事件顺序）。
#[derive(Debug, Default)]
struct RecordingSink {
    records: RefCell<Vec<LogRecord>>,
}

impl RecordingSink {
    fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    /// 按记录顺序挑出正文含任一 needle 的行（所有事件断言都走它：顺序与内容一起比）。
    fn matching(&self, needles: &[&str]) -> Vec<String> {
        self.records
            .borrow()
            .iter()
            .filter(|record| needles.iter().any(|needle| record.message.contains(needle)))
            .map(|record| record.message.clone())
            .collect()
    }

    /// 正文含 needle 的记录条数（「各收到一条」）。
    fn count_matching(&self, needle: &str) -> usize {
        self.records
            .borrow()
            .iter()
            .filter(|record| record.message.contains(needle))
            .count()
    }
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
    }
}

/// 一次装配现场：根上下文 + `WasmHost` + 事件表契约 + 内存日志 sink。
struct Harness {
    sink: Rc<RecordingSink>,
    host: Rc<WasmHost>,
    root: Context,
    contract: Rc<Contract>,
}

impl Harness {
    /// 标准契约：两行示例事件都带载荷类型（事件桥可用）。
    fn new() -> Self {
        let contract = Rc::new(
            Contract::builder()
                .event(HELLO_PING)
                .event(HELLO_PONG)
                .build(),
        );
        Self::with_contract_rc(contract)
    }

    /// 自定义契约（空事件表 / 没带载荷类型的行 / 变体对不上的行）。
    fn with_contract(contract: Contract) -> Self {
        Self::with_contract_rc(Rc::new(contract))
    }

    fn with_contract_rc(contract: Rc<Contract>) -> Self {
        let sink = RecordingSink::new();
        let root = Context::root();
        root.install_log_sink(sink.clone());
        let host = WasmHost::new(WasmConfig::default());
        Self {
            sink,
            host,
            root,
            contract,
        }
    }

    /// 把一份 fixture 装进 `MemoryFileStore` 并走 `WasmResolver::load`（加载前校验在这里发生）。
    fn load_fixture(
        &self,
        dir: &str,
        manifest: &str,
        entry: &str,
        wasm: &[u8],
    ) -> Result<Rc<cordis_wasm::WasmPluginFactory>, CordisError> {
        let store = Rc::new(MemoryFileStore::new());
        store.set_file(format!("/plugins/{dir}/manifest.yaml"), manifest);
        store.set_file_bytes(format!("/plugins/{dir}/{entry}"), wasm.to_vec());
        let resolver: Rc<WasmResolver> = self.host.resolver(store, Rc::clone(&self.contract));
        resolver.load(&format!("/plugins/{dir}"))
    }

    /// 装一只插件并等它收敛到 `Active`。
    fn spawn_fixture(
        &self,
        dir: &str,
        manifest: &str,
        entry: &str,
        wasm: &[u8],
        config: Value,
    ) -> Fiber {
        let factory = self
            .load_fixture(dir, manifest, entry, wasm)
            .expect("fixture 要能解析（加载前校验通过）");
        let fiber = factory.spawn(&self.root, config).expect("spawn 插件");
        let _ = block_on(fiber.await_settled());
        assert_eq!(
            fiber.state(),
            FiberState::Active,
            "{dir} 要激活成功（error: {:?}）",
            fiber.error()
        );
        fiber
    }

    /// 装一只 `event_guest`（订阅 hello/ping、发 hello/pong）：`tag` 进日志，`extra` 是额外配置。
    fn spawn_event_guest(&self, tag: &str, extra: Value) -> Fiber {
        let mut config = serde_json::Map::new();
        config.insert("tag".to_string(), Value::String(tag.to_owned()));
        if let Value::Object(extra) = extra {
            for (key, value) in extra {
                config.insert(key, value);
            }
        }
        self.spawn_fixture(
            "event-guest",
            EVENT_GUEST_MANIFEST,
            "event_guest.wasm",
            EVENT_GUEST_WASM,
            Value::Object(config),
        )
    }

    /// 装一只 `event_listener`（只订阅 hello/ping 与 hello/pong，不发事件）。
    fn spawn_event_listener(&self, tag: &str) -> Fiber {
        self.spawn_fixture(
            "event-listener",
            EVENT_LISTENER_MANIFEST,
            "event_listener.wasm",
            EVENT_LISTENER_WASM,
            serde_json::json!({ "tag": tag }),
        )
    }
}

/// 把 fiber 卸掉（`dispose` 是异步清理，要驱动）。
fn dispose(fiber: &Fiber) {
    block_on(fiber.dispose());
}

/// AC1（W-06 / W-07 / W-09）：宿主 `emit` → 两个 guest 监听者按**注册序**各收到一次；guest 的 `emit`
/// → 宿主监听者与**另一个 guest 监听者**各收到一条；同步派发（宿主 `emit` 返回时 guest 已经跑完）。
///
/// 判的是**顺序**：宿主监听者注册在前 / 在 B 之后各一条，guest A 的 hook 在 B 的前面（spawn 顺序 =
/// 注册顺序），所以期望序列同时钉住「宿主管线按注册序、不按宿主 / guest 分组」。
#[test]
fn w_m4_03_host_event_reaches_guests_in_registration_order_and_guest_emit_reaches_host_and_another_guest(
) {
    let harness = Harness::new();
    let root = &harness.root;
    let logger = root.logger("test");

    // 注册序：宿主 H_ping（先）→ A 的 hello/ping hook → B 的 hello/ping hook → 宿主 H_ping2（后）。
    let first = logger.clone();
    root.on(
        ping(),
        Hook::plain(move |value: &u32| {
            first.info(format!("host ping {value} (first)"));
            Ok(())
        }),
    )
    .expect("注册第一个宿主监听者");
    // hello/pong 的宿主监听者：在 guest 之前注册（pong 的 guest 监听者只有 B）。
    let on_pong = logger.clone();
    root.on(
        pong(),
        Hook::plain(move |text: &String| {
            on_pong.info(format!("host pong {text}"));
            Ok(())
        }),
    )
    .expect("注册 hello/pong 的宿主监听者");

    // A：订阅 hello/ping，收到 ping 回一条 hello/pong（guest → 宿主）。
    let a = harness.spawn_event_guest("A", serde_json::json!({ "reply": true }));
    // B：另一个 guest 监听者（订阅 hello/ping 与 hello/pong，不发事件）。
    let b = harness.spawn_event_listener("B");
    let last = logger.clone();
    root.on(
        ping(),
        Hook::plain(move |value: &u32| {
            last.info(format!("host ping {value} (last)"));
            Ok(())
        }),
    )
    .expect("注册最后一个宿主监听者");

    root.emit(&ping(), 7, EventScope::Unfiltered)
        .expect("宿主 emit hello/ping(7)");

    let lines = harness.sink.matching(&[
        "ping ",
        "pong ",
        "replied ",
        "emit failed",
        "runtime subscribe",
    ]);
    assert_eq!(
        lines,
        vec![
            "host ping 7 (first)".to_string(),
            "event-guest: ping 7 [A]".to_string(),
            "host pong reply-7".to_string(),
            "event-listener: pong reply-7 [B]".to_string(),
            "event-guest: replied 7 [A]".to_string(),
            "event-listener: ping 7 [B]".to_string(),
            "host ping 7 (last)".to_string(),
        ],
        "宿主 → guest → 宿主 → 另一个 guest 都按注册序、同步派发（W-06 / W-07 / W-09）"
    );
    assert_eq!(
        harness.sink.count_matching("host pong reply-7"),
        1,
        "宿主监听者收到 guest 发的事件恰好一条"
    );
    assert_eq!(
        harness
            .sink
            .count_matching("event-listener: pong reply-7 [B]"),
        1,
        "另一个 guest 监听者收到 guest 发的事件恰好一条"
    );
    assert_eq!(
        harness.sink.count_matching("event-guest: ping 7 [A]"),
        1,
        "A 收到宿主事件恰好一次"
    );

    // 卸载：事件 hook 随 fiber 按 LIFO 摘掉（§8.4 第 3 步）——卸载后再 emit，guest 不再收到。
    dispose(&a);
    dispose(&b);
    root.emit(&ping(), 8, EventScope::Unfiltered)
        .expect("卸载后的宿主 emit");
    let after = harness.sink.matching(&["ping 8", "host ping 8"]);
    assert_eq!(
        after,
        vec![
            "host ping 8 (first)".to_string(),
            "host ping 8 (last)".to_string(),
        ],
        "卸载后 guest 不再收到事件（hook 已摘），宿主监听者照常"
    );
}

/// AC1 的边界（W-07：**只支持 plain 监听**）：guest 不参与 `serial` / `bail` / `waterfall` 的返回值
/// 协商。这三种派发按 hook 形态筛（query / waterfall），guest 的 plain hook 被跳过（记一条
/// `lifecycle.event_signature_mismatch` 告警），事件不会送进 guest；`emit` 才是 guest 的入口。
///
/// 这是账本登记的形态替换（差异：无协商），不是 bug。
#[test]
fn w_m4_03_guest_listeners_are_plain_and_do_not_join_serial_bail_or_waterfall() {
    let harness = Harness::new();
    let root = &harness.root;
    let a = harness.spawn_event_guest("A", serde_json::json!({}));

    // emit（plain）到得了 guest。
    root.emit(&ping(), 7, EventScope::Unfiltered)
        .expect("宿主 emit hello/ping(7)");
    assert_eq!(
        harness.sink.count_matching("event-guest: ping 7 [A]"),
        1,
        "plain 的 emit 到得了 guest"
    );

    // bail / serial / waterfall：guest 的 plain hook 不参与（被跳过）。
    let bailed: Option<u32> = root
        .bail::<u32, u32>(&ping(), 8, EventScope::Unfiltered)
        .expect("bail 不因 guest 的 plain hook 失败");
    assert_eq!(bailed, None, "guest 的 plain hook 不参与 bail 的返回值协商");
    let serial = block_on(root.serial::<u32, u32>(&ping(), 9, EventScope::Unfiltered))
        .expect("serial 不因 guest 的 plain hook 失败");
    assert_eq!(serial, None, "guest 不参与 serial");
    let outcome = root
        .waterfall::<u32, u32>(&ping(), 10, EventScope::Unfiltered, || 42)
        .expect("waterfall 不因 guest 的 plain hook 失败");
    assert_eq!(outcome, 42, "guest 不参与 waterfall（终端值原样回来）");

    // 这三种派发都没有把事件送进 guest（guest 的 ping 记录仍只有 emit 那一条）。
    assert_eq!(
        harness.sink.count_matching("event-guest: ping "),
        1,
        "guest 只在 emit 上收事件：bail / serial / waterfall 不送进 guest"
    );

    // 再 emit 一次：照样到 guest（plain 监听本身没问题）。
    root.emit(&ping(), 11, EventScope::Unfiltered)
        .expect("宿主 emit hello/ping(11)");
    assert_eq!(
        harness.sink.count_matching("event-guest: ping "),
        2,
        "emit 照常把事件送到 guest"
    );
    dispose(&a);
}

/// AC3：运行期订阅返回「需重新激活」的错误（不做运行期动态订阅）。
///
/// guest 在事件回调（运行期）里调 `Ctx::on` → 返回错误串（含事件名与 `reactivate the plugin`），
/// 没有注册成功：再 emit 一次，原 handler 仍只跑一次、被拒的那条订阅不在表里。
#[test]
fn w_m4_03_runtime_subscription_is_rejected_with_a_reactivation_error() {
    let harness = Harness::new();
    let root = &harness.root;
    let a = harness.spawn_event_guest("A", serde_json::json!({ "runtime_subscribe": true }));

    root.emit(&ping(), 7, EventScope::Unfiltered)
        .expect("宿主 emit hello/ping(7)");
    let rejected = harness.sink.matching(&["runtime subscribe rejected"]);
    assert_eq!(
        rejected.len(),
        1,
        "运行期订阅返回一个错误（实际：{rejected:?}）"
    );
    assert!(
        rejected[0].contains("hello/ping"),
        "错误串指出哪个事件：{}",
        rejected[0]
    );
    assert!(
        rejected[0].contains("reactivate the plugin"),
        "错误串说明要改清单并重新激活：{}",
        rejected[0]
    );
    assert_eq!(
        harness.sink.count_matching("runtime subscribe accepted"),
        0,
        "不做运行期动态订阅：没有一次被受理"
    );

    root.emit(&ping(), 8, EventScope::Unfiltered)
        .expect("宿主 emit hello/ping(8)");
    assert_eq!(
        harness.sink.count_matching("event-guest: ping 8 [A]"),
        1,
        "被拒的运行期订阅没有注册成功（handler 仍只有原那一条）"
    );
    assert_eq!(
        harness.sink.count_matching("runtime subscribe rejected"),
        2,
        "每次收到事件都会再被拒一次"
    );
    dispose(&a);
}

/// AC4（W-08 / D-M4-04）：同实例重入不嵌套 —— 宿主监听者回头再发两条 hello/ping，目标 guest 此刻
/// 正在 on-event 调用里，所以那两次投递排进 FIFO 队列，最外层桥接返回前 drain。
///
/// 期望顺序同时钉住三件事：**不嵌套**（`replied 7` 之后才轮到 `ping 8`）、**FIFO**（8 在 9 前）、
/// **最外层桥接返回前 drain**（宿主这一次 `emit` 返回时 8 / 9 两条都已经跑完）。
#[test]
fn w_m4_03_same_instance_reentry_is_queued_fifo_and_drained_before_the_outermost_bridge_returns() {
    let harness = Harness::new();
    let root = &harness.root;
    let logger = root.logger("test");

    // 宿主监听者（hello/pong）：收到 `reply-7` 时回头再发两条 hello/ping —— 目标 guest 正在调用里。
    let logger_hook = logger.clone();
    let reemit = root.clone();
    root.on(
        pong(),
        Hook::plain(move |text: &String| {
            logger_hook.info(format!("host pong {text}"));
            if text == "reply-7" {
                reemit
                    .emit(&ping(), 8, EventScope::Unfiltered)
                    .expect("回头再发 hello/ping(8)");
                reemit
                    .emit(&ping(), 9, EventScope::Unfiltered)
                    .expect("回头再发 hello/ping(9)");
            }
            Ok(())
        }),
    )
    .expect("注册回头再发的宿主监听者");

    let a = harness.spawn_event_guest("A", serde_json::json!({ "reply": true }));

    root.emit(&ping(), 7, EventScope::Unfiltered)
        .expect("宿主 emit hello/ping(7)");

    let lines = harness.sink.matching(&[
        "ping 7 [A]",
        "ping 8 [A]",
        "ping 9 [A]",
        "replied ",
        "host pong ",
    ]);
    assert_eq!(
        lines,
        vec![
            "event-guest: ping 7 [A]".to_string(),
            "host pong reply-7".to_string(),
            "event-guest: replied 7 [A]".to_string(),
            "event-guest: ping 8 [A]".to_string(),
            "host pong reply-8".to_string(),
            "event-guest: replied 8 [A]".to_string(),
            "event-guest: ping 9 [A]".to_string(),
            "host pong reply-9".to_string(),
            "event-guest: replied 9 [A]".to_string(),
        ],
        "同实例重入走 FIFO、不嵌套，且在最外层桥接返回前 drain（W-08）"
    );
    assert_eq!(
        harness.sink.count_matching("event-guest: ping 7 [A]")
            + harness.sink.count_matching("event-guest: ping 8 [A]")
            + harness.sink.count_matching("event-guest: ping 9 [A]"),
        3,
        "三条 ping 各投一次（不多不少）"
    );
    dispose(&a);
}

/// AC2（装载前校验，§8.1 第 2 步 ②⑥⑦）：三种拒绝都在 `load` 就发生（不实例化），口径是
/// `wasm.interface_missing`；最后正面对照两份事件夹具都能装。
#[test]
fn w_m4_03_manifest_and_component_checks_reject_before_load() {
    // ① 订阅的事件名不在宿主事件表 → 加载前拒。
    let harness = Harness::new();
    let unknown = EVENT_LISTENER_MANIFEST.replace(
        "subscribe: [hello/ping, hello/pong]",
        "subscribe: [hello/nope]",
    );
    let error = harness
        .load_fixture(
            "event-listener",
            &unknown,
            "event_listener.wasm",
            EVENT_LISTENER_WASM,
        )
        .expect_err("事件名不在事件表里要拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(error.message.contains("hello/nope"), "{}", error.message);

    // ② 事件表是空的（宿主没 bind_event!）→ 契约里的名字也拒。
    let empty = Harness::with_contract(Contract::default());
    let error = empty
        .load_fixture(
            "event-listener",
            EVENT_LISTENER_MANIFEST,
            "event_listener.wasm",
            EVENT_LISTENER_WASM,
        )
        .expect_err("空事件表要拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(
        error.message.contains("hello/ping") && error.message.contains("host event table"),
        "消息指出事件名与事件表：{}",
        error.message
    );

    // ③ subscribe 非空但组件没导出 on-events → 拒（hello 的组件配一份带 subscribe 的清单）。
    let subscribe_no_export = HELLO_MANIFEST.replace("subscribe: []", "subscribe: [hello/ping]");
    let error = harness
        .load_fixture("hello", &subscribe_no_export, "hello.wasm", HELLO_WASM)
        .expect_err("没导出 on-events 要拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(
        error.message.contains("cordis:plugin/on-events@0.1.0"),
        "消息指出缺的接口：{}",
        error.message
    );

    // ④ emit 非空但组件没 import events-in → 拒（hello 组件不 import events-in）。
    let emit_no_import = HELLO_MANIFEST
        .replace("emit: []", "emit: [hello/pong]")
        .replace(
            "capabilities: [log, effect]",
            "capabilities: [log, effect, event]",
        );
    let error = harness
        .load_fixture("hello", &emit_no_import, "hello.wasm", HELLO_WASM)
        .expect_err("没 import events-in 要拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(
        error.message.contains("cordis:plugin/events-in@0.1.0"),
        "消息指出缺的接口：{}",
        error.message
    );

    // ⑤ 正面对照：两份事件夹具都能装、能激活。
    let a = harness.spawn_event_guest("A", serde_json::json!({}));
    let b = harness.spawn_event_listener("B");
    dispose(&a);
    dispose(&b);
}

/// AC1 的错误路径（W-07 的 `result<_, string>`）：guest 的 `Ctx::emit` 拿到的错是可读字符串。
///
/// ① 事件表行没带载荷类型（`bind_event!` 的旧两参写法）→ `wasm.interface_missing` + 事件名 + 「payload」；
/// ② 变体分支不在事件表（表配错：名字在表里、分支对不上）→ 指出变体与事件表。
#[test]
fn w_m4_03_guest_emit_errors_are_returned_to_the_guest() {
    // ① 没带载荷类型的行。
    bind_event!(PING_BOUND: "hello/ping" => "hello-ping": u32);
    bind_event!(PONG_PLAIN: "hello/pong" => "hello-pong");
    let contract = Rc::new(
        Contract::builder()
            .event(PING_BOUND)
            .event(PONG_PLAIN)
            .build(),
    );
    let harness = Harness::with_contract_rc(contract);
    let a = harness.spawn_event_guest("A", serde_json::json!({ "emit_on_start": "hello" }));
    let failed = harness.sink.matching(&["emit failed"]);
    assert_eq!(
        failed.len(),
        1,
        "guest 的 emit 失败要在 guest 侧留下可读错误（实际：{failed:?}）"
    );
    assert!(
        failed[0].contains("wasm.interface_missing"),
        "错误串带 wasm.* 码：{}",
        failed[0]
    );
    assert!(
        failed[0].contains("hello/pong") && failed[0].contains("payload"),
        "错误串指出事件与缺的载荷绑定：{}",
        failed[0]
    );
    dispose(&a);

    // ② 变体分支不在事件表（名字在表里、分支对不上）。
    bind_event!(PING_BOUND2: "hello/ping" => "hello-ping": u32);
    let misbound = HostEvent::new("hello/pong", "hello-other");
    let contract = Rc::new(
        Contract::builder()
            .event(PING_BOUND2)
            .event(misbound)
            .build(),
    );
    let harness = Harness::with_contract_rc(contract);
    let a = harness.spawn_event_guest("A", serde_json::json!({ "emit_on_start": "hello" }));
    let failed = harness.sink.matching(&["emit failed"]);
    assert_eq!(
        failed.len(),
        1,
        "变体不在事件表里也要把错误回给 guest（实际：{failed:?}）"
    );
    assert!(
        failed[0].contains("hello-pong") && failed[0].contains("not in the host event table"),
        "错误串指出变体与事件表：{}",
        failed[0]
    );
    dispose(&a);
}

/// AC5（§6.4 / §7.1 的事件表）：`bind_event!` 落两行示例事件（事件名 ↔ 变体分支 ↔ 载荷类型）；
/// `Contract::event_by_variant` 按分支查回；没带载荷类型的行在订阅时（激活期）拒 `wasm.interface_missing`。
#[test]
fn w_m4_03_event_table_binds_the_two_example_events_with_payload_types() {
    let contract = Contract::builder()
        .event(HELLO_PING)
        .event(HELLO_PONG)
        .build();
    assert_eq!(
        contract.event("hello/ping").map(|event| event.variant),
        Some("hello-ping")
    );
    assert_eq!(
        contract.event("hello/pong").map(|event| event.variant),
        Some("hello-pong")
    );
    assert_eq!(
        contract
            .event_by_variant("hello-ping")
            .map(|event| event.name),
        Some("hello/ping")
    );
    assert_eq!(
        contract
            .event_by_variant("hello-pong")
            .map(|event| event.name),
        Some("hello/pong")
    );
    assert_eq!(contract.event_by_variant("hello-other"), None);
    assert_eq!(EventPayload::HelloPing(7).variant(), "hello-ping");
    assert_eq!(
        EventPayload::HelloPong("x".to_string()).variant(),
        "hello-pong"
    );

    // 订阅的行没带载荷类型（旧两参写法）→ 激活期拒（加载前校验只看名字，挂 hook 时才发现没载荷转换）。
    bind_event!(PING_PLAIN: "hello/ping" => "hello-ping");
    let contract = Rc::new(Contract::builder().event(PING_PLAIN).build());
    let harness = Harness::with_contract_rc(contract);
    let manifest = EVENT_GUEST_MANIFEST.replace("emit: [hello/pong]", "emit: []");
    let factory = harness
        .load_fixture(
            "event-guest",
            &manifest,
            "event_guest.wasm",
            EVENT_GUEST_WASM,
        )
        .expect("加载前校验能过（订阅的名字在事件表里）");
    let fiber = factory
        .spawn(&harness.root, serde_json::json!({}))
        .expect("spawn 插件");
    let _ = block_on(fiber.await_settled());
    assert_eq!(
        fiber.state(),
        FiberState::Failed,
        "没有载荷转换的行挂不上事件 hook"
    );
    let error = fiber.error().expect("fiber.error() 可读");
    assert_eq!(error.code.as_str(), "wasm.interface_missing");
    assert!(
        error.message.contains("hello/ping") && error.message.contains("payload"),
        "消息指出事件与缺的载荷绑定：{}",
        error.message
    );
}

/// major 1（修前会红）：载荷类型 → 变体分支是 1:1 的（`HostPayload::VARIANT`）—— 把 `u32` 绑到声明成
/// `hello-zap` 的行上（`u32` 只会编出 `HelloPing` / 分支 `hello-ping`）时，加载前校验对**整张表**逐行拒
/// （`wasm.interface_missing`，消息给事件名、声明的分支与载荷类型实际编出的分支）。
///
/// 修前：`bind_event!(ZAP: "hello/zap" => "hello-zap": u32)` 能编过、能挂 hook，`u32::encode` 永远回
/// `EventPayload::HelloPing` —— 宿主 → guest 静默把事件投到 `hello-ping` 分支（这条用例会红：`load`
/// 成功而不是 `wasm.interface_missing`）。
#[test]
fn w_m4_03_misbound_event_table_row_is_rejected_before_load() {
    bind_event!(PING_OK: "hello/ping" => "hello-ping": u32);
    bind_event!(PONG_OK: "hello/pong" => "hello-pong": String);
    // 错配行：u32 只会编出 hello-ping，却声明成 hello-zap。
    bind_event!(ZAP: "hello/zap" => "hello-zap": u32);
    let contract = Rc::new(
        Contract::builder()
            .event(PING_OK)
            .event(PONG_OK)
            .event(ZAP)
            .build(),
    );
    let harness = Harness::with_contract_rc(contract);
    let error = harness
        .load_fixture(
            "event-guest",
            EVENT_GUEST_MANIFEST,
            "event_guest.wasm",
            EVENT_GUEST_WASM,
        )
        .expect_err("事件表里有绑错分支的行要拒（哪怕清单没引用它）");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(
        error.message.contains("hello/zap"),
        "消息指出事件名：{}",
        error.message
    );
    assert!(
        error.message.contains("hello-zap") && error.message.contains("hello-ping"),
        "消息给声明的分支与载荷类型实际编出的分支：{}",
        error.message
    );
    assert!(
        error.message.contains("mis-bound"),
        "消息说明是事件表行绑错：{}",
        error.message
    );

    // 正面对照：同一份清单与组件，去掉那一行就能装。
    let harness = Harness::new();
    let a = harness.spawn_event_guest("A", serde_json::json!({}));
    dispose(&a);
}

/// major 2（修前会挂住）：guest 自触发的事件环被 drain 上限截断 —— 宿主一次 emit 返回，guest 收到
/// 1（直接投递）+ `MAX_EVENT_DRAIN`（排队投递）条 ping，记一条 `drain_limit=64 dropped=1` 的 error，
/// 超限之后的事件不投递（不新增错误码、不把丢弃算成 emit 失败）。
///
/// 场景：`event_guest`（`reply: true`）收到 ping(v) 回一条 pong(`reply-v`)；宿主 `hello/pong` 监听者
/// 收到任何 pong 都无条件再发一条 hello/ping(v+1) —— 没有上限时这个环不终止（每次投递 `reset_budgets`
/// 重设 fuel，limiter 也抓不到）。
#[test]
fn w_m4_03_event_drain_stops_at_the_limit_and_drops_the_rest() {
    let harness = Harness::new();
    let root = &harness.root;
    let logger = root.logger("test");

    let logger_hook = logger.clone();
    let reemit = root.clone();
    root.on(
        pong(),
        Hook::plain(move |text: &String| {
            logger_hook.info(format!("host pong {text}"));
            // 无条件回发：环不终止（靠 MAX_EVENT_DRAIN 截断）。
            let next = text
                .trim_start_matches("reply-")
                .parse::<u32>()
                .unwrap_or(0)
                + 1;
            reemit
                .emit(&ping(), next, EventScope::Unfiltered)
                .expect("宿主回发 hello/ping");
            Ok(())
        }),
    )
    .expect("注册无条件回发的宿主监听者");

    let a = harness.spawn_event_guest("A", serde_json::json!({ "reply": true }));

    root.emit(&ping(), 7, EventScope::Unfiltered)
        .expect("宿主 emit hello/ping(7)（环被上限截断，emit 要返回）");

    assert_eq!(
        harness.sink.count_matching("event-guest: ping "),
        1 + MAX_EVENT_DRAIN,
        "guest 收到 1 条直接投递 + MAX_EVENT_DRAIN 条排队投递"
    );
    let last = 7 + MAX_EVENT_DRAIN as u32;
    assert_eq!(
        harness
            .sink
            .count_matching(&format!("event-guest: ping {last} [A]")),
        1,
        "最后一条投递是 ping {last}（7 + MAX_EVENT_DRAIN）"
    );
    assert_eq!(
        harness
            .sink
            .count_matching(&format!("event-guest: ping {} [A]", last + 1)),
        0,
        "超限之后不再投递（ping {} 没进 guest）",
        last + 1
    );
    let limit = harness.sink.matching(&["drain_limit="]);
    assert_eq!(limit.len(), 1, "超限只记一条 error（实际：{limit:?}）");
    assert!(
        limit[0].contains(&format!("drain_limit={MAX_EVENT_DRAIN}")),
        "错误行带上限：{}",
        limit[0]
    );
    assert!(
        limit[0].contains("dropped=1"),
        "剩余 1 条被丢弃：{}",
        limit[0]
    );
    assert!(
        limit[0].contains("name=event-guest"),
        "错误行带插件名：{}",
        limit[0]
    );
    assert!(
        harness.sink.matching(&["emit failed"]).is_empty(),
        "丢弃对 guest 是静默的（环不算 emit 失败）"
    );
    dispose(&a);
}

/// minor 2（修前会红）：清单 `subscribe` / `emit` 里同一事件重复出现 → 加载前拒 `wasm.manifest`
/// （消息指出字段与事件名、`more than once`）。修前：`subscribe: [hello/ping, hello/ping]` 会挂两条
/// hook、guest 的 `on-event` 被调两次。
#[test]
fn w_m4_03_duplicate_manifest_events_are_rejected_as_manifest_error() {
    let harness = Harness::new();

    let dup_subscribe = EVENT_GUEST_MANIFEST.replace(
        "subscribe: [hello/ping]",
        "subscribe: [hello/ping, hello/ping]",
    );
    let error = harness
        .load_fixture(
            "event-guest",
            &dup_subscribe,
            "event_guest.wasm",
            EVENT_GUEST_WASM,
        )
        .expect_err("subscribe 的重复项要拒");
    assert_eq!(error.code, ErrorCode::WasmManifest);
    assert!(
        error.message.contains("subscribe") && error.message.contains("hello/ping"),
        "消息指出字段与事件名：{}",
        error.message
    );
    assert!(
        error.message.contains("more than once"),
        "消息说明是重复：{}",
        error.message
    );

    let dup_emit =
        EVENT_GUEST_MANIFEST.replace("emit: [hello/pong]", "emit: [hello/pong, hello/pong]");
    let error = harness
        .load_fixture(
            "event-guest",
            &dup_emit,
            "event_guest.wasm",
            EVENT_GUEST_WASM,
        )
        .expect_err("emit 的重复项要拒");
    assert_eq!(error.code, ErrorCode::WasmManifest);
    assert!(
        error.message.contains("emit") && error.message.contains("hello/pong"),
        "消息指出字段与事件名：{}",
        error.message
    );

    // 正面对照：不重复的同一份清单能装。
    let a = harness.spawn_event_guest("A", serde_json::json!({}));
    dispose(&a);
}

/// minor 1（变体歧义，绕过校验的入口）：两行事件表行绑到同一个变体分支时 —— `event_by_variant` 不再静默挑
/// 字典序第一行（回 `None`）、`events_for_variant` 回两行；走 `load` 的表在加载前就被 ①′ 拒（复审 minor 1，
/// 见 `w_m4_03_duplicate_variant_rows_are_rejected_before_load`）；这里补的是**绕过校验的入口**
/// （`WasmHost::factory` 直接给清单 + 组件 + 契约）下 guest 的 `Ctx::emit` 仍拿到一条指明歧义的错误串
/// （`ErrorCode::Internal` 前缀 + 候选事件名）。
#[test]
fn w_m4_03_ambiguous_variant_in_event_table_is_reported_to_the_guest() {
    bind_event!(PING: "hello/ping" => "hello-ping": u32);
    bind_event!(PONG: "hello/pong" => "hello-pong": String);
    bind_event!(PONG_ALIAS: "hello/pong-alias" => "hello-pong": String);
    let contract = Rc::new(
        Contract::builder()
            .event(PING)
            .event(PONG)
            .event(PONG_ALIAS)
            .build(),
    );
    assert_eq!(
        contract.event_by_variant("hello-pong"),
        None,
        "歧义分支不静默挑一行"
    );
    let candidates: Vec<&'static str> = contract
        .events_for_variant("hello-pong")
        .into_iter()
        .map(|event| event.name)
        .collect();
    assert_eq!(candidates, vec!["hello/pong", "hello/pong-alias"]);

    // 走 `load`：这张表在加载前就被 ①′ 拒（整表变体唯一，复审 minor 1）。
    let harness = Harness::with_contract_rc(Rc::clone(&contract));
    let error = harness
        .load_fixture(
            "event-guest",
            EVENT_GUEST_MANIFEST,
            "event_guest.wasm",
            EVENT_GUEST_WASM,
        )
        .expect_err("重复变体的表过不了加载前校验");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);

    // 绕过校验的入口（`WasmHost::factory`）：guest 的 `emit` 仍拿到歧义错误串，不静默挑一行。
    let manifest =
        Manifest::parse(EVENT_GUEST_MANIFEST, "/plugins/event-guest/manifest.yaml").expect("清单");
    let component =
        cordis_wasm::Component::new(harness.host.engine(), EVENT_GUEST_WASM).expect("组件");
    let factory = harness
        .host
        .factory(manifest, component, Rc::clone(&contract));
    let fiber = factory
        .spawn(
            &harness.root,
            serde_json::json!({ "emit_on_start": "hello" }),
        )
        .expect("spawn 插件");
    let _ = block_on(fiber.await_settled());
    assert_eq!(
        fiber.state(),
        FiberState::Active,
        "绕过校验的工厂能激活（error: {:?}）",
        fiber.error()
    );
    let failed = harness.sink.matching(&["emit failed"]);
    assert_eq!(failed.len(), 1, "歧义要在 guest 侧看到（实际：{failed:?}）");
    assert!(
        failed[0].contains("internal: "),
        "前缀来自 ErrorCode::Internal：{}",
        failed[0]
    );
    assert!(failed[0].contains("ambiguous"), "{}", failed[0]);
    assert!(failed[0].contains("hello-pong"), "{}", failed[0]);
    assert!(
        failed[0].contains("hello/pong") && failed[0].contains("hello/pong-alias"),
        "错误串列出候选事件：{}",
        failed[0]
    );
    dispose(&fiber);
}

/// 复审 minor 1（修前会红）：两行**各自自洽**却绑到同一个变体分支 —— 宿主 → guest 会静默把那个分支投进
/// guest（两行挂的 hook 接的是同一个 `Event<T>`），所以加载前校验 ①′ 对每行再查一次「绑这个分支的行只有
/// 它自己」，不唯一就拒 `wasm.interface_missing`（消息列出绑这个分支的所有事件名与分支名）。
///
/// 修前：这张表能过 `load`（①′ 只查行内自洽：`hello/pong` ↔ `String` 与 `hello/pong2` ↔ `String` 各自对得上）。
#[test]
fn w_m4_03_duplicate_variant_rows_are_rejected_before_load() {
    bind_event!(PING_OK: "hello/ping" => "hello-ping": u32);
    bind_event!(PONG_OK: "hello/pong" => "hello-pong": String);
    // 第二行也绑到 hello-pong：载荷类型对得上（String ↔ hello-pong），不是「绑错分支」，是「两行共用分支」。
    bind_event!(PONG_TWIN: "hello/pong2" => "hello-pong": String);
    let contract = Rc::new(
        Contract::builder()
            .event(PING_OK)
            .event(PONG_OK)
            .event(PONG_TWIN)
            .build(),
    );
    let harness = Harness::with_contract_rc(contract);
    let error = harness
        .load_fixture(
            "event-guest",
            EVENT_GUEST_MANIFEST,
            "event_guest.wasm",
            EVENT_GUEST_WASM,
        )
        .expect_err("两行绑同一变体分支要在加载前拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(
        error.message.contains("hello-pong"),
        "消息指出分支名：{}",
        error.message
    );
    assert!(
        error.message.contains("hello/pong") && error.message.contains("hello/pong2"),
        "消息列出绑这个分支的两个事件名：{}",
        error.message
    );
    assert!(
        error.message.contains("exactly one row"),
        "消息说明每个分支只能被一行绑：{}",
        error.message
    );

    // 正面对照：去掉那一行就能装。
    let harness = Harness::new();
    let a = harness.spawn_event_guest("A", serde_json::json!({}));
    dispose(&a);
}

/// 复审 minor 2：待投队列满（`queue_limit`）—— 宿主 `hello/pong` 监听者一次回发 `MAX_EVENT_DRAIN + 1` 条
/// `hello/ping`（比队列上限多 1）：前 `MAX_EVENT_DRAIN` 条排队、第 `MAX_EVENT_DRAIN + 1` 条丢弃并**只记一条**
/// `queue_limit=64` 的 error；宿主 `emit` 返回 `Ok`（不把持续自发的 guest 算成 emit 失败）；guest 收到
/// 1（直接投递）+ `MAX_EVENT_DRAIN`（队列）条 ping，被丢的那条没进 guest。
#[test]
fn w_m4_03_event_queue_full_drops_new_events_with_one_error() {
    let harness = Harness::new();
    let root = &harness.root;
    let logger = root.logger("test");

    // 宿主 hello/pong 监听者：只在收到 `reply-7` 时**一次回发** `MAX_EVENT_DRAIN + 1` 条 hello/ping；
    // 其它 pong 只记一条日志（不回流，免得变成自触发环）。
    let logger_hook = logger.clone();
    let reemit = root.clone();
    root.on(
        pong(),
        Hook::plain(move |text: &String| {
            logger_hook.info(format!("host pong {text}"));
            if text == "reply-7" {
                let burst = 100..=100 + MAX_EVENT_DRAIN as u32;
                for value in burst {
                    reemit
                        .emit(&ping(), value, EventScope::Unfiltered)
                        .expect("一次回发多条 hello/ping（队列满的丢弃不冒泡成 emit 失败）");
                }
            }
            Ok(())
        }),
    )
    .expect("注册一次回发超过上限的宿主监听者");

    let a = harness.spawn_event_guest("A", serde_json::json!({ "reply": true }));
    root.emit(&ping(), 7, EventScope::Unfiltered)
        .expect("宿主 emit hello/ping(7) 要返回 Ok");

    let last_kept = 100 + MAX_EVENT_DRAIN as u32 - 1;
    let dropped = 100 + MAX_EVENT_DRAIN as u32;
    assert_eq!(
        harness.sink.count_matching("event-guest: ping "),
        1 + MAX_EVENT_DRAIN,
        "直接投递 1 条 + 队列收下 MAX_EVENT_DRAIN 条"
    );
    assert_eq!(
        harness
            .sink
            .count_matching(&format!("event-guest: ping {last_kept} [A]")),
        1,
        "队列里的最后一条（ping {last_kept}）投到了 guest"
    );
    assert_eq!(
        harness
            .sink
            .count_matching(&format!("event-guest: ping {dropped} [A]")),
        0,
        "超上限的那条（ping {dropped}）被丢弃、没进 guest"
    );
    let full = harness.sink.matching(&["queue_limit="]);
    assert_eq!(
        full.len(),
        1,
        "只记一条 queue_limit error（实际：{full:?}）"
    );
    assert!(
        full[0].contains(&format!("queue_limit={MAX_EVENT_DRAIN}")),
        "错误行带上限：{}",
        full[0]
    );
    assert!(
        full[0].contains("name=event-guest") && full[0].contains("hello-ping"),
        "错误行带插件名与变体分支：{}",
        full[0]
    );
    assert!(
        harness.sink.matching(&["drain_limit="]).is_empty(),
        "队列满丢的是新事件，不是 drain 超限"
    );
    assert!(
        harness.sink.matching(&["emit failed"]).is_empty(),
        "丢弃对 guest 是静默的（不把队列满算成 emit 失败）"
    );
    dispose(&a);
}
