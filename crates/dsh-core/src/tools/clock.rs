//! 超时（方案 §6.6 / §4.4 ①；D-P1-05-01 / D-P1-05-23 / D-P1-05-03；账本 P105-B22 / B23）。
//!
//! | 项 | 作用 |
//! |---|---|
//! | [`ToolClock`] | 单调毫秒（进程内起点）的**注入端口**：管线只读它，不碰系统时间 |
//! | [`SystemToolClock`] | 缺省实现（`std::time::Instant` 起点，不加依赖） |
//! | [`ToolDeadline`] | 一条死亡线：`at_ms` + 预算 `timeout_ms` + 读表用的时钟句柄（`expired` / `remaining_ms`） |
//! | [`deadline_for`] | **唯一读 `ToolDefinition::timeout_ms` 的地方**：`None`（无预算）⇒ 无死亡线 |
//!
//! **规则收在一处**（D-P1-05-23）：工具定义的 `timeout_ms` 只被本文件的 [`deadline_for`] 读一次
//! （另一处是 `project_tool_schema` 的剔除 —— 那个是「不下发模型」，不是读预算）。将来换预算来源
//! （按作用域 / 按会话）**只改这一个函数**：管线只调 `deadline_for` 与 `expired() / timeout_ms()`，
//! 看不见定义上的字段（`p105_b22_timeout_result` 的源码断言按「其它 src/tools 文件正文不含该字段名」守）。
//!
//! **协作式**（不上定时器线程、不加依赖；任务书 §12.1 的风险行）：体拿 `run.deadline()` 当等待上限
//! 或在自己的边界查 `expired()`；管线**等体落定**再在结算点判定，不硬停、不放弃体。
//!
//! **取消先于死亡线**（D-P1-05-03 / 账本 §10 例外 E3）：判定顺序固定在管线（`dispatch` 的 3e 与
//! `complete` 的第 5 步：先看调用方取消，取消已触发就不再问死亡线）。本模块只给「到点了吗」这一问。

use std::fmt;
use std::rc::Rc;
use std::time::Instant;

use crate::tools::definition::ToolDefinition;

thread_local! {
    /// 进程内起点（线程本地）：所有 [`SystemToolClock`] 共用一个原点，读数只增不减。
    static MONOTONIC_START: Instant = Instant::now();
}

/// 单调毫秒时钟（方案 §6.6 / D-P1-05-01）：**唯一的时间源**，由管线注入（缺省 [`SystemToolClock`]）。
///
/// 端口里只有「现在是第几毫秒」一问：超时判定是协作式的（管线在结算点问，不推送），所以不需要定时器
/// 线程，也不需要异步时钟（单线程逻辑内核，§6.14）。
pub trait ToolClock {
    /// 单调毫秒（进程内起点；读数只增不减）。
    fn now_ms(&self) -> u64;
}

/// 缺省时钟（方案 §6.6）：`std::time::Instant` 起点，**不加依赖**（`tokio` / 线程定时器都不进依赖面）。
///
/// 原点放在线程本地的一次性 `Instant` 上 —— 这样 [`ToolClock`] 的每个实例读数同源（`clock()` 每次
/// 新造一个句柄也不会换原点），本类型是零尺寸值，`Clone` / `Default` 都便宜。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SystemToolClock;

impl SystemToolClock {
    /// 造一个系统时钟（原点 = 进程内第一次取时的 `Instant`）。
    pub fn new() -> Self {
        Self
    }
}

impl ToolClock for SystemToolClock {
    fn now_ms(&self) -> u64 {
        let elapsed = MONOTONIC_START.with(Instant::elapsed);
        u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
    }
}

/// 一条死亡线（方案 §6.6）：`at_ms` 是到点时刻（同一个时钟的读数），`timeout_ms` 是预算（进文案），
/// `clock` 是读表用的时间源。
///
/// 只由 [`deadline_for`] 造（`ToolDefinition::timeout_ms` 的读点收在那一处）；管线在派发前算它、
/// 在结算点问 [`expired`](ToolDeadline::expired)，体拿 [`remaining_ms`](ToolDeadline::remaining_ms)
/// 当等待上限。
#[derive(Clone)]
pub struct ToolDeadline {
    at_ms: u64,
    timeout_ms: u64,
    clock: Rc<dyn ToolClock>,
}

impl fmt::Debug for ToolDeadline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolDeadline")
            .field("at_ms", &self.at_ms)
            .field("timeout_ms", &self.timeout_ms)
            .finish_non_exhaustive()
    }
}

impl ToolDeadline {
    /// 到点时刻（与 [`now_ms`](ToolClock::now_ms) 同一读数轴）。
    pub fn at_ms(&self) -> u64 {
        self.at_ms
    }

    /// 这条死亡线的预算（毫秒；超时文案 `tool call timed out after <ms>ms` 用它）。
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }

    /// 到点了吗（`now_ms() >= at_ms`；到点即「已过死亡线」）。
    pub fn expired(&self) -> bool {
        self.clock.now_ms() >= self.at_ms
    }

    /// 还剩多少预算（已过点 ⇒ 0）：体拿它当等待上限，或在自己的边界查 [`expired`](Self::expired)。
    pub fn remaining_ms(&self) -> u64 {
        self.at_ms.saturating_sub(self.clock.now_ms())
    }
}

/// 唯一的预算读点（D-P1-05-23）：`definition.timeout_ms` 在这里读一次，换成一条死亡线。
///
/// `None`（工具没给预算）⇒ 无死亡线（管线不判超时）；`Some(ms)` ⇒ 到点时刻 = 现在 + 预算。
/// 换预算来源（按作用域 / 按会话）只改本函数，其它调用点看不到定义上的预算字段。
pub fn deadline_for(
    definition: &ToolDefinition,
    clock: &Rc<dyn ToolClock>,
) -> Option<ToolDeadline> {
    let timeout_ms = definition.timeout_ms?;
    Some(ToolDeadline {
        at_ms: clock.now_ms().saturating_add(timeout_ms),
        timeout_ms,
        clock: Rc::clone(clock),
    })
}
