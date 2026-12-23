//! # M4 / T11 资源实测程序（方案 §9.5 的第 4–9 项）
//!
//! 九项里第 1–3 项是 cargo 层面的量（冷构建时间 / 依赖数 / 产物增量），由
//! `scripts/measure-resources.sh` 直接调 cargo 测；本程序测其余六项：
//!
//! | 子命令 | 第几项 | 测什么 |
//! | --- | --- | --- |
//! | `component-compile` | 4 | 同一个 `hello.wasm` 连做 20 次 `Component::new`，记每次的毫秒数（p50 / p95） |
//! | `activate` | 5 | 组件编译一次、复用同一份 `Component`，20 次 `spawn`（实例化 + `init` + `configure` + `start`，i.e. `apply` 全程）到收敛 + 卸载，记每次毫秒数 |
//! | `memory` | 6 | 空插件（`hello`）起 50 个实例（默认 `max_instances = 64`），`/proc/self/status` 的 VmRSS 前后差 ÷ 50；另记 `Component::resources_required()` 的静态估算 |
//! | `call-latency` | 7 | 1000 次无操作服务调用（宿主经类型化代理调提供方 guest 的 `noop`，跨边界一次），记每次微秒数（p50 / p99） |
//! | `idle` | 8 | 两个模式各 10 秒：`auto_tick = None` 与 `Some(5ms)`；`/proc/self/status` 的 Threads 与 `/proc/self/stat` 的 utime+stime 增量 |
//! | `dynamic-bridge` | 9 | 两个插件（A 提供、B 消费）各配一条 `noop` 接口；B 的 `probe.once()` 1000 次 × 两条路径（类型化 `func_wrap` / 动态 `func_new + Val`），记两条的 p50 / p99 与比值 |
//!
//! ## 输出
//!
//! 每行 `key=value`（`item<N>.` 前缀），照抄进 `docs/tech/m4-resource-measurement.md` 的表。
//! 环境信息（机器 / OS / 工具链 / wasmtime 版本 / commit / 日期）由驱动脚本打印（`env.*` 行）。
//!
//! ## 口径与边界
//!
//! - **只读公开 API**：`WasmHost` / `WasmResolver` / `WasmPluginFactory` / `WasmService` /
//!   `bind_service!` / `build_engine` —— 不改库代码、不加依赖（只用根 Cargo.lock 里已有的 crate）。
//! - **第 6 / 8 项读 `/proc`**：只在 `scripts/` 下的本程序里读（`crates/` 的代码面 grep 门禁不禁 scripts/）。
//! - **第 9 项的「B 调 A」**：B（`measure_consumer`）在 guest 里调它 import 的 `noop`，宿主在外层调
//!   `probe.once()` 一次记一次 `Instant` —— 每次计时都是「宿主 → B → 过桥 → A」两跳，两条路径逐项对称
//!   （guest 里没有时钟：不授 WASI，`std::time` 在 guest 里不可用，所以 `Instant` 在宿主侧）。
//! - **不编数字**：测什么打印什么；失败（激活不 Active / 返回值不是 `Ok(1) / 调用数量不对）直接 panic
//!   退出非 0，不打印看似成功的数字。

use std::future::Future;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};
use std::time::{Duration, Instant};

use cordis_core::{Context, Fiber, FiberState, LogRecord, LogSink, ServiceKey};
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::resolve::PluginFactory;
use cordis_wasm::{
    build_engine, Component, Contract, Manifest, ServiceBinding, Val, WasmConfig, WasmHost,
    WasmLimits, WasmPluginFactory, WasmService,
};
use serde_json::Value;

