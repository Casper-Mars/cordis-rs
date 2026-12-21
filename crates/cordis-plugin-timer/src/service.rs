//! timer 服务（API-28）：TimerService / Scheduled / Interval / TimerLedger。
//!
//! ## 语义（方案 §6.3 写死的几条）
//!
//! - **调度挂在调用方 fiber 的 effect 上**（注册即 effect）：释放顺序固定为「先置 disposed，再取消」
//!   （§8.1 的释放路径 / T2-B1），挂着的读以 timer.disposed 完成；
//! - **is_disposed 独立于「取消定时器」**：包装入口先看它，为真就静默返回、不抛错、不查驱动（AC-04）；
//! - **回调先摘表再执行**（防重入双执行）：fire 里先把回调从表项取出来、放开 state 借用，再调；
//! - **不持 state 借用跨用户代码**：driver 的 now / schedule / cancel、logger 的 warn、回调与 effect
//!   的清理闭包都可能同步回调进本服务（例如驱动在 cancel 里立刻再 fire 一次），所以每处都是
//!   「借用内取数 / 算计划 → 借用外调用户代码 → 重新借用写回」三段（§8.1 的竞争安全）；
//! - **饱和算术**：`now + delay`、`last_call + delay - now` 一律 saturating（`delay = u64::MAX` 时
//!   不 panic、不回绕，到期时刻饱和在 `u64::MAX`）；
//! - **effect 跟着表项走**：清理句柄存在表项里，到点触发（一次性形态）与 dispose / close / 释放都把它
//!   摘掉（上游 `vendor/timer` 也是到点先 dispose 再回调）；
//! - **interval 的排队语义**：等待者是队列，每 tick 弹出队首完成一个；队列空则该 tick 丢弃（不补发）；
//! - **throttle 的 remaining**：last_call + delay - now()；no_trailing 为真时丢弃延迟调用；
//! - **debounce**：每次触发先取消旧调度再排新的。
//!
//! ## 错误码（AC-02 的 timer.disposed）
//!
//! 方案 §6.5 的第一行：`timer.disposed` 是 `ErrorCode` 的**加性变体**（`ErrorCode::TimerDisposed`，
//! 落在 cordis-core 的 `error.rs`；谁抛：本服务）。释放后挂着的读以它完成，message = `context has
//! been disposed`（AC-02 的判定文本），所以 Display 是 `timer.disposed: context has been disposed`。
//! [`DISPOSED_CODE`] 只是同一个码字符串的常量（= `ErrorCode::TimerDisposed.as_str()`，用例里有
//! 相等断言，防止两边漂移）。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Waker};

use cordis_core::{Context, CordisError, Disposer, ErrorCode, Logger, ServiceKey};

use crate::driver::{ScheduleId, TimerDriver};
use crate::read::{channel, ReadCell};

/// 插件名与服务名：NAME = "timer"（服务面是 [`TimerService`]，服务名同名）。
pub const NAME: &str = "timer";

/// timer 服务的类型化查询键（[`Context::get`] 用；名字即 [`NAME`]）。
pub const TIMER_KEY: ServiceKey<TimerService> = ServiceKey::new(NAME);

/// `timer.disposed` 的码字符串（= `ErrorCode::TimerDisposed.as_str()`；方案 §6.5 的第一行）。
///
/// 只是这个码的字符串常量（用例断言它与 `ErrorCode::TimerDisposed.as_str()` 相等，防漂移）；判错误
/// 一律读 [`cordis_core::ErrorCode`]，别按 message 判。
pub const DISPOSED_CODE: &str = "timer.disposed";

/// 释放后 settle 的错误：code = [`ErrorCode::TimerDisposed`]（`timer.disposed`）、
/// message = `context has been disposed`（AC-02 的判定文本）。
pub(crate) fn disposed_error() -> CordisError {
    CordisError::new(ErrorCode::TimerDisposed, "context has been disposed")
}

/// timer 的只读账本快照（观察面；AC-15 的「定时任务计数归零」就是 pending == 0）。
///
/// 快照是值拷贝：拿到之后不会跟着服务变（读一次就是那一刻的数）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimerLedger {
    /// 活着的调度数（timeout / interval / debounce / throttle 各计一条）。
    pub pending: usize,
    /// 已触发次数（到点触发一次算一次；回调 panic 被兜住的那次也算）。
    pub fired: u64,
    /// 因 owner 释放而 settle 的读取次数（[`Interval::close`] 的 settle 不算；调用方已经丢掉的
    /// 读格子没被 settle，也不计 —— 与 `Interval::next` 的「丢弃的读不占 tick」同口径）。
    pub disposed_reads: u64,
}

/// 一次读取的单元：timeout_once 的结果（Ok(()) / Err(timer.disposed)）。
type OnceCell = ReadCell<Result<(), CordisError>>;

/// Interval::next 的读取单元：Ok(Some(())) = 被一个 tick 完成 / Ok(None) = 已 close /
/// Err(timer.disposed) = owner 已释放。
type TickCell = ReadCell<Result<Option<()>, CordisError>>;

/// 句柄与服务共享的「已释放」标志。
type Flag = Rc<Cell<bool>>;

