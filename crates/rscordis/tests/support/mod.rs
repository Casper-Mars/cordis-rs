//! `rscordis` 集成测试的夹具：临时目录、假 `wkg` 的路径、home。
//!
//! 不用 `tempfile`（门禁的禁止 crate 名单里有它）；临时目录名用「系统临时目录 + 时间纳秒 + 进程内计数」。

#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cordis_plugin_store::{Home, InstalledVersion, Lock, LockedPlugin, Source};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// 测试用临时目录：Drop 时整棵删掉。
#[derive(Debug)]
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// 在系统临时目录下建一个唯一目录。
    pub fn new(label: &str) -> Self {
        let nonce = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("rscordis-{label}-{nanos}-{nonce}"));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    /// 目录路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 目录下的相对路径。
    pub fn join(&self, relative: &str) -> PathBuf {
        self.path.join(relative)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 本 crate 目录（`crates/rscordis`）。
pub fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// 假 `wkg` 的目录（`tests/support/bin`）：`PATH` 前置或按变体直接指给 `CORDIS_WKG`。
pub fn fake_wkg_dir() -> PathBuf {
    crate_dir().join("tests").join("support").join("bin")
}

/// 假 `wkg` 的某个变体脚本绝对路径：`ok` → `bin/wkg`，其余 → `bin/wkg-<mode>`
/// （`version-mismatch` / `version-fail` / `pull-fail` / `push-fail` / `timeout` /
/// `zero-files` / `two-files`）。
pub fn fake_wkg(mode: &str) -> PathBuf {
    let bin = fake_wkg_dir();
    if mode == "ok" {
        bin.join("wkg")
    } else {
        bin.join(format!("wkg-{mode}"))
    }
}

/// 以 `--home <dir>` 建一个 home（不建任何文件、不读环境变量）。
pub fn home_at(dir: &Path) -> Home {
    Home::resolve(Some(dir), None, None, dir).expect("resolve home")
}

// ---------------------------------------------------------------------------
// 宿主接线（T3）的夹具：真 hello 组件、锁、起真进程读 stderr
// ---------------------------------------------------------------------------

/// 插件夹具目录：仓库里已有的真 hello 组件（不新造 helloworld 插件）。
pub fn hello_plugin_dir() -> PathBuf {
    crate_dir()
        .join("..")
        .join("cordis-wasm")
        .join("tests")
        .join("fixtures")
        .join("hello")
}

/// 夹具根（`crates/cordis-wasm/tests/fixtures`）：里面每个子目录是一份最小插件目录。
pub fn fixtures_dir() -> PathBuf {
    crate_dir()
        .join("..")
        .join("cordis-wasm")
        .join("tests")
        .join("fixtures")
}

/// 把一个插件目录按清单复制进 `destination`：只拷 `manifest.yaml` 与清单 `entry:` 指的那个组件
/// （不整目录拷 —— 夹具目录可能同时是源码目录）。
pub fn install_plugin(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).expect("create plugin dir");
    let manifest = fs::read_to_string(source.join("manifest.yaml")).expect("read fixture manifest");
    let entry = manifest
        .lines()
        .find_map(|line| {
            let value = line.trim().strip_prefix("entry:")?.trim().trim_matches('"');
            let valid = !value.is_empty() && !value.contains('/') && !value.contains('\\');
            valid.then(|| value.to_owned())
        })
        .expect("fixture manifest has a flat `entry:` line");
    fs::copy(
        source.join("manifest.yaml"),
        destination.join("manifest.yaml"),
    )
    .expect("copy manifest.yaml");
    fs::copy(source.join(&entry), destination.join(&entry)).expect("copy component");
}

