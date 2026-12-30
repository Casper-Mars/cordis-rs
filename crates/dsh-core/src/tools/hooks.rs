//! 五个事件的产品层钩子链（方案 §6.4 / §4.2 规则 ①；账本 P105-B11 / B12 / B15 / B16 / B17）。
//!
//! 事件名逐字同上游 `events.ts`，**不走内核事件总线**（D-P1-05-04 / 账本 §10 例外 E1）：内核的
//! `waterfall` 是同步的、`EventScope` 按 fiber 归属，按 `ScopeKey` 过滤与异步 `next()` 只能在产品层做。
//! 本文件给三个 waterfall（`tools/pre-execute` / `tools/execute` / `tools/post-execute`）与一个
//! emit（`tools/result`）的钩子 trait + 链本体；`tools/change` 的监听由 `tools::service` 的
//! `on_change` 承担（T2 已落）。
//!
//! 语义（AC1 的断言面）：
//!
//! 1. **注册序 + 作用域近者在前**：同层按注册顺序；跨层按 `scope_chain_of` 的顺序（本作用域 →
//!    父链 → 全局层）；
//! 2. **作用域准入**：钩子注册时的 `Option<ScopeKey>` 与调用的 `scope` 过 `scope_admits`，不通过
//!    就整条跳过（连它的 `next` 都不经过）；
//! 3. **短路**：钩子不调 `next` 直接返回决策 ⇒ 后面的钩子与终端都不跑；
//! 4. **`next` 调两次**：该次 `next` 的第二次调用回 `Err(ToolFault::Invariant)`，消息逐字
//!    `<事件名> next was called more than once`（方案 §6.4 第 4 条 / §11）；
//! 5. **钩子报错**：钩子回 `Err(ToolFault)` 原样上抛（管线把它落成该调用的失败结果，不影响别的调用）；
//! 6. **`tools/result` 的观察者失败被隔离**：panic 兜成一条 warn（`tools` 日志门面），不影响结果。
//!
//! 包裹层只**读**执行视图：三个 `Next` 句柄只给「走下一环」一个能力（`call()`），没有换掉
//! `CancelToken` 的入口（`tools/execute` 的包裹层拿不到可改的取消令牌 —— 调用方取消永不被摘掉，
//! 方案 §6.7 / D-P1-05-02）。`tools/execute` 的 `Next` 另有一个**加性**能力
//! `with_deadline(deadline)`：换一条死亡线再走下一环（方案 §5.3 / §6.4「包裹层看到的可替换视图**只有**
//! deadline」）—— 能收紧、不能放松（管线与定义上的预算取更早到点的那一条），也不碰取消令牌。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

use cordis_core::{LocalBoxFuture, Logger};

use crate::scope::{scope_admits, scope_chain_of, ScopeKey};
use crate::tools::clock::ToolDeadline;
use crate::tools::execution::{PostToolDecision, PreToolDecision, ToolExecution};
use crate::tools::result::{ToolFault, ToolOutcome};

/// 事件名：`tools/pre-execute`（waterfall；决策 [`PreToolDecision`]，终端 `Allow`）。
pub const PRE_EXECUTE_EVENT: &str = "tools/pre-execute";
/// 事件名：`tools/execute`（waterfall；终端 = 跑体）。
pub const EXECUTE_EVENT: &str = "tools/execute";
/// 事件名：`tools/post-execute`（waterfall；决策 [`PostToolDecision`]，终端 `Accept{}`）。
pub const POST_EXECUTE_EVENT: &str = "tools/post-execute";
/// 事件名：`tools/result`（emit；无返回，观察者失败被隔离）。
pub const RESULT_EVENT: &str = "tools/result";

/// `next` 被调两次时的 `Invariant` 消息（方案 §6.4 第 4 条 / §11 的例子）。
pub fn next_called_twice_message(event: &str) -> String {
    format!("{event} next was called more than once")
}

