//! HmrPlugin（API-29）：监听 → 频率收敛 → 分类 → 受影响 entry 重载 → 失败回滚。
//!
//! ## 启动（方案 §8.3 第 1–2 步）
//!
//! - [HmrPlugin::inject] 声明 `loader` 与 `timer`：缺任一个 fiber 停在 `Pending`（H1-B1）；
//! - `apply` 里按配置算出 [WatchRequest]（`root` 相对 loader 的 `base_url` 解析，`ignore_initial = true`），
//!   把 `timer.debounce` 注册到自己的 ctx 上，再调 [WatchDriver::watch]；
//! - **就绪语义**（H1-B3）：`watch()` 返回 `Err` 时以 `hmr.watch` 上抛（带监听根）；返回之后的事件处理
//!   问题（未归属路径 / 不可替换 / 配置刷新失败 / 批次起不来）只 warn，不打断 hmr 自己。
//!   [WatchDriver] 的失败面只有 `watch()` 的返回值（`sink` 只投事件、不投错误），所以「返回后的错误」
//!   在 Rust 侧就是**事件处理路径上的失败**。
//!
//! ## 收敛与分类（§8.3 第 3–6 步）
//!
//! - 事件进 sink 只做两件事：记下路径、触发 timer 的 debounce 窗口（**复用 timer 插件**，H1-B2）；
//!   忽略规则由注入的 [WatchDriver] 匹配（U-M3-02），hmr 只把列表原样传过去；
//! - 窗口到点（debounce 回调）把攒下的路径交给一个批次：批次是 `ctx.effect_async` 起的异步任务
//!   （批次要 await `Include::refresh()` 与 `tree.reload_entry()`；单线程内核没有别的起任务口子）；
//! - 批次开头逐条发 `hmr/change`（收敛结束后、分类之前，载荷 `PathBuf`）；
//! - 分类（§6.4 的两条通道，不混，D-M3-10）：
//!   1. 配置通道：路径 = 根文件或任一 include 文件 → 调现成的 `Include::refresh()`，**不产生**
//!      `ReloadRecord`；
//!   2. 产物通道：[ArtifactIndex::owners] 非空 → 受影响 name → `loader.snapshot()` 映射成 entry id
//!      （hmr 只做这个映射，闭包由宿主给，D-M3-08）；`replaceable = false` 只 warn 不重载（D-M3-09）；
//!   3. 其它：warn「未归属的变更」并忽略；entry 已停用 / 已 dispose → warn 跳过；
//! - 批次结束发**一次** `hmr/reload`（载荷 `Vec<ReloadRecord>`；配置通道与不可替换的批次载荷是空表）。
//!   批次串行：上一批没跑完时新窗口的路径先攒着，上一批收尾再接着跑（不并发重载同一条 entry）。
//!
//! ## 重载与回滚（§8.4）
//!
//! - **换产物前**先取 `entry.current_factory()`（T5 的口径：它是「最近一次 spawn 出 fiber 的工厂」，
//!   换完产物就跟着变了 —— 回滚必须在换之前记下来，D-M3-17）；
//! - 调 `tree.reload_entry(id)`：
//!   - 成功（`current = None`）→ `Applied`，并把「上一次成功应用的产物身份」更新成这次的身份；
//!   - **路径 A**（`outcome.to != Failed`，即旧实例没被动过）→ `Failed` + `hmr.artifact`（带 name 与产物 id），
//!     旧实例继续跑、身份不更新；
//!   - **路径 B**（`outcome.to == Failed`，新产物装上但激活失败）→ `hmr.reload`（带 entry id 与 name，
//!     entry 有源位置时写进 `details` 的 `location=file:line:col`，否则只 warn，H3-B4）→ 用记下的旧工厂
//!     `tree.reload_entry_with(id, 旧工厂)` 装回（**不重新解析名字**）→ 成功 `RolledBack`、失败
//!     `RestoreFailed`（`error` 仍是第一次的原因，第二次失败进 `warnings` 一条，AC-10）；
//! - 失败的替换**不更新**「上一次成功应用的产物身份」（H1-B4）：产物身份与上次成功的一样时不再重装。
//!   这个身份记在 hmr 的进程内状态里（按 name），跨 hmr 实例不保留（没有持久化面）。
//!
//! ## 释放（H1-B5）
//!
//! cleanup 第一件事是 `WatchHandle::close`：`hmr.watch` 这条 effect 注册在 debounce 之后，
//! fiber 按 LIFO 清理它，所以它先于 timer 的 debounce 释放跑。
//!
//! ## 已知边界
//!
//! - 每个批次在 hmr 的 ctx 上留一条 `hmr.batch` 的异步 effect（批次完成后是空清理），随 hmr 卸载一起清；
//! - 批次异步任务经内核注入的执行器跑（`Context::root_with_spawner` / `Runtime`）；没有执行器的裸
//!   `Context::root()` 上批次会停在 effect 节点上不推进（与本仓库所有「起任务」的口径一致）；
//! - 配置变更真正的树更新由 `Include::refresh()` 完成（M2 的语义），hmr 不重写它。

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_core::{
    Context, CordisError, Disposer, ErrorCode, EventScope, FiberState, Inject, LocalBoxFuture,
    Logger, Plugin,
};
use cordis_loader::include::Include;
use cordis_loader::loader::{Loader, LOADER_KEY};
use cordis_loader::observer::{EntryPhase, EntrySnapshot};
use cordis_loader::resolve::resolve_relative;
use cordis_loader::tree::{ReloadOutcome, TreeError};
use cordis_plugin_timer::{Scheduled, TIMER_KEY};