/// 第 4 项：同一个 `hello.wasm` 连做多少次 `Component::new`（方案 §9.5 第 4 项）。
const COMPONENT_COMPILE_RUNS: usize = 20;
/// 第 5 项：实例化 + 激活连做多少次。
const ACTIVATION_RUNS: usize = 20;
/// 第 6 项：起多少个空插件实例。
const MEMORY_INSTANCES: usize = 50;
/// 第 7 / 9 项：计时多少条样本。
const LATENCY_CALLS: usize = 1000;
/// 第 7 / 9 项：正式计时前的预热条数（把首次进 guest 的惰性初始化摊掉）。
const WARMUP_CALLS: usize = 50;
/// 第 8 项：两个空闲模式各观察多少秒。
const IDLE_SECONDS: u64 = 10;
/// 第 9 项动态路径的 probe 接口全名（宿主绑定表里没有它）。
const DYN_PROBE: &str = "cordis:measure-dyn/probe@0.1.0";
/// 第 7 项类型化 noop 的接口全名（宿主绑定表认识它）。
const TYPED_NOOP: &str = "cordis:measure-typed/noop@0.1.0";
/// 第 9 项类型化 probe 的接口全名。
const TYPED_PROBE: &str = "cordis:measure-typed/probe@0.1.0";

/// 宿主侧的类型化 noop trait（原生消费者的类型面，`bind_service!` 的 trait 参数）。
pub trait Noop {
    /// 无操作：返回 1。
    fn noop(&self) -> Result<u32, String>;
}

/// 宿主侧的类型化 probe trait（`probe.once()` 是第 9 项类型化路径的入口）。
pub trait Probe {
    /// 让消费方调一次它 import 的 noop。
    fn once(&self) -> Result<u32, String>;
}

cordis_wasm::bind_service! {
    /// 类型化 noop 的宿主绑定（第 7 项的直接靶子 + 第 9 项类型化路径的提供方）。
    pub NOOP_TYPED: "cordis:measure-typed/noop@0.1.0" => NoopProxy : Noop {
        fn noop() -> Result<u32, String>;
    }
}

cordis_wasm::bind_service! {
    /// 类型化 probe 的宿主绑定（第 9 项类型化路径的入口：消费方 export 的 probe）。
    pub PROBE_TYPED: "cordis:measure-typed/probe@0.1.0" => ProbeProxy : Probe {
        fn once() -> Result<u32, String>;
    }
}

/// 静默 sink：实测里不收集日志（guest 的 `hello` 会打日志，字符串拼接不进任何测量）。
#[derive(Debug, Default)]
struct SilentSink;

impl LogSink for SilentSink {
    fn log(&self, _record: &LogRecord) {}
}

/// 装好静默 sink 的根上下文（宿主日志面不影响测量）。
fn silent_root() -> Context {
    let root = Context::root();
    let sink: Rc<dyn LogSink> = Rc::new(SilentSink);
    root.install_log_sink(sink);
    root
}

/// 最小的单线程驱动（与 cordis-wasm 集成用例同一写法：`Waker::noop` + 轮询）。
fn block_on<F: Future>(future: F) -> F::Output {
    let waker: &Waker = Waker::noop();
    let mut cx = TaskContext::from_waker(waker);
    let mut future = Box::pin(future);
    for _ in 0..10_000 {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
    }
    panic!("block_on: the future did not settle within 10000 polls");
}

/// 卸掉一条 fiber（`dispose` 是异步清理，要驱动）。
fn dispose(fiber: &Fiber) {
    block_on(fiber.dispose());
}

/// 最近秩百分位（`sorted` 必须已升序）：第 ceil(p/100 × n) 个样本。
fn percentile(sorted: &[f64], percent: f64) -> f64 {
    let n = sorted.len();
    // 空样本时 `rank.clamp(1, 0)` 会 panic（clamp 要求 min ≤ max）—— 先显式拦掉，错误消息说清原因。
    assert!(n > 0, "percentile: need at least one sample");
    let rank = ((percent / 100.0) * n as f64).ceil() as usize;
    sorted[rank.clamp(1, n) - 1]
}

/// 从样本里取百分位（内部自己排序）。
fn sample_percentile(samples: &[f64], percent: f64) -> f64 {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).expect("finite timing sample"));
    percentile(&sorted, percent)
}

/// 把所有样本打印成 `<prefix>.` 前缀的 key=value 行（runs / pXX / min / max / mean）。
fn report(prefix: &str, samples: &[f64], percents: &[u32], unit: &str) {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).expect("finite timing sample"));
    let n = sorted.len();
    println!("{prefix}.runs={n}");
    for percent in percents {
        println!(
            "{prefix}.p{percent}_{unit}={:.3}",
            percentile(&sorted, f64::from(*percent))
        );
    }
    println!("{prefix}.min_{unit}={:.3}", sorted[0]);
    println!("{prefix}.max_{unit}={:.3}", sorted[n - 1]);
    let mean = samples.iter().sum::<f64>() / n as f64;
    println!("{prefix}.mean_{unit}={mean:.3}");
}

