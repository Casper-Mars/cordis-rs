//! 内核状态与最小调度接缝：`LocalSpawner` trait、内置任务队列、一次性信号。
//!
//! 内核状态是 `Rc` / `RefCell`（`!Send`，设计 §5.2 第 2 条）。M1 不提供执行器：
//! 默认的 `TaskQueue` 把转移任务排进队列，由 `Fiber` 的等待点把队列跑到停滞；
//! `cordis-runtime`（下一批卡）会用 tokio current_thread + LocalSet 实现同一个 trait。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll};

use futures_util::future::LocalBoxFuture;
use futures_util::task::noop_waker;

use crate::error::CordisError;
use crate::fiber::PluginRuntime;
use crate::logger::LogSink;

/// 内核自己的插件运行记录键：类型身份 + 名字（K7）。
pub(crate) type PluginKey = (std::any::TypeId, Rc<str>);

/// 把一段 `!Send` 任务提交到内核逻辑环上的最小抽象（API-10 的内核侧形态）。
///
/// M1 只有 trait：`crate::Context::root` 用内置单线程队列实现它；`cordis-runtime` 会换成
/// `LocalSet`。实现方必须是单线程的：任务本身 `!Send`。
pub trait LocalSpawner {
    /// 提交一个 `!Send` 任务。返回 `Err` 表示环已关闭或拒绝（内核不 panic，只回错误码）。
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError>;
}

/// 单线程任务队列（默认 spawner）。
///
/// `drain` 把队列里的任务反复 poll 到停滞：任务拿 noop waker，所以「还能不能推进」由
/// **内核状态变化导致的前进**决定，不依赖外部唤醒。
pub(crate) struct TaskQueue {
    tasks: RefCell<Vec<LocalBoxFuture<'static, ()>>>,
}

impl TaskQueue {
    pub(crate) fn new() -> Rc<Self> {
        Rc::new(Self {
            tasks: RefCell::new(Vec::new()),
        })
    }

    fn push(&self, task: LocalBoxFuture<'static, ()>) {
        self.tasks.borrow_mut().push(task);
    }

    /// 把队列跑到停滞：一轮里没有任务完成、也没有新任务入队就停。
    pub(crate) fn drain(&self) {
        // 防死循环的硬上限：队列里全是永不就绪的任务时也能退出。
        const MAX_PASSES: usize = 100_000;
        let waker = noop_waker();
        let mut cx = TaskContext::from_waker(&waker);
        for _ in 0..MAX_PASSES {
            // 先把队列整个取出来：poll 期间任务可能继续 spawn（不能持有借用）。
            let batch = std::mem::take(&mut *self.tasks.borrow_mut());
            if batch.is_empty() {
                return;
            }
            let mut pending: Vec<LocalBoxFuture<'static, ()>> = Vec::new();
            let mut progressed = false;
            for mut task in batch {
                match task.as_mut().poll(&mut cx) {
                    Poll::Ready(()) => progressed = true,
                    Poll::Pending => pending.push(task),
                }
            }
            // poll 期间新入队的任务也要留下来。
            let newly_spawned = !self.tasks.borrow().is_empty();
            let fresh = std::mem::take(&mut *self.tasks.borrow_mut());
            pending.extend(fresh);
            *self.tasks.borrow_mut() = pending;
            if !progressed && !newly_spawned {
                return;
            }
        }
    }
}

impl LocalSpawner for TaskQueue {
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError> {
        self.push(task);
        Ok(())
    }
}

/// 内核共享状态（root 唯一，`Rc`）。
pub(crate) struct KernelState {
    pub(crate) next_ctx_id: Cell<u64>,
    pub(crate) next_label: Cell<u64>,
    pub(crate) next_fiber_uid: Cell<u64>,
    pub(crate) next_effect_generation: Cell<u64>,
    pub(crate) next_effect_seq: Cell<u64>,
    pub(crate) spawner: Rc<dyn LocalSpawner>,
    pub(crate) queue: Option<Rc<TaskQueue>>,
    pub(crate) log_sink: RefCell<Option<Rc<dyn LogSink>>>,
    pub(crate) runtimes: RefCell<HashMap<PluginKey, Rc<PluginRuntime>>>,
}

