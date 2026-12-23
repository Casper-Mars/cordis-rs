//! 热换与回滚（M4 方案 §8.6 / AC-08；用例 `w_m4_08a_` / `w_m4_08b_`）：**复用** M3 的三件重载入口
//! （`EntryTree::reload_entry` / `EntryTree::reload_entry_with` / `Entry::current_factory`），
//! 不新造 swap 机制、不改 `cordis-loader`。
//!
//! ## 一次热换走的路（§8.6 第 1–6 步）
//!
//! 1. 记下旧工厂（`entry.current_factory()`）—— 回滚要装回的就是它（工厂里钉着旧字节与旧清单，
//!    磁盘上已经换成新文件也不影响，§8.1 第 3 步）；
//! 2. `reload_entry(id)`：按 entry 的 `name` **重新解析**（读清单 → 读字节 → 编译 → 加载前校验，
//!    全在碰旧实例之前）→ 发 `loader/partial-dispose` → 卸旧纤维 → 用新工厂装新实例 → 等收敛；
//! 3. 解析期失败（缺接口 / 版本不兼容 / 字节坏 / 清单坏）：loader 的既有路径**不碰旧实例**（不卸、
//!    不记错、不换工厂）—— 结果里 `error` 是那条根因错、`restored = false`、`to` 是原样观察态；
//! 4. 新版本激活失败（`apply` 返回错，典型是 `start` 里 trap）：`to = Failed` → 用第 1 步记下的
//!    旧工厂 `reload_entry_with(id, 旧工厂)` **装回**（不重新解析名字）；
//! 5. 装回成功 → `ok = false`、`restored = true`、`error = wasm.reload`（消息带根因码与
//!    `restored=true`）；装回也失败 → `ok = false`、`restored = false`、错误仍报**第一次**的根因
//!    （`wasm.reload` 带 `restored=false`），第二次失败只进一条 warn（M3 的「装回也失败 → 只告警」）；
//! 6. 每一趟都打一行 §10.2 的「热换」日志：`name=… from=… to=… ok=… restored=…`（门面固定
//!    `wasm`；新版本成功或装回成功打 info，其余打 warn）。
//!
//! ## 为什么这不是「新的 swap 入口」
//!
//! 机制面全部是 `cordis-loader` 的既有入口（`reload_entry` / `reload_entry_with` /
//! `current_factory`）；本模块只是把 §8.6 的第 5 / 6 步串起来，补上 `wasm.reload` 的错误面与
//! §10.2 的日志行。`cordis-loader` 与 `cordis-plugin-hmr` 一个字不改，`WasmResolver` /
//! `WasmPluginFactory` 不为热换加接口（§8.1 第 4 条）。
//!
//! ## 口径（落在 `docs/test-baseline.md` §4.17）
//!
//! - **`wasm.reload` 的触发面**（§7.5 码表：热换时新版本装不上）：消息措辞**中性** ——
//!   `reload of entry {id} ({name}) failed: {根因码}: {根因消息}; restored={true|false}`（**不写死**
//!   `failed to activate`：走这条路的不只有激活失败，还有「重装前 entry 已是 `Failed` 残行」时的
//!   解析期失败，见下一条），带根因码与 `restored=true|false`，`details` 带 `entry:` / `root:` /
//!   `restored:` 三行；
//! - **旧实例在跑（`Active` 等非 `Failed` 观察态）时的解析期失败不包 `wasm.reload`**：错误就是 loader
//!   从解析器带上来的那条（`internal`，消息里是 `failed to import plugin module <name>: wasm.<根因码>: …`）
//!   再追加两行可机读 `details`（`entry: <id>` / `stage: resolve`，与激活失败那条形状对称）；
//!   `restored = false`（没卸旧实例，没有可装回的）；
//! - **「装不上」的判据是 loader 的 `ReloadOutcome::to == EntryPhase::Failed`**（取产物失败时旧实例
//!   原样在跑、`to` 保持原样；激活 / spawn 失败 `to = Failed`）。**已知边界**：重装前 entry 本身
//!   就是 `Failed` 的残行时，解析期失败也会是 `to = Failed`，会拿旧工厂试一次装回（有旧工厂时）——
//!   这一路也会包成 `wasm.reload`（措辞中性，不带 `failed to activate`）；装不上就照常报错（不 panic、
//!   不留半卸载）；
//! - **装回的成功判据是「回到 `Active`」**：`current.is_none() && to == Active` —— `Disabled` /
//!   `Pending` 不算装回成功（比 HMR `crates/cordis-plugin-hmr` 的 `!matches!(to, Failed | Disabled)`
//!   更严：装回是「旧版本继续服务」，停用 / 缺依赖都不算；T10 收口时若把这条判据收进 loader 一处，
//!   以 loader 为准）；装回那趟 `reload_entry_with` 自己回 `Err`（entry 不在 / 树释放）时，报告的
//!   `to` 取**重新读到的树的相位**（不写死 `Failed`），`restored = false`；
//! - **`name` 字段**：重装前那条 fiber 的 `Fiber::name()`（= 旧清单名）；没有 fiber 时退回 entry 的
//!   `name` 选项；日志门面固定 `wasm`（§10.2 的表）；
//! - **`ok` / `restored`**：`ok` = 新版本激活成功；`restored` = 走了一次装回且装回成功（装回的实例
//!   回到 `Active`）；
//! - **停用的行不重挂**（loader 的既有口径：`to = Disabled`、不是错误）：本模块直接返回
//!   `ok = false` / `restored = false` / `error = None` 的报告，不动树、不打热换日志；
//! - **没有旧工厂（从没装出过 fiber 的行）不试装回**：照常走 `wasm.reload`（`restored=false`）、打
//!   热换 warn 行，但不调 `reload_entry_with`、不产生 `reload restore failed` 告警；
//! - **`reload_entry` 自己回 Err**（entry 不存在 / 树已释放）原样上抛成 `CordisError`，不打日志
//!   （树上就已经做不了，没有热换可记）。
//!
//! ## 为什么热换的失败路径不依赖 T8 的延后 restart
//!
//! 新版本激活失败走的是 **`apply` 返回错** 那条路（`start` 里 trap → 适配器 `classify` →
//! `wasm.trap` → fiber `Failed`，T4 起的老口径），不是 §8.5 的运行期故障（那条才需要
//! `fiber.restart()` 与可运行点）；装回旧版本是**另一次 `apply`**（`reload_entry_with`）。所以整趟
//! 热换不需要 `advance_epoch()`、也不需要 T8 记的「下一次进 guest」那个可运行点 —— 宿主只调
//! `reload_entry_with_rollback` 一次就收敛。

