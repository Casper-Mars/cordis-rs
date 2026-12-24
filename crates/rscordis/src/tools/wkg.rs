//! `wkg` 的具体实现（M5 方案 §7.4）：工具查找、argv 形态、版本检查、超时与超时后的清理。
//!
//! argv 只用参数数组、不经 shell：
//!
//! - 拉包：`wkg oci pull <ref> -o <dir>/<name>.wasm`（拉完断言目录里**恰好一个** `.wasm`）；
//! - 推包：`wkg oci push <ref> <file.wasm>`；
//! - 版本检查：`wkg --version`（一次调用内最多跑一次，结果进 `--verbose` 与 T6 的 `doctor`）。

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use semver::Version;

use super::{extract_digest, PullError, PushedArtifact, ToolError, Transport};

/// 工具名（错误消息与日志里用）。
pub const TOOL_NAME: &str = "wkg";
/// 支持的工具版本线。
///
/// M5 方案 §9.1 原文写的是「1.x 线」并允许「实施时把实际版本写进 `docs/plugin-distribution.md` 与
/// `doctor` 的输出；版本不符在验收前对齐」——真实工具线是 **0.x**（本卡实测 `wkg 0.16.3`），
/// 所以这里对齐到 **0.16.x**（口径变更见 `docs/plugin-distribution.md` §5.7；CTO 在方案 v1.2 改口径）。
pub const SUPPORTED_VERSION_LINE: &str = "0.16.x";
/// 支持的版本线的主版本号。
pub const SUPPORTED_MAJOR: u64 = 0;
/// 支持的版本线的次版本号（0.x 线的「线」定在次版本上：`0.16.x`）。
pub const SUPPORTED_MINOR: u64 = 16;
/// `CORDIS_WKG`：工具的绝对路径（不设就在 `PATH` 上找）。
pub const CORDIS_WKG: &str = "CORDIS_WKG";
/// 默认超时：120 s（§7.4）。
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;
/// 子进程退出（或超时被终止）之后，读者线程收尾的上限：兜住「工具派生的子进程握着 stdout / stderr
/// 管道」的情况——不设它的话「120 s 超时」在墙钟上就不是上界（读者线程会一直等到那个子进程退出）。
/// 到点放弃捕获（按空输出处理），读者线程自己留着慢慢退。
pub const READER_GRACE_SECS: u64 = 1;

/// 工具查找：`CORDIS_WKG`（绝对路径）否则 `PATH`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolLocator {
    cordis_wkg: Option<PathBuf>,
    path_dirs: Vec<PathBuf>,
}

impl ToolLocator {
    /// 读进程环境（`CORDIS_WKG` / `PATH`）。
    pub fn from_env() -> Self {
        let cordis_wkg = env::var_os(CORDIS_WKG)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let path_dirs = env::var_os("PATH")
            .map(|value| env::split_paths(&value).collect())
            .unwrap_or_default();
        Self {
            cordis_wkg,
            path_dirs,
        }
    }

    /// 纯函数版（测试与调用方直接给 `CORDIS_WKG` / `PATH`，不读环境变量）。
    pub fn from_parts(cordis_wkg: Option<PathBuf>, path: Option<&OsStr>) -> Self {
        let path_dirs = path
            .map(|value| env::split_paths(value).collect())
            .unwrap_or_default();
        Self {
            cordis_wkg: cordis_wkg.filter(|value| !value.as_os_str().is_empty()),
            path_dirs,
        }
    }

    /// 找到工具路径：`CORDIS_WKG` 必须是绝对路径且是文件；否则按 `PATH` 顺序找第一个 `wkg`。
    ///
    /// 找不到（含 `CORDIS_WKG` 不合法）一律 [`super::ToolErrorKind::Missing`]，
    /// 由转译层给 `plugin.tool_missing`（退出 5）。
    pub fn locate(&self) -> Result<PathBuf, ToolError> {
        if let Some(program) = &self.cordis_wkg {
            if !program.is_absolute() {
                return Err(ToolError::missing(format!(
                    "{CORDIS_WKG}={} must be an absolute path",
                    program.display()
                )));
            }
            if !program.is_file() {
                return Err(ToolError::missing(format!(
                    "{CORDIS_WKG}={} is not a file",
                    program.display()
                )));
            }
            return Ok(program.clone());
        }
        for directory in &self.path_dirs {
            let candidate = directory.join(program_file_name());
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        Err(ToolError::missing(format!(
            "{TOOL_NAME} was not found on PATH and {CORDIS_WKG} is unset"
        )))
    }
}

/// 平台上的可执行文件名。
fn program_file_name() -> &'static str {
    if cfg!(windows) {
        "wkg.exe"
    } else {
        "wkg"
    }
}