/// `tools/pre-execute` 钩子（方案 §6.4）：`next()` 委托给后面的钩子（终端 `Allow`）；不调 `next`
/// 直接回 `Deny` / `Cancel` / `Ask` 就是否决（`Allow` 不调 `next` 只是短路后面的钩子，守卫照跑）。
pub trait PreToolHook {
    /// 一次派发前判定。
    fn on_pre_execute(
        &self,
        exec: &ToolExecution,
        next: PreNext,
    ) -> LocalBoxFuture<'static, Result<PreToolDecision, ToolFault>>;
}

/// `tools/execute` 包裹层（方案 §6.4）：`next()` 走下一环（终端 = 跑体）；不调 `next` 直接回结果
/// 就是短路（体不跑）。包裹层只读执行视图（只能看 `cancel`，没有替换入口）。
pub trait ExecuteHook {
    /// 一次包裹层调用。
    fn on_execute(
        &self,
        exec: &ToolExecution,
        next: ExecuteNext,
    ) -> LocalBoxFuture<'static, Result<ToolOutcome, ToolFault>>;
}

/// `tools/post-execute` 钩子（方案 §6.4）：`next()` 委托给后面的钩子（终端 `Accept{}`）；回 `Block`
/// 不调 `next` 就是短路（后面的钩子不跑、结果被换成失败）。
pub trait PostToolHook {
    /// 一次派发后判定。
    fn on_post_execute(
        &self,
        exec: &ToolExecution,
        outcome: &ToolOutcome,
        next: PostNext,
    ) -> LocalBoxFuture<'static, Result<PostToolDecision, ToolFault>>;
}

/// `tools/result` 观察者（方案 §6.4）：结果已经冻结（只读视图）；没有返回、没有错误通道 ——
/// panic 被隔离成一条 warn。
pub trait ToolResultObserver {
    /// 一次结果通知。
    fn on_result(&self, exec: &ToolExecution, outcome: &ToolOutcome);
}

/// `tools/pre-execute` 的「下一环」句柄（每个钩子一份；同一个句柄调两次 ⇒ `Invariant`）。
#[derive(Clone)]
pub struct PreNext {
    called: Rc<Cell<bool>>,
    run: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<PreToolDecision, ToolFault>>>,
}

impl PreNext {
    fn new(
        run: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<PreToolDecision, ToolFault>>>,
    ) -> Self {
        Self {
            called: Rc::new(Cell::new(false)),
            run,
        }
    }

    /// 走下一环（这一次 `next` 只能调一次；第二次回 `ToolFault::Invariant`）。
    pub fn call(&self) -> LocalBoxFuture<'static, Result<PreToolDecision, ToolFault>> {
        if self.called.replace(true) {
            let fault = ToolFault::Invariant {
                message: next_called_twice_message(PRE_EXECUTE_EVENT),
            };
            return Box::pin(async move { Err(fault) });
        }
        (self.run)()
    }
}

impl fmt::Debug for PreNext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreNext")
            .field("called", &self.called.get())
            .finish()
    }
}

/// 「走下一环」的那一段（已经带上这一环的死亡线）。
type ExecuteRun = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<ToolOutcome, ToolFault>>>;

/// 「换一条死亡线后再走下一环」的工厂（`ExecuteNext::with_deadline` 的实现；与 `run` 共享 `called`）。
type ExecuteNarrow = Rc<dyn Fn(ToolDeadline) -> ExecuteNext>;

/// `tools/execute` 的「下一环」句柄（每个包裹层一份；同一个句柄调两次 ⇒ `Invariant`）。
///
/// 两个能力，都不碰取消令牌（包裹层拿不到可改的取消视图）：
/// - [`call`](Self::call)：走下一环；
/// - [`with_deadline`](Self::with_deadline)：换一条**更紧的**死亡线再走下一环（方案 §5.3 / §6.4 的
///   「包裹层看到的可替换视图只有 deadline」—— 加性入口，T4 返工补上）。
#[derive(Clone)]
pub struct ExecuteNext {
    called: Rc<Cell<bool>>,
    run: ExecuteRun,
    narrow: ExecuteNarrow,
}

