//! M2 退出条件 ①（设计 §9.2 的宿主接线顺序 + §10.1 的验收判定）：一份 `cordis.yaml` 装配成树。
//!
//! 装配走 §9.2 第 4 步的**文件装配**那条路：`Runtime::builder(RuntimeConfig).build()` →
//! `root_context()` → 准备 `Rc<MemoryFileStore>` / `Rc<StaticResolver>` →
//! `ctx.plugin(LoaderPlugin { store, resolver }, {"base_url": "…"})` → 挂一条 `cordis:include` entry。
//! fixture 在 `tests/fixtures/m2-e2e/`：`cordis.yaml`（主文件，含 `cordis:include` 行 + `group: true`
//! 子树 + 两条 patch 覆盖 + `isolate` 行 + `disabled` 行）与 `demo-plugin.yaml`（include 行引用的
//! 文件）。两份都用 `include_str!` 读进内存 `MemoryFileStore`（loader 的测试不碰 `std::fs`）。
//!
//! 覆盖：树形状（include 行 / group 子树 / patch insert 的行 / disabled 行 / 按 id 覆盖后的选项）、
//! fiber 状态（普通行 Active、disabled 行不启动、group 与 include 载体）、生效配置（patch 覆盖 +
//! include 文件的值 + 共享 isolate realm 的台账）、`Include::refresh()` 只重挂改的那条并重放 patch
//! （T-RELOAD-03 / 06 的组合场景）、§9.2 第 6 步的关停顺序。
//!
//! 基线归属：T-RELOAD-03（每次重读重放 overlay patches 与 inserted entries）与本用例的两条 patch 对应；
//! T-RELOAD-06（启动后组合共享同一 isolate realm 的一组行）的 realm 台账面在这里（一条 `isolate` 行 + 共享
//! label 进 `Realms`）；T-RELOAD-04 的精确形状（后一层 patch 命中前一层 `insert` 的行）与「组内多行共享
//! 同一个 realm」由 `crates/cordis-loader/tests/include.rs` 的既有用例覆盖
//! （`a_later_patch_layer_can_configure_or_disable_a_row_an_earlier_layer_inserted` /
//! `a_group_in_the_included_file_shares_one_isolate_realm_between_its_rows`）—— 本次的两条 patch 按验收判据
//! 是「一条 insert + 一条按 id 覆盖已有行」，不把后一层指向前一层插入的行。
//!
//! feature 门（T7 补）：这份装配用 `cordis-loader` 的内存 `FileStore`，而它是 `std-fs` 才有的
//! optional 依赖 —— 关掉 `std-fs` 时这个用例文件整块不编（与 `tests/file_store.rs` 同口径）。
//! `cargo test -p cordis-runtime --no-default-features` 因此能跑（只少了 std-fs / std-watch 两面的用例）。

#![cfg(feature = "std-fs")]

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::Path;
use std::rc::Rc;

use cordis_core::{Context, CordisError, ErrorCode, Fiber, FiberState, LocalBoxFuture, Plugin};
use cordis_loader::entry::{Entry, EntryOptions};
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::include::Include;
use cordis_loader::loader::{Loader, LoaderPlugin, LOADER_KEY};
use cordis_loader::observer::EntryPhase;
use cordis_loader::resolve::{plugin_factory, StaticResolver};
use cordis_loader::tree::EntryTree;
use cordis_loader::value::ConfigValue;
use cordis_runtime::{Runtime, RuntimeConfig, RuntimeHandle};
use serde_json::{json, Value};

const CORDIS_YAML: &str = include_str!("fixtures/m2-e2e/cordis.yaml");
const DEMO_YAML: &str = include_str!("fixtures/m2-e2e/demo-plugin.yaml");
/// `base_url`：树的根，也是 `./cordis.yaml` 的解析基准。
const BASE_URL: &str = "/proj/cordis.yaml";
/// `cordis:include` 行的 `path` 相对 `base_url` 解析出来的文件（`store` 里的键）。
const DEMO_FILE: &str = "/proj/demo-plugin.yaml";
/// `isolate` 行用的共享 label（`isolate: { "demo.svc": "<label>" }` 走 GlobalRealm）。
const SHARED_LABEL: &str = "demo-shared";
/// `isolate` 表里的服务名。
const SVC: &str = "demo.svc";
/// 会被装配起来的普通行（含 group 子项、include 子项与 patch 的 insert 行）。
const WORKERS: [&str; 6] = [
    "main:incl:demo",
    "main:incl:keep",
    "main:incl:extra",
    "main:worker-a",
    "main:worker-b",
    "main:shared",
];