impl KernelState {
    pub(crate) fn new(spawner: Rc<dyn LocalSpawner>, queue: Option<Rc<TaskQueue>>) -> Rc<Self> {
        Rc::new(Self {
            next_ctx_id: Cell::new(1),
            next_label: Cell::new(1),
            next_fiber_uid: Cell::new(1),
            next_effect_generation: Cell::new(1),
            next_effect_seq: Cell::new(1),
            spawner,
            queue,
            log_sink: RefCell::new(None),
            runtimes: RefCell::new(HashMap::new()),
        })
    }

    /// 把内置队列跑到停滞（自定义 spawner 时是空操作）。
    pub(crate) fn drive(&self) {
        if let Some(queue) = &self.queue {
            queue.drain();
        }
    }

    pub(crate) fn next_ctx_id(&self) -> u64 {
        let id = self.next_ctx_id.get();
        self.next_ctx_id.set(id + 1);
        id
    }

    pub(crate) fn next_label(&self) -> crate::context::Label {
        let id = self.next_label.get();
        self.next_label.set(id + 1);
        crate::context::Label::from_raw(id)
    }

    pub(crate) fn next_fiber_uid(&self) -> u64 {
        let uid = self.next_fiber_uid.get();
        self.next_fiber_uid.set(uid + 1);
        uid
    }

    /// effect 注册序（effect id 的 `seq` 一半）。
    pub(crate) fn next_effect_seq(&self) -> u64 {
        let seq = self.next_effect_seq.get();
        self.next_effect_seq.set(seq + 1);
        seq
    }

    /// 新开一代 effect（fiber 每次激活一代，effect id 的 `generation` 一半）。
    pub(crate) fn next_effect_generation(&self) -> u64 {
        let generation = self.next_effect_generation.get();
        self.next_effect_generation.set(generation + 1);
        generation
    }

    /// 依赖查找的接缝（K3）：M1 的服务表在下一张卡，这里恒返回 `None`。
    ///
    /// 返回值是依赖实现在依赖 epoch 里的身份（impl uid）。有依赖而查不到实现时，
    /// fiber 的 epoch 保持 `Inactive`，停在 `Pending`。
    pub(crate) fn find_dependency(&self, _name: &str) -> Option<u64> {
        None
    }

    /// 按插件身份复用运行记录（K7）：同一插件多个 fiber 共用名字与 Config。
    pub(crate) fn intern_runtime(&self, key: PluginKey, name: Rc<str>) -> Rc<PluginRuntime> {
        if let Some(existing) = self.runtimes.borrow().get(&key) {
            return existing.clone();
        }
        let runtime = Rc::new(PluginRuntime::new(name));
        self.runtimes.borrow_mut().insert(key, runtime.clone());
        runtime
    }
}

/// 一次性信号：`fire` 一次，`wait` 可以多等（join）。
///
/// 用 noop waker 轮询：`wait` 返回 `Pending` 直到 `fire`，由内核队列的 drain 复跑推进。
pub(crate) struct Signal<T> {
    slot: RefCell<Option<T>>,
}

impl<T: Clone> Signal<T> {
    pub(crate) fn new() -> Rc<Self> {
        Rc::new(Self {
            slot: RefCell::new(None),
        })
    }

    pub(crate) fn fire(&self, value: T) {
        let mut slot = self.slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(value);
        }
    }

    pub(crate) fn is_fired(&self) -> bool {
        self.slot.borrow().is_some()
    }

    /// 等信号；已就绪时立即返回。
    pub(crate) fn wait(self: &Rc<Self>) -> SignalWait<T> {
        SignalWait { signal: self.clone() }
    }
}

/// `Signal::wait` 的等待句柄。
pub(crate) struct SignalWait<T> {
    signal: Rc<Signal<T>>,
}

impl<T: Clone> Future for SignalWait<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<T> {
        match &*self.signal.slot.borrow() {
            Some(value) => Poll::Ready(value.clone()),
            None => Poll::Pending,
        }
    }
}