impl ExecuteNext {
    /// 走下一环（终环 = 跑体；第二次调回 `ToolFault::Invariant`）。
    pub fn call(&self) -> LocalBoxFuture<'static, Result<ToolOutcome, ToolFault>> {
        if self.called.replace(true) {
            let fault = ToolFault::Invariant {
                message: next_called_twice_message(EXECUTE_EVENT),
            };
            return Box::pin(async move { Err(fault) });
        }
        (self.run)()
    }

    /// 换一条（更紧的）死亡线后走下一环：后面的包裹层与终端都拿到换过的那一条 —— 管线 3e 按它判超时、
    /// 体从 `run.deadline()` 看到的就是它（方案 §5.3 / §6.4 / 账本 P105-B15）。
    ///
    /// **能收紧、不能放松**：管线把这条与工具定义上的预算取**更早到点**的那一条（上游
    /// `fuseToolSignals` 的「任一触发即中止」）；**改不掉调用方取消** —— 令牌只读，本句柄上也没有换令牌的
    /// 入口（D-P1-05-02）。派生出来的句柄与本体共享「调过没有」的那个标志：同一个 `next`（含派生）调两次
    /// 仍回 `ToolFault::Invariant`。
    pub fn with_deadline(&self, deadline: ToolDeadline) -> ExecuteNext {
        (self.narrow)(deadline)
    }
}

impl fmt::Debug for ExecuteNext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecuteNext")
            .field("called", &self.called.get())
            .finish()
    }
}

/// `tools/post-execute` 的「下一环」句柄（每个钩子一份；同一个句柄调两次 ⇒ `Invariant`）。
#[derive(Clone)]
pub struct PostNext {
    called: Rc<Cell<bool>>,
    run: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<PostToolDecision, ToolFault>>>,
}

impl PostNext {
    fn new(
        run: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<PostToolDecision, ToolFault>>>,
    ) -> Self {
        Self {
            called: Rc::new(Cell::new(false)),
            run,
        }
    }

    /// 走下一环（终端 = `Accept{}`；第二次调回 `ToolFault::Invariant`）。
    pub fn call(&self) -> LocalBoxFuture<'static, Result<PostToolDecision, ToolFault>> {
        if self.called.replace(true) {
            let fault = ToolFault::Invariant {
                message: next_called_twice_message(POST_EXECUTE_EVENT),
            };
            return Box::pin(async move { Err(fault) });
        }
        (self.run)()
    }
}

impl fmt::Debug for PostNext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostNext")
            .field("called", &self.called.get())
            .finish()
    }
}

/// `tools/execute` waterfall 的终端（waterfall 走到底时调用）：管线把它设成「跑体」。
pub type ExecuteTerminal =
    Rc<dyn Fn(&ToolExecution) -> LocalBoxFuture<'static, Result<ToolOutcome, ToolFault>>>;

/// 一条注册过的钩子（`id` 用于摘掉自己那一条；`scope` 是注册时的作用域标记）。
struct Scoped<H: ?Sized> {
    id: u64,
    scope: Option<ScopeKey>,
    hook: Rc<H>,
}

/// 钩子句柄（摘掉注册时那一条；摘两次无副作用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookId(u64);

/// 四个事件（`tools/pre-execute` / `tools/execute` / `tools/post-execute` / `tools/result`）的钩子链
/// （方案 §6.4）：注册序、按 `ScopeKey` 准入、`next()` 委托、`next` 两次即 `Invariant`、观察者失败被隔离。
pub struct HookChain {
    logger: Logger,
    pre: RefCell<Vec<Scoped<dyn PreToolHook>>>,
    execute: RefCell<Vec<Scoped<dyn ExecuteHook>>>,
    post: RefCell<Vec<Scoped<dyn PostToolHook>>>,
    result: RefCell<Vec<Scoped<dyn ToolResultObserver>>>,
    next_id: Cell<u64>,
}