/// 调度的形态（决定触发时的动作）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// 一次性回调（timeout）。
    Timeout,
    /// 一次性读（timeout_once）。
    TimeoutOnce,
    /// 重复 tick，完成等待队列（interval）。
    IntervalTick,
    /// 重复回调（interval_callback）。
    IntervalCallback,
    /// 触发重排（debounce）。
    Debounce,
    /// 触发判 remaining（throttle）。
    Throttle {
        /// 为真时丢弃延迟调用（T2-B3）。
        no_trailing: bool,
    },
}

/// 一条活着的调度（表项）。句柄活着的整个期间都在表里。
struct Slot {
    kind: Kind,
    delay_ms: u64,
    /// 这条调度的 effect 清理句柄（注册即 effect）：句柄 dispose / 到点触发 / 释放时一起摘掉，
    /// 所以长命 fiber 上反复 timeout 不会越积越多的 effect 节点。清理闭包只持 `Weak<TimerService>`。
    effect: Option<Disposer>,
    /// 排期代次：每次排期 +1；驱动回调带着它认领（旧 arming 的迟到回调被丢）。
    generation: u64,
    /// 当前排着的驱动调度（没有排期时为 None，例如 debounce / throttle 还没触发）。
    armed: Option<ScheduleId>,
    disposed: Flag,
    closed: Flag,
    cb: Option<Box<dyn FnMut()>>,
    once: Option<Rc<OnceCell>>,
    waiters: VecDeque<Rc<TickCell>>,
    last_call: Option<u64>,
}

/// 驱动调度身份 → 它认领的（表项, 代次）。
#[derive(Clone, Copy)]
struct Armed {
    slot: u64,
    generation: u64,
}

/// 服务的全部可变状态（单线程：RefCell，不持任何借用跨用户代码）。
struct State {
    next_slot: u64,
    slots: HashMap<u64, Slot>,
    armed: HashMap<ScheduleId, Armed>,
    /// 驱动在 `schedule` 返回之前就同步 fire 掉的 id（最近若干条，容量有限、去重）：`commit_arming`
    /// 据此拒绝提交那次 arming。契约上驱动不该这么做（见 `TimerDriver::schedule` 的文档），
    /// 这里只是不让违约变成孤儿调度。
    early_fired: VecDeque<ScheduleId>,
    fired: u64,
    disposed_reads: u64,
    closed: bool,
}

/// 注册的产物：表项号 + 与句柄共享的两个标志。
struct Handle {
    slot: u64,
    disposed: Flag,
    closed: Flag,
}

/// 注册一只调度要的东西（把参数收成一个结构，免得七八个入参）。
struct Seed {
    kind: Kind,
    delay_ms: u64,
    cb: Option<Box<dyn FnMut()>>,
    once: Option<Rc<OnceCell>>,
    /// 注册时就排第一次期（timeout / timeout_once / interval）；debounce / throttle 等第一次触发。
    arm: bool,
    label: &'static str,
}

/// 把任意返回值的回调擦成 FnMut()：**不转发回调返回值**（T2 的边界，Scheduled 没有返回值通道）。
fn erase_cb<R: 'static>(mut cb: impl FnMut() -> R + 'static) -> Box<dyn FnMut()> {
    Box::new(move || {
        let _ = cb();
    })
}

/// 调一次回调：panic 用 catch_unwind 兜住并记一条 timer warn；回调原样还回去（interval 还要用）。
fn call_guarded(cb: Option<Box<dyn FnMut()>>, logger: &Logger) -> Option<Box<dyn FnMut()>> {
    let mut f = cb?;
    if catch_unwind(AssertUnwindSafe(&mut f)).is_err() {
        logger.warn("timer: callback panicked; contained (the schedule keeps running)");
    }
    Some(f)
}

/// timer 服务（服务名 timer）：timeout / interval / debounce / throttle 与只读账本。
///
/// 从 [`Context::get`] 拿（键是 [`TIMER_KEY`]）：宿主装 [`crate::TimerPlugin`] 之后，插件与宿主都这样取。
/// 每个方法都要调用方给一个 [`Context`]：**调度挂在那个上下文的 fiber 上**（注册即 effect），
/// fiber 释放就取消并 settle 挂着的读 —— 所以「谁排的期」由调用方显式给，不猜。
///
/// ## 时间与饱和
///
/// 到期时刻 = `driver.now() + delay_ms`，throttle 的 remaining = `last_call + delay_ms - now()`：
/// 两处都按**饱和算术**算（`saturating_add` / `saturating_sub`）。`delay_ms = u64::MAX` 这类极端值
/// 不会 panic 也不会回绕成立即触发 —— 到期时刻停在上限 `u64::MAX`（等不到的那一刻）。
pub struct TimerService {
    driver: Rc<dyn TimerDriver>,
    logger: Logger,
    state: RefCell<State>,
}

impl fmt::Debug for TimerService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.borrow();
        f.debug_struct("TimerService")
            .field("name", &NAME)
            .field("pending", &state.slots.len())
            .field("fired", &state.fired)
            .field("disposed_reads", &state.disposed_reads)
            .field("closed", &state.closed)
            .finish()
    }
}