use std::rc::Rc;

use cordis_core::{CordisError, ErrorCode, Logger};
use cordis_loader::observer::EntryPhase;
use cordis_loader::resolve::PluginFactory;
use cordis_loader::tree::EntryTree;

/// 热换日志的门面名（§10.2「热换」那一行的 label 固定 `wasm`）。
const RELOAD_LOG_LABEL: &str = "wasm";

/// 一次热换的记账（§10.2 的「热换」日志一行 + 调用方拿到的结果；§8.6 第 4 / 5 / 6 步）。
///
/// 与 loader 的 `ReloadOutcome` 的区别：后者是**一趟重装**的记账，本结构是**一次热换（含装回）**
/// 的记账 —— 多了 `name` / `ok` / `restored` / `error`（热换的对外口径），`from` / `to` 仍是
/// loader 的观察态（§6.4 五态，不另立枚举）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReloadReport {
    /// 被热换 entry 的完整 id（`Entry::id()`：父树路径 + 局部 id）。
    pub id: String,
    /// 插件名：重装前那条 fiber 的 `Fiber::name()`（= 旧清单名）；没有 fiber 时退回 entry 的
    /// `name` 选项（§10.2 的 `name` 字段）。
    pub name: String,
    /// 重装**前**的观察态（`EntryPhase`）。
    pub from: EntryPhase,
    /// **最终**观察态：新版本成功 = `Active`；装回成功 = `Active`；装回也失败 = `Failed`；
    /// 解析期失败 = 原样（旧的 `Active` 等；entry 原就是 `Failed` 残行时是 `Failed`，会走一次装回）；
    /// 停用的行 = `Disabled`。
    pub to: EntryPhase,
    /// 新版本是否激活成功（`true` = 换版成功；解析期失败 / 激活失败 / 装回失败 / 停用的行都是
    /// `false`）。
    pub ok: bool,
    /// 旧版本是否**装回成功**（只有「新版本装不上、走了一次 `reload_entry_with`」那条路才可能是
    /// `true`；解析期失败没卸旧实例，也是 `false`）。
    pub restored: bool,
    /// 错误面：成功是 `None`；解析期失败（旧实例在跑）是解析器的根因错（`internal`，消息里是
    /// `wasm.*` 码与插件名，`details` 带 `entry:` / `stage: resolve`）；激活失败 / 装不上是
    /// `wasm.reload`（中性措辞 `failed:`，消息带根因码与 `restored=`，`details` 带
    /// `entry:` / `root:` / `restored:`）。
    pub error: Option<CordisError>,
}

