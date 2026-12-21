//! 可 settle 的一次性读取：timeout_once 与 Interval::next 的等待原语。
//!
//! 与内核的等待原语同一条口径：值先到就 Ready，否则登记 waker 等 settle 唤醒；settle **只第一次
//! 生效**（重复 settle 静默丢 —— close / 释放 / tick 三方竞争时不会串值）。

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

/// 一次读取的共享单元：服务侧 settle，调用方侧等待。
pub(crate) struct ReadCell<T> {
    state: RefCell<ReadState<T>>,
}

struct ReadState<T> {
    value: Option<T>,
    waker: Option<Waker>,
}

/// 调用方拿到的等待侧（就是返回给调用方的那个 future）。
pub(crate) struct ReadFuture<T> {
    cell: Rc<ReadCell<T>>,
}

/// 造一对（共享单元 + 等待侧）。
pub(crate) fn channel<T>() -> (Rc<ReadCell<T>>, ReadFuture<T>) {
    let cell = Rc::new(ReadCell {
        state: RefCell::new(ReadState {
            value: None,
            waker: None,
        }),
    });
    (cell.clone(), ReadFuture { cell })
}

impl<T> ReadCell<T> {
    /// 交付一个值（只第一次生效），并唤醒登记过的 waker。
    pub(crate) fn settle(&self, value: T) -> bool {
        let waker = {
            let mut state = self.state.borrow_mut();
            if state.value.is_some() {
                return false;
            }
            state.value = Some(value);
            state.waker.take()
        };
        // 不持借用 wake：waker 可能就地复 poll（借着重入会 panic）。
        if let Some(waker) = waker {
            waker.wake();
        }
        true
    }
}

impl<T> Future for ReadFuture<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<T> {
        let mut state = self.cell.state.borrow_mut();
        if let Some(value) = state.value.take() {
            state.waker = None;
            return Poll::Ready(value);
        }
        state.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}
