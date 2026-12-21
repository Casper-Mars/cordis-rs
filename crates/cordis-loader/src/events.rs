//! `loader/*` 事件（设计 §7.2 / §7.3；API-16；L11）：**5 个**描述符与派发接缝。
//!
//! 设计 §7.2 的表就是这 5 个名字；上游 `vendor/loader/src/index.ts` 的 `Events` 声明也只有
//! 这 5 个（`exit` 不实现：Node 进程信号钩子，不适用）。
//!
//! | 事件 | 形态 | 参数 | 派发范围 | 发点 |
//! | --- | --- | --- | --- | --- |
//! | `loader/entry-init` | emit | [`Entry`]（`Rc<Entry>`） | 全上下文 | [`crate::entry::Entry`] 构造（fiber 未建） |
//! | `loader/patch-context` | waterfall | [`PatchContextEvent`] + `next` | 全上下文 | 重挂路径在 `Entry::update` 第 6 步（`loader/partial-dispose` 之后）包住「换覆盖表（+ 需要时 fiber.update）」；新建路径在 `Entry::init` 里 **import 成功之后、spawn 之前**（import 失败不发事件、不换表；设计 §8.1 第 6 步 / 上游 `_init`）—— **重装**（`Entry::reload`）走的就是新建路径这一发点（它先停旧实例、再调 `init`） |
//! | `loader/partial-dispose` | emit | [`PartialDisposeEvent`] | 全上下文 | 重挂前 `active = true`（[`Entry::update`] 第 6 步，以及**重装** `Entry::reload` 停旧实例之前 —— 同一个发点、同一份载荷，且同一个条件：那条 entry 眼下真有存活 fiber）；remove / `_reject` 时 `active = false` |
//! | `loader/config-update` | emit | 无（`()`） | 全上下文 | `EntryTree::commit`（树侧变更进入 journal 前；根树不报） |
//! | `loader/volatile-update` | emit | `Vec<ConfigPath>` | **只投所属 fiber**（`EventScope::Filtered`） | 值已提交后发一次（[`emit_volatile_update`]；volatile 提交路径调它） |
//!
//! 三个发射约定的口径：
//!
//! - **监听者抛错不打断树的动作**：事件是观察面。emit 的聚合错误只记一条 `loader` warn
//!   （`loader/volatile-update` 更硬：K11 的规则 ③ 要求监听者抛错不得让 entry 更新失败；
//!   `loader/patch-context` 是 waterfall，hook 的错误按链的语义上抛给 `Entry::update`）；
//! - **`loader/volatile-update` 的三条硬规则**（K11）：① 所有引用先提交、再发一次事件；
//!   ② 值没变不通知（路径列表只含真的变了的 path；空列表直接不发）；③ 监听者抛错只 warn；
//! - **`loader/entry-init` 的 payload 是 `Rc<Entry>`**：监听者拿到 entry 的上下文与选项
//!   （isolate 插件需要）；M2 不要求监听者改 entry 的选项（改选项走 `EntryTree::update`）。

use std::rc::Rc;

use cordis_core::{ConfigPath, Context, EmitError, Event, EventScope, Fiber};

use crate::entry::{Entry, EntryOptions};

/// `loader/entry-init` 的事件描述符（emit；payload = `Rc<Entry>`；全上下文）。
///
/// 发点：[`Entry`] 构造（entry 上下文建好、fiber 未建）——监听者可以在这时给 entry ctx 加覆盖层。
pub fn entry_init() -> Event<Rc<Entry>> {
    Event::new("loader/entry-init")
}

/// `loader/patch-context` 的参数：要刷新上下文的 entry（单参数；`next` 在 waterfall 里另给）。
#[derive(Clone, Debug)]
pub struct PatchContextEvent {
    entry: Rc<Entry>,
}

impl PatchContextEvent {
    /// 用 entry 造参数。
    pub fn new(entry: Rc<Entry>) -> Self {
        Self { entry }
    }

    /// 正在刷新上下文的 entry。
    pub fn entry(&self) -> &Rc<Entry> {
        &self.entry
    }
}

/// `loader/patch-context` 的事件描述符（waterfall；全上下文）。
///
/// 发点两处（同一份语义，对齐设计 §8.1 第 6 步 / 上游 `entry.ts` 的 `_init` 与 `_patchContext`）：
/// - **重挂路径**：`Entry::update` 第 6 步（`loader/partial-dispose` 之后）包住「换覆盖表
///   （ScopeCell 的 isolate / intercept）+ 需要时 `fiber.update`」；
/// - **新建路径**：`Entry::init` 里 **import 成功之后、spawn 之前**（`patch_context` 的
///   `alive = false` 终端：换父指针 + 换两张表）；**import 失败不发事件、也不换表**（直接
///   `_report_import` 返回）。
///
/// hook 不调 `next` 即否决（该步不跑）；默认终端就是那一步本身。
pub fn patch_context() -> Event<PatchContextEvent> {
    Event::new("loader/patch-context")
}

