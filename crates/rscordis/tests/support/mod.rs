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

// ---------------------------------------------------------------------------
// 本地生命周期（T4）的夹具：跑 CLI、变体插件目录、单文件打包、home 快照、pty 确认
// ---------------------------------------------------------------------------

/// 一次 `rscordis` 命令的结论（黑盒：真二进制、`--home <临时 home>`、stdin 默认 null = 非 TTY）。
#[derive(Debug)]
pub struct CliRun {
    /// 进程退出码。
    pub code: i32,
    /// stdout（`--json` 的外壳 / 空）。
    pub stdout: String,
    /// stderr（人读输出 / 错误 / 确认提示）。
    pub stderr: String,
}

impl CliRun {
    /// 把 stdout 当 `--json` 外壳解析。
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|error| {
            panic!(
                "stdout is not a json envelope ({error}): stdout={:?} stderr={:?}",
                self.stdout, self.stderr
            )
        })
    }
}

/// 与当前 `wkg` 版本线匹配的一个假版本号（`1.x` → `1.0.0`、`0.16.x` → `0.16.0`）：doctor 的 D14 用例
/// 靠它落「工具在且版本在线」，不依赖容器里装的真 `wkg`（换版本线时用例跟着常量走，不写死）。
pub fn supported_wkg_version() -> String {
    let line = rscordis::tools::wkg::SUPPORTED_VERSION_LINE;
    let mut parts: Vec<String> = line
        .split('.')
        .map(|part| {
            if part == "x" {
                "0".to_owned()
            } else {
                part.to_owned()
            }
        })
        .collect();
    while parts.len() < 3 {
        parts.push("0".to_owned());
    }
    parts.join(".")
}

/// `CORDIS_WKG` + `FAKE_WKG_VERSION`：让 doctor 的 D14 稳定落在「工具在、版本在支持的线上」。
pub fn supported_wkg_envs() -> Vec<(String, String)> {
    vec![
        (
            "CORDIS_WKG".to_owned(),
            fake_wkg("ok").display().to_string(),
        ),
        ("FAKE_WKG_VERSION".to_owned(), supported_wkg_version()),
    ]
}

/// 以 `--home <home>` 跑一次 `rscordis`（stdin = null，非 TTY；不读环境变量里的 home）。
///
/// 子进程里先去掉继承来的 `CORDIS_WKG`（测试不依赖跑测试的 shell 环境），需要时用
/// [`run_cli_env`] 显式给。
pub fn run_cli(home: &Home, args: &[&str]) -> CliRun {
    run_cli_env(home, args, &[] as &[(&str, &str)])
}