impl TimerService {
    pub(crate) fn new(driver: Rc<dyn TimerDriver>, logger: Logger) -> Rc<Self> {
        Rc::new(Self {
            driver,
            logger,
            state: RefCell::new(State {
                next_slot: 0,
                slots: HashMap::new(),
                armed: HashMap::new(),
                early_fired: VecDeque::new(),
                fired: 0,
                disposed_reads: 0,
                closed: false,
            }),
        })
    }

    /// 只读账本快照（观察面）。
    pub fn ledger(&self) -> TimerLedger {
        let state = self.state.borrow();
        TimerLedger {
            pending: state.slots.len(),
            fired: state.fired,
            disposed_reads: state.disposed_reads,
        }
    }

    /// 一次性超时（带回调）：到点调一次 cb，返回句柄（[`Scheduled::dispose`] 取消）。
    ///
    /// 调度挂在 ctx 所属 fiber 的 effect 上：fiber 释放即取消，句柄 [`Scheduled::is_disposed`] 变真，
    /// 回调不再被调。
    ///
    /// # Errors
    ///
    /// - 驱动排期失败：**原样上抛**（不建表项、不注册 effect，不留半条调度）；
    /// - 卸载期 / 已 dispose 的上下文：lifecycle.inactive_effect；
    /// - 装着本服务的 timer 插件已经卸载（服务关了门口）：`timer.disposed`（不排期、不注册 effect）；
    /// - delay 过大的饱和规则见 [`TimerService`] 的「时间与饱和」一节。
    pub fn timeout<R: 'static>(
        self: &Rc<Self>,
        ctx: &Context,
        cb: impl FnMut() -> R + 'static,
        delay_ms: u64,
    ) -> Result<Scheduled, CordisError> {
        let handle = self.register(
            ctx,
            Seed {
                kind: Kind::Timeout,
                delay_ms,
                cb: Some(erase_cb(cb)),
                once: None,
                arm: true,
                label: "timer.timeout",
            },
        )?;
        Ok(Scheduled::new(self.clone(), handle))
    }

    /// 一次性等待（无回调）：到点以 Ok(()) 完成；owner 释放时以 Err(timer.disposed) 完成（AC-02）。
    ///
    /// 注册（排期 + effect + 表项）在调用这一刻就做完，返回的 future 只等结果；驱动失败 / 卸载期
    /// 注册被拒时，future 立刻以那个错误完成（不建表项、不留半条调度）。
    pub fn timeout_once(
        self: &Rc<Self>,
        ctx: &Context,
        delay_ms: u64,
    ) -> impl Future<Output = Result<(), CordisError>> {
        let (cell, future) = channel::<Result<(), CordisError>>();
        let seed = Seed {
            kind: Kind::TimeoutOnce,
            delay_ms,
            cb: None,
            once: Some(cell.clone()),
            arm: true,
            label: "timer.timeout_once",
        };
        if let Err(error) = self.register(ctx, seed) {
            cell.settle(Err(error));
        }
        future
    }

    /// 间隔读（等价 JS 的 interval(delay) -> AsyncIterableIterator）：每 tick 完成一个 [`Interval::next`]。
    ///
    /// 没有等待者的 tick 丢弃、不补发（AC-03）。close() / owner 释放都会 settle 挂着的读。
    ///
    /// # Errors
    ///
    /// 同 [`TimerService::timeout`]：驱动排期失败原样上抛；卸载期注册被拒上抛
    /// lifecycle.inactive_effect；timer 插件已卸载（服务关了门口）→ `timer.disposed`。
    pub fn interval(
        self: &Rc<Self>,
        ctx: &Context,
        delay_ms: u64,
    ) -> Result<Interval, CordisError> {
        let handle = self.register(
            ctx,
            Seed {
                kind: Kind::IntervalTick,
                delay_ms,
                cb: None,
                once: None,
                arm: true,
                label: "timer.interval",
            },
        )?;
        Ok(Interval {
            service: self.clone(),
            slot: handle.slot,
            disposed: handle.disposed,
            closed: handle.closed,
        })
    }

    /// 间隔回调（等价 JS 的 interval(cb, delay) -> disposer）：每 tick 调一次 cb，返回句柄。
    ///
    /// 回调 panic 被兜住并记一条 timer warn，**继续排下一 tick**（§8.1 的失败路径表）。
    /// JS 侧两个 interval 是同一方法的两个重载；Rust 没有重载，迭代形态叫 [`TimerService::interval`]，
    /// 回调形态叫这个方法，语义各归各的。
    ///
    /// # Errors
    ///
    /// 同 [`TimerService::timeout`]（驱动排期失败 / lifecycle.inactive_effect / `timer.disposed`）。
    pub fn interval_callback<R: 'static>(
        self: &Rc<Self>,
        ctx: &Context,
        cb: impl FnMut() -> R + 'static,
        delay_ms: u64,
    ) -> Result<Scheduled, CordisError> {
        let handle = self.register(
            ctx,
            Seed {
                kind: Kind::IntervalCallback,
                delay_ms,
                cb: Some(erase_cb(cb)),
                once: None,
                arm: true,
                label: "timer.interval_callback",
            },
        )?;
        Ok(Scheduled::new(self.clone(), handle))
    }

    /// 防抖包装：每次 [`Scheduled::trigger`] 先取消旧调度再排新的，窗口内只回调一次。
    ///
    /// 注册时不排期（第一次触发才排）。释放后再触发静默 no-op（AC-04）。
    ///
    /// # Errors
    ///
    /// - 卸载期 / 已 dispose 的上下文：lifecycle.inactive_effect（没有排期，所以不会有驱动错误）；
    /// - timer 插件已卸载（服务关了门口）：`timer.disposed`（不注册 effect）。
    pub fn debounce<R: 'static>(
        self: &Rc<Self>,
        ctx: &Context,
        cb: impl FnMut() -> R + 'static,
        delay_ms: u64,
    ) -> Result<Scheduled, CordisError> {
        let handle = self.register(
            ctx,
            Seed {
                kind: Kind::Debounce,
                delay_ms,
                cb: Some(erase_cb(cb)),
                once: None,
                arm: false,
                label: "timer.debounce",
            },
        )?;
        Ok(Scheduled::new(self.clone(), handle))
    }

    /// 节流包装：remaining = last_call + delay - now()；remaining <= 0 立即回调，否则
    /// no_trailing 为假时排尾调用、为真时丢弃延迟调用（T2-B3）。
    ///
    /// 释放后再触发静默 no-op（AC-04）。
    ///
    /// # Errors
    ///
    /// 同 [`TimerService::debounce`]。
    pub fn throttle<R: 'static>(
        self: &Rc<Self>,
        ctx: &Context,
        cb: impl FnMut() -> R + 'static,
        delay_ms: u64,
        no_trailing: bool,
    ) -> Result<Scheduled, CordisError> {
        let handle = self.register(
            ctx,
            Seed {
                kind: Kind::Throttle { no_trailing },
                delay_ms,
                cb: Some(erase_cb(cb)),
                once: None,
                arm: false,
                label: "timer.throttle",
            },
        )?;
        Ok(Scheduled::new(self.clone(), handle))
    }

    // ---- 内部：注册、触发、释放 ----
    //
    // 一条约定贯穿这一段：**不持 state 借用跨用户代码**。driver 的 now / schedule / cancel、logger
    // 的 warn、回调本身、以及 effect 的清理闭包都是用户代码，它们可能同步回调进本服务（例如驱动在
    // cancel 里立刻再 fire 一次），那一下再借 state 就是 RefCell 双重可变借用 panic（方案 §8.1 的
    // 「驱动 event 与 cancel 竞争的结果必须安全」）。所以每处都按三段写：
    // 借用内取数 / 算计划 → 借用外调用户代码 → 重新借用写回。

    fn register(self: &Rc<Self>, ctx: &Context, seed: Seed) -> Result<Handle, CordisError> {
        if self.state.borrow().closed {
            return Err(disposed_error());
        }
        // 先排期：失败原样上抛，此刻还没有表项、也没注册 effect（不留半条调度，§8.1 的失败路径表）。
        let armed = if seed.arm {
            let at = self.driver.now().saturating_add(seed.delay_ms);
            Some(self.driver.schedule(at)?)
        } else {
            None
        };
        let disposed: Flag = Rc::new(Cell::new(false));
        let closed: Flag = Rc::new(Cell::new(false));
        let slot_id = {
            let mut guard = self.state.borrow_mut();
            let state = &mut *guard;
            state.next_slot += 1;
            let slot_id = state.next_slot;
            let generation = u64::from(armed.is_some());
            state.slots.insert(
                slot_id,
                Slot {
                    kind: seed.kind,
                    delay_ms: seed.delay_ms,
                    generation,
                    armed,
                    disposed: disposed.clone(),
                    closed: closed.clone(),
                    cb: seed.cb,
                    once: seed.once,
                    waiters: VecDeque::new(),
                    last_call: None,
                    effect: None,
                },
            );
            if let Some(id) = armed {
                state.armed.insert(
                    id,
                    Armed {
                        slot: slot_id,
                        generation,
                    },
                );
            }
            slot_id
        };
        // 注册即 effect：清理 = 置 disposed → 取消 → 摘表 → settle 挂着的读（§8.1 的释放路径）。
        // 清理闭包只持 **Weak**：清理句柄这会儿要存进 Slot，Slot 又在 TimerService 的表里，
        // 闭包强持 Rc<TimerService> 会凑成 service → slot → disposer → service 的强环。
        let service = Rc::downgrade(self);
        let label = seed.label;
        let disposer = match ctx.effect(label, move |_scope| {
            Ok(Disposer::from_fn(move || {
                if let Some(service) = service.upgrade() {
                    service.dispose_slot(slot_id);
                }
            }))
        }) {
            Ok(disposer) => disposer,
            Err(error) => {
                // 注册门拒绝（卸载期 / 已 dispose）：把刚建的调度与表项收干净，错误原样上抛（M1 口径）。
                self.rollback_slot(slot_id);
                return Err(error);
            }
        };
        // 清理句柄存进表项：一次性调度到点时与表项一起摘（长命 fiber 上多次 timeout 不累积 effect 节点）。
        {
            let mut guard = self.state.borrow_mut();
            if let Some(slot) = guard.slots.get_mut(&slot_id) {
                slot.effect = Some(disposer);
            }
        }
        Ok(Handle {
            slot: slot_id,
            disposed,
            closed,
        })
    }

    /// 注册被拒时的回滚：取消刚排的期 + 摘表（不留半条调度）。
    fn rollback_slot(&self, slot_id: u64) {
        let (armed, effect) = {
            let mut guard = self.state.borrow_mut();
            let state = &mut *guard;
            match state.slots.remove(&slot_id) {
                Some(mut slot) => {
                    slot.disposed.set(true);
                    let armed = slot.armed.take();
                    if let Some(id) = armed {
                        state.armed.remove(&id);
                    }
                    (armed, slot.effect)
                }
                None => (None, None),
            }
        };
        if let Some(id) = armed {
            self.driver.cancel(id);
        }
        if let Some(effect) = effect {
            drive_disposer(&effect);
        }
    }

    /// 释放路径（owner 释放 / 句柄 dispose / 插件卸载共用）：**先置 disposed，再取消**，然后摘表并
    /// 把挂着的读以 timer.disposed 完成（计入 disposed_reads）。
    fn dispose_slot(&self, slot_id: u64) {
        let (armed, once, waiters, effect) = {
            let mut guard = self.state.borrow_mut();
            let state = &mut *guard;
            let Some(mut slot) = state.slots.remove(&slot_id) else {
                return;
            };
            // 顺序固定（§8.1 / T2-B1）：先置 disposed，清理期内进来的回调一律静默；再取消未到期的调度。
            slot.disposed.set(true);
            let armed = slot.armed.take();
            let once = slot.once.take();
            let waiters: Vec<Rc<TickCell>> = slot.waiters.drain(..).collect();
            if let Some(id) = armed {
                state.armed.remove(&id);
            }
            // 只计**还活着**的读（调用方已经丢掉的格子没被 settle，不算；与 pop_live_waiter 同口径）。
            let live_waiters = waiters.iter().filter(|cell| is_live_read(cell)).count();
            let live_once = once.as_ref().is_some_and(is_live_read);
            state.disposed_reads += (live_waiters + usize::from(live_once)) as u64;
            (armed, once, waiters, slot.effect.take())
        };
        if let Some(effect) = effect {
            drive_disposer(&effect);
        }
        if let Some(id) = armed {
            self.driver.cancel(id);
        }
        if let Some(cell) = once {
            cell.settle(Err(disposed_error()));
        }
        for cell in waiters {
            cell.settle(Err(disposed_error()));
        }
    }

    /// [`Interval::close`] 的落地：settle 全部挂着的读为 Ok(None)、取消调度、摘表（不计 disposed_reads）。
    fn close_slot(&self, slot_id: u64) {
        let (armed, waiters, effect) = {
            let mut guard = self.state.borrow_mut();
            let state = &mut *guard;
            let Some(mut slot) = state.slots.remove(&slot_id) else {
                return;
            };
            slot.closed.set(true);
            slot.disposed.set(true);
            let armed = slot.armed.take();
            let waiters: Vec<Rc<TickCell>> = slot.waiters.drain(..).collect();
            if let Some(id) = armed {
                state.armed.remove(&id);
            }
            (armed, waiters, slot.effect.take())
        };
        if let Some(effect) = effect {
            drive_disposer(&effect);
        }
        if let Some(id) = armed {
            self.driver.cancel(id);
        }
        for cell in waiters {
            cell.settle(Ok(None));
        }
    }

    /// 驱动排下一 tick 被拒：记一条 warn，把挂着的读以驱动给的错误 settle，表项摘掉（不静默失败）。
    fn fail_slot(&self, slot_id: u64, error: CordisError) {
        let (armed, once, waiters, effect) = {
            let mut guard = self.state.borrow_mut();
            let state = &mut *guard;
            let Some(mut slot) = state.slots.remove(&slot_id) else {
                return;
            };
            slot.disposed.set(true);
            let armed = slot.armed.take();
            let once = slot.once.take();
            let waiters: Vec<Rc<TickCell>> = slot.waiters.drain(..).collect();
            if let Some(id) = armed {
                state.armed.remove(&id);
            }
            (armed, once, waiters, slot.effect.take())
        };
        if let Some(effect) = effect {
            drive_disposer(&effect);
        }
        if let Some(id) = armed {
            self.driver.cancel(id);
        }
        if let Some(cell) = once {
            cell.settle(Err(error.clone()));
        }
        for cell in waiters {
            cell.settle(Err(error.clone()));
        }
    }

    /// 插件卸载（timer.sink 的 effect 清理）：关门口（后续注册直接 timer.disposed），
    /// 再把还挂着的调度按释放路径收干净（账本 pending 归零）。
    pub(crate) fn shutdown(&self) {
        let ids: Vec<u64> = {
            let mut guard = self.state.borrow_mut();
            guard.closed = true;
            guard.slots.keys().copied().collect()
        };
        for id in ids {
            self.dispose_slot(id);
        }
    }

    /// 驱动的到点回调（sink 的落地）：认领 → 取回调 → **先摘表再执行** → settle / 排下一 tick。
    pub(crate) fn fire(&self, id: ScheduleId) {
        // 读时间放在认领**之前**：驱动在 now() 里重入（例如 trigger 同一槽位）时，不会让后面的
        // 「slot.armed = None」把刚写回的 arming 变成 armed 表里的孤儿条目（N3）。
        let now = self.driver.now();
        let claimed = self.state.borrow_mut().armed.remove(&id);
        let Some(Armed {
            slot: slot_id,
            generation,
        }) = claimed
        else {
            // 已被取消 / 不在表里：静默丢（取消与触发的竞争必须安全）。
            // 顺手记下这个 id：若它是驱动在 schedule 返回前就同步 fire 出来的新 id，后面的
            // commit_arming 会据此拒绝那次 arming（N1）。
            remember_early_fired(&mut self.state.borrow_mut().early_fired, id);
            return;
        };

        let kind;
        let (fire_cb, settle_once, tick_waiter, rearm, fired_effect) = {
            let mut guard = self.state.borrow_mut();
            let state = &mut *guard;
            let Some(slot) = state.slots.get_mut(&slot_id) else {
                // 表项已摘（释放 / close 与触发竞争）：静默丢。
                return;
            };
            if slot.generation != generation {
                return;
            }
            slot.armed = None;
            kind = slot.kind;
            let (cb, once, waiter, rearm) = match kind {
                Kind::Timeout | Kind::Debounce => (slot.cb.take(), None, None, None),
                Kind::TimeoutOnce => (None, slot.once.take(), None, None),
                Kind::IntervalCallback => (slot.cb.take(), None, None, Some(slot.delay_ms)),
                Kind::IntervalTick => (
                    None,
                    None,
                    pop_live_waiter(&mut slot.waiters),
                    Some(slot.delay_ms),
                ),
                Kind::Throttle { .. } => {
                    // 尾调用真的调到点：last_call 记在这一刻，后续 trigger 的 remaining 从它算。
                    slot.last_call = Some(now);
                    (slot.cb.take(), None, None, None)
                }
            };
            // 一次性形态触发即摘表，并把它的 effect 节点一起摘掉（上游也是到点先 dispose 再回调）。
            let fired_effect = if matches!(kind, Kind::Timeout | Kind::TimeoutOnce) {
                state.slots.remove(&slot_id).and_then(|slot| slot.effect)
            } else {
                None
            };
            state.fired += 1;
            (cb, once, waiter, rearm, fired_effect)
        };

        // effect 的清理闭包会回调进本服务（dispose_slot），所以在借用之外推它。
        if let Some(effect) = fired_effect {
            drive_disposer(&effect);
        }

        // 回调：表项已摘（或回调已取出）、state 借用已放开 —— 回调里再 dispose / trigger 自己不会重入双执行。
        if let Some(cb) = fire_cb {
            let cb = call_guarded(Some(cb), &self.logger);
            let keeps_callback = matches!(
                kind,
                Kind::Debounce | Kind::Throttle { .. } | Kind::IntervalCallback
            );
            if keeps_callback {
                let mut guard = self.state.borrow_mut();
                if let Some(slot) = guard.slots.get_mut(&slot_id) {
                    slot.cb = cb;
                }
            }
        }
        if let Some(cell) = settle_once {
            cell.settle(Ok(()));
        }
        if let Some(cell) = tick_waiter {
            cell.settle(Ok(Some(())));
        }
        if let Some(delay) = rearm {
            self.rearm(slot_id, delay);
        }
    }

    /// 重复形态排下一 tick：表项已摘（回调里 dispose / close 掉）就不再排。
    fn rearm(&self, slot_id: u64, delay_ms: u64) {
        if !self.state.borrow().slots.contains_key(&slot_id) {
            return;
        }
        let at = self.driver.now().saturating_add(delay_ms);
        match self.driver.schedule(at) {
            Ok(id) => self.commit_arming(slot_id, id),
            Err(error) => {
                self.logger
                    .warn(format!("timer: driver refused the next tick: {error}"));
                self.fail_slot(slot_id, error);
            }
        }
    }

    /// 把驱动给的新排期写回表项（借用内）：表项已摘、或期间被别的排期抢先（重入）→ 立刻取消它。
    ///
    /// 驱动若**在 schedule 返回前就同步 fire 了新 id**（契约不允许，见 `TimerDriver::schedule`）：
    /// 那一下 fire 已经被当作「不在表里」丢弃，这里就把这次 arming 判为作废 —— 不写回表项（不留
    /// armed 表里的孤儿条目）、并把这个 id 在驱动那边取消掉。那一 tick 丢了（违约的代价），
    /// 但表项、账本与驱动三边一致，之后这个槽位照常可用。
    fn commit_arming(&self, slot_id: u64, id: ScheduleId) {
        let early = {
            let mut guard = self.state.borrow_mut();
            let state = &mut *guard;
            match state.early_fired.iter().position(|item| *item == id) {
                Some(index) => {
                    state.early_fired.remove(index);
                    true
                }
                None => false,
            }
        };
        if early {
            self.driver.cancel(id);
            return;
        }
        let committed = {
            let mut guard = self.state.borrow_mut();
            let state = &mut *guard;
            match state.slots.get_mut(&slot_id) {
                Some(slot) if slot.armed.is_none() => {
                    slot.generation += 1;
                    let generation = slot.generation;
                    slot.armed = Some(id);
                    state.armed.insert(
                        id,
                        Armed {
                            slot: slot_id,
                            generation,
                        },
                    );
                    true
                }
                _ => false,
            }
        };
        if !committed {
            self.driver.cancel(id);
        }
    }

    /// 包装再调用（debounce / throttle）：**先看 disposed**，为真静默 no-op（不查驱动、不抛错，AC-04）。
    ///
    /// 三段：① 借用内读表算计划、把旧排期摘出来；② 借用外调 driver / logger（用户代码，可能同步
    /// 回调进本服务）；③ 借用内把新排期写回。所以驱动在 cancel / schedule 里重入也不会撞借用。
    fn trigger(&self, slot_id: u64) {
        enum Step {
            Nothing,
            FireNow(Option<Box<dyn FnMut()>>),
            Arm { at_ms: u64, what: &'static str },
        }

        // ① 借时间 + 读表算计划（不调驱动、不打日志）。
        let now = self.driver.now();
        let (step, cancelled) = {
            let mut guard = self.state.borrow_mut();
            let state = &mut *guard;
            let Some(slot) = state.slots.get_mut(&slot_id) else {
                return;
            };
            if slot.disposed.get() {
                return;
            }
            match slot.kind {
                Kind::Debounce => {
                    // 每次取消旧调度再排新的（T2-B4）。
                    let old = slot.armed.take();
                    if let Some(id) = old {
                        state.armed.remove(&id);
                    }
                    let at_ms = now.saturating_add(slot.delay_ms);
                    (
                        Step::Arm {
                            at_ms,
                            what: "debounce",
                        },
                        old,
                    )
                }
                Kind::Throttle { no_trailing } => {
                    let delay = slot.delay_ms;
                    // remaining = last_call + delay - now()（§6.3）；饱和到 0，不溢出。
                    let remaining = slot
                        .last_call
                        .map_or(0, |last| last.saturating_add(delay).saturating_sub(now));
                    if remaining == 0 {
                        // 立即回调：算 remaining 的同一刻记 last_call，并取消排着的尾调用。
                        slot.last_call = Some(now);
                        let old = slot.armed.take();
                        if let Some(id) = old {
                            state.armed.remove(&id);
                        }
                        // 只有真的取到回调才计一次 fired：重入把回调先取走时（cb 为 None）不计数，
                        // 免得「账本记了触发、回调却没跑」（N4）。
                        let cb = slot.cb.take();
                        if cb.is_some() {
                            state.fired += 1;
                        }
                        (Step::FireNow(cb), old)
                    } else if !no_trailing {
                        // 尾调用：重排到 now + remaining。
                        let old = slot.armed.take();
                        if let Some(id) = old {
                            state.armed.remove(&id);
                        }
                        let at_ms = now.saturating_add(remaining);
                        (
                            Step::Arm {
                                at_ms,
                                what: "throttle",
                            },
                            old,
                        )
                    } else {
                        // no_trailing = 真：尾调用丢弃（不排新调度）。
                        (Step::Nothing, None)
                    }
                }
                Kind::Timeout | Kind::TimeoutOnce | Kind::IntervalTick | Kind::IntervalCallback => {
                    // 不是包装形态：trigger 静默忽略（见 Scheduled::trigger 的文档）。
                    (Step::Nothing, None)
                }
            }
        };

        // ② 借用之外：先取消旧排期（driver 是用户代码，可能同步回调进本服务）。
        if let Some(id) = cancelled {
            self.driver.cancel(id);
        }
        match step {
            Step::Nothing => {}
            Step::FireNow(cb) => {
                // 立即回调（throttle 的第一次触发）：回调也是用户代码，同样在借用之外跑。
                if let Some(cb) = cb {
                    let cb = call_guarded(Some(cb), &self.logger);
                    let mut guard = self.state.borrow_mut();
                    if let Some(slot) = guard.slots.get_mut(&slot_id) {
                        slot.cb = cb;
                    }
                }
            }
            Step::Arm { at_ms, what } => {
                // ③ 排新期：schedule 在借用之外，结果由 commit_arming 在借用内写回（再查一遍表项）。
                match self.driver.schedule(at_ms) {
                    Ok(id) => self.commit_arming(slot_id, id),
                    Err(error) => {
                        self.logger
                            .warn(format!("timer: {what} re-arm failed: {error}"));
                    }
                }
            }
        }
    }

    /// Interval::next 的排队：等待者是队列，每 tick 弹队首（表项不在 = 已释放，立刻 settle）。
    fn enqueue_tick(&self, slot_id: u64, cell: Rc<TickCell>) {
        let mut guard = self.state.borrow_mut();
        match guard.slots.get_mut(&slot_id) {
            Some(slot) => slot.waiters.push_back(cell),
            None => {
                drop(guard);
                cell.settle(Err(disposed_error()));
            }
        }
    }
}