/// 读 `/proc/self/status` 的一行数字字段（`VmRSS:` 的 KiB、`Threads:` 的线程数）。
fn status_u64(prefix: &str) -> u64 {
    let text = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(prefix) {
            let field = rest.split_whitespace().next().unwrap_or("");
            return field
                .parse()
                .unwrap_or_else(|_| panic!("parse `{prefix}` line: {line}"));
        }
    }
    panic!("/proc/self/status has no `{prefix}` line");
}

/// 进程当前常驻内存（KiB，`/proc/self/status` 的 `VmRSS`）。
fn vm_rss_kib() -> u64 {
    status_u64("VmRSS:")
}

/// 进程累计 CPU 时间（utime + stime，clock ticks；`/proc/self/stat` 的第 14 / 15 个字段）。
///
/// `comm` 字段可能带空格，按最后一个 `)` 切开后第 0 个是 state（第 3 字段），所以 utime 是
/// index 11、stime 是 index 12。Linux 上 `USER_HZ` 恒为 100 → 1 tick = 10 ms（调用方换算）。
fn cpu_ticks() -> u64 {
    let text = std::fs::read_to_string("/proc/self/stat").expect("read /proc/self/stat");
    let after_comm = match text.rfind(')') {
        Some(index) => &text[index + 1..],
        None => panic!("/proc/self/stat has no comm field: {text}"),
    };
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    // 用 `.get()` 而不是直接下标：字段少了 / 不是数字时给可读的 panic，不是越界。
    let utime: u64 = fields
        .get(11)
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("/proc/self/stat utime (field index 11): {text}"));
    let stime: u64 = fields
        .get(12)
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("/proc/self/stat stime (field index 12): {text}"));
    utime + stime
}

/// 读并校验一份清单。
fn load_manifest(path: &str) -> Manifest {
    let source =
        std::fs::read_to_string(path).unwrap_or_else(|error| panic!("read {path}: {error}"));
    Manifest::parse(&source, path).unwrap_or_else(|error| panic!("parse {path}: {error}"))
}

/// 一次装配现场：根上下文 + 一个 `WasmHost` + 一份契约（带不带服务绑定）。
struct Harness {
    root: Context,
    host: Rc<WasmHost>,
    contract: Rc<Contract>,
}

impl Harness {
    /// 按绑定表与 `dynamic_services` 开关搭现场（其余配置取默认：限额默认、`auto_tick = None`）。
    fn new(bindings: &[ServiceBinding], dynamic_services: bool) -> Self {
        let root = silent_root();
        let host = WasmHost::new(WasmConfig {
            dynamic_services,
            ..WasmConfig::default()
        });
        let mut builder = Contract::builder();
        for binding in bindings {
            builder = builder.service(*binding);
        }
        let contract = Rc::new(builder.build());
        Self {
            root,
            host,
            contract,
        }
    }

    /// `resolve` 一个夹具目录（读清单 / 读字节都走注入的 `MemoryFileStore`）拿到工厂。
    fn load(&self, fixtures: &str, plugin: &str, entry: &str) -> Rc<WasmPluginFactory> {
        let dir = format!("{fixtures}/{plugin}");
        let manifest = std::fs::read_to_string(format!("{dir}/manifest.yaml"))
            .unwrap_or_else(|error| panic!("read {dir}/manifest.yaml: {error}"));
        let bytes = std::fs::read(format!("{dir}/{entry}"))
            .unwrap_or_else(|error| panic!("read {dir}/{entry}: {error}"));
        let store = Rc::new(MemoryFileStore::new());
        store.set_file(format!("/plugins/{plugin}/manifest.yaml"), manifest);
        store.set_file_bytes(format!("/plugins/{plugin}/{entry}"), bytes);
        let resolver = self.host.resolver(store, Rc::clone(&self.contract));
        resolver
            .load(&format!("/plugins/{plugin}"))
            .unwrap_or_else(|error| panic!("resolve {plugin}: {error}"))
    }