use crate::artifact::{ArtifactId, ArtifactIndex, ArtifactOwner};
use crate::config::HmrConfig;
use crate::record::{change_event, reload_event, ReloadRecord, ReloadStatus};
use crate::watch::{WatchDriver, WatchError, WatchEvent, WatchRequest};

/// 规范名（数据契约，API-31 的名字表）：`hmr`。
pub const NAME: &str = "hmr";

/// hmr 插件（API-29）：装上一个 [WatchDriver] 与一个 [ArtifactIndex]，提供热重载链路。
///
/// `inject = [loader, timer]`：缺任一个 fiber 停在 `Pending`（H1-B1），不会「装上了但不工作」。
pub struct HmrPlugin {
    watch: Rc<dyn WatchDriver>,
    artifacts: Rc<dyn ArtifactIndex>,
}

impl fmt::Debug for HmrPlugin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HmrPlugin")
            .field("name", &NAME)
            .finish()
    }
}

impl HmrPlugin {
    /// 造插件：注入监听驱动与产物归属表。
    pub fn new(watch: Rc<dyn WatchDriver>, artifacts: Rc<dyn ArtifactIndex>) -> Self {
        Self { watch, artifacts }
    }
}

impl Plugin for HmrPlugin {
    type Config = HmrConfig;

    fn name(&self) -> &str {
        NAME
    }