/// 把一段时间跑到完成：`RuntimeHandle::block_on` 同时驱动逻辑环（`LocalSet`）。
fn drive<F: Future>(handle: &RuntimeHandle, future: F) -> F::Output {
    handle.block_on(future).expect("驱动逻辑环")
}

/// 记录 apply 次数与每次拿到的 `config`：断言「哪些行起来了 / 重挂了几次 / 拿到什么配置」。
struct DemoWorker {
    applies: Rc<Cell<usize>>,
    seen: Rc<RefCell<Vec<Value>>>,
}

impl Plugin for DemoWorker {
    type Config = Value;

    fn name(&self) -> &str {
        "demo-worker"
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        self.applies.set(self.applies.get() + 1);
        self.seen.borrow_mut().push(config);
        Box::pin(async { Ok(()) })
    }
}

/// 一次完整的装配现场：Runtime / 树 / 注入物 / 观察计数。
struct Assembly {
    /// 持有 Runtime：丢掉它执行器就跟着没了（`Runtime::handle` 拿到的是纯数据句柄）。
    runtime: Runtime,
    handle: RuntimeHandle,
    root: Context,
    store: Rc<MemoryFileStore>,
    tree: EntryTree,
    loader: Rc<Loader>,
    loader_fiber: Fiber,
    applies: Rc<Cell<usize>>,
    seen: Rc<RefCell<Vec<Value>>>,
}

impl Assembly {
    /// §9.2 的接线顺序：1 建 Runtime → `root_context()`；2 准备注入物（`Rc<StdFileStore>` 或宿主自己的
    /// `FileStore` + `Rc<StaticResolver>`）；3 `ctx.plugin(LoaderPlugin, {"base_url": "…"})`；
    /// 4 挂一条 `cordis:include` entry 走文件装配。
    fn build() -> Self {
        let runtime = Runtime::builder(RuntimeConfig::default())
            .build()
            .expect("建 Runtime");
        let handle = runtime.handle();
        let root = runtime.root_context();

        // 2. 注入物：内存 FileStore + 静态解析表（本项目里没有 `.cordis` / `cordis.toml` 项目标记）。
        let store = Rc::new(MemoryFileStore::new());
        store.set_file(BASE_URL, CORDIS_YAML);
        store.set_file(DEMO_FILE, DEMO_YAML);
        let resolver = Rc::new(StaticResolver::new(|_: &Path| false));
        let applies = Rc::new(Cell::new(0));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let (slot_applies, slot_seen) = (applies.clone(), seen.clone());
        resolver.register(
            "demo-worker",
            plugin_factory(move || DemoWorker {
                applies: slot_applies.clone(),
                seen: slot_seen.clone(),
            }),
        );

        // 3. 装 Loader 插件：装上之后 `loader` 服务可用（`LOADER_KEY`），`base_url` 决定树的根。
        let loader_fiber = root
            .plugin(
                LoaderPlugin::new(store.clone(), resolver.clone()),
                json!({ "base_url": BASE_URL }),
            )
            .expect("装载 LoaderPlugin");
        drive(&handle, loader_fiber.await_settled()).expect("LoaderPlugin 激活");
        let loader = root.get(&LOADER_KEY).expect("loader 服务");
        let tree = loader.entry_tree().clone();

        // 4. 文件装配：挂一条 `cordis:include` entry，文件内容由 Include 读链读进来。
        let id = drive(
            &handle,
            tree.create(
                EntryOptions::from_json(&json!({
                    "id": "main",
                    "name": "cordis:include",
                    "config": { "path": "./cordis.yaml" }
                })),
                None,
                None,
            ),
        )
        .expect("挂根 include entry");
        assert_eq!(id, "main");

        let assembly = Self {
            runtime,
            handle,
            root,
            store,
            tree,
            loader,
            loader_fiber,
            applies,
            seen,
        };
        assembly.drive_to_rest();
        assembly
    }

    /// 把整棵树（含全部嵌套子树）推到稳定态：逐条等 fiber 收敛，再等 loader 的在飞任务清空。
    fn drive_to_rest(&self) {
        for entry in self.tree.entries() {
            if let Some(fiber) = entry.fiber() {
                drive(&self.handle, fiber.await_settled()).expect("entry fiber 收敛");
            }
        }
        drive(&self.handle, self.loader.await_ready());
    }