    /// `spawn` 一条工厂并驱动到收敛；不是 `Active` 就 panic（不打印假数字）。
    fn spawn(&self, factory: &Rc<WasmPluginFactory>) -> Fiber {
        let fiber = factory
            .spawn(&self.root, Value::Null)
            .expect("spawn the wasm plugin");
        let _ = block_on(fiber.await_settled());
        assert_eq!(
            fiber.state(),
            FiberState::Active,
            "the plugin must activate (error: {:?})",
            fiber.error()
        );
        fiber
    }
}

/// 第 4 项：组件冷编译耗时（同一个 `hello.wasm` 连做 20 次 `Component::new`，取 p50 / p95）。
fn measure_component_compile(hello_wasm: &str) {
    let bytes =
        std::fs::read(hello_wasm).unwrap_or_else(|error| panic!("read {hello_wasm}: {error}"));
    println!("item4.component_bytes={}", bytes.len());
    let engine = build_engine(&WasmLimits::default()).expect("build the wasmtime engine");
    let mut samples = Vec::with_capacity(COMPONENT_COMPILE_RUNS);
    for run in 0..COMPONENT_COMPILE_RUNS {
        let started = Instant::now();
        let component = Component::new(&engine, &bytes)
            .unwrap_or_else(|error| panic!("compile run {run}: {error}"));
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        drop(component);
        samples.push(elapsed_ms);
    }
    report("item4", &samples, &[50, 95], "ms");
}

/// 第 5 项：实例化 + 激活耗时（组件编译一次、复用同一份 `Component`，20 次 `apply` 全程）。
fn measure_activation(hello_wasm: &str, hello_manifest: &str) {
    let root = silent_root();
    let host = WasmHost::new(WasmConfig::default());
    let manifest = load_manifest(hello_manifest);
    let bytes =
        std::fs::read(hello_wasm).unwrap_or_else(|error| panic!("read {hello_wasm}: {error}"));
    let component = Component::new(host.engine(), &bytes).expect("compile hello.wasm once");
    let contract = Rc::new(Contract::builder().build());
    let mut samples = Vec::with_capacity(ACTIVATION_RUNS);
    for run in 0..ACTIVATION_RUNS {
        let factory = host.factory(manifest.clone(), component.clone(), Rc::clone(&contract));
        let started = Instant::now();
        let fiber = factory.spawn(&root, Value::Null).expect("spawn hello");
        let _ = block_on(fiber.await_settled());
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(
            fiber.state(),
            FiberState::Active,
            "activation run {run} failed: {:?}",
            fiber.error()
        );
        dispose(&fiber);
        samples.push(elapsed_ms);
    }
    report("item5", &samples, &[50, 95], "ms");
}