/// 同 [`run_cli`]，再给子进程加几组环境变量（如 `CORDIS_WKG` / `FAKE_WKG_SOURCE` / `PATH`）。
///
/// `envs` 两种写法都收：字面量数组 `[(&str, &str); N]` 与 `Vec<(String, String)>`。
pub fn run_cli_env<K: AsRef<str>, V: AsRef<str>>(
    home: &Home,
    args: &[&str],
    envs: &[(K, V)],
) -> CliRun {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rscordis"));
    command
        .arg("--home")
        .arg(home.root())
        .args(args)
        .stdin(Stdio::null())
        .env_remove("CORDIS_WKG");
    for (key, value) in envs {
        command.env(key.as_ref(), value.as_ref());
    }
    let output = command.output().expect("spawn rscordis");
    CliRun {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// 在伪终端里跑一次 `rscordis`（确认环节要 TTY）：用 util-linux 的 `script -qec`，`answer` 从 stdin
/// 喂给 pty（如 `"n\n"` / `"yes\n"`）。stdout / stderr 在 pty 上合流（都进 `stdout`，`stderr` 为空）。
pub fn run_cli_in_pty(home: &Home, args: &[&str], answer: &str) -> CliRun {
    // `script` 是**未声明的系统依赖**（util-linux）：先探测，缺了给明确报错（不是 spawn 的裸 NotFound）；
    // argv 数组逐项 shell-quote 后交给 `script -c`（pty 只吃一条命令串——路径含空格 / 引号不散）。
    if let Err(error) = Command::new("script")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        panic!("run_cli_in_pty needs util-linux `script` on PATH (a pty for the confirmation prompt): {error}");
    }
    let mut words = vec![
        env!("CARGO_BIN_EXE_rscordis").to_owned(),
        "--home".to_owned(),
        home.root().display().to_string(),
    ];
    words.extend(args.iter().map(|arg| (*arg).to_owned()));
    let command = words
        .iter()
        .map(|word| shell_quote(word))
        .collect::<Vec<_>>()
        .join(" ");
    let mut child = Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn script (util-linux)");
    {
        use std::io::Write as _;
        let stdin = child.stdin.as_mut().expect("piped stdin");
        stdin.write_all(answer.as_bytes()).expect("feed answer");
        stdin.flush().expect("flush answer");
    }
    let output = child.wait_with_output().expect("wait script");
    CliRun {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// 单引号 shell-quote：字面量只由安全字符组成时原样给，否则用 `'...'`（内部的 `'` 写成 `'\''`）。
fn shell_quote(word: &str) -> String {
    let safe = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_/.:=@%+".contains(c));
    if safe {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// 清单里的 `entry:` 文件名（夹具清单都写成一行 `entry: x.wasm`）。
pub fn entry_of_manifest(manifest: &str) -> String {
    manifest
        .lines()
        .find_map(|line| {
            let value = line.trim().strip_prefix("entry:")?.trim().trim_matches('"');
            let valid = !value.is_empty() && !value.contains('/') && !value.contains('\\');
            valid.then(|| value.to_owned())
        })
        .expect("manifest has a flat `entry:` line")
}

/// 照 `source` 造一个变体插件目录（只拷 `manifest.yaml` + `entry` 组件），并按 `edits` 改清单文本。
pub fn plugin_variant(source: &Path, destination: &Path, edits: &[(&str, &str)]) -> PathBuf {
    fs::create_dir_all(destination).expect("create variant dir");
    let mut manifest = fs::read_to_string(source.join("manifest.yaml")).expect("read manifest");
    for (from, to) in edits {
        manifest = manifest.replace(from, to);
    }
    let entry = entry_of_manifest(&manifest);
    fs::write(destination.join("manifest.yaml"), &manifest).expect("write variant manifest");
    fs::copy(source.join(&entry), destination.join(&entry)).expect("copy variant component");
    destination.to_path_buf()
}

/// 把插件目录打成单个 `.wasm` 包（清单嵌进 `cordis.manifest` 段）：走 store 的唯一实现
/// `embed_manifest`。`digest` 给 `None` = 算对的载荷摘要（缺 `digest:` 就补一行）；`Some(text)` =
/// 写进清单的摘要原文（造「摘要不符」的坏包用）。
pub fn pack_plugin(
    source: &Path,
    manifest_edits: &[(&str, &str)],
    digest: Option<&str>,
) -> Vec<u8> {
    let mut manifest = fs::read_to_string(source.join("manifest.yaml")).expect("read manifest");
    for (from, to) in manifest_edits {
        manifest = manifest.replace(from, to);
    }
    let entry = entry_of_manifest(&manifest);
    let component = fs::read(source.join(&entry)).expect("read component");
    let payload = cordis_plugin_store::sha256_digest(&component);
    let declared = digest.map(str::to_owned).unwrap_or_else(|| payload.clone());
    if !manifest
        .lines()
        .any(|line| line.trim_start().starts_with("digest:"))
    {
        manifest.push_str(&format!("digest: {declared}\n"));
    }
    cordis_plugin_store::embed_manifest(&component, manifest.as_bytes(), "tests/support/pack")
        .expect("embed manifest into the component")
}

/// home 的「不该在确认前变」的那部分快照：`plugins/` 下所有文件 + `cordis.lock` + `plugins.yaml`
/// （按相对路径排序的 `(路径, 字节)`；`.lock` / `.tmp/` 不算）。
pub fn snapshot_store(home: &Home) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    for relative in ["plugins", "cordis.lock", "plugins.yaml"] {
        let path = home.root().join(relative);
        collect_files(&path, home.root(), &mut files);
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));
    files
}

fn collect_files(path: &Path, root: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    if path.is_dir() {
        let mut children: Vec<PathBuf> = fs::read_dir(path)
            .expect("read dir")
            .flatten()
            .map(|entry| entry.path())
            .collect();
        children.sort();
        for child in children {
            collect_files(&child, root, out);
        }
    } else if path.is_file() {
        let relative = path
            .strip_prefix(root)
            .expect("inside home")
            .to_string_lossy()
            .replace('\\', "/");
        out.push((relative, fs::read(path).expect("read file")));
    }
}

/// 锁里两个固定的假摘要（`sha256:` + 64 位小写 hex；锁校验只认形状）。
const DIGEST_A: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST_B: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