    fn entry(&self, id: &str) -> Rc<Entry> {
        self.tree
            .resolve(id)
            .unwrap_or_else(|error| panic!("entry {id} 应该能解析：{error}"))
    }

    /// 选项里的 `config`（patch 覆盖后的形状）。
    fn config(&self, id: &str) -> Option<Value> {
        self.entry(id).options().config().map(ConfigValue::to_json)
    }

    fn phase(&self, id: &str) -> EntryPhase {
        self.entry(id).phase()
    }

    /// 某条 entry 的根 fiber 身份（没起来就是 `None`）。
    fn uid(&self, id: &str) -> Option<u64> {
        self.entry(id).fiber().and_then(|fiber| fiber.uid())
    }

    /// 某条 entry 的根 fiber 的**配置轮次**（`Fiber::config_revision`：`update()` 推进它）：
    /// 用来断言「只有改的那条重跑了 apply」。
    fn config_revision(&self, id: &str) -> Option<u64> {
        self.entry(id).fiber().map(|fiber| fiber.config_revision())
    }
}

/// M2 退出条件 ①：示例配置正确装配 —— 树形状 / fiber 状态 / 生效配置。
#[test]
fn the_sample_configuration_assembles_with_the_expected_tree_fiber_states_and_effective_config() {
    let fx = Assembly::build();

    // ---- 树形状：宿主挂的 include entry → cordis.yaml 的行 → 嵌套 include 的行 ----
    let main = fx.entry("main");
    assert_eq!(main.options().name(), Some("cordis:include"));
    assert_eq!(fx.phase("main"), EntryPhase::Active);
    assert!(
        main.subtree().is_some(),
        "include entry 有自己的文件树（cordis.yaml 的行住在这里）"
    );

    let incl = fx.entry("main:incl");
    assert_eq!(
        incl.options().name(),
        Some("cordis:include"),
        "cordis.yaml 里的第一条是 cordis:include 行"
    );
    assert_eq!(
        fx.config("main:incl"),
        Some(json!({
            "path": "./demo-plugin.yaml",
            "patches": [
                { "insert": [{ "id": "extra", "name": "demo-worker", "config": { "value": 100 } }] },
                { "id": "demo", "config": { "value": "patched" } }
            ]
        })),
        "include 行的 config 原样保留（path + 两条 patch）"
    );
    assert!(
        incl.subtree().is_some(),
        "嵌套的 include 行也有自己的文件树（demo-plugin.yaml 的行）"
    );

    let group = fx.entry("main:group");
    assert!(group.options().group(), "group: true 的子树");
    assert_eq!(group.options().name(), Some("cordis:group"));

    // 下面把两条 patch 的结果都查出来 —— insert 的行与按 id 覆盖的行。
    assert_eq!(fx.config("main:incl:extra"), Some(json!({ "value": 100 })));
    assert_eq!(
        fx.config("main:incl:demo"),
        Some(json!({ "value": "patched" })),
        "按 id 覆盖的 patch 生效（文件里本来是 base）"
    );
    assert_eq!(
        fx.config("main:incl:keep"),
        Some(json!({ "value": 7 })),
        "include 文件的值被读进来，没被 patch 命中的行保持文件值"
    );

    // disabled 行与 isolate 行都在树上。
    assert_eq!(fx.config("main:napping"), Some(json!({ "value": 4 })));
    assert_eq!(fx.config("main:shared"), Some(json!({ "value": 3 })));

    // ---- fiber 状态：普通行 Active、disabled 行不启动、载体行为 ----
    for id in WORKERS {
        let entry = fx.entry(id);
        let fiber = entry
            .fiber()
            .unwrap_or_else(|| panic!("{id} 应该起了一条 fiber"));
        assert_eq!(fiber.state(), FiberState::Active, "{id} 的 fiber 是 Active");
        assert_eq!(fx.phase(id), EntryPhase::Active, "{id} 的观察态是 Active");
    }
    let group_fiber = group.fiber().expect("group 载体 fiber");
    assert_eq!(group_fiber.name(), "cordis:group");
    assert_eq!(group_fiber.state(), FiberState::Active);
    assert_eq!(fx.phase("main:group"), EntryPhase::Active);
    let subgroup = group.subgroup().expect("组 entry 回填了 subgroup");
    for child in ["main:worker-a", "main:worker-b"] {
        assert_eq!(
            fx.entry(child).parent(),
            subgroup,
            "{child} 是 group 子树的子项"
        );
    }
    let incl_fiber = incl.fiber().expect("include 载体 fiber");
    assert_eq!(incl_fiber.name(), "cordis:include");
    assert_eq!(incl_fiber.state(), FiberState::Active);

    let napping = fx.entry("main:napping");
    assert!(napping.options().disabled(), "选项里写着 disabled: true");
    assert!(napping.disabled(), "disabled 沿父链判定也是真");
    assert!(napping.fiber().is_none(), "disabled 行不启动：没有 fiber");
    assert_eq!(fx.phase("main:napping"), EntryPhase::Disabled);

    // ---- 生效配置：patch 覆盖生效、include 文件的值被读进来 ----
    assert_eq!(
        fx.entry("main:incl:demo")
            .fiber()
            .expect("demo fiber")
            .config_effective(),
        Some(json!({ "value": "patched" })),
        "demo 的生效配置是 patch 覆盖后的值"
    );
    assert_eq!(
        fx.entry("main:incl:keep")
            .fiber()
            .expect("keep fiber")
            .config_effective(),
        Some(json!({ "value": 7 })),
        "keep 的生效配置来自 include 文件"
    );

    // 六个普通行各 apply 一次；disabled 行一次都没有；被 patch 覆盖掉的 base 值从没进过插件。
    assert_eq!(fx.applies.get(), WORKERS.len(), "六个普通行各 apply 一次");
    let seen = fx.seen.borrow().clone();
    assert!(seen.contains(&json!({ "value": "patched" })));
    assert!(seen.contains(&json!({ "value": 7 })));
    assert!(
        seen.contains(&json!({ "value": 100 })),
        "patch insert 的行起来了"
    );
    assert!(
        !seen.contains(&json!({ "value": "base" })),
        "被 patch 覆盖掉的 base 值没有进过插件"
    );
    assert!(
        !seen.contains(&json!({ "value": 4 })),
        "disabled 行的配置没有进过插件"
    );

    // ---- isolate 行的作用域台账：label 进了共享 realm 登记表 ----
    let label = fx
        .tree
        .realms()
        .shared_label(SHARED_LABEL, SVC)
        .expect("共享 realm 登记表里有 (demo-shared, demo.svc) 这一格");
    assert_eq!(fx.tree.realms().shared_count(), 1, "只有这一张共享表");
    assert_eq!(
        fx.entry("main:shared")
            .ctx()
            .scope_label(SVC)
            .map(|l| l.id()),
        Some(label.id()),
        "isolate 行的上下文解析到这个 label"
    );
    assert!(
        fx.root.scope_label(SVC).is_none(),
        "根作用域里没有这张表：realm 是 entry 私有的覆盖，不上浮"
    );
}

