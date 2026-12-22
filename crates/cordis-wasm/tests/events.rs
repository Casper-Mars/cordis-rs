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
    bind_event, Contract, EventPayload, HostEvent, WasmConfig, WasmHost, WasmResolver,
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
