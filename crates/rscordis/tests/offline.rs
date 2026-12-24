//! 离线三形态（T9 / M5 方案 §5.7、§8.1 步 3 / 4 / 5、§6.5、§7.1 第 1–3 行）：
//!
//! | 形态 | 入口 | 走什么 | 锁里 `source.kind` |
//! | --- | --- | --- | --- |
//! | 本地单文件 / 目录 | `add <路径>` / `add file:<路径>` | 读文件 + 本地算载荷摘要；不出网 | `local`（`source.path`） |
//! | vendored | `add <name>@<ver> --vendor` | `<home>/vendor/<name>-<ver>.wasm` + `vendor.lock`：先校**整文件** sha256，再校包内清单的**载荷**摘要；不出网 | `vendor`（`source.vendor`） |
//! | 索引读缓存 | `search` / `info` / 依赖索引的 `add` | `--offline` 下只读 `<home>/cache/indexes/`；无缓存 → `plugin.index_unreachable` | 不变 |
//!
//! **三条都不出网**：假 `wkg` 的 trace 文件为空（一次 `wkg` 都没调）+ 自起的 127.0.0.1 索引 server 计数 0。
//! 夹具用仓库里已有的 `crates/cordis-wasm/tests/fixtures/hello`（插件名 `hello`、版本 `0.1.0`，`start` 里打
//! `helloworld`）。
//!
//! 覆盖验收 14（离线本地文件）与验收 16（vendored），以及 appendix D 的 M5-U15（`vendor.lock` 校验）。

mod support;

use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

use cordis_plugin_store::{sha256_digest, Entries, Home, Lock, SourceKind};

/// 一个空 home（`--home <临时目录>`，不建任何文件）。
fn fresh_home(label: &str) -> (support::TempDir, Home) {
    let temp = support::TempDir::new(label);
    let home_dir = temp.join("home");
    let home = support::home_at(&home_dir);
    (temp, home)
}

/// 把 hello 夹具目录打成单个 `.wasm` 包（`digest: None` = 算对的载荷摘要）写到临时文件。
fn hello_package(temp: &support::TempDir, name: &str, digest: Option<&str>) -> PathBuf {
    let bytes = support::pack_plugin(&support::hello_plugin_dir(), &[], digest);
    let path = temp.join(name);
    fs::write(&path, bytes).expect("write package");
    path
}

/// 把一份组件字节放进 `<home>/vendor/hello-0.1.0.wasm`，并按它写一份 `vendor.lock`
/// （`digest` = 整文件 sha256；返回那个摘要）。
fn write_vendored(home: &Home, package: &[u8]) -> String {
    let vendor_dir = home.vendor_dir();
    fs::create_dir_all(&vendor_dir).expect("create vendor dir");
    fs::write(vendor_dir.join("hello-0.1.0.wasm"), package).expect("write vendored component");
    let digest = sha256_digest(package);
    fs::write(
        home.vendor_lock(),
        format!(
            "vendor_version: 1\npackages:\n  - name: hello\n    version: 0.1.0\n    file: hello-0.1.0.wasm\n    digest: {digest}\n"
        ),
    )
    .expect("write vendor.lock");
    digest
}

/// 假 `wkg` 的环境变量：工具路径 + `FAKE_WKG_TRACE`（每次调用的 argv 追加进 trace 文件）。
/// `FAKE_WKG_SOURCE` 也给一份合法组件（万一真被调到 `oci pull`，能看出是「调了工具」而不是别的错）。
fn wkg_env(program: &Path, package: &Path, trace: &Path) -> Vec<(String, String)> {
    vec![
        ("CORDIS_WKG".to_owned(), program.display().to_string()),
        ("FAKE_WKG_SOURCE".to_owned(), package.display().to_string()),
        ("FAKE_WKG_TRACE".to_owned(), trace.display().to_string()),
    ]
}

/// 读 trace 文件（不存在 = 空）；每行一次 `wkg` 调用的 argv。
fn trace_lines(path: &Path) -> Vec<String> {
    match fs::read_to_string(path) {
        Ok(text) => text.lines().map(str::to_owned).collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("cannot read trace {}: {error}", path.display()),
    }
}

/// 127.0.0.1 上的最小 HTTP server（回一份固定索引正文，记请求次数）：断言「离线一次请求都没发」。
struct TinyServer {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
}