/// `early_fired` 的容量（只用来认出「驱动在 schedule 返回前就 fire 了新 id」这一支，不攒历史）。
const EARLY_FIRED_CAPACITY: usize = 8;

/// 记下一个「表里没有的 id」：最近若干个（去重 + 有上限）。
fn remember_early_fired(queue: &mut VecDeque<ScheduleId>, id: ScheduleId) {
    queue.retain(|item| *item != id);
    queue.push_back(id);
    while queue.len() > EARLY_FIRED_CAPACITY {
        queue.pop_front();
    }
}

/// 还活着的读：`Rc::strong_count > 1`（调用方那边还持着 future）。已经丢掉的读不算 settle，
/// 也不该被下一个 tick 吃掉（`pop_live_waiter` 与 `disposed_reads` 用同一口径）。
fn is_live_read<T>(cell: &Rc<ReadCell<T>>) -> bool {
    Rc::strong_count(cell) > 1
}

/// 取出队首还活着的等待者：`Rc::strong_count == 1` 说明 future 已经丢掉（只剩队列里这一份）——
/// 跳过它，不占 tick（客户端取消等待不该让下一个 tick 白丢）。
fn pop_live_waiter(waiters: &mut VecDeque<Rc<TickCell>>) -> Option<Rc<TickCell>> {
    while let Some(cell) = waiters.pop_front() {
        if Rc::strong_count(&cell) > 1 {
            return Some(cell);
        }
    }
    None
}