/// `loader/partial-dispose` 的参数：`(entry, legacy, active)`（emit；全上下文）。
///
/// `legacy` 是变更前的选项快照；`active` 为真表示「重挂前的部分释放」（fiber 还在），为假表示
/// 「entry 被移除 / 选项被拒」（fiber 已 dispose、entry 已反注册）。
///
/// 发点三处、两种取值：`Entry::update` 第 6 步（重挂前，`active = true`）、**重装**
/// `Entry::reload`（停旧实例之前，`active = true`，同一份载荷口径 —— 宿主在它上面做的重挂前动作
/// 重装时一样收得到）、`EntryGroup::remove` 与创建被拒（`active = false`）。
///
/// `active = true` 两处是**同一个条件**：那条 entry 眼下**真有存活 fiber**（`Entry::alive_fiber` 在，
/// 也就是马上要被卸掉的那个实例）。重装前就没有存活 fiber 的行（从没装上过 / 上次就失败）也发不
/// 出来 —— 监听者在 `active = true` 上读到 `fiber()` 时，一定是那条正在被卸的实例。
#[derive(Clone, Debug)]
pub struct PartialDisposeEvent {
    entry: Rc<Entry>,
    legacy: EntryOptions,
    active: bool,
}

impl PartialDisposeEvent {
    /// 用 entry、旧选项快照与 active 标志造参数。
    pub fn new(entry: Rc<Entry>, legacy: EntryOptions, active: bool) -> Self {
        Self {
            entry,
            legacy,
            active,
        }
    }

    /// 被部分释放的 entry。
    pub fn entry(&self) -> &Rc<Entry> {
        &self.entry
    }

    /// 变更前的选项快照。
    pub fn legacy(&self) -> &EntryOptions {
        &self.legacy
    }

    /// 重挂前为真；移除 / 拒绝时为假。
    pub fn active(&self) -> bool {
        self.active
    }
}

/// `loader/partial-dispose` 的事件描述符（emit；全上下文）。
///
/// 发点：`Entry::update` 重挂前（`active = true`）、`EntryGroup::remove` / `stop` 与 `create` 的
/// `_reject` 路径（`active = false`）。
pub fn partial_dispose() -> Event<PartialDisposeEvent> {
    Event::new("loader/partial-dispose")
}

/// `loader/config-update` 的事件描述符（emit；无参数；全上下文）。
///
/// 发点：`EntryTree::commit`（树侧变更进入变更接收方 / journal 之前）。根树（`EntryTree::new`，
/// 内存树、commit 空实现）**不报**——对齐 dsh：只有带持久化的树（Include）才在 `commit` 里发。
pub fn config_update() -> Event<()> {
    Event::new("loader/config-update")
}

/// `loader/volatile-update` 的事件描述符（emit；payload = 变了的 `ConfigPath` 列表；
/// **只投所属 fiber**：`EventScope::Filtered`）。
///
/// 发点：值全部提交完之后**一次**（K11 规则 ①）；空列表不发（规则 ②）；监听者抛错只 warn（规则 ③）。
pub fn volatile_update() -> Event<Vec<ConfigPath>> {
    Event::new("loader/volatile-update")
}

/// 发一次 `loader/entry-init`（全上下文）；监听者的错误只记 `loader` warn。
pub fn emit_entry_init(ctx: &Context, entry: Rc<Entry>) {
    if let Err(error) = ctx.emit(&entry_init(), entry, EventScope::Unfiltered) {
        log_listener_failure(ctx, "loader/entry-init", &error);
    }
}

/// 发一次 `loader/partial-dispose`（全上下文）；监听者的错误只记 `loader` warn。
pub fn emit_partial_dispose(ctx: &Context, entry: Rc<Entry>, legacy: EntryOptions, active: bool) {
    let event = PartialDisposeEvent::new(entry, legacy, active);
    if let Err(error) = ctx.emit(&partial_dispose(), event, EventScope::Unfiltered) {
        log_listener_failure(ctx, "loader/partial-dispose", &error);
    }
}

/// 发一次 `loader/config-update`（全上下文；**在树侧变更进入变更接收方 / journal 之前**）。
pub fn emit_config_update(ctx: &Context) {
    if let Err(error) = ctx.emit(&config_update(), (), EventScope::Unfiltered) {
        log_listener_failure(ctx, "loader/config-update", &error);
    }
}

/// 发一次 `loader/volatile-update`：**只投所属 fiber**（`EventScope::Filtered { ctx: fiber.ctx() }`）。
///
/// 三条硬规则（K11）的落点：值已提交后再调（调用方责任）、空列表不发、监听者抛错只 warn 不上抛。
/// 没有 fiber / 路径为空时是 no-op。
pub fn emit_volatile_update(ctx: &Context, fiber: &Fiber, paths: Vec<ConfigPath>) {
    if paths.is_empty() {
        return;
    }
    let scope = EventScope::Filtered { ctx: fiber.ctx() };
    if let Err(error) = ctx.emit(&volatile_update(), paths, scope) {
        log_listener_failure(ctx, "loader/volatile-update", &error);
    }
}

fn log_listener_failure(ctx: &Context, event: &str, error: &EmitError) {
    ctx.logger("loader")
        .warn(format!("{event} listeners failed: {error}"));
}