impl TinyServer {
    fn start(body: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("local addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_thread = Arc::clone(&hits);
        let body = Arc::new(body);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                hits_thread.fetch_add(1, Ordering::SeqCst);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Both);
            }
        });
        Self { addr, hits }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

/// 一份索引正文：`helloworld` 的 0.1.0 指向一个 registry ref（离线装不了，但读得到）。
fn helloworld_index() -> String {
    r#"{"index_version":1,"plugins":[{"name":"helloworld","description":"示例插件","versions":[{"version":"0.1.0","source":"ghcr.io/casper-mars/helloworld:0.1.0","api":">=0.1.0 <0.2.0","capabilities":["log","effect"]}]}]}"#.to_owned()
}

/// 写 `<home>/index-sources.yaml`（一个源）与它的缓存。
fn write_index_source(home: &Home, url: &str, cache: Option<&str>) {
    fs::create_dir_all(home.root()).expect("create home dir");
    fs::write(
        home.index_sources_yaml(),
        format!("sources:\n  - id: main\n    url: {url}\n    added_at: 2026-12-23T00:00:00Z\n"),
    )
    .expect("write index-sources.yaml");
    if let Some(contents) = cache {
        fs::create_dir_all(home.cache_indexes_dir()).expect("create cache dir");
        fs::write(
            cordis_plugin_store::cached_index_path(home, "main"),
            contents,
        )
        .expect("write cached index");
    }
}

/// 起宿主，等日志出现 `helloworld`（插件真的跑起来了），再 SIGTERM 收尾（退出 0）。
fn assert_host_logs_helloworld(home: &Home) {
    let mut host = support::HostProcess::start(home);
    host.wait_for_line("helloworld");
    host.wait_for_line("entry=managed:hello phase=active");
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());
    assert!(
        host.stderr().contains("shutdown active=0 residual=0"),
        "{}",
        host.stderr()
    );
}

// ---------------------------------------------------------------------------
// ① 本地单文件 / 目录（`--offline` 下装得上、起得来）
// ---------------------------------------------------------------------------