/// 第 6 项：单实例常驻内存（空插件起 50 个实例，VmRSS 前后差 ÷ 50 + 组件的静态估算）。
fn measure_memory(hello_wasm: &str, hello_manifest: &str) {
    let root = silent_root();
    let host = WasmHost::new(WasmConfig::default());
    assert_eq!(
        host.limits().max_instances,
        64,
        "方案 §9.5 第 6 项的口径是「max_instances 调到 64」——默认限额就是 64"
    );
    let manifest = load_manifest(hello_manifest);
    let bytes =
        std::fs::read(hello_wasm).unwrap_or_else(|error| panic!("read {hello_wasm}: {error}"));
    let component = Component::new(host.engine(), &bytes).expect("compile hello.wasm once");
    match component.resources_required() {
        Some(resources) => {
            println!("item6.static.num_memories={}", resources.num_memories);
            println!("item6.static.num_tables={}", resources.num_tables);
            match resources.max_initial_memory_size {
                Some(pages) => {
                    println!("item6.static.max_initial_memory_pages={pages}");
                    // 1 wasm 页 = 64 KiB
                    println!("item6.static.max_initial_memory_kib={}", pages * 64);
                }
                None => println!("item6.static.max_initial_memory_pages=none"),
            }
        }
        None => {
            println!("item6.static=unavailable (the component instantiates imported core modules)")
        }
    }
    let contract = Rc::new(Contract::builder().build());
    let before_kib = vm_rss_kib();
    let mut fibers = Vec::with_capacity(MEMORY_INSTANCES);
    for run in 0..MEMORY_INSTANCES {
        let factory = host.factory(manifest.clone(), component.clone(), Rc::clone(&contract));
        let fiber = factory.spawn(&root, Value::Null).expect("spawn hello");
        let _ = block_on(fiber.await_settled());
        assert_eq!(
            fiber.state(),
            FiberState::Active,
            "instance {run} failed: {:?}",
            fiber.error()
        );
        fibers.push(fiber);
    }
    let after_kib = vm_rss_kib();
    // 反常显形：起 50 个实例之后 RSS 不该降（`saturating_sub` 会把下降静默吞成 0）。
    let delta_kib = if after_kib < before_kib {
        panic!(
            "VmRSS went down while spawning {MEMORY_INSTANCES} instances: before={before_kib} KiB, after={after_kib} KiB"
        );
    } else {
        after_kib - before_kib
    };
    println!("item6.instances={MEMORY_INSTANCES}");
    println!("item6.rss_before_kib={before_kib}");
    println!("item6.rss_after_kib={after_kib}");
    println!("item6.rss_delta_kib={delta_kib}");
    println!(
        "item6.per_instance_kib={:.1}",
        delta_kib as f64 / MEMORY_INSTANCES as f64
    );
    println!("item6.registry_count={}", host.registry().count());
    for fiber in &fibers {
        dispose(fiber);
    }
}

/// 第 7 项：跨边界无操作调用延迟（宿主经类型化代理调提供方 guest 的 `noop` 1000 次，取 p50 / p99）。
fn measure_calls(fixtures: &str) {
    let harness = Harness::new(&[NOOP_TYPED, PROBE_TYPED], true);
    let provider_factory = harness.load(fixtures, "measure-provider", "measure_provider.wasm");
    let provider = harness.spawn(&provider_factory);
    let noop = harness
        .root
        .get(&ServiceKey::<NoopProxy>::new(TYPED_NOOP))
        .expect("the typed noop proxy must be provided");
    assert_eq!(NoopProxy::SERVICE_NAME, TYPED_NOOP);
    for call in 0..WARMUP_CALLS {
        assert_eq!(noop.noop(), Ok(1), "warm-up noop call {call}");
    }
    let mut samples = Vec::with_capacity(LATENCY_CALLS);
    for call in 0..LATENCY_CALLS {
        let started = Instant::now();
        let outcome = noop.noop();
        let elapsed_us = started.elapsed().as_secs_f64() * 1_000_000.0;
        assert_eq!(outcome, Ok(1), "noop call {call}");
        samples.push(elapsed_us);
    }
    report("item7", &samples, &[50, 99], "us");
    dispose(&provider);
}

/// 第 8 项：空闲开销（`auto_tick = None` 与 `Some(5ms)` 各 10 秒：线程数 + CPU 时间）。
fn measure_idle(hello_wasm: &str, hello_manifest: &str) {
    let modes: [(&str, Option<Duration>); 2] = [
        ("no_ticker", None),
        ("ticker_5ms", Some(Duration::from_millis(5))),
    ];
    for (label, auto_tick) in modes {
        let root = silent_root();
        let host = WasmHost::new(WasmConfig {
            auto_tick,
            ..WasmConfig::default()
        });
        let manifest = load_manifest(hello_manifest);
        let bytes =
            std::fs::read(hello_wasm).unwrap_or_else(|error| panic!("read {hello_wasm}: {error}"));
        let component = Component::new(host.engine(), &bytes).expect("compile hello.wasm once");
        let contract = Rc::new(Contract::builder().build());
        let factory = host.factory(manifest, component, contract);
        let fiber = factory.spawn(&root, Value::Null).expect("spawn hello");
        let _ = block_on(fiber.await_settled());
        assert_eq!(
            fiber.state(),
            FiberState::Active,
            "idle probe ({label}) failed to activate: {:?}",
            fiber.error()
        );
        let threads_before = status_u64("Threads:");
        let cpu_before = cpu_ticks();
        let started = Instant::now();
        std::thread::sleep(Duration::from_secs(IDLE_SECONDS));
        let wall_ms = started.elapsed().as_secs_f64() * 1000.0;
        let cpu_after = cpu_ticks();
        let threads_after = status_u64("Threads:");
        let cpu_delta_ticks = cpu_after.saturating_sub(cpu_before);
        println!("item8.{label}.threads_before={threads_before}");
        println!("item8.{label}.threads_after={threads_after}");
        println!("item8.{label}.cpu_ticks={cpu_delta_ticks}");
        // Linux 的 USER_HZ 恒为 100 → 1 tick = 10 ms
        println!("item8.{label}.cpu_ms={:.1}", cpu_delta_ticks as f64 * 10.0);
        println!("item8.{label}.wall_ms={wall_ms:.1}");
        dispose(&fiber);
    }
}