impl fmt::Debug for HookChain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookChain")
            .field("pre_execute", &self.pre.borrow().len())
            .field("execute", &self.execute.borrow().len())
            .field("post_execute", &self.post.borrow().len())
            .field("result", &self.result.borrow().len())
            .finish()
    }
}

impl HookChain {
    /// 造一条空链（`logger` 是 `tools` 日志门面，`tools/result` 的观察者失败记 warn 用它）。
    pub fn new(logger: Logger) -> Self {
        Self {
            logger,
            pre: RefCell::new(Vec::new()),
            execute: RefCell::new(Vec::new()),
            post: RefCell::new(Vec::new()),
            result: RefCell::new(Vec::new()),
            next_id: Cell::new(1),
        }
    }

    /// `tools` 日志门面（管线报组合失败 warn 用它）。
    pub fn logger(&self) -> Logger {
        self.logger.clone()
    }

    /// 四个事件的钩子条数（下标同 `tools::service` 的 `HOOK_PRE_EXECUTE` … `HOOK_RESULT`）。
    pub fn counts(&self) -> [usize; 4] {
        [
            self.pre.borrow().len(),
            self.execute.borrow().len(),
            self.post.borrow().len(),
            self.result.borrow().len(),
        ]
    }

    fn mint_id(&self) -> HookId {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        HookId(id)
    }

    /// 挂一个 `tools/pre-execute` 钩子（`scope` = 注册时的作用域标记）。
    pub fn add_pre_execute(&self, scope: Option<&ScopeKey>, hook: Rc<dyn PreToolHook>) -> HookId {
        let id = self.mint_id();
        self.pre.borrow_mut().push(Scoped {
            id: id.0,
            scope: scope.cloned(),
            hook,
        });
        id
    }

    /// 摘掉一个 `tools/pre-execute` 钩子（摘两次无副作用）。
    pub fn remove_pre_execute(&self, id: HookId) {
        self.pre.borrow_mut().retain(|entry| entry.id != id.0);
    }

    /// 挂一个 `tools/execute` 包裹层。
    pub fn add_execute(&self, scope: Option<&ScopeKey>, hook: Rc<dyn ExecuteHook>) -> HookId {
        let id = self.mint_id();
        self.execute.borrow_mut().push(Scoped {
            id: id.0,
            scope: scope.cloned(),
            hook,
        });
        id
    }

    /// 摘掉一个 `tools/execute` 包裹层（摘两次无副作用）。
    pub fn remove_execute(&self, id: HookId) {
        self.execute.borrow_mut().retain(|entry| entry.id != id.0);
    }

    /// 挂一个 `tools/post-execute` 钩子。
    pub fn add_post_execute(&self, scope: Option<&ScopeKey>, hook: Rc<dyn PostToolHook>) -> HookId {
        let id = self.mint_id();
        self.post.borrow_mut().push(Scoped {
            id: id.0,
            scope: scope.cloned(),
            hook,
        });
        id
    }

    /// 摘掉一个 `tools/post-execute` 钩子（摘两次无副作用）。
    pub fn remove_post_execute(&self, id: HookId) {
        self.post.borrow_mut().retain(|entry| entry.id != id.0);
    }

    /// 挂一个 `tools/result` 观察者。
    pub fn add_result(
        &self,
        scope: Option<&ScopeKey>,
        observer: Rc<dyn ToolResultObserver>,
    ) -> HookId {
        let id = self.mint_id();
        self.result.borrow_mut().push(Scoped {
            id: id.0,
            scope: scope.cloned(),
            hook: observer,
        });
        id
    }