/// 立刻把一条 effect 的清理推到完成（同步清理就地跑完）。
///
/// fire / dispose 都是同步入口（驱动回调里），不能 await；而内核的 effect 清理挂在
/// `Disposer::dispose` 返回的等待句柄上，所以这里用 noop waker 推一次 —— 我们的清理是同步闭包，
/// 一次就完；万一还有异步清理没跑完，节点自己留着清理 future，fiber 卸载时的等待点会接着推。
fn drive_disposer(disposer: &Disposer) {
    let waker = Waker::noop();
    let mut cx = TaskContext::from_waker(waker);
    let mut future = disposer.dispose();
    let _ = Pin::new(&mut future).poll(&mut cx);
}

/// 回调形态的句柄（timeout / interval_callback / debounce / throttle）：取消 / 释放后再调用静默。
///
/// 没有返回值通道：回调的返回值不转发（T2 的边界）。
#[derive(Debug)]
pub struct Scheduled {
    service: Rc<TimerService>,
    slot: u64,
    disposed: Flag,
}

impl Scheduled {
    fn new(service: Rc<TimerService>, handle: Handle) -> Self {
        Self {
            service,
            slot: handle.slot,
            disposed: handle.disposed,
        }
    }

    /// 是否已经释放（owner 释放 / 插件卸载 / [`Scheduled::dispose`]）。
    ///
    /// **独立于「取消定时器」**：包装入口先看它，为真就静默返回（T2 的边界）。
    pub fn is_disposed(&self) -> bool {
        self.disposed.get()
    }