/// 第 9 项：动态服务调用延迟（B 调 A 的 noop 1000 次 × 两条路径，与类型化路径逐项对照）。
fn measure_dynamic_bridge(fixtures: &str) {
    // ① 类型化路径：宿主绑定表认识 measure-typed 的 noop + probe（func_wrap 代理转发）。
    let typed = {
        let harness = Harness::new(&[NOOP_TYPED, PROBE_TYPED], true);
        let provider_factory = harness.load(fixtures, "measure-provider", "measure_provider.wasm");
        let consumer_factory = harness.load(fixtures, "measure-consumer", "measure_consumer.wasm");
        let provider = harness.spawn(&provider_factory);
        let consumer = harness.spawn(&consumer_factory);
        let probe = harness
            .root
            .get(&ServiceKey::<ProbeProxy>::new(TYPED_PROBE))
            .expect("the typed probe proxy must be provided");
        assert_eq!(ProbeProxy::SERVICE_NAME, TYPED_PROBE);
        let samples = time_probe_typed(&probe);
        dispose(&consumer);
        dispose(&provider);
        samples
    };
    // ② 动态路径：宿主绑定表**空**（两条接口都走动态桥：func_new + Val 转发）。
    let dynamic = {
        let harness = Harness::new(&[], true);
        assert_eq!(
            harness.contract.service_bindings().count(),
            0,
            "the dynamic path needs an empty host binding table"
        );
        let provider_factory = harness.load(fixtures, "measure-provider", "measure_provider.wasm");
        let consumer_factory = harness.load(fixtures, "measure-consumer", "measure_consumer.wasm");
        let provider = harness.spawn(&provider_factory);
        let consumer = harness.spawn(&consumer_factory);
        let probe = dynamic_handle(&harness.root, DYN_PROBE);
        let samples = time_probe_dynamic(&probe);
        dispose(&consumer);
        dispose(&provider);
        samples
    };
    report("item9.typed", &typed, &[50, 99], "us");
    report("item9.dynamic", &dynamic, &[50, 99], "us");
    let typed_p50 = sample_percentile(&typed, 50.0);
    let typed_p99 = sample_percentile(&typed, 99.0);
    let dynamic_p50 = sample_percentile(&dynamic, 50.0);
    let dynamic_p99 = sample_percentile(&dynamic, 99.0);
    println!("item9.p50_ratio={:.2}", dynamic_p50 / typed_p50);
    println!("item9.p99_ratio={:.2}", dynamic_p99 / typed_p99);
    println!("item9.calls_each_path={LATENCY_CALLS}");
}

/// 类型化路径的 1000 次计时（宿主调 `probe.once()`：宿主 → 消费方 → 类型化代理 → 提供方）。
fn time_probe_typed(probe: &ProbeProxy) -> Vec<f64> {
    for call in 0..WARMUP_CALLS {
        assert_eq!(probe.once(), Ok(1), "warm-up typed probe {call}");
    }
    let mut samples = Vec::with_capacity(LATENCY_CALLS);
    for call in 0..LATENCY_CALLS {
        let started = Instant::now();
        let outcome = probe.once();
        let elapsed_us = started.elapsed().as_secs_f64() * 1_000_000.0;
        assert_eq!(outcome, Ok(1), "typed probe call {call}");
        samples.push(elapsed_us);
    }
    samples
}