/// 按 §8.6 把一条 entry 热换一次：**解析新版（在卸旧之前）→ 卸旧 → 装新 → 激活失败用旧工厂装回**。
///
/// 只动 `id` 这一条 entry（loader 的 `reload_entry` / `reload_entry_with` 的既有语义）；选项一个字
/// 不改；`cordis-loader` / `cordis-plugin-hmr` 零改动。返回的 [`ReloadReport`] 就是 §10.2「热换」
/// 那一行的字段（`name` / `from` / `to` / `ok` / `restored`）加 `id` 与 `error`。
///
/// 三种结束态：
///
/// | 情形 | `ok` | `restored` | `to` | `error` |
/// | --- | --- | --- | --- | --- |
/// | 新版本激活成功 | `true` | `false` | `Active` | `None` |
/// | 解析期失败（缺接口 / 版本 / 字节 / 清单；旧实例在跑） | `false` | `false` | 原样（旧实例没动） | 根因错（`internal`，消息里 `wasm.*`；`details` 带 `entry:` / `stage: resolve`） |
/// | 新版本激活失败、装回成功 | `false` | `true` | `Active` | `wasm.reload`（根因 + `restored=true`） |
/// | 新版本激活失败 / `Failed` 残行上的解析期失败、装回也失败（或没有旧工厂） | `false` | `false` | `Failed`（装回回 `Err` 时取重读的树相位） | `wasm.reload`（中性 `failed:` + 根因 + `restored=false`；第二次失败只 warn） |
///
/// # Errors
///
/// `id` 在树上解析不到（`TreeError::NotFound`）或树已释放（`TreeError::Detached`）时回 `Err`（原样
/// 来自 `cordis_loader::tree::TreeError`）；树不动。插件装不上**不是** `Err`（在报告里，与 loader
/// 的 `ReloadOutcome.current` 同一口径）。
pub async fn reload_entry_with_rollback(
    tree: &EntryTree,
    id: &str,
) -> Result<ReloadReport, CordisError> {
    let entry = tree.resolve(id).map_err(CordisError::from)?;
    let name = entry
        .fiber()
        .map(|fiber| fiber.name().to_owned())
        .or_else(|| entry.options().name().map(str::to_owned))
        .unwrap_or_default();
    let logger = entry.ctx().logger(RELOAD_LOG_LABEL);

    // 停用的行：loader 的 `reload_entry` 不重挂（`to = Disabled`、不是错误）。没有热换可做：不动树、
    // 不打热换日志，直接给一份「没换成」的报告。
    if entry.disabled() {
        let phase = entry.phase();
        return Ok(ReloadReport {
            id: entry.id(),
            name,
            from: phase,
            to: phase,
            ok: false,
            restored: false,
            error: None,
        });
    }

    // 第 1 步：回滚要装的旧工厂（工厂里钉着重装那刻的旧字节与旧清单 —— 磁盘上换了文件也装得回）。
    let old_factory = entry.current_factory();

    // 第 2–3 步：重新解析 → 卸旧 → 装新。解析期失败时 loader 不碰旧实例（`to` 保持原样）。
    let outcome = tree.reload_entry(id).await.map_err(CordisError::from)?;
    let from = outcome.from;
    let id_full = outcome.id.clone();

    let Some(root_error) = outcome.current else {
        // 新版本激活成功（§8.6 第 4 步）。
        let report = ReloadReport {
            id: id_full,
            name,
            from,
            to: outcome.to,
            ok: true,
            restored: false,
            error: None,
        };
        log_swap(&logger, &report);
        return Ok(report);
    };

    if outcome.to != EntryPhase::Failed {
        // 解析期失败（取产物失败）：旧实例一个字段没动，没有东西可装回。错误是解析器那条根因错，
        // 再追加两行可机读 `details`（与激活失败那条 `wasm.reload` 的形状对称：`entry:` + `stage:`）。
        let error = root_error
            .with_detail(format!("entry: {id_full}"))
            .with_detail("stage: resolve");
        let report = ReloadReport {
            id: id_full,
            name,
            from,
            to: outcome.to,
            ok: false,
            restored: false,
            error: Some(error),
        };
        log_swap(&logger, &report);
        return Ok(report);
    }

    // 第 5 步：新版本激活失败（`to = Failed`）→ 用第 1 步记下的旧工厂装回（不重新解析名字）。
    let (to, restored, restore_error) = match &old_factory {
        Some(factory) => restore(tree, id, Rc::clone(factory)).await,
        // 从没装出过 fiber 的行没有旧工厂可装回：照常报 `wasm.reload`、只告警（不试装回）。
        None => (EntryPhase::Failed, false, None),
    };

    // 第 6 步：错误报**第一次**的根因（`wasm.reload` + `restored=`）；第二次失败只 warn（M3 口径）。
    let error = reload_error(&id_full, &name, &root_error, restored);
    let report = ReloadReport {
        id: id_full,
        name,
        from,
        to,
        ok: false,
        restored,
        error: Some(error),
    };
    log_swap(&logger, &report);
    if let Some(restore_error) = restore_error {
        logger.warn(format!(
            "reload restore failed: entry {} ({}): {}: {}",
            report.id,
            report.name,
            restore_error.code.as_str(),
            restore_error.message
        ));
    }
    Ok(report)
}

