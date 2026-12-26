//! P1-02 / T4 的夹具：临时根目录、往盘上落一份会话日志、跨进程子进程的手递手。
//!
//! 跨进程那两条判据（写租约的跨进程独占、pending 只在创建它的进程里存在）要**真起第二个进程**：
//! 做法是拿本用例二进制再起一份（`current_exe()` + `--exact <子进程角色用例名>`），双方靠手递手目录里
//! 的标记文件对齐（`ready` / `go` / `report`）。起子进程用的那一面只在 `crates/dsh-core/tests/` 里放行
//! （`scripts/check-deps.sh` 的 A 口径，2026-12-26 签），net 仍禁。
//!
//! 子进程角色用例在被正常收集执行（没设 `DSH_P1_02_T4_HANDOFF`）时就是个空壳：什么都不做、直接过。

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use dsh_core::session::SessionHeader;
use dsh_core::session_persistence::{
    SessionAccess, SessionHandle, SessionPersistence, SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::layout::{
    current_log_path, session_dir, JsonlCompression,
};
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlSessionPersistence};
use serde_json::Value;

use super::p102::{event_lines, fixed_header, log_bytes, zstd_log};
use super::runtime::block_on;

/// 手递手目录的环境变量名（子进程角色靠它认出自己）。
pub const HANDOFF_ENV: &str = "DSH_P1_02_T4_HANDOFF";

/// 每个用例一个独立的临时根（用例名 + 进程 id；并行跑也不撞）。
pub fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("dsh-p1_02-t4-{name}-{}", std::process::id()));
    // 上一次失败留下的残渣先清掉，再建。
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("a fresh temp root");
    root
}

/// 一份会话当前世代的落盘路径。
pub fn log_path(root: &Path, header: &SessionHeader, compression: JsonlCompression) -> PathBuf {
    current_log_path(root, header.cwd.as_deref(), &header.id, compression)
        .expect("current log path")
}

/// 往 `root` 下落一份当前世代的会话日志（header 行 + 事件行；zstd 档是 header 帧 + 一批事件帧）。
///
/// 返回产物路径。
pub fn write_stored_session(
    root: &Path,
    header: &SessionHeader,
    events: &[Value],
    compression: JsonlCompression,
) -> PathBuf {
    let path = log_path(root, header, compression);
    fs::create_dir_all(path.parent().expect("the session directory")).expect("session directory");
    let bytes = match compression {
        JsonlCompression::None => log_bytes(header, events),
        JsonlCompression::Zstd => {
            let batches: Vec<String> = if events.is_empty() {
                Vec::new()
            } else {
                vec![event_lines(events)]
            };
            zstd_log(header, &batches)
        }
    };
    fs::write(&path, bytes).expect("write the session log");
    path
}

/// 在某个会话目录里写一个任意文件（坏体 / 历史世代 / 残渣 这些用例用），返回该路径。
pub fn write_raw(root: &Path, id: &str, cwd: Option<&str>, name: &str, bytes: &[u8]) -> PathBuf {
    let session_id = dsh_core::session::SessionId::new(id).expect("session id");
    let dir = session_dir(root, cwd, &session_id).expect("session directory");
    fs::create_dir_all(&dir).expect("session directory");
    let path = dir.join(name);
    fs::write(&path, bytes).expect("write the raw file");
    path
}

/// 把 `name` 写进 `dir`，原子（先写临时名再改名：读的一方不会看到半份内容）。
pub fn write_atomic(path: &Path, text: &str) {
    let temp = path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&temp, text).expect("write the temp marker");
    fs::rename(&temp, path).expect("rename the marker");
}

/// 子进程侧的手递手目录（没设环境变量 → `None`：这一次不是子进程角色）。
pub fn handoff_dir() -> Option<PathBuf> {
    std::env::var(HANDOFF_ENV).ok().map(PathBuf::from)
}

/// 子进程侧的会话根（手递手目录下的 `root`，与父进程同一个盘上目录）。
pub fn handoff_root(handoff: &Path) -> PathBuf {
    handoff.join("root")
}