    /// 摘掉一个 `tools/result` 观察者（摘两次无副作用）。
    pub fn remove_result(&self, id: HookId) {
        self.result.borrow_mut().retain(|entry| entry.id != id.0);
    }

    /// 跑一次 `tools/pre-execute` waterfall（终端 `Allow`）。
    pub fn pre_execute(
        &self,
        exec: &ToolExecution,
    ) -> LocalBoxFuture<'static, Result<PreToolDecision, ToolFault>> {
        let hooks: Rc<Vec<Rc<dyn PreToolHook>>> =
            Rc::new(admitted(&self.pre.borrow(), exec.scope.as_ref()));
        let exec = exec.clone();
        pre_step(hooks, 0, exec)
    }

    /// 跑一次 `tools/execute` waterfall（终端 = [`ExecuteTerminal`]）。
    pub fn execute(
        &self,
        exec: &ToolExecution,
        terminal: ExecuteTerminal,
    ) -> LocalBoxFuture<'static, Result<ToolOutcome, ToolFault>> {
        let hooks: Rc<Vec<Rc<dyn ExecuteHook>>> =
            Rc::new(admitted(&self.execute.borrow(), exec.scope.as_ref()));
        let exec = exec.clone();
        execute_step(hooks, 0, exec, terminal)
    }

    /// 跑一次 `tools/post-execute` waterfall（终端 `Accept{}`）。
    pub fn post_execute(
        &self,
        exec: &ToolExecution,
        outcome: &ToolOutcome,
    ) -> LocalBoxFuture<'static, Result<PostToolDecision, ToolFault>> {
        let hooks: Rc<Vec<Rc<dyn PostToolHook>>> =
            Rc::new(admitted(&self.post.borrow(), exec.scope.as_ref()));
        let exec = exec.clone();
        let outcome = outcome.clone();
        post_step(hooks, 0, exec, outcome)
    }

    /// 发一次 `tools/result`（emit）：逐个观察者；每个观察者的 panic 兜成一条 warn，不影响结果。
    pub fn emit_result(&self, exec: &ToolExecution, outcome: &ToolOutcome) {
        let observers: Vec<Rc<dyn ToolResultObserver>> =
            admitted(&self.result.borrow(), exec.scope.as_ref());
        for observer in observers {
            let observed = catch_unwind(AssertUnwindSafe(|| observer.on_result(exec, outcome)));
            if let Err(payload) = observed {
                self.logger.warn(format!(
                    "tool \"{}\" ({}): tools/result observer failed: {}",
                    exec.name,
                    exec.call_id,
                    panic_message(payload.as_ref())
                ));
            }
        }
    }
}

/// 某次调用应当经过的钩子：作用域近者在前（本作用域 → 父链 → 全局层），同层按注册顺序；
/// 作用域准入不通过的整条跳过（方案 §6.4 第 1 / 2 条）。
fn admitted<H: ?Sized>(entries: &[Scoped<H>], target: Option<&ScopeKey>) -> Vec<Rc<H>> {
    let chain = scope_chain_of(target);
    let mut ordered: Vec<Rc<H>> = Vec::new();
    for key in &chain {
        for entry in entries {
            if entry.scope.as_ref() == Some(key) && scope_admits(entry.scope.as_ref(), target) {
                ordered.push(entry.hook.clone());
            }
        }
    }
    for entry in entries {
        if entry.scope.is_none() {
            ordered.push(entry.hook.clone());
        }
    }
    ordered
}

/// `tools/pre-execute` 链的一步：走到表尾就是终端 `Allow`。
fn pre_step(
    hooks: Rc<Vec<Rc<dyn PreToolHook>>>,
    index: usize,
    exec: ToolExecution,
) -> LocalBoxFuture<'static, Result<PreToolDecision, ToolFault>> {
    Box::pin(async move {
        let Some(hook) = hooks.get(index).cloned() else {
            return Ok(PreToolDecision::Allow);
        };
        let next = {
            let hooks = hooks.clone();
            let exec = exec.clone();
            PreNext::new(Rc::new(move || {
                pre_step(hooks.clone(), index + 1, exec.clone())
            }))
        };
        hook.on_pre_execute(&exec, next).await
    })
}