/// §8.6 第 5 步的装回：`reload_entry_with(id, 旧工厂)` —— 返回 `(最终观察态, 是否装回成功, 装回失败原因)`。
async fn restore(
    tree: &EntryTree,
    id: &str,
    factory: Rc<dyn PluginFactory>,
) -> (EntryPhase, bool, Option<CordisError>) {
    match tree.reload_entry_with(id, factory).await {
        Ok(outcome) => match outcome.current {
            // 装回成功 = 旧版本回到 `Active`（§8.6：旧版本继续服务）。
            None if outcome.to == EntryPhase::Active => (outcome.to, true, None),
            None => (
                outcome.to,
                false,
                Some(CordisError::new(
                    ErrorCode::WasmReload,
                    format!(
                        "the prior plugin did not come back (entry phase = {})",
                        outcome.to.as_str()
                    ),
                )),
            ),
            Some(error) => (outcome.to, false, Some(error)),
        },
        // `reload_entry_with` 自己回 `Err`（entry 不在 / 树释放）：树没被这趟动过，报告的 `to` 取
        // 重新读到的树的相位，不写死 `Failed`。
        Err(error) => (
            current_entry_phase(tree, id),
            false,
            Some(CordisError::from(error)),
        ),
    }
}

/// 重新读一次树上的观察态（装回那趟 `reload_entry_with` 回 `Err` 时用：树没被动过，报告的 `to` 要跟树
/// 一致，不写死 `Failed`）；`id` 已不在树上（被卸 / 树释放）时兜底 `Failed`。
fn current_entry_phase(tree: &EntryTree, id: &str) -> EntryPhase {
    tree.resolve(id)
        .map(|entry| entry.phase())
        .unwrap_or(EntryPhase::Failed)
}

