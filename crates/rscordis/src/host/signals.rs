//! 宿主信号（M5 方案 §5.5 第 10 步 / §8.9）：SIGINT / SIGTERM → `shutdown_timeout(5s)` → 退出 0；
//! 关停期间第二个信号 → 立刻退出 1。
//!
//! ## 为什么信号要在独立线程上等
//!
//! `cordis-runtime` 的 tokio current_thread 运行时**只开时间轮**（`enable_time()`，不开 I/O 驱动 ——
//! 设计 §9.1 的依赖里没有 io）。tokio 的 unix signal 要 I/O / signal 驱动（`Handle::signal()` 在没开
//! IO 驱动的运行时里直接 panic）。所以这里在**一条独立线程**上起一个最小的 current_thread 运行时
//! （`enable_all()`，rscordis 自己的 tokio 依赖开了 `signal`），收到信号后经
//! `tokio::sync::mpsc` 把它搬到内核线程上的 `block_on` 里；内核线程的 Runtime 一行不改。
//!
//! ## 判据（可注入，单测用假信号源）
//!
//! `shutdown_on_signals` 把「第一个信号 → 关停」「关停期间第二个信号 → 立刻中断」压在一个函数里，
//! 信号源是 [`Signals`] trait：宿主用 [`TokioSignals`]（真信号），测试用假源（结果确定，不靠时序）。

use std::future::Future;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

use crate::error::{CliError, INTERNAL};

/// 第 10 步的结果：关停跑完（退出 0） / 关停期间收到第二个信号（退出 1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeOutcome {
    /// 第一个信号触发关停，`shutdown_timeout(5s)` 跑完 → 退出 0。
    Shutdown,
    /// 关停期间第二个信号到了 → 不等关停，立刻退出 1。
    Interrupted,
}

/// 信号源：抽掉「等下一个信号」的实现，[crate::host::Host::serve] 的退出判据因此可单测。
pub trait Signals {
    /// 等下一个信号（SIGINT / SIGTERM 任一）；返回的未来在同一执行器上驱动。
    fn next(&mut self) -> Pin<Box<dyn Future<Output = ()> + '_>>;
}

/// 等第一个信号 → 关停；关停期间再来一个信号 → 立刻中断（§5.5 第 10 步）。
///
/// - [`ServeOutcome::Shutdown`]：`shutdown` 跑完（退出 0）；
/// - [`ServeOutcome::Interrupted`]：关停没跑完就来了第二个信号（退出 1，不等关停）。
pub async fn shutdown_on_signals<S, F>(signals: &mut S, shutdown: F) -> ServeOutcome
where
    S: Signals,
    F: Future<Output = ()>,
{
    signals.next().await;
    let mut second = signals.next();
    let mut shutdown = std::pin::pin!(shutdown);
    std::future::poll_fn(|cx: &mut TaskContext<'_>| {
        if shutdown.as_mut().poll(cx).is_ready() {
            return Poll::Ready(ServeOutcome::Shutdown);
        }
        if second.as_mut().poll(cx).is_ready() {
            return Poll::Ready(ServeOutcome::Interrupted);
        }
        Poll::Pending
    })
    .await
}

/// 真信号源：独立线程上的 tokio signal（SIGINT / SIGTERM）→ `tokio::sync::mpsc` → 内核线程。
///
/// [`TokioSignals::install`] 返回前信号处理器已经装好（线程发回「就绪」），宿主启动后不会漏掉
/// 早到的信号。
#[derive(Debug)]
pub struct TokioSignals {
    receiver: tokio::sync::mpsc::UnboundedReceiver<()>,
}

impl TokioSignals {
    /// 装 SIGINT / SIGTERM 的监听（独立线程 + 最小 tokio 运行时）。失败 → `plugin.internal`（退出 1）。
    pub fn install() -> Result<Self, CliError> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (ready_sender, ready_receiver) = std::sync::mpsc::channel::<Result<(), String>>();
        std::thread::Builder::new()
            .name("rscordis-signals".to_owned())
            .spawn(move || watch_signals(sender, ready_sender))
            .map_err(|cause| {
                CliError::new(INTERNAL, format!("cannot start the signal thread: {cause}"))
            })?;
        match ready_receiver.recv() {
            Ok(Ok(())) => Ok(Self { receiver }),
            Ok(Err(message)) => Err(CliError::new(INTERNAL, message)),
            Err(_) => Err(CliError::new(
                INTERNAL,
                "the signal thread stopped before installing the signal handlers",
            )),
        }
    }
}

impl Signals for TokioSignals {
    fn next(&mut self) -> Pin<Box<dyn Future<Output = ()> + '_>> {
        Box::pin(async move {
            // 通道关了（信号线程退出）也当作「等到了」：交给上层按退出 1 处理，不永远挂着。
            let _ = self.receiver.recv().await;
        })
    }
}

/// 信号线程的本体：建最小运行时 → 装 SIGINT / SIGTERM → 发「就绪」→ 每来一个信号发一条消息。
fn watch_signals(
    sender: tokio::sync::mpsc::UnboundedSender<()>,
    ready: std::sync::mpsc::Sender<Result<(), String>>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = ready.send(Err(format!("cannot build the signal runtime: {error}")));
            return;
        }
    };
    runtime.block_on(async move {
        #[cfg(unix)]
        let streams = {
            use tokio::signal::unix::{signal, SignalKind};
            match (
                signal(SignalKind::interrupt()),
                signal(SignalKind::terminate()),
            ) {
                (Ok(interrupt), Ok(terminate)) => Ok((interrupt, terminate)),
                (Err(error), _) | (_, Err(error)) => Err(format!(
                    "cannot install the SIGINT / SIGTERM handlers: {error}"
                )),
            }
        };
        #[cfg(unix)]
        let (mut interrupt, mut terminate) = match streams {
            Ok(streams) => streams,
            Err(message) => {
                let _ = ready.send(Err(message));
                return;
            }
        };
        if ready.send(Ok(())).is_err() {
            return;
        }
        loop {
            #[cfg(unix)]
            std::future::poll_fn(|cx: &mut TaskContext<'_>| {
                if interrupt.poll_recv(cx).is_ready() {
                    return Poll::Ready(());
                }
                if terminate.poll_recv(cx).is_ready() {
                    return Poll::Ready(());
                }
                Poll::Pending
            })
            .await;
            #[cfg(not(unix))]
            {
                if tokio::signal::ctrl_c().await.is_err() {
                    break;
                }
            }
            if sender.send(()).is_err() {
                break;
            }
        }
    });
}