/// 写一份最小可用的 `cordis.lock`（走 store 的唯一实现：`Lock::write`）：每个插件一条安装记录，
/// `active` = 非空时那个版本（`None` = 已装未激活）。
pub fn write_lock(home: &Home, plugins: &[(&str, Option<&str>)]) {
    let installed = |version: &str| InstalledVersion {
        version: version.to_owned(),
        source: Source::local(format!("/tmp/rscordis-fixture-{version}")),
        digest: DIGEST_A.to_owned(),
        manifest_sha256: DIGEST_B.to_owned(),
        api: ">=0.1.0 <0.2.0".to_owned(),
        capabilities: vec!["log".to_owned(), "effect".to_owned()],
        installed_at: "2026-12-23T12:00:00Z".to_owned(),
    };
    let mut lock = Lock::empty();
    for (name, active) in plugins {
        let version = active.unwrap_or("0.1.0");
        lock.plugins.push(LockedPlugin {
            name: (*name).to_owned(),
            active: active.map(str::to_owned),
            previous: None,
            installed: vec![installed(version)],
            last_failure: None,
        });
    }
    lock.write(&home.lock_file()).expect("write cordis.lock");
}

/// 一次真的 `rscordis` 宿主进程（黑盒）：stderr 逐行进一条通道，测试按行等、再发信号看退出码。
pub struct HostProcess {
    child: Child,
    lines: Receiver<String>,
    collected: Vec<String>,
    reader: Option<JoinHandle<()>>,
    stdout: Option<ChildStdout>,
    stdout_text: String,
}

impl HostProcess {
    /// 用 `--home <dir>` 起宿主（不读环境变量里的 home）。
    pub fn start(home: &Home) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_rscordis"))
            .arg("--home")
            .arg(home.root())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn rscordis");
        let stderr = child.stderr.take().expect("piped stderr");
        let stdout = child.stdout.take().expect("piped stdout");
        let (sender, receiver) = mpsc::channel::<String>();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            lines: receiver,
            collected: Vec::new(),
            reader: Some(reader),
            stdout: Some(stdout),
            stdout_text: String::new(),
        }
    }

    /// 等到某一行包含 `needle`（最多 120 s；期间收到的行都攒着，后面的断言按全文看）。
    pub fn wait_for_line(&mut self, needle: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if let Some(line) = self.collected.iter().find(|line| line.contains(needle)) {
                return line.clone();
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(remaining) {
                Ok(line) => self.collected.push(line),
                Err(mpsc::RecvTimeoutError::Timeout) => panic!(
                    "timed out waiting for a stderr line containing {needle:?}; collected: {:#?}",
                    self.collected
                ),
                Err(mpsc::RecvTimeoutError::Disconnected) => panic!(
                    "the host exited before printing {needle:?}; collected: {:#?}",
                    self.collected
                ),
            }
        }
    }

    /// 给宿主进程发一个信号（`INT` / `TERM` / `KILL`）。容器里没有独立的 `kill` 命令，
    /// 用 bash 的内建 kill。
    pub fn signal(&self, signal: &str) {
        let status = Command::new("bash")
            .args(["-c", &format!("kill -{signal} {}", self.child.id())])
            .status()
            .expect("run bash kill");
        assert!(status.success(), "kill -{signal} failed: {status}");
    }

    /// 等进程退出并收齐剩下的输出；返回退出码（没有退出码 → -1）。
    pub fn wait_exit(&mut self) -> i32 {
        let status = self.child.wait().expect("wait rscordis");
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        while let Ok(line) = self.lines.try_recv() {
            self.collected.push(line);
        }
        if let Some(mut stdout) = self.stdout.take() {
            let mut text = String::new();
            let _ = stdout.read_to_string(&mut text);
            self.stdout_text = text;
        }
        status.code().unwrap_or(-1)
    }

    /// 进程是不是还在跑（`try_wait` 还是 `None`）。
    pub fn is_running(&mut self) -> bool {
        self.child.try_wait().expect("try_wait").is_none()
    }

    /// 已经收到的 stderr 全文（行间换行）。
    pub fn stderr(&self) -> String {
        self.collected.join("\n")
    }

    /// 退出后收到的 stdout（宿主不该写 stdout）。
    pub fn stdout(&self) -> &str {
        &self.stdout_text
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        // 断言失败时也别把宿主进程留下。
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// 锁里两个固定的假摘要（`sha256:` + 64 位小写 hex；锁校验只认形状）。
const DIGEST_A: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST_B: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