/// 热换失败的错误面：`wasm.reload`，消息**中性**（`failed:` 而不是 `failed to activate` —— 走这条路的
/// 不只有激活失败，还有 `Failed` 残行上的解析期失败），带根因码与 `restored=`，`details` 带三行可机读
/// 字段（§7.5 的码表：根因码 + 旧版本是否装回成功）。
fn reload_error(id: &str, name: &str, root: &CordisError, restored: bool) -> CordisError {
    CordisError::new(
        ErrorCode::WasmReload,
        format!(
            "reload of entry {id} ({name}) failed: {}: {}; restored={restored}",
            root.code.as_str(),
            root.message
        ),
    )
    .with_detail(format!("entry: {id}"))
    .with_detail(format!("root: {}", root.code.as_str()))
    .with_detail(format!("restored: {restored}"))
}

/// §10.2「热换」那一行：`name=… from=… to=… ok=… restored=…`。
///
/// 级别：新版本成功（`ok=true`）或装回成功（`restored=true`）打 info（事情有个能跑的结局）；
/// 其余（解析期失败 / 装回也失败）打 warn（§8.6 第 6 步「只告警」）。
fn log_swap(logger: &Logger, report: &ReloadReport) {
    let line = format!(
        "name={} from={} to={} ok={} restored={}",
        report.name,
        report.from.as_str(),
        report.to.as_str(),
        report.ok,
        report.restored
    );
    if report.ok || report.restored {
        logger.info(line);
    } else {
        logger.warn(line);
    }
}
#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::path::Path;
    use std::pin::pin;
    use std::task::{Context as TaskContext, Poll, Waker};

    use cordis_core::Context;
    use cordis_loader::entry::EntryOptions;
    use cordis_loader::resolve::StaticResolver;
    use cordis_loader::tree::TreeDeps;
    use serde_json::json;

    use super::*;

    fn block_on<F: Future>(future: F) -> F::Output {
        let waker = Waker::noop();
        let mut task = TaskContext::from_waker(waker);
        let mut future = pin!(future);
        for _ in 0..10_000 {
            if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
                return value;
            }
        }
        panic!("block_on: the future did not settle within 10000 polls");
    }

    /// 装回那趟 `reload_entry_with` 回 `Err` 时报告的 `to` 是**重新读到的树的相位**（不是写死 `Failed`）：
    /// 停用行的树上是 `Disabled`，就照给 `Disabled`；id 已不在树上才兜底 `Failed`。
    #[test]
    fn current_entry_phase_mirrors_the_tree_and_falls_back_to_failed() {
        let tree = EntryTree::new(
            Context::root(),
            TreeDeps::new(
                Rc::new(StaticResolver::new(|_: &Path| false)),
                "/proj/cordis.yml",
            ),
        )
        .expect("tree");
        // 停用的行：entry 建起来但没 fiber、没错误 → 树上的观察态是 Disabled（不是 Failed）。
        let id = block_on(tree.create(
            EntryOptions::from_json(&json!({ "id": "a", "name": "nope", "disabled": true })),
            None,
            None,
        ))
        .expect("create the disabled entry");
        assert_eq!(id, "a");
        assert_eq!(current_entry_phase(&tree, "a"), EntryPhase::Disabled);
        // id 已不在树上：兜底 Failed（不 panic）。
        assert_eq!(current_entry_phase(&tree, "missing"), EntryPhase::Failed);
    }
}