    fn inject(&self) -> Inject {
        Inject::of(&["loader", "timer"])
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: HmrConfig,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let loader = ctx.get(&LOADER_KEY).ok_or_else(|| {
                CordisError::new(ErrorCode::Internal, "hmr requires the loader service")
            })?;
            let timer = ctx.get(&TIMER_KEY).ok_or_else(|| {
                CordisError::new(ErrorCode::Internal, "hmr requires the timer service")
            })?;
            let base = loader.entry_tree().base().to_path_buf();
            let roots: Vec<PathBuf> = config
                .root
                .iter()
                .map(|root| resolve_relative(&base, root))
                .collect();
            let request = WatchRequest {
                roots: roots.clone(),
                ignored: config.ignored.clone(),
                // 挂上监听前的既有文件不算变更（AC-11 / H1-B5）。
                ignore_initial: true,
            };
            let shared = Rc::new(Shared {
                loader,
                artifacts: self.artifacts.clone(),
                state: RefCell::new(State::default()),
            });
            // 1. 频率收敛：复用 timer 的 debounce（调度挂在 hmr 自己的 ctx 上 → 随 hmr 释放）。
            let debounce = {
                let shared = shared.clone();
                let spawn_ctx = ctx.clone();
                timer.debounce(
                    &ctx,
                    move || {
                        let paths = {
                            let mut state = shared.state.borrow_mut();
                            std::mem::take(&mut state.pending)
                        };
                        if paths.is_empty() {
                            return;
                        }
                        {
                            let mut state = shared.state.borrow_mut();
                            if state.batch_running {
                                for path in paths {
                                    queue_path(&mut state, path);
                                }
                                return;
                            }
                            state.batch_running = true;
                        }
                        start_batch(&shared, &spawn_ctx, paths);
                    },
                    u64::from(config.debounce_ms),
                )?
            };
            shared.state.borrow_mut().scheduled = Some(Rc::new(debounce));
            // 2. 监听：sink 只攒路径、触发收敛窗口（忽略规则由注入的驱动匹配，U-M3-02）。
            let sink = {
                let weak = Rc::downgrade(&shared);
                let sink = move |event: WatchEvent| {
                    let Some(shared) = weak.upgrade() else {
                        return;
                    };
                    let scheduled = shared.state.borrow().scheduled.clone();
                    let Some(scheduled) = scheduled else {
                        return;
                    };
                    queue_path(&mut shared.state.borrow_mut(), event.path);
                    scheduled.trigger();
                };
                Rc::new(sink) as Rc<dyn Fn(WatchEvent)>
            };
            // 3. 就绪前的错误按错误上抛（`hmr.watch`，带监听根）。
            let handle = self
                .watch
                .watch(request, sink)
                .map_err(|error| watch_error(&roots, &error))?;
            ctx.logger(NAME).info(format!(
                "watching {} root(s) with a {} ms debounce window",
                roots.len(),
                config.debounce_ms
            ));
            // 4. 释放：cleanup 第一件事是 WatchHandle::close（H1-B5）。它在 debounce 的 effect 之后注册，
            //    LIFO 清理时排最前。注册失败（正在卸载）就把刚起的监听关掉再上抛。
            let watched = handle.clone();
            if let Err(error) = ctx.effect("hmr.watch", move |_scope| {
                Ok(Disposer::from_fn(move || handle.close()))
            }) {
                watched.close();
                return Err(error);
            }
            Ok(())
        })
    }
}