/// T-RELOAD-03 / 06 的组合场景：`Include::refresh()` 只重挂文件里改过的那条，patch 被重放，
/// 共享 realm 与其它行的 fiber 身份不变。
#[test]
fn refreshing_the_included_file_remounts_only_the_edited_row_and_replays_the_patches() {
    let fx = Assembly::build();
    let incl = fx.entry("main:incl");
    let include = Include::from_tree(&incl.subtree().expect("include 子树")).expect("include 句柄");

    let before_applies = fx.applies.get();
    let before: Vec<Option<u64>> = WORKERS.iter().map(|id| fx.config_revision(id)).collect();
    let before_uids: Vec<Option<u64>> = WORKERS.iter().map(|id| fx.uid(id)).collect();
    let before_group = fx.config_revision("main:group");
    let before_label = fx.tree.realms().shared_label(SHARED_LABEL, SVC);

    // 只改 include 文件里的一条（keep: 7 → 8），别的字节不动。
    let edited = DEMO_YAML.replace("value: 7", "value: 8");
    assert_ne!(edited, DEMO_YAML, "fixture 里应当有 keep 那一行");
    fx.store.set_file(DEMO_FILE, edited);
    drive(&fx.handle, include.refresh()).expect("refresh 读回改过的文件");
    fx.drive_to_rest();

    assert_eq!(
        fx.config("main:incl:keep"),
        Some(json!({ "value": 8 })),
        "只改的那条值更新了"
    );
    let after: Vec<Option<u64>> = WORKERS.iter().map(|id| fx.config_revision(id)).collect();
    let changed: Vec<&str> = WORKERS
        .iter()
        .zip(before.iter().zip(after.iter()))
        .filter(|(_, (old, new))| old != new)
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(
        changed,
        vec!["main:incl:keep"],
        "只有改过的 keep 重跑了 apply，邻居与 patch 行都不动"
    );
    let after_uids: Vec<Option<u64>> = WORKERS.iter().map(|id| fx.uid(id)).collect();
    assert_eq!(
        after_uids, before_uids,
        "六条普通行的 fiber 身份都保住（改配置不换 fiber）"
    );
    assert_eq!(
        fx.applies.get(),
        before_applies + 1,
        "重读只多 apply 一次（其余行不重挂）"
    );

    // patch 被重放：覆盖与 insert 行仍在，且不重挂。
    assert_eq!(
        fx.config("main:incl:demo"),
        Some(json!({ "value": "patched" })),
        "重读后按 id 的覆盖仍生效（patch 被重放）"
    );
    assert_eq!(fx.config("main:incl:extra"), Some(json!({ "value": 100 })));
    assert_eq!(
        fx.entry("main:incl:demo")
            .fiber()
            .expect("demo fiber")
            .config_effective(),
        Some(json!({ "value": "patched" }))
    );

    // 组、disabled 行与共享 realm 都不受重读影响。
    assert_eq!(
        fx.config_revision("main:group"),
        before_group,
        "group 载体不重跑 apply"
    );
    assert_eq!(fx.phase("main:napping"), EntryPhase::Disabled);
    assert!(fx.entry("main:napping").fiber().is_none());
    assert_eq!(
        fx.tree.realms().shared_label(SHARED_LABEL, SVC),
        before_label,
        "共享 realm 的 label 跨重读不变"
    );
    assert_eq!(fx.tree.realms().shared_count(), 1);
}