/// `wkg --version` 的结论：原始首行 + 解析出的版本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WkgVersion {
    /// `wkg --version` 的首行原文（`--verbose` 与 `doctor` 展示用）。
    pub raw: String,
    /// 解析出的版本（已在支持的版本线上）。
    pub version: Version,
}

/// `wkg` 适配器实现：工具路径 + 超时上限 + 版本检查结果缓存。
#[derive(Debug, Clone)]
pub struct WkgTransport {
    program: PathBuf,
    timeout: Duration,
    version: std::cell::OnceCell<WkgVersion>,
}

impl WkgTransport {
    /// 按 [`ToolLocator`] 找到工具并建适配器（缺工具 → `Missing`，不再往下走）。
    pub fn discover(locator: &ToolLocator) -> Result<Self, ToolError> {
        let program = locator.locate()?;
        Ok(Self::with_program(program))
    }

    /// 直接指定工具路径（测试与 `CORDIS_WKG` 已经解析过的调用方用）；超时用默认 120 s。
    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            version: std::cell::OnceCell::new(),
        }
    }

    /// 注入超时（测试用短值，别真等 120 s）。
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// 工具路径。
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// 超时上限。
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// 版本检查（`wkg --version`）：一次调用内最多跑一次，结果缓存。
    ///
    /// 不在版本线上（`major` / `minor` 对不上 [`SUPPORTED_VERSION_LINE`]，含输出解析不出 semver）→
    /// `VersionUnsupported`（`stderr` 里是实际版本或原始输出），由转译层给 `plugin.tool_version`（退出 5）。
    pub fn version(&self) -> Result<WkgVersion, ToolError> {
        if let Some(version) = self.version.get() {
            return Ok(version.clone());
        }
        let version = self.check_version()?;
        let _ = self.version.set(version.clone());
        Ok(version)
    }

    fn check_version(&self) -> Result<WkgVersion, ToolError> {
        let output = run_tool(&self.program, &["--version".to_owned()], self.timeout)?;
        let raw = first_non_empty(&output.stdout)
            .or_else(|| first_non_empty(&output.stderr))
            .unwrap_or_default();
        match parse_semver_in(&raw) {
            Some(version)
                if version.major == SUPPORTED_MAJOR && version.minor == SUPPORTED_MINOR =>
            {
                Ok(WkgVersion { raw, version })
            }
            Some(version) => Err(ToolError::version_unsupported(version.to_string())),
            None => Err(ToolError::version_unsupported(if raw.is_empty() {
                "unknown".to_owned()
            } else {
                raw
            })),
        }
    }
}

/// 输出文本的第一个非空行（trim 过）。
fn first_non_empty(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// 文本里第一个能按 semver 解析出来的词（`wkg 1.2.3` / `wasm-pkg-tools 1.2.3` 都认）。
fn parse_semver_in(text: &str) -> Option<Version> {
    text.split_whitespace().find_map(|token| {
        let trimmed = token.trim_matches(|c: char| {
            !(c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '+')
        });
        Version::parse(trimmed).ok()
    })
}

/// `pull` 落盘的文件名：ref 的末段去 tag / digest（`ghcr.io/x/helloworld:0.1.0` → `helloworld`）。
pub fn artifact_name(reference: &str) -> String {
    let tail = reference.rsplit('/').next().unwrap_or(reference);
    let name = tail.split([':', '@']).next().unwrap_or(tail);
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "component".to_owned()
    } else {
        cleaned
    }
}