/// 验收 14（本地目录形态）：`--offline plugin add <hello 目录> --yes` → 退出 0、`list` 启用、
/// 起宿主日志出现 `helloworld`；锁里 `source.kind=local` + `source.path` 是那个目录；零网络动作。
#[test]
fn offline_directory_install_succeeds_and_host_logs_helloworld() {
    let (temp, home) = fresh_home("offline-local-dir");
    let trace = temp.join("wkg-trace.log");
    let package = hello_package(&temp, "hello-package.wasm", None);
    let server = TinyServer::start(helloworld_index());
    // 挂一个索引源（http）：本地来源不该去读它，更不该发请求。
    write_index_source(&home, &server.url("/index.json"), None);
    let env = wkg_env(&support::fake_wkg("ok"), &package, &trace);

    let hello = support::hello_plugin_dir();
    let run = support::run_cli_env(
        &home,
        &[
            "--offline",
            "plugin",
            "add",
            hello.to_str().expect("utf8 fixture path"),
            "--yes",
        ],
        &env,
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("installed hello@0.1.0"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("probe:        ok"), "{}", run.stderr);
    assert!(run.stderr.contains("(local)"), "{}", run.stderr);

    // 锁里记 local 来源 + 目录原路径（§6.1）。
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let installed = &lock.plugin("hello").expect("hello").installed[0];
    assert_eq!(installed.source.kind, SourceKind::Local);
    assert_eq!(
        installed.source.path.as_deref(),
        Some(hello.to_str().expect("utf8 fixture path"))
    );
    assert!(installed.source.vendor.is_none(), "local 不写 vendor 键");
    let entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml parses");
    assert_eq!(entries.disabled("hello"), Some(false));

    let list = support::run_cli(&home, &["--offline", "plugin", "list"]);
    assert_eq!(list.code, 0, "stderr: {}", list.stderr);
    assert!(
        list.stderr.contains("hello") && list.stderr.contains("enabled"),
        "{}",
        list.stderr
    );

    assert_host_logs_helloworld(&home);
    assert_eq!(server.hits(), 0, "--offline 的本地安装不该抓索引");
    assert!(
        trace_lines(&trace).is_empty(),
        "--offline 的本地安装不该调 wkg: {:?}",
        trace_lines(&trace)
    );
}

/// 验收 14（本地单文件形态）：`--offline plugin add <pack 出来的 .wasm> --yes` → 退出 0、
/// 锁里 `source.kind=local` + `source.path` 是那个文件、起宿主日志出现 `helloworld`。
#[test]
fn offline_single_file_install_succeeds_and_host_logs_helloworld() {
    let (temp, home) = fresh_home("offline-local-file");
    let trace = temp.join("wkg-trace.log");
    let package = hello_package(&temp, "hello-0.1.0.wasm", None);
    let server = TinyServer::start(helloworld_index());
    write_index_source(&home, &server.url("/index.json"), None);
    let env = wkg_env(&support::fake_wkg("ok"), &package, &trace);

    let run = support::run_cli_env(
        &home,
        &[
            "--offline",
            "plugin",
            "add",
            package.to_str().expect("utf8 package path"),
            "--yes",
        ],
        &env,
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("installed hello@0.1.0"),
        "{}",
        run.stderr
    );

    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let installed = &lock.plugin("hello").expect("hello").installed[0];
    assert_eq!(installed.source.kind, SourceKind::Local);
    assert_eq!(
        installed.source.path.as_deref(),
        Some(package.to_str().expect("utf8 package path"))
    );

    assert_host_logs_helloworld(&home);
    assert_eq!(server.hits(), 0, "--offline 的本地安装不该抓索引");
    assert!(
        trace_lines(&trace).is_empty(),
        "--offline 的本地安装不该调 wkg: {:?}",
        trace_lines(&trace)
    );
}

// ---------------------------------------------------------------------------
// ② vendored（`--vendor`：整文件摘要 → 载荷摘要 → 落盘启用；不出网）
// ---------------------------------------------------------------------------

/// 验收 16：`<home>/vendor/hello-0.1.0.wasm` + `vendor.lock`（整文件 sha256 正确）→
/// `add hello@0.1.0 --vendor --offline --yes` → 退出 0；锁里 `source.kind=vendor` +
/// `source.vendor=hello-0.1.0.wasm`；`list` 启用；起宿主日志出现 `helloworld`；
/// 索引 server 计数 0、`wkg` trace 为空（**两条都不出网**）。
#[test]
fn vendored_install_lands_in_lock_with_vendor_source_and_never_touches_the_network() {
    let (temp, home) = fresh_home("vendor-install");
    let trace = temp.join("wkg-trace.log");
    let package = hello_package(&temp, "hello-package.wasm", None);
    let bytes = fs::read(&package).expect("read package");
    let whole_file_digest = write_vendored(&home, &bytes);

    // 挂一个索引源 + 一个假 wkg：vendored 安装 **一次都不该碰**它们。
    let server = TinyServer::start(helloworld_index());
    write_index_source(&home, &server.url("/index.json"), None);
    let env = wkg_env(&support::fake_wkg("ok"), &package, &trace);

    let run = support::run_cli_env(
        &home,
        &[
            "--offline",
            "plugin",
            "add",
            "hello@0.1.0",
            "--vendor",
            "--yes",
        ],
        &env,
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("installed hello@0.1.0"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("probe:        ok"), "{}", run.stderr);
    assert!(
        run.stderr.contains("hello-0.1.0.wasm (vendor)"),
        "确认 / 输出里的来源那一行应是 vendored 文件名：{}",
        run.stderr
    );

    // 锁里：source.kind = vendor、source.vendor = 文件名、载荷摘要 = 包内清单声明的那个。
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let installed = &lock.plugin("hello").expect("hello").installed[0];
    assert_eq!(installed.source.kind, SourceKind::Vendor);
    assert_eq!(
        installed.source.vendor.as_deref(),
        Some("hello-0.1.0.wasm"),
        "source.vendor 记文件名"
    );
    assert!(installed.source.path.is_none(), "vendor 不写 path 键");
    assert!(installed.source.reference.is_none(), "vendor 不写 ref 键");
    assert_ne!(
        installed.digest, whole_file_digest,
        "锁里的 digest 是**载荷**摘要，与 vendor.lock 的整文件摘要不是一回事"
    );
    assert_eq!(
        installed.digest,
        sha256_digest(&fs::read(support::hello_plugin_dir().join("hello.wasm")).expect("payload")),
        "载荷摘要 = 目录形态的 sha256(组件)（清单段被剥掉）"
    );

    let entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml parses");
    assert_eq!(entries.disabled("hello"), Some(false));
    let list = support::run_cli(&home, &["--offline", "plugin", "list"]);
    assert_eq!(list.code, 0, "stderr: {}", list.stderr);
    assert!(list.stderr.contains("enabled"), "{}", list.stderr);

    // store 里存的是原始组件（保留 cordis.manifest 段）+ 抽出的 manifest.yaml。
    let store_dir = home.version_dir("hello", "0.1.0");
    assert_eq!(
        fs::read(store_dir.join("hello.wasm")).expect("stored component"),
        bytes
    );
    assert!(store_dir.join("manifest.yaml").is_file(), "抽出的清单落盘");

    assert_host_logs_helloworld(&home);
    assert_eq!(server.hits(), 0, "vendored 安装不该抓索引");
    assert!(
        trace_lines(&trace).is_empty(),
        "vendored 安装不该调 wkg: {:?}",
        trace_lines(&trace)
    );
}

/// 验收 16（不带 `--offline` 也一样不出网）：同一条 vendored 安装不带 `--offline` 也一次
/// `wkg` 不调、一次索引不抓（vendored 行根本不该碰网络路径）。
#[test]
fn vendored_install_without_offline_flag_still_makes_no_network_call() {
    let (temp, home) = fresh_home("vendor-online");
    let trace = temp.join("wkg-trace.log");
    let package = hello_package(&temp, "hello-package.wasm", None);
    write_vendored(&home, &fs::read(&package).expect("read package"));
    let server = TinyServer::start(helloworld_index());
    write_index_source(&home, &server.url("/index.json"), None);
    let env = wkg_env(&support::fake_wkg("ok"), &package, &trace);

    let run = support::run_cli_env(
        &home,
        &["plugin", "add", "hello@0.1.0", "--vendor", "--yes"],
        &env,
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert_eq!(server.hits(), 0, "vendored 安装不该抓索引");
    assert!(
        trace_lines(&trace).is_empty(),
        "vendored 安装不该调 wkg: {:?}",
        trace_lines(&trace)
    );
}

// ---------------------------------------------------------------------------
// ③ 改过一个字节的 vendored 包被拒（整文件摘要不符 → 零写入）
// ---------------------------------------------------------------------------

/// 验收 16（负向）：vendored 的 `.wasm` 被改一个字节 → 整文件摘要不符 → 拒（`plugin.vendor_mismatch`，
/// 退出 8，§7.3 的码表）；**不落盘**：store / `cordis.lock` / `plugins.yaml` 三处零写入、`.tmp/add`
/// 清干净；`wkg` 一次不调、索引一次不抓。
#[test]
fn a_single_changed_byte_in_a_vendored_component_is_vendor_mismatch_exit_8() {
    let (temp, home) = fresh_home("vendor-tampered");
    let trace = temp.join("wkg-trace.log");
    let package = hello_package(&temp, "hello-package.wasm", None);
    let bytes = fs::read(&package).expect("read package");
    let before = support::snapshot_store(&home);
    assert!(before.is_empty(), "空 home 的快照应是空的");

    // 先按**原始**字节写 vendor.lock，再把 vendor/ 里的组件改一个字节。
    let digest = write_vendored(&home, &bytes);
    let mut tampered = bytes.clone();
    tampered[0] ^= 0xff;
    fs::write(home.vendor_dir().join("hello-0.1.0.wasm"), &tampered)
        .expect("write tampered component");

    let server = TinyServer::start(helloworld_index());
    write_index_source(&home, &server.url("/index.json"), None);
    let env = wkg_env(&support::fake_wkg("ok"), &package, &trace);
    let snapshot_after_setup = support::snapshot_store(&home);

    let run = support::run_cli_env(
        &home,
        &[
            "--offline",
            "plugin",
            "add",
            "hello@0.1.0",
            "--vendor",
            "--yes",
        ],
        &env,
    );
    assert_eq!(run.code, 8, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.vendor_mismatch"),
        "stderr: {}",
        run.stderr
    );
    // 消息要带名字 + 两个摘要（§7.3）。
    assert!(run.stderr.contains("hello@0.1.0"), "{}", run.stderr);
    assert!(run.stderr.contains(&digest), "期望值：{}", run.stderr);
    assert!(run.stderr.contains("got sha256:"), "实际值：{}", run.stderr);

    // 三处零写入 + 暂存清干净（快照含 plugins/ / cordis.lock / plugins.yaml）。
    assert_eq!(
        support::snapshot_store(&home),
        snapshot_after_setup,
        "被拒的 vendored 安装不该写 store / 锁 / 条目"
    );
    assert!(
        !home.version_dir("hello", "0.1.0").exists(),
        "被拒的包不该落盘"
    );
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    assert!(
        lock.plugins.iter().all(|plugin| plugin.name != "hello"),
        "锁里不该有被拒的版本"
    );
    assert!(!home.tmp_dir().join("add").exists(), ".tmp/add 不该残留");
    assert_eq!(server.hits(), 0, "不该抓索引");
    assert!(
        trace_lines(&trace).is_empty(),
        "不该调 wkg: {:?}",
        trace_lines(&trace)
    );
}

/// 两侧校验的**另一侧**：整文件摘要对（`vendor.lock` 就是按这份字节算的），但包内清单声明的**载荷**
/// 摘要不对 → 拒在 `plugin.digest_mismatch`（退出 4，§7.3），同样零写入。
#[test]
fn a_vendored_package_with_a_wrong_payload_digest_is_digest_mismatch_exit_4() {
    let (temp, home) = fresh_home("vendor-payload");
    let wrong_digest: &str =
        "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    let package = hello_package(&temp, "hello-bad-digest.wasm", Some(wrong_digest));
    write_vendored(&home, &fs::read(&package).expect("read package"));
    let snapshot_before = support::snapshot_store(&home);
    let env = wkg_env(
        &support::fake_wkg("ok"),
        &package,
        &temp.join("wkg-trace.log"),
    );

    let run = support::run_cli_env(
        &home,
        &[
            "--offline",
            "plugin",
            "add",
            "hello@0.1.0",
            "--vendor",
            "--yes",
        ],
        &env,
    );
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.digest_mismatch"),
        "stderr: {}",
        run.stderr
    );
    assert!(run.stderr.contains(wrong_digest), "{}", run.stderr);
    assert_eq!(
        support::snapshot_store(&home),
        snapshot_before,
        "载荷摘要不符同样不该写任何东西"
    );
    assert!(!home.version_dir("hello", "0.1.0").exists());
    assert!(!home.tmp_dir().join("add").exists(), ".tmp/add 不该残留");
}

/// `vendor.lock` 与 `vendor/` 对不上的一族（§6.5 / §7.3）：缺 `vendor.lock` / 没列这个 `name@version` /
/// `file` 与 `--vendor` 的取件路径不一致 / 列了文件但文件不在 —— 一律 `plugin.vendor_mismatch`（退出 8），
/// 不落盘、不动锁。
#[test]
fn vendored_install_requires_a_vendor_lock_that_matches_the_vendor_directory() {
    let (temp, home) = fresh_home("vendor-lock-shapes");
    let package = hello_package(&temp, "hello-package.wasm", None);
    let bytes = fs::read(&package).expect("read package");
    let env = wkg_env(
        &support::fake_wkg("ok"),
        &package,
        &temp.join("wkg-trace.log"),
    );
    let add = |home: &Home| {
        support::run_cli_env(
            home,
            &[
                "--offline",
                "plugin",
                "add",
                "hello@0.1.0",
                "--vendor",
                "--yes",
            ],
            &env,
        )
    };

    // ① 一个 `vendor.lock` 都没有。
    fs::create_dir_all(home.vendor_dir()).expect("create vendor dir");
    fs::write(home.vendor_dir().join("hello-0.1.0.wasm"), &bytes).expect("write component");
    let run = add(&home);
    assert_eq!(run.code, 8, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.vendor_mismatch"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("vendor.lock not found"),
        "stderr: {}",
        run.stderr
    );

    // ② `vendor.lock` 在，但没列 `hello@0.1.0`。
    fs::write(
        home.vendor_lock(),
        format!(
            "vendor_version: 1\npackages:\n  - name: other\n    version: 0.1.0\n    file: other-0.1.0.wasm\n    digest: {}\n",
            sha256_digest(&bytes)
        ),
    )
    .expect("write vendor.lock");
    let run = add(&home);
    assert_eq!(run.code, 8, "stderr: {}", run.stderr);
    assert!(
        run.stderr
            .contains("no `packages[]` entry for `hello@0.1.0`"),
        "stderr: {}",
        run.stderr
    );

    // ③ 列了 `hello@0.1.0`，但 `file` 不是 `--vendor` 的取件路径。
    fs::write(
        home.vendor_lock(),
        format!(
            "vendor_version: 1\npackages:\n  - name: hello\n    version: 0.1.0\n    file: ehllo-0.1.0.wasm\n    digest: {}\n",
            sha256_digest(&bytes)
        ),
    )
    .expect("write vendor.lock");
    let run = add(&home);
    assert_eq!(run.code, 8, "stderr: {}", run.stderr);
    assert!(run.stderr.contains("lists file"), "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("vendor/hello-0.1.0.wasm"),
        "stderr: {}",
        run.stderr
    );

    // ④ 列的是对的文件名，但目录里没有那个文件。
    fs::write(
        home.vendor_lock(),
        format!(
            "vendor_version: 1\npackages:\n  - name: hello\n    version: 0.1.0\n    file: hello-0.1.0.wasm\n    digest: {}\n",
            sha256_digest(&bytes)
        ),
    )
    .expect("write vendor.lock");
    fs::remove_file(home.vendor_dir().join("hello-0.1.0.wasm")).expect("remove component");
    let run = add(&home);
    assert_eq!(run.code, 8, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("is listed in vendor.lock"),
        "stderr: {}",
        run.stderr
    );

    // 四种情况都不该碰 store / 锁 / 条目。
    assert!(support::snapshot_store(&home).is_empty(), "不该写任何东西");
    assert!(!home.tmp_dir().join("add").exists(), ".tmp/add 不该残留");
}

// ---------------------------------------------------------------------------
// ④ 索引形态（`--offline` 只读 cache/indexes；registry 来源被挡且不调 wkg）
// ---------------------------------------------------------------------------

/// 验收 14 / U14 的 `--offline` 一面：`search` / `info` / 依赖索引的 `add` 只用
/// `<home>/cache/indexes/`（**一次请求都不发**）；`--offline` 下无缓存 → `plugin.index_unreachable`
/// （退出 5），同样不发请求。
#[test]
fn offline_index_forms_read_only_the_cache_and_never_fetch() {
    let server = TinyServer::start(helloworld_index());

    // 有缓存：search / info 走缓存（--json 里看得到版本），server 计数 0。
    let (temp, home) = fresh_home("offline-index-cache");
    let trace = temp.join("wkg-trace.log");
    write_index_source(&home, &server.url("/index.json"), Some(&helloworld_index()));
    let package = hello_package(&temp, "hello-package.wasm", None);
    let env = wkg_env(&support::fake_wkg("ok"), &package, &trace);

    let search = support::run_cli_env(
        &home,
        &["--offline", "--json", "plugin", "search", "helloworld"],
        &env,
    );
    assert_eq!(search.code, 0, "stderr: {}", search.stderr);
    let value = search.json();
    assert_eq!(
        value["data"]["results"][0]["versions"][0]["version"], "0.1.0",
        "离线读缓存：{}",
        search.stdout
    );
    assert_eq!(value["data"]["indexes"][0]["used_cache"], true);

    let info = support::run_cli_env(
        &home,
        &["--offline", "--json", "plugin", "info", "helloworld"],
        &env,
    );
    assert_eq!(info.code, 0, "stderr: {}", info.stderr);
    assert_eq!(
        info.json()["data"]["index_versions"]
            .as_array()
            .expect("index_versions")
            .len(),
        1
    );

    // 依赖索引的 add（命中 registry 来源）：--offline 下解析出来就挡 → source_unreachable（5）。
    let add = support::run_cli_env(
        &home,
        &["--offline", "plugin", "add", "helloworld@0.1.0", "--yes"],
        &env,
    );
    assert_eq!(add.code, 5, "stderr: {}", add.stderr);
    assert!(
        add.stderr.contains("plugin.source_unreachable"),
        "stderr: {}",
        add.stderr
    );
    assert!(
        add.stderr.contains("已开启 --offline"),
        "stderr: {}",
        add.stderr
    );

    assert_eq!(
        server.hits(),
        0,
        "--offline 下索引一律不抓（search / info / add）"
    );
    assert!(
        trace_lines(&trace).is_empty(),
        "--offline 下不该调 wkg: {:?}",
        trace_lines(&trace)
    );

    // 没有缓存：同一个源、干净 home → 三个入口都 plugin.index_unreachable（退出 5），一次请求都不发。
    let (temp2, empty_home) = fresh_home("offline-index-nocache");
    write_index_source(&empty_home, &server.url("/index.json"), None);
    let env2 = wkg_env(
        &support::fake_wkg("ok"),
        &package,
        &temp2.join("wkg-trace.log"),
    );
    for args in [
        vec!["--offline", "plugin", "search", "helloworld"],
        vec!["--offline", "plugin", "info", "helloworld"],
        vec!["--offline", "plugin", "add", "helloworld@0.1.0", "--yes"],
    ] {
        let run = support::run_cli_env(&empty_home, &args, &env2);
        assert_eq!(run.code, 5, "args {args:?} stderr: {}", run.stderr);
        assert!(
            run.stderr.contains("plugin.index_unreachable"),
            "args {args:?} stderr: {}",
            run.stderr
        );
    }
    assert_eq!(server.hits(), 0, "--offline 且无缓存也不该去抓索引");
    assert!(
        trace_lines(&temp2.join("wkg-trace.log")).is_empty(),
        "--offline 且无缓存不该调 wkg"
    );
}

/// `--offline` + registry 来源（`--registry` / OCI ref / `--source <ref>`）：`plugin.source_unreachable`
/// （退出 5）+「已开启 --offline」提示，**不调 `wkg`**（trace 为空）；同一条命令去掉 `--offline`
/// 才会调工具（对照组，证明「不调 wkg」不是别的原因挡住的）。
#[test]
fn offline_blocks_registry_sources_without_invoking_wkg() {
    let (temp, home) = fresh_home("offline-registry");
    let trace = temp.join("wkg-trace.log");
    let package = hello_package(&temp, "hello-package.wasm", None);
    let env = wkg_env(&support::fake_wkg("ok"), &package, &trace);
    let server = TinyServer::start(helloworld_index());
    write_index_source(&home, &server.url("/index.json"), None);

    for args in [
        vec![
            "--offline",
            "plugin",
            "add",
            "hello@0.1.0",
            "--registry",
            "registry.internal/team",
            "--yes",
        ],
        vec![
            "--offline",
            "plugin",
            "add",
            "ghcr.io/x/hello:0.1.0",
            "--yes",
        ],
        vec![
            "--offline",
            "plugin",
            "add",
            "hello",
            "--source",
            "ghcr.io/x/hello:0.1.0",
            "--yes",
        ],
    ] {
        let run = support::run_cli_env(&home, &args, &env);
        assert_eq!(run.code, 5, "args {args:?} stderr: {}", run.stderr);
        assert!(
            run.stderr.contains("plugin.source_unreachable"),
            "args {args:?} stderr: {}",
            run.stderr
        );
        assert!(
            run.stderr.contains("已开启 --offline"),
            "args {args:?} stderr: {}",
            run.stderr
        );
    }
    assert!(
        trace_lines(&trace).is_empty(),
        "--offline 下 registry 来源不该调 wkg: {:?}",
        trace_lines(&trace)
    );
    assert_eq!(server.hits(), 0, "--offline 下不该抓索引");
    assert!(
        support::snapshot_store(&home).is_empty(),
        "一次都不该写 store"
    );

    // 对照：去掉 --offline，同一条 --registry 安装会调 wkg（oci pull）并装成功。
    let online = support::run_cli_env(
        &home,
        &[
            "plugin",
            "add",
            "hello@0.1.0",
            "--registry",
            "registry.internal/team",
            "--yes",
        ],
        &env,
    );
    assert_eq!(online.code, 0, "stderr: {}", online.stderr);
    let trace = trace_lines(&trace);
    assert!(
        trace.iter().any(|line| line.contains("oci pull")),
        "在线时应调到 wkg: {:?}",
        trace
    );
}