/// 子进程侧：写 `ready` 标记，然后等父进程写 `go`（最长等 30 秒）。
pub fn child_ready_then_wait(handoff: &Path, payload: &str) {
    write_atomic(&handoff.join("ready"), payload);
    let go = handoff.join("go");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !go.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 子进程侧：写一份 `report`（父进程读它拿子进程侧看到的事实）。
pub fn child_report(handoff: &Path, text: &str) {
    write_atomic(&handoff.join("report"), text);
}

/// 子进程角色：用后端 `open(Write)` 持住写租约，写 `ready`，等 `go`，然后**不关句柄**收场。
///
/// `abrupt` = `true` 直接 `exit(0)`（进程死释放：内核回收文件锁）；`false` 正常返回（由父进程决定什么时候
/// 放它走）。两种都不显式 `close`（句柄的 Drop 也不跑 `close`）。
pub fn child_hold_lease(handoff: &Path, id: &str, abrupt: bool) {
    let root = handoff_root(handoff);
    // 子进程的物理编码由手递手目录里的 `compression` 标记给（父进程的根是什么编码就写什么；
    // 缺省 zstd，与后端缺省同）：读 / 写打开按配置的编码选世代（§5.8），另一个编码有任一规范
    // 世代文件就拒 —— 配置对不上时子进程会开不出父进程写的会话。
    let compression = match fs::read_to_string(handoff.join("compression"))
        .ok()
        .as_deref()
        .map(str::trim)
    {
        Some("none") => JsonlCompression::None,
        _ => JsonlCompression::Zstd,
    };
    let backend =
        JsonlSessionPersistence::new(JsonlConfig::new(root).with_compression(compression));
    let session_id = dsh_core::session::SessionId::new(id).expect("session id");
    let handle = match block_on(backend.open(
        &session_id,
        SessionAccess::Write,
        SessionPersistenceOpenOptions::default(),
    )) {
        Ok(handle) => handle,
        Err(error) => {
            child_report(handoff, &format!("open(Write) failed: {error}"));
            std::process::exit(3);
        }
    };
    child_ready_then_wait(handoff, "lease-held");
    // 句柄一直活着：`open` 拿到的锁靠进程结束释放（不 close、不 release）。
    std::mem::forget(handle);
    if abrupt {
        std::process::exit(0);
    }
}

/// 父进程侧的句柄：起好的子进程 + 手递手目录。
pub struct Child {
    child: std::process::Child,
    handoff: PathBuf,
    settled: bool,
}

impl Child {
    /// 等子进程写下 `ready`（返回它写的内容）；超时 / 子进程提前死了 → 打挂（带子进程输出）。
    pub fn await_ready(&mut self, timeout: Duration) -> String {
        let marker = self.handoff.join("ready");
        let deadline = Instant::now() + timeout;
        loop {
            if marker.exists() {
                return fs::read_to_string(&marker).expect("the ready marker");
            }
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                self.settled = true;
                panic!(
                    "the child exited before it was ready ({status}); handoff output:\n{}",
                    self.output()
                );
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                panic!(
                    "the child never became ready within {timeout:?}; handoff output:\n{}",
                    self.output()
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// 放子进程继续（写 `go`），等它正常退出并返回 `report` 的内容（没有 report 就空串）。
    pub fn finish(mut self, timeout: Duration) -> String {
        write_atomic(&self.handoff.join("go"), "go");
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait().expect("try_wait") {
                Some(status) => {
                    self.settled = true;
                    assert!(
                        status.success(),
                        "the child failed ({status}); handoff output:\n{}",
                        self.output()
                    );
                    return fs::read_to_string(self.handoff.join("report")).unwrap_or_default();
                }
                None if Instant::now() >= deadline => {
                    let _ = self.child.kill();
                    panic!(
                        "the child did not exit within {timeout:?}; handoff output:\n{}",
                        self.output()
                    );
                }
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    /// 杀掉子进程（`kill()` 的即杀语义：子进程来不及跑任何收尾 —— 进程死释放那条判据用它）。
    pub fn kill(mut self) {
        self.child.kill().expect("kill the child");
        let _ = self.child.wait();
        self.settled = true;
    }

    /// 子进程的 stdout / stderr（失败时进 panic 文案）。
    fn output(&self) -> String {
        let out = fs::read_to_string(self.handoff.join("child.out")).unwrap_or_default();
        let err = fs::read_to_string(self.handoff.join("child.err")).unwrap_or_default();
        format!("--- stdout ---\n{out}\n--- stderr ---\n{err}")
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if !self.settled {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// 起一个子进程跑本二进制里的 `test_name`（`--exact`），把 `handoff` 目录交给它。
pub fn spawn_child(test_name: &str, handoff: &Path) -> Child {
    fs::create_dir_all(handoff).expect("the handoff directory");
    let exe = std::env::current_exe().expect("the current test binary");
    let out = fs::File::create(handoff.join("child.out")).expect("child stdout");
    let err = fs::File::create(handoff.join("child.err")).expect("child stderr");
    let child = std::process::Command::new(exe)
        .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
        .env(HANDOFF_ENV, handoff)
        .stdout(std::process::Stdio::from(out))
        .stderr(std::process::Stdio::from(err))
        .spawn()
        .expect("spawn the child process");
    Child {
        child,
        handoff: handoff.to_path_buf(),
        settled: false,
    }
}

/// 断言一次接缝调用**被拒**（`Rc<dyn SessionHandle>` 不是 `Debug`，不能用 `Result::expect_err`）：
/// 码 + 消息片段。
pub fn expect_refused(
    result: Result<Rc<dyn SessionHandle>, dsh_core::DshError>,
    code: dsh_core::ErrorCode,
    fragments: &[&str],
) {
    match result {
        Ok(_) => panic!("expected a refusal ({code:?}) but the call succeeded"),
        Err(error) => super::expect_error(&error, code, fragments),
    }
}

/// 一份固定 header 的会话（`cwd` 与 `isSeeded` 由用例给）。
pub fn session_header(id: &str, cwd: Option<&str>) -> SessionHeader {
    fixed_header(id, cwd, false)
}