/// 把启动监听的失败包成 `hmr.watch`（带监听根；§6.5 的 message 口径）。
fn watch_error(roots: &[PathBuf], error: &WatchError) -> CordisError {
    let listed = roots
        .iter()
        .map(|root| root.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let mut shaped = CordisError::new(
        ErrorCode::HmrWatch,
        format!("failed to watch [{listed}]: {error}"),
    );
    for root in roots {
        shaped = shaped.with_detail(format!("root={}", root.display()));
    }
    shaped.with_detail(format!("cause={error}"))
}

/// hmr 的进程内状态（单线程：`Rc` / `RefCell`）。
struct Shared {
    loader: Rc<Loader>,
    artifacts: Rc<dyn ArtifactIndex>,
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    scheduled: Option<Rc<Scheduled>>,
    /// 当前收敛窗口里攒下的路径（窗口到点由 debounce 回调取走）。
    pending: Vec<PathBuf>,
    /// 上一次**成功应用**的产物身份（按插件名；失败的替换不更新，H1-B4）。
    applied: HashMap<String, ArtifactId>,
    /// 批次串行：上一批没跑完时新窗口的路径先攒着。
    batch_running: bool,
}

/// 攒一个路径进当前收敛窗口（同一路径多次事件合并成一次；§8.3 第 3 步）。
fn queue_path(state: &mut State, path: PathBuf) {
    if state.pending.iter().any(|queued| queued == &path) {
        return;
    }
    state.pending.push(path);
}

/// 起一批（经 `ctx.effect_async` 挂到 hmr 的 ctx 上）；批次完成后是空清理。
fn start_batch(shared: &Rc<Shared>, ctx: &Context, paths: Vec<PathBuf>) {
    let batch = shared.clone();
    let batch_ctx = ctx.clone();
    let spawned = ctx.effect_async("hmr.batch", async move {
        run_batch(batch, batch_ctx, paths).await;
        Ok::<Disposer, CordisError>(Disposer::noop())
    });
    if let Err(error) = spawned {
        // 返回后的错误只 warn（这里是 hmr 正在卸载 / 执行器拒绝）。
        shared.state.borrow_mut().batch_running = false;
        ctx.logger(NAME)
            .warn(format!("hmr batch could not be started: {error}"));
    }
}

/// 跑一批：发 `hmr/change` → 分类 → 重载 → 收尾发一次 `hmr/reload`。
async fn run_batch(shared: Rc<Shared>, ctx: Context, paths: Vec<PathBuf>) {
    let logger = ctx.logger(NAME);
    // 收敛结束、分类之前：逐条 hmr/change（载荷 PathBuf）。
    for path in &paths {
        if let Err(error) = ctx.emit(&change_event(), path.clone(), EventScope::Unfiltered) {
            logger.warn(format!("hmr/change listeners failed: {error}"));
        }
    }
    let includes = collect_includes(&shared.loader);
    let base = shared.loader.entry_tree().base().to_path_buf();
    let mut records: Vec<ReloadRecord> = Vec::new();
    for path in &paths {
        // 通道一：配置通道（根文件 / 任一 include 文件）→ 现成的 Include::refresh()，不产生记录（D-M3-10）。
        let config_files: Vec<Rc<Include>> = includes
            .iter()
            .filter(|include| include.filename() == path.as_path())
            .cloned()
            .collect();
        if *path == base || !config_files.is_empty() {
            if config_files.is_empty() {
                logger.warn(format!(
                    "hmr: config file {} changed but no include instance can refresh it",
                    path.display()
                ));
                continue;
            }
            for include in config_files {
                if let Err(error) = include.refresh().await {
                    logger.warn(format!(
                        "hmr: refreshing config file {} failed: {error}",
                        path.display()
                    ));
                }
            }
            continue;
        }
        // 通道二：产物通道（ArtifactIndex 有归属）→ 受影响 entry 重载。
        let owners = shared.artifacts.owners(path);
        if owners.is_empty() {
            logger.warn(format!("hmr: unowned change ignored: {}", path.display()));
            continue;
        }
        for owner in owners {
            process_owner(&shared, &logger, &owner, path, &mut records).await;
        }
    }
    // 批次结束：一个批次只发一次 hmr/reload（配置 / 未归属的批次载荷是空表）。
    if let Err(error) = ctx.emit(&reload_event(), records, EventScope::Unfiltered) {
        logger.warn(format!("hmr/reload listeners failed: {error}"));
    }
    // 批次期间又被攒下的路径：接着跑下一批（串行，不并发重载同一条 entry）。
    let more = {
        let mut state = shared.state.borrow_mut();
        state.batch_running = false;
        std::mem::take(&mut state.pending)
    };
    if !more.is_empty() {
        shared.state.borrow_mut().batch_running = true;
        start_batch(&shared, &ctx, more);
    }
}

/// 处理一条归属声明：不可替换只 warn；产物没换跳过；按 name 映射到 entry 逐条重载。
async fn process_owner(
    shared: &Rc<Shared>,
    logger: &Logger,
    owner: &ArtifactOwner,
    path: &Path,
    records: &mut Vec<ReloadRecord>,
) {
    // D-M3-09 / U3：原生插件（replaceable = false）不热更，只 warn（H2-B3 / H2-B5）。
    if !owner.replaceable {
        logger.warn(format!(
            "hmr: artifact {} of {} is not replaceable (built into the host); host restart required (path {})",
            owner.artifact,
            owner.name,
            path.display()
        ));
        return;
    }
    let applied_before = shared.state.borrow().applied.get(&owner.name).cloned();
    if applied_before.as_ref() == Some(&owner.artifact) {
        // 上一次成功应用的产物身份就是这个：什么都没换（§6.4 的「是否真的换了产物」），不重装。
        logger.info(format!(
            "hmr: artifact {} of {} is already applied; nothing to reload",
            owner.artifact, owner.name
        ));
        return;
    }
    // 分类：name → entry id（loader.snapshot()；一条 name 命中多条 entry 时逐条重载，H2-B2）。
    let matching: Vec<EntrySnapshot> = shared
        .loader
        .snapshot()
        .into_iter()
        .filter(|snapshot| snapshot.name() == owner.name)
        .collect();
    if matching.is_empty() {
        logger.warn(format!(
            "hmr: no entry matches artifact owner {} (path {})",
            owner.name,
            path.display()
        ));
        return;
    }
    for snapshot in matching {
        let id = snapshot.id().to_owned();
        if snapshot.phase() == EntryPhase::Disabled
            || snapshot.fiber() == Some(FiberState::Disposed)
        {
            logger.warn(format!(
                "hmr: entry {id} ({}) is disposed or disabled; skipped",
                owner.name
            ));
            continue;
        }
        if let Some(record) = reload_one(shared, logger, owner, &id, applied_before.clone()).await {
            if record.outcome == ReloadStatus::Applied {
                shared
                    .state
                    .borrow_mut()
                    .applied
                    .insert(owner.name.clone(), owner.artifact.clone());
            }
            records.push(record);
        }
    }
}

/// 重装一条 entry（§8.4 的路径 A / B）。返回 `None` 表示没有可记账的结果（entry 不可解析 / 停用）。
async fn reload_one(
    shared: &Rc<Shared>,
    logger: &Logger,
    owner: &ArtifactOwner,
    id: &str,
    applied_before: Option<ArtifactId>,
) -> Option<ReloadRecord> {
    let tree = shared.loader.entry_tree().clone();
    let Ok(entry) = tree.resolve(id) else {
        logger.warn(format!("hmr: entry {id} cannot be resolved; skipped"));
        return None;
    };
    // 回滚要在换产物之前先记下旧工厂：current_factory 跟着新产物换（D-M3-17 / T5 的口径）。
    let old_factory = entry.current_factory();
    let failed_artifact = || {
        applied_before
            .clone()
            .unwrap_or_else(|| owner.artifact.clone())
    };
    let outcome = match tree.reload_entry(id).await {
        Ok(outcome) => outcome,
        Err(error) => {
            let first = CordisError::new(
                ErrorCode::HmrReload,
                format!("reload of entry {id} ({}) failed: {error}", owner.name),
            )
            .with_detail(format!("entry_id={id}"))
            .with_detail(format!("name={}", owner.name));
            logger.error(first.to_string());
            return Some(ReloadRecord {
                entry_id: id.to_owned(),
                name: owner.name.clone(),
                artifact: failed_artifact(),
                outcome: ReloadStatus::Failed,
                error: Some(first),
                warnings: Vec::new(),
            });
        }
    };
    if outcome.to == EntryPhase::Disabled {
        logger.warn(format!(
            "hmr: entry {id} ({}) is disabled; nothing reloaded",
            owner.name
        ));
        return None;
    }
    if outcome.current.is_none() {
        // 新产物装上并激活成功（Applied）。
        let artifact = owner.artifact.clone();
        logger.info(format!(
            "hmr: reloaded entry {id} ({}) with artifact {artifact}",
            owner.name
        ));
        return Some(ReloadRecord {
            entry_id: id.to_owned(),
            name: owner.name.clone(),
            artifact,
            outcome: ReloadStatus::Applied,
            error: None,
            warnings: Vec::new(),
        });
    }
    let original = outcome
        .current
        .clone()
        .unwrap_or_else(|| CordisError::new(ErrorCode::Internal, "reload failed without an error"));
    if outcome.to != EntryPhase::Failed {
        // 路径 A：取产物失败 —— 旧实例从未被卸，身份不更新（§8.4 / AC-09）。
        let error = CordisError::new(
            ErrorCode::HmrArtifact,
            format!(
                "artifact {} for {} could not be loaded (entry {id})",
                owner.artifact, owner.name
            ),
        )
        .with_detail(format!("entry_id={id}"))
        .with_detail(format!("name={}", owner.name))
        .with_detail(format!("artifact={}", owner.artifact))
        .with_detail(format!("cause={original}"));
        logger.error(error.to_string());
        return Some(ReloadRecord {
            entry_id: id.to_owned(),
            name: owner.name.clone(),
            artifact: failed_artifact(),
            outcome: ReloadStatus::Failed,
            error: Some(error),
            warnings: Vec::new(),
        });
    }
    // 路径 B：激活失败 —— 卸新 → 装回旧（用换产物前记下的旧工厂，不重新解析名字）。
    let mut first = CordisError::new(
        ErrorCode::HmrReload,
        format!("reload of entry {id} ({}) failed to activate", owner.name),
    )
    .with_detail(format!("entry_id={id}"))
    .with_detail(format!("name={}", owner.name))
    .with_detail(format!("cause={original}"));
    // H3-B4：错误有 location（entry 的源位置，file:line:col）就写进 details；没有就只 warn。
    match activation_location(shared, id) {
        Some(location) => first = first.with_detail(format!("location={location}")),
        None => logger.warn(format!(
            "hmr: reload failure of entry {id} ({}) has no source location to report",
            owner.name
        )),
    }
    logger.error(first.to_string());
    let artifact = failed_artifact();
    let Some(old_factory) = old_factory else {
        let warning = format!(
            "restore failed for entry {id} ({}): no prior factory to restore",
            owner.name
        );
        logger.warn(warning.clone());
        return Some(ReloadRecord {
            entry_id: id.to_owned(),
            name: owner.name.clone(),
            artifact,
            outcome: ReloadStatus::RestoreFailed,
            error: Some(first),
            warnings: vec![warning],
        });
    };
    let restored = tree.reload_entry_with(id, old_factory).await;
    let restored_ok = matches!(
        &restored,
        Ok(outcome)
            if outcome.current.is_none()
                && !matches!(outcome.to, EntryPhase::Failed | EntryPhase::Disabled)
    );
    if restored_ok {
        logger.warn(format!(
            "hmr: restored the prior plugin of entry {id} ({}) after a failed reload",
            owner.name
        ));
        return Some(ReloadRecord {
            entry_id: id.to_owned(),
            name: owner.name.clone(),
            artifact,
            outcome: ReloadStatus::RolledBack,
            error: Some(first),
            warnings: Vec::new(),
        });
    }
    let warning = format!(
        "restore failed for entry {id} ({}): {}",
        owner.name,
        describe_restore_failure(&restored)
    );
    logger.warn(warning.clone());
    Some(ReloadRecord {
        entry_id: id.to_owned(),
        name: owner.name.clone(),
        artifact,
        outcome: ReloadStatus::RestoreFailed,
        error: Some(first),
        warnings: vec![warning],
    })
}

/// 装回旧插件失败的原因（给 `warnings` 用）。
fn describe_restore_failure(result: &Result<ReloadOutcome, TreeError>) -> String {
    match result {
        Ok(outcome) => match &outcome.current {
            Some(error) => error.to_string(),
            None => format!("entry ended in {}", outcome.to),
        },
        Err(error) => error.to_string(),
    }
}

/// 这条 entry 的源位置（`EntrySnapshot::source`；`file:line:col`）；没装 Locate 就是 `None`。
fn activation_location(shared: &Shared, id: &str) -> Option<String> {
    shared
        .loader
        .entry(id)
        .and_then(|snapshot| snapshot.source().map(ToString::to_string))
}

/// 树里全部 include 文件句柄（配置通道：路径命中任一 include 文件就调它的 `refresh()`）。
fn collect_includes(loader: &Loader) -> Vec<Rc<Include>> {
    let mut includes = Vec::new();
    for entry in loader.entry_tree().entries() {
        let Some(subtree) = entry.subtree() else {
            continue;
        };
        if let Some(include) = Include::from_tree(&subtree) {
            includes.push(include);
        }
    }
    includes
}