/// `tools/execute` 链的一步：走到表尾就是终端（跑体）。
fn execute_step(
    hooks: Rc<Vec<Rc<dyn ExecuteHook>>>,
    index: usize,
    exec: ToolExecution,
    terminal: ExecuteTerminal,
) -> LocalBoxFuture<'static, Result<ToolOutcome, ToolFault>> {
    Box::pin(async move {
        let Some(hook) = hooks.get(index).cloned() else {
            return terminal(&exec).await;
        };
        let next = execute_next(hooks, index, exec.clone(), terminal);
        hook.on_execute(&exec, next).await
    })
}

/// 给 `hooks[index]` 造一个 `next` 句柄：`run` 走下一环（带当前 deadline），`narrow` 换死亡线再走下一环。
fn execute_next(
    hooks: Rc<Vec<Rc<dyn ExecuteHook>>>,
    index: usize,
    exec: ToolExecution,
    terminal: ExecuteTerminal,
) -> ExecuteNext {
    let called = Rc::new(Cell::new(false));
    let run = execute_run(hooks.clone(), index, exec.clone(), terminal.clone());
    let narrow = execute_narrow(hooks, index, exec, terminal, called.clone());
    ExecuteNext {
        called,
        run,
        narrow,
    }
}

/// 「走下一环」（`hooks[index + 1]`）：走到表尾就是终端（跑体）。
fn execute_run(
    hooks: Rc<Vec<Rc<dyn ExecuteHook>>>,
    index: usize,
    exec: ToolExecution,
    terminal: ExecuteTerminal,
) -> ExecuteRun {
    Rc::new(move || execute_step(hooks.clone(), index + 1, exec.clone(), terminal.clone()))
}

/// 「换一条死亡线后走下一环」的工厂：换过的死亡线写进执行视图的 `deadline` 字段（`ToolExecution` 上
/// **只有**这一个字段可换），后面的包裹层与终端看到的就是它。派生出来的句柄共享同一个 `called` 标志。
fn execute_narrow(
    hooks: Rc<Vec<Rc<dyn ExecuteHook>>>,
    index: usize,
    exec: ToolExecution,
    terminal: ExecuteTerminal,
    called: Rc<Cell<bool>>,
) -> ExecuteNarrow {
    Rc::new(move |deadline: ToolDeadline| {
        let switched = exec.clone().with_deadline(Some(deadline));
        let run = execute_run(hooks.clone(), index, switched.clone(), terminal.clone());
        let narrow = execute_narrow(
            hooks.clone(),
            index,
            switched,
            terminal.clone(),
            called.clone(),
        );
        ExecuteNext {
            called: called.clone(),
            run,
            narrow,
        }
    })
}

/// `tools/post-execute` 链的一步：走到表尾就是终端 `Accept{}`。
fn post_step(
    hooks: Rc<Vec<Rc<dyn PostToolHook>>>,
    index: usize,
    exec: ToolExecution,
    outcome: ToolOutcome,
) -> LocalBoxFuture<'static, Result<PostToolDecision, ToolFault>> {
    Box::pin(async move {
        let Some(hook) = hooks.get(index).cloned() else {
            return Ok(PostToolDecision::default());
        };
        let next = {
            let hooks = hooks.clone();
            let exec = exec.clone();
            let outcome = outcome.clone();
            PostNext::new(Rc::new(move || {
                post_step(hooks.clone(), index + 1, exec.clone(), outcome.clone())
            }))
        };
        hook.on_post_execute(&exec, &outcome, next).await
    })
}

/// 从 panic 载荷里取消息文本（不带栈 / 路径）。
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&'static str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "observer panicked".to_string())
}