    /// 取消这次调度（**幂等**：重复调用、释放后调用都是 no-op）。
    pub fn dispose(&self) {
        if self.disposed.replace(true) {
            // 已经释放过（owner 释放 / 上一次 dispose）：不再动表，也不再查驱动。
            return;
        }
        self.service.dispose_slot(self.slot);
    }

    /// 包装再调用（debounce 重排窗口 / throttle 算 remaining）。
    ///
    /// 释放后**静默 no-op**：不抛错、不查驱动（AC-04）。非包装形态（timeout / interval_callback）上
    /// 静默忽略。返回值是 ()：回调的返回值不转发（T2 的边界）。
    pub fn trigger(&self) {
        if self.disposed.get() {
            return;
        }
        self.service.trigger(self.slot);
    }
}

/// 间隔读的句柄（等价 JS 的 AsyncIterableIterator）：每 tick 完成一个 [`Interval::next`]。
#[derive(Debug)]
pub struct Interval {
    service: Rc<TimerService>,
    slot: u64,
    disposed: Flag,
    closed: Flag,
}

impl Interval {
    /// 等下一个 tick。**没有等待者的 tick 丢弃**（不补发，AC-03）。
    ///
    /// 结果三态：Ok(Some(())) = 被一个 tick 完成；Ok(None) = 句柄已 [`Interval::close`]（迭代结束）；
    /// Err(timer.disposed) = owner 已释放（AC-02）。
    ///
    /// **丢掉未完成的读**（取消等待）= 那一格作废：下一个 tick 跳过它，不会把它算成一次完成
    /// （调用方不用为放弃的读负责，也不会白丢 tick）。
    pub fn next(&self) -> impl Future<Output = Result<Option<()>, CordisError>> {
        let (cell, future) = channel::<Result<Option<()>, CordisError>>();
        if self.closed.get() {
            cell.settle(Ok(None));
        } else if self.disposed.get() {
            cell.settle(Err(disposed_error()));
        } else {
            self.service.enqueue_tick(self.slot, cell);
        }
        future
    }

    /// 等价 JS 的 return()：settle 全部挂着的读为 Ok(None)、取消调度、摘表（幂等）。
    pub fn close(&self) {
        if self.closed.replace(true) {
            return;
        }
        self.disposed.set(true);
        self.service.close_slot(self.slot);
    }

    /// 是否已经释放（owner 释放 / 插件卸载 / [`Interval::close`]）。
    pub fn is_disposed(&self) -> bool {
        self.disposed.get()
    }
}