/// 动态路径的 1000 次计时（宿主调 `WasmService::call("once")`：宿主 → 消费方 → 动态桥 → 提供方）。
fn time_probe_dynamic(probe: &Rc<WasmService>) -> Vec<f64> {
    for call in 0..WARMUP_CALLS {
        assert_eq!(
            call_probe_dynamic(probe),
            Ok(1),
            "warm-up dynamic probe {call}"
        );
    }
    let mut samples = Vec::with_capacity(LATENCY_CALLS);
    for call in 0..LATENCY_CALLS {
        let started = Instant::now();
        let outcome = call_probe_dynamic(probe);
        let elapsed_us = started.elapsed().as_secs_f64() * 1_000_000.0;
        assert_eq!(outcome, Ok(1), "dynamic probe call {call}");
        samples.push(elapsed_us);
    }
    samples
}

/// 一次动态 probe 调用：`once()` 返回 `result<u32, string>`（`Val::Result`）。
fn call_probe_dynamic(probe: &Rc<WasmService>) -> Result<u32, String> {
    let values = probe.call("once", &[]).expect("call the dynamic probe");
    assert_eq!(values.len(), 1, "once returns exactly one value");
    result_u32(&values[0])
}

/// 内核里按接口全名取动态服务句柄（`ctx.provide_named` 登记的那一个）。
fn dynamic_handle(root: &Context, interface: &str) -> Rc<WasmService> {
    root.service(interface)
        .unwrap_or_else(|| panic!("dynamic service `{interface}` must be registered in the kernel"))
        .downcast::<WasmService>()
        .unwrap_or_else(|_| panic!("service `{interface}` must be a WasmService handle"))
}

/// 动态调用返回的 `Val::Result(Ok(Some(U32(n))))` → `Ok(n)`；`Err(string)` → `Err(string)`。
fn result_u32(value: &Val) -> Result<u32, String> {
    match value {
        Val::Result(Ok(Some(inner))) => match inner.as_ref() {
            Val::U32(number) => Ok(*number),
            other => panic!("expected a u32 ok payload, got {other:?}"),
        },
        Val::Result(Err(Some(inner))) => match inner.as_ref() {
            Val::String(message) => Err(message.clone()),
            other => panic!("expected a string err payload, got {other:?}"),
        },
        other => panic!("expected a result value, got {other:?}"),
    }
}

/// 取一个 `--flag <value>`；缺了直接退 2（不拿默认值补齐路径）。
fn flag(args: &[String], name: &str) -> String {
    for pair in args.windows(2) {
        if pair[0] == name {
            return pair[1].clone();
        }
    }
    usage_and_exit(&format!("missing `{name} <value>`"));
}

/// 打用法并退 2。
fn usage_and_exit(message: &str) -> ! {
    eprintln!("m4-resource-measure: {message}");
    eprintln!(
        "usage: m4-resource-measure <component-compile|activate|memory|call-latency|idle|dynamic-bridge> \
         [--hello-wasm <path>] [--hello-manifest <path>] [--fixtures <dir>]"
    );
    std::process::exit(2);
}

fn main() {
    let mut args = std::env::args().skip(1);
    let command = args
        .next()
        .unwrap_or_else(|| usage_and_exit("missing subcommand"));
    let rest: Vec<String> = args.collect();
    match command.as_str() {
        "component-compile" => measure_component_compile(&flag(&rest, "--hello-wasm")),
        "activate" => measure_activation(
            &flag(&rest, "--hello-wasm"),
            &flag(&rest, "--hello-manifest"),
        ),
        "memory" => measure_memory(
            &flag(&rest, "--hello-wasm"),
            &flag(&rest, "--hello-manifest"),
        ),
        "call-latency" => measure_calls(&flag(&rest, "--fixtures")),
        "idle" => measure_idle(
            &flag(&rest, "--hello-wasm"),
            &flag(&rest, "--hello-manifest"),
        ),
        "dynamic-bridge" => measure_dynamic_bridge(&flag(&rest, "--fixtures")),
        other => usage_and_exit(&format!("unknown subcommand `{other}`")),
    }
}