/// §9.2 第 6 步的关停顺序：`Include::stop` → Loader 插件卸载 → 根 fiber 卸载 → `Runtime::shutdown`。
///
/// Rust 侧「根 fiber 卸载」与「Runtime 关停」是同一个动作（K4：根 fiber 的 `dispose` 等于
/// `restart`，`shutdown()` 就是它 + 等清理 + 释放执行器），所以最后两步由 `shutdown()` 一次走完。
#[test]
fn shutdown_follows_the_inline_order_from_include_stop_to_runtime_shutdown() {
    let fx = Assembly::build();
    let incl = fx.entry("main:incl");
    let subtree = incl.subtree().expect("include 子树");
    let include = Include::from_tree(&subtree).expect("include 句柄");

    // 1. Include::stop：最后一次 flush + 停子树。
    drive(&fx.handle, include.stop());
    assert!(
        subtree.entries().is_empty(),
        "include 子树停掉后不留 entry：{:?}",
        subtree.entries().iter().map(|e| e.id()).collect::<Vec<_>>()
    );
    assert!(
        fx.tree.resolve("main:incl:demo").is_err(),
        "include 的子项随子树一起被停"
    );
    assert_eq!(
        fx.phase("main"),
        EntryPhase::Active,
        "父 include 的载体还活着"
    );

    // 2. Loader 插件卸载：树释放、子 fiber dispose。
    let main_fiber = fx.entry("main").fiber().expect("main 载体 fiber");
    drive(&fx.handle, fx.loader_fiber.dispose());
    assert_eq!(fx.loader_fiber.state(), FiberState::Disposed);
    assert_eq!(
        main_fiber.state(),
        FiberState::Disposed,
        "Loader 插件卸载把树上的子 fiber 一起拆掉"
    );

    // 3 + 4. 根 fiber 卸载 → Runtime::shutdown（同一个动作，见本用例的文档注释）。
    drive(&fx.handle, fx.handle.shutdown());
    assert!(
        fx.root.fiber().effects().is_empty(),
        "根 fiber 不留 effect 条目：{:?}",
        fx.root.fiber().effects()
    );
    assert_eq!(
        fx.root.fiber().state(),
        FiberState::Active,
        "根 fiber 的 dispose 等于 restart（K4）：卸载完 effect 之后回到 Active"
    );
    assert_eq!(fx.loader_fiber.state(), FiberState::Disposed);
    assert_eq!(
        fx.runtime
            .handle()
            .spawn_local(async {})
            .expect_err("关闭之后执行器不再收任务")
            .code,
        ErrorCode::Internal,
        "Runtime::shutdown 释放执行器"
    );
}
