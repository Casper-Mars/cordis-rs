//! 契约面（D-M5-17）与宿主接线的**进程内**用例：直接调 `Host::start` / `Host::shutdown`，
//! 断言 `WasmConfig` 与 `Contract` 的逐字段形状（空事件表 / 无服务绑定 / TimerPort / auto_tick /
//! dynamic_services = false）、`host.yaml` 的 wasm 段怎么落到宿主上，以及用真组件证明
//! 「无服务绑定表 + dynamic_services = false」会把服务接口 import 拒成 `wasm.interface_missing`。
//!
//! 黑盒（起真进程 + 信号）的用例在 tests/host.rs；信号判据在 tests/host_signals.rs。

mod support;

use std::fs;
use std::time::Duration;

use cordis_loader::observer::EntryPhase;
use cordis_plugin_store::Home;
use cordis_wasm::WasmLimits;
use rscordis::host::{Host, ShutdownSummary, WASM_LABEL};
use rscordis::resolve::DEFAULT_AUTO_TICK_MS;

fn empty_home(label: &str) -> (support::TempDir, Home) {
    let temp = support::TempDir::new(label);
    let home_dir = temp.join("home");
    fs::create_dir_all(&home_dir).expect("create home");
    let home = support::home_at(&home_dir);
    (temp, home)
}

/// D-M5-17：空事件表、无服务绑定表、四个能力接口恒在、TimerPort 在契约里、
/// `WasmConfig { dynamic_services: false, auto_tick: Some(5ms), limits: 默认, label: "wasm" }`。
#[test]
fn contract_face_is_d_m5_17() {
    let (_temp, home) = empty_home("host-contract");
    let host = Host::start(&home).expect("start host");

    let config = host.wasm_config();
    assert_eq!(config.label, WASM_LABEL);
    assert!(
        !config.dynamic_services,
        "D-M5-17：dynamic_services = false"
    );
    assert_eq!(config.auto_tick, Some(Duration::from_millis(5)));
    assert_eq!(config.limits, WasmLimits::default());
    assert_eq!(DEFAULT_AUTO_TICK_MS, 5);
    assert!(
        host.wasm_host().auto_tick_running(),
        "auto_tick = Some(5ms) → epoch ticker 线程在跑"
    );

    let contract = host.contract();
    assert_eq!(
        contract.events().count(),
        0,
        "空事件表：本期不提供任何宿主事件"
    );
    assert_eq!(contract.service_bindings().count(), 0, "无服务绑定表");
    assert!(
        contract.timer_port().is_some(),
        "TimerPort 恒在（§5.5 第 5 步）"
    );
    // 四个宿主接口（log / timer / effect / event）是 M4 编进宿主的常量表，恒在。
    for name in [
        "cordis:plugin/logs@0.1.0",
        "cordis:plugin/timers@0.1.0",
        "cordis:plugin/effects@0.1.0",
        "cordis:plugin/events-in@0.1.0",
    ] {
        assert!(
            contract.host_interface(name).is_some(),
            "宿主接口表缺 {name}"
        );
    }

    assert!(host.entries().is_empty(), "空宿主没有 entry");
    assert!(host.manifest().is_empty());
    assert_eq!(
        host.shutdown(),
        ShutdownSummary {
            active: 0,
            residual: 0
        }
    );
}

/// `host.yaml` 的 `wasm` 段（§6.5）：写了字段按写的来、没写的用默认；`auto_tick_ms` 落到 `auto_tick`。
#[test]
fn host_yaml_wasm_section_feeds_the_wasm_config() {
    let (_temp, home) = empty_home("host-yaml-wasm");
    fs::write(
        home.host_yaml(),
        "host_version: 1
wasm:
  limits:
    fuel: 1000
    time_ms: 0
  auto_tick_ms: 7
",
    )
    .expect("write host.yaml");
    let host = Host::start(&home).expect("start host");
    let config = host.wasm_config();
    assert_eq!(config.limits.fuel, 1000);
    assert_eq!(config.limits.time_ms, 0);
    assert_eq!(
        config.limits.memory_bytes,
        WasmLimits::default().memory_bytes,
        "没写的字段用默认"
    );
    assert_eq!(config.auto_tick, Some(Duration::from_millis(7)));
    assert_eq!(config.label, "wasm");
    assert!(!config.dynamic_services);
    let summary = host.shutdown();
    assert_eq!(summary.active, 0);
    assert_eq!(summary.residual, 0);
}

/// 真组件证明「无服务绑定表 + dynamic_services = false」：greeter-consumer import 了
/// `cordis:plugin-services/greeter@0.1.0`，rscordis 不认识 → `wasm.interface_missing`，entry 留 Failed。
#[test]
fn service_interface_is_rejected_without_any_binding() {
    let (_temp, home) = empty_home("host-no-services");
    support::install_plugin(
        &support::fixtures_dir().join("greeter-consumer"),
        &home.version_dir("consumer", "0.1.0"),
    );
    support::write_lock(&home, &[("consumer", Some("0.1.0"))]);
    fs::write(
        home.plugins_yaml(),
        "- id: consumer
  name: consumer
  disabled: false
",
    )
    .expect("write plugins.yaml");

    let host = Host::start(&home).expect("start host");
    let snapshot = host
        .entries()
        .iter()
        .find(|entry| entry.id() == "managed:consumer")
        .cloned()
        .expect("consumer entry in the snapshot");
    assert_eq!(snapshot.phase(), EntryPhase::Failed, "{snapshot:?}");
    let error = snapshot.error().expect("consumer error");
    assert!(error.contains("wasm.interface_missing"), "{error}");

    let summary = host.shutdown();
    assert_eq!(summary.active, 0);
    assert_eq!(summary.residual, 0);
}
