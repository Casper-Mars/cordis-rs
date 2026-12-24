//! 第 10 步的判据（可注入信号源）：第一个信号 → 关停 → 退出 0；关停期间第二个信号 → 立刻退出 1。
//!
//! 判据是确定性的（假信号源 + 假关停未来），不靠时序；真信号（SIGINT / SIGTERM → 退出 0）在
//! tests/host.rs 的黑盒用例里走真进程。

mod support;

use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll, Waker};

use rscordis::host::signals::{shutdown_on_signals, ServeOutcome, Signals};
use rscordis::host::Host;

/// 假信号源：队列里还有信号就立刻给，没有就一直挂着（对应「真信号还没来」）。
struct FakeSignals {
    queued: usize,
}

impl FakeSignals {
    fn with_signals(count: usize) -> Self {
        Self { queued: count }
    }
}

impl Signals for FakeSignals {
    fn next(&mut self) -> Pin<Box<dyn Future<Output = ()> + '_>> {
        let ready = self.queued > 0;
        if ready {
            self.queued -= 1;
        }
        Box::pin(async move {
            if !ready {
                std::future::pending::<()>().await;
            }
        })
    }
}

/// 最小执行器：noop waker 轮询到就绪（判据都是确定性的，不需要真时间）。
fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = std::pin::pin!(future);
    for _ in 0..100_000 {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return value;
        }
    }
    panic!("future did not settle within 100000 polls");
}

#[test]
fn first_signal_starts_shutdown_and_exits_zero() {
    let mut signals = FakeSignals::with_signals(1);
    let outcome = block_on(shutdown_on_signals(&mut signals, async {}));
    assert_eq!(outcome, ServeOutcome::Shutdown);
}

#[test]
fn second_signal_during_shutdown_exits_one_immediately() {
    let mut signals = FakeSignals::with_signals(2);
    // 关停永远跑不完：第二个信号一到就中断，不等关停。
    let outcome = block_on(shutdown_on_signals(
        &mut signals,
        std::future::pending::<()>(),
    ));
    assert_eq!(outcome, ServeOutcome::Interrupted);
}

#[test]
fn interrupted_maps_to_exit_code_one() {
    let error = rscordis::error::interrupted();
    assert_eq!(error.code(), "plugin.internal");
    assert_eq!(error.exit_code(), 1);
}

/// 真宿主 + 假信号源：一个信号 → 关停跑完（空宿主）→ Shutdown（退出 0）。
#[test]
fn host_serve_shuts_down_on_the_first_signal() {
    let temp = support::TempDir::new("host-serve");
    let home_dir = temp.join("home");
    fs::create_dir_all(&home_dir).expect("create home");
    let home = support::home_at(&home_dir);
    let host = Host::start(&home).expect("start host");
    let mut signals = FakeSignals::with_signals(1);
    assert_eq!(host.serve(&mut signals), ServeOutcome::Shutdown);
}