impl Transport for WkgTransport {
    /// `wkg oci pull <ref> -o <dir>/<name>.wasm`，然后断言目录里**恰好一个** `.wasm`。
    fn pull(&self, reference: &str, into: &Path) -> Result<PathBuf, PullError> {
        let output = into.join(format!("{}.wasm", artifact_name(reference)));
        let args = vec![
            "oci".to_owned(),
            "pull".to_owned(),
            reference.to_owned(),
            "-o".to_owned(),
            output.to_string_lossy().into_owned(),
        ];
        run_tool(&self.program, &args, self.timeout).map_err(PullError::Tool)?;
        let listing = fs::read_dir(into).map_err(|error| PullError::Io {
            path: into.to_path_buf(),
            message: error.to_string(),
        })?;
        let mut wasm = Vec::new();
        let mut entries = Vec::new();
        for entry in listing {
            let entry = entry.map_err(|error| PullError::Io {
                path: into.to_path_buf(),
                message: error.to_string(),
            })?;
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "wasm")
            {
                wasm.push(entry.path());
            }
            entries.push(file_name);
        }
        wasm.sort();
        entries.sort();
        if wasm.len() == 1 {
            return Ok(wasm.remove(0));
        }
        let found: Vec<String> = wasm
            .iter()
            .map(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .collect();
        let detail = Some(format!(
            "directory {}: {}",
            into.display(),
            if entries.is_empty() {
                "(empty)".to_owned()
            } else {
                entries.join(", ")
            }
        ));
        Err(PullError::Artifacts {
            reference: reference.to_owned(),
            dir: into.to_path_buf(),
            found,
            detail,
        })
    }

    /// `wkg oci push <ref> <file.wasm>`；成功时从输出里抽 manifest digest。
    fn push(&self, reference: &str, component: &Path) -> Result<PushedArtifact, ToolError> {
        let args = vec![
            "oci".to_owned(),
            "push".to_owned(),
            reference.to_owned(),
            component.to_string_lossy().into_owned(),
        ];
        let output = run_tool(&self.program, &args, self.timeout)?;
        let digest = extract_digest(&output.stdout).or_else(|| extract_digest(&output.stderr));
        Ok(PushedArtifact {
            reference: reference.to_owned(),
            digest,
        })
    }
}

/// 一次工具调用的捕获输出。
struct RunOutput {
    stdout: String,
    stderr: String,
}

/// 跑一次工具：参数数组、不经 shell、父进程 stdin 关掉、stdout / stderr 全量捕获、超时杀进程。
fn run_tool(program: &Path, args: &[String], timeout: Duration) -> Result<RunOutput, ToolError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ToolError::missing(format!(
                "cannot spawn {}: {error}",
                program.display()
            )));
        }
        Err(error) => {
            return Err(ToolError::failed(
                None,
                format!("cannot spawn {}: {error}", program.display()),
            ));
        }
    };
    let stdout_pipe = match child.stdout.take() {
        Some(pipe) => pipe,
        None => {
            return Err(ToolError::failed(
                None,
                format!("{}: stdout pipe unavailable", program.display()),
            ));
        }
    };
    let stderr_pipe = match child.stderr.take() {
        Some(pipe) => pipe,
        None => {
            return Err(ToolError::failed(
                None,
                format!("{}: stderr pipe unavailable", program.display()),
            ));
        }
    };
    let (stdout_tx, stdout_rx) = mpsc::channel::<Vec<u8>>();
    let (stderr_tx, stderr_rx) = mpsc::channel::<Vec<u8>>();
    let stdout_reader = thread::spawn(move || {
        let _ = stdout_tx.send(read_all(stdout_pipe));
    });
    let stderr_reader = thread::spawn(move || {
        let _ = stderr_tx.send(read_all(stderr_pipe));
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ToolError::failed(
                    None,
                    format!("cannot wait for {}: {error}", program.display()),
                ));
            }
        }
    };
    let stdout = collect_reader(stdout_rx, stdout_reader);
    let stderr = collect_reader(stderr_rx, stderr_reader);
    match status {
        None => Err(ToolError::timeout(timeout, stderr)),
        Some(status) if status.success() => Ok(RunOutput { stdout, stderr }),
        Some(status) => Err(ToolError::failed(status.code(), stderr)),
    }
}

/// 把一条管道读到 EOF（原始字节）。
fn read_all(mut pipe: impl Read) -> Vec<u8> {
    let mut buffer = Vec::new();
    let _ = pipe.read_to_end(&mut buffer);
    buffer
}

/// 收一条管道的捕获结果：最多等 [`READER_GRACE_SECS`] 秒。
///
/// 等到就 join 读者线程（它已经送完就走）；等不到（工具派生的子进程还握着管道）就放弃捕获、按空串
/// 处理，读者线程不 join 自己退——这样「超时」在墙钟上仍有上界（超时 + 这一秒）。
fn collect_reader(receiver: mpsc::Receiver<Vec<u8>>, handle: thread::JoinHandle<()>) -> String {
    match receiver.recv_timeout(Duration::from_secs(READER_GRACE_SECS)) {
        Ok(bytes) => {
            let _ = handle.join();
            String::from_utf8_lossy(&bytes).into_owned()
        }
        Err(_) => String::new(),
    }
}
