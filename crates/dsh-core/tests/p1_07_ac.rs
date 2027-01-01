//! P1-07 的 AC 契约用例（方案 v1.0 §2 的 AC 覆盖表 / §9.2 / §9.4；v1.1–v1.8 修订页）。
//!
//! | 用例 | AC | 判据 |
//! |---|---|---|
//! | [`p1_07_ac1_fs_seam_and_local`] | AC1（fs 接缝契约 read / write / edit / stat / list 与 fs-local 实现） | 经 `ctx.get(&FS)` 拿回 trait object：装 `fs-local` 后写 / 读 / 改 / stat / list 各通一次，版本令牌写后变化；守卫拒绝（`FS_NOT_OBSERVED`）与缺失读（`FS_NOT_FOUND`）可读；裸后端 `sandbox_mode()` = `None` |
//! | [`p1_07_ac2_sandbox_mode_fence`] | AC2（sandbox mode 围栏：read-only / workspace-write / danger-full-access） | read-only 拒写且读放行；workspace-write 内与外（追加根）各一条、越界被拒；danger-full-access 写穿到 workspace 外成功；无 per-call 策略时走 `sandboxPolicy.resolve()` |
//! | [`p1_07_ac3_policy_resolution`] | AC3（sandbox-policy 解析：mode / workspaceRoot / additionalWritableRoots） | 四级优先序逐级组合、目录来源端口 → 头 `cwd` → 配置 root、追加根合并去重、非法 root 给 `SANDBOX_INVALID_ROOT` |
//! | [`p1_07_ac4_boundary_denial_readable`] | AC4（越界拒绝给可读错误，不静默） | 越界写 / 改 / 删 / 补丁被拒的码 `FS_SANDBOX_DENIED` + 逐字消息（带 display 与 mode）；被拒无副作用；坏追加根 ⇒ `FS_IO_ERROR` + 坏 root 的拼写可读 |
//! | [`p1_07_ac5_backend_regression`] | AC5（平台后端逐后端回归记录：Linux bwrap / macOS Seatbelt） | Linux bwrap：argv 形状 + enforcement + 方言 + 失败规则 + `describe`；macOS Seatbelt：SBPL 文本 + argv + 方言 + 失败规则 + `describe`；Windows / 未知平台 ⇒ `SANDBOX_UNAVAILABLE`（fail-closed） |
//!
//! ## 逐后端回归记录（方案 §9.4；AC5 的载体）
//!
//! - **Linux bwrap**：① argv 形状 / ② 方言与失败规则 = 本用例断言（纯函数 + `confine`，任一平台可跑；
//!   单候选链**不探针**）。③ **真跑**（方案 §9.4 ③）：先探测（`bwrap --version`）再试探建 mount
//!   namespace，两步都过才真 spawn —— 写 workspace 内应落地、写 workspace 外（`/var/tmp`，在 ro-bind `/`
//!   下）应被拒且 stderr 含 `BWRAP_DENIAL_SIGNATURES`、宿主侧无残留。环境不满足（无 bwrap / 建不了
//!   namespace）⇒ 打印「未执行（原因）」并跳过，**不 fail**（**不伪造真跑**：skip 分支绝不打印 executed）；
//!   `DSH_AC5_REQUIRE_REAL_RUN=1` 时任何 skip 都变 panic（CI 上不许静默退化）。
//! - **macOS Seatbelt**：① profile 文本 / ② argv / ③ 方言 = 本用例断言。**真跑：未执行（无 macOS 环境）**。
//! - **Landlock / windows-acl**：不落（E5 / E6）⇒ 无链 ⇒ `confine` 报 `SANDBOX_UNAVAILABLE`（I7 兜底）。
//!
//! 判法口径（方案 §9.5）：**码稳定 + 关键片段**；§6.5 的围栏拒绝消息与 §6.6 的不可用消息是**逐字**契约，
//! 所以整句比。路径断言用 `TmpDir` / `OutsideDir` 拼，不硬写根。

mod support;

use std::fs as stdfs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use cordis_core::Context;
use dsh_core::fs::{
    FileSystem, FsEditRequest, FsErrorCode, FsFault, FsKind, FsWriteIntent, WriteOperation, FS,
};
use dsh_core::fs_local::FsLocalPlugin;
use dsh_core::fs_patch::PatchHunk;
use dsh_core::fs_sandbox::FsSandboxPlugin;
use dsh_core::sandbox::{
    bwrap_profile_args, writable_roots, ConfinedSandboxMode, SandboxBackendDescription,
    SandboxEnforcement, SandboxErrorCode, SandboxExecutionPolicy, SandboxMode, SandboxPolicy,
    SandboxProvider, SandboxRunner, SandboxUnavailableError, BWRAP_DENIAL_SIGNATURES,
    BWRAP_RUNNER_FAILURE_RULES,
};
use dsh_core::sandbox_local::{
    LocalSandboxConfig, LocalSandboxProvider, SEATBELT_RUNNER_FAILURE_RULES,
};
use dsh_core::sandbox_policy::{
    set_sandbox_mode, ExecutionModeToken, SandboxPolicyRequest, WorkspaceDirectoryPort,
    SANDBOX_WORKSPACE_ROOT,
};
use dsh_core::session::SessionId;
use serde_json::{json, Value};
use support::agent_session::{policy_harness, PolicyHarness};
use support::fs_tmp::TmpDir;
use support::runtime::block_on;

/// 服务表里拿回来的 fs 服务（`ServiceKey<Rc<dyn FileSystem>>` 的 `get` 再包一层 `Rc`）。
type FsService = Rc<Rc<dyn FileSystem>>;

/// 进程内计数器（OutsideDir 的唯一后缀：并行跑多个用例也不撞）。
static OUTSIDE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 一次失败（否则 panic）。
fn fault<T: std::fmt::Debug>(result: Result<T, FsFault>) -> FsFault {
    result.expect_err("expected a failure")
}

/// 一条编辑请求（单处替换）。
fn edit(old: &str, new: &str) -> FsEditRequest {
    FsEditRequest {
        old_string: old.to_string(),
        new_string: new.to_string(),
        replace_all: false,
    }
}

/// 版本令牌形状：`dev:ino:size:mtime_ns:ctime_ns`（五段十进制整数；手写判，不引正则）。
fn assert_version_shape(version: &str) {
    let parts: Vec<&str> = version.split(':').collect();
    assert_eq!(
        parts.len(),
        5,
        "version {version:?} must have 5 colon parts"
    );
    for part in parts {
        assert!(
            !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()),
            "version {version:?} has a non-numeric part {part:?}"
        );
    }
}

/// 一列 `String`。
fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

/// 临时根的 canonical 拼写（围栏比较的口径）。
fn canonical_str(path: &Path) -> String {
    stdfs::canonicalize(path)
        .expect("canonicalize a fixture path")
        .to_string_lossy()
        .into_owned()
}

/// 一份 per-call 策略（无会话）。
fn policy_of(
    mode: SandboxMode,
    workspace_root: &str,
    additional_writable_roots: Option<Vec<String>>,
) -> SandboxExecutionPolicy {
    SandboxExecutionPolicy {
        mode,
        workspace_root: workspace_root.to_string(),
        additional_writable_roots,
        session_id: None,
    }
}

/// 一份围栏策略（`mode` 是 2 值闭集）。
fn confined_policy(
    mode: ConfinedSandboxMode,
    workspace_root: &str,
    additional_writable_roots: Option<Vec<String>>,
) -> SandboxPolicy {
    SandboxPolicy {
        mode,
        workspace_root: workspace_root.to_string(),
        additional_writable_roots,
        session_id: None,
    }
}

/// 装一套带围栏的装配：`sandbox-policy`（配置 `policy_config`）+ `fs-sandbox`（配置 `fs_config`）。
fn fenced(policy_config: Value, fs_config: Value) -> (PolicyHarness, FsService) {
    let harness = policy_harness();
    harness
        .load_policy(policy_config)
        .expect("load sandbox-policy");
    let fiber = harness
        .root
        .plugin(FsSandboxPlugin, fs_config)
        .expect("spawn fs-sandbox");
    block_on(fiber.await_settled()).expect("fs-sandbox active");
    harness.fibers.borrow_mut().push(fiber);
    let service = harness
        .root
        .get(&FS)
        .expect("the fs service is provided by fs-sandbox");
    (harness, service)
}

/// 工作目录端口桩（D-P1-07-17）：`get` 恒回同一个目录。
struct FixedPort {
    root: Option<String>,
}

impl WorkspaceDirectoryPort for FixedPort {
    fn get(&self, _session: &SessionId) -> Option<String> {
        self.root.clone()
    }
}

/// 临时区之外的私有目录（给 workspace-write 的「越界」样本用）。
///
/// `writable_roots` 恒含 `/tmp` 与平台临时目录，所以越界目标不能放在 `std::env::temp_dir()` 里；
/// 依次试 `/var/tmp` 与 `$HOME`，选第一个不在临时区（也不在 `/tmp`）且可写的，建一个带 pid + 计数器的
/// 子目录，`Drop` 时删掉。一个都找不到就显式 panic（不静默变绿）。
struct OutsideDir {
    root: PathBuf,
}

impl OutsideDir {
    fn new(tag: &str) -> Self {
        let plain_tmp = PathBuf::from("/tmp");
        let temp = std::env::temp_dir();
        let temp_canon = stdfs::canonicalize(&temp).unwrap_or_else(|_| temp.clone());
        let plain_tmp_canon = stdfs::canonicalize(&plain_tmp).unwrap_or_else(|_| plain_tmp.clone());
        let mut candidates: Vec<PathBuf> = vec![PathBuf::from("/var/tmp")];
        if let Some(home) = std::env::var_os("HOME") {
            candidates.push(PathBuf::from(home));
        }
        for base in candidates {
            if !base.is_dir() {
                continue;
            }
            let base_canon = stdfs::canonicalize(&base).unwrap_or_else(|_| base.clone());
            let under_temp =
                base_canon.starts_with(&temp_canon) || base_canon.starts_with(&plain_tmp_canon);
            if under_temp {
                continue;
            }
            let index = OUTSIDE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = base.join(format!(
                "dsh-core-p107-ac-{tag}-{}-{index}",
                std::process::id()
            ));
            let _ = stdfs::remove_dir_all(&root);
            if stdfs::create_dir_all(&root).is_ok() {
                return OutsideDir { root };
            }
        }
        panic!("no writable directory outside the temp area is available for the out-of-bounds fixture");
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn display(&self, name: &str) -> String {
        self.path(name).to_string_lossy().into_owned()
    }

    fn write_text(&self, name: &str, text: &str) -> PathBuf {
        let path = self.path(name);
        if let Some(parent) = path.parent() {
            stdfs::create_dir_all(parent).expect("a parent directory for a fixture file");
        }
        stdfs::write(&path, text.as_bytes()).expect("write a fixture file");
        path
    }

    fn read_text(&self, name: &str) -> String {
        String::from_utf8(stdfs::read(self.path(name)).expect("read a fixture file"))
            .expect("a UTF-8 fixture file")
    }

    fn mkdir(&self, name: &str) -> PathBuf {
        let path = self.path(name);
        stdfs::create_dir_all(&path).expect("a fixture directory");
        path
    }

    fn exists(&self, name: &str) -> bool {
        stdfs::symlink_metadata(self.path(name)).is_ok()
    }
}

impl Drop for OutsideDir {
    fn drop(&mut self) {
        let _ = stdfs::remove_dir_all(&self.root);
    }
}

// ---- AC1：fs 接缝契约（read / write / edit / stat / list）与 fs-local 实现 ----

/// AC1：装 `fs-local` 后经服务键 `FS`（trait object）走通写 / 读 / 改 / stat / list；
/// 守卫与缺失路径的错误可读；裸后端的能力位 `sandbox_mode()` = `None`。
#[test]
fn p1_07_ac1_fs_seam_and_local() {
    let tmp = TmpDir::new("ac1");
    let ws_root = tmp.root().to_string_lossy().into_owned();
    let root = Context::root();
    let fiber = root
        .plugin(FsLocalPlugin, json!({ "cwd": ws_root }))
        .expect("spawn fs-local");
    block_on(fiber.await_settled()).expect("fs-local active");

    // AC1 的「契约」一半：服务键上拿到的是 trait object；裸后端没有围栏（B33 的能力位）。
    let fs = root.get(&FS).expect("the fs service is provided");
    assert!(
        fs.sandbox_mode().is_none(),
        "the bare local backend reports no sandbox mode"
    );

    // 写：新建（operation = Create、无 before、after 是 LF 归一后的内容）。
    let target = fs
        .resolve("note.txt", None, None)
        .expect("resolve note.txt");
    let created = fs
        .write_text(&target, "hello\nworld\n", None, None, None)
        .expect("create note.txt");
    assert_eq!(created.operation, WriteOperation::Create);
    assert_eq!(created.before, None);
    assert_eq!(created.after, "hello\nworld\n");
    assert_version_shape(created.version.as_str());
    assert_eq!(tmp.read_text("note.txt"), "hello\nworld\n");

    // 读：read_text 拿回同一份文本；stat 给 File + size + 同一枚版本令牌。
    assert_eq!(
        fs.read_text(&target, None).expect("read note.txt"),
        "hello\nworld\n"
    );
    let stat = fs
        .stat(&target, None)
        .expect("stat note.txt")
        .expect("note.txt is present");
    assert_eq!(stat.kind, FsKind::File);
    assert_eq!(stat.size, Some(12));
    assert_eq!(
        stat.version, created.version,
        "the write outcome carries the post-write version"
    );

    // 改：字面量替换；结果 before / after 都 LF 归一，版本令牌写后变化。
    let edited = fs
        .edit_text(&target, &edit("world", "there"), None, None, None)
        .expect("edit note.txt");
    assert_eq!(edited.before, "hello\nworld\n");
    assert_eq!(edited.after, "hello\nthere\n");
    assert_ne!(
        edited.version, created.version,
        "an edit yields a fresh version token"
    );
    assert_eq!(
        fs.read_text(&target, None).expect("read edited note.txt"),
        "hello\nthere\n"
    );

    // 列：以 workspace 根为目标，条目带名字 / 种类 / 尺寸 / 版本。
    let dir = fs
        .resolve(&ws_root, None, None)
        .expect("resolve the workspace root");
    let entries = fs.list_dir(&dir, None).expect("list the workspace root");
    assert_eq!(entries.len(), 1, "only note.txt exists yet: {entries:?}");
    assert_eq!(entries[0].name, "note.txt");
    assert_eq!(entries[0].kind, FsKind::File);
    assert_eq!(entries[0].size, Some(12));
    assert_eq!(entries[0].version, Some(edited.version.clone()));

    // 接缝的其余面：process_path = key、contains 父子为真、file_url 是 file:// 前缀。
    assert_eq!(fs.process_path(&target), target.target_key.as_str());
    assert!(
        fs.contains(&dir, &target),
        "the workspace root contains note.txt"
    );
    assert!(fs.file_url(&target).starts_with("file://"));

    // 错误路径不静默：createIfAbsent 撞已有 ⇒ FS_NOT_OBSERVED；缺失读 ⇒ FS_NOT_FOUND；空路径 ⇒ FS_NOT_FOUND。
    let err = fault(fs.write_text(
        &target,
        "x",
        Some(&FsWriteIntent::CreateIfAbsent),
        None,
        None,
    ));
    assert_eq!(err.code, FsErrorCode::FsNotObserved);
    assert!(
        err.message.contains("without reading it first"),
        "got: {}",
        err.message
    );
    let missing = fs
        .resolve("absent.txt", None, None)
        .expect("resolve absent.txt");
    let err = fault(fs.read_text(&missing, None));
    assert_eq!(err.code, FsErrorCode::FsNotFound);
    assert!(err.message.contains("cannot read"), "got: {}", err.message);
    let err = fault(fs.resolve("   ", None, None));
    assert_eq!(err.code, FsErrorCode::FsNotFound);
    assert!(
        err.message.contains("file_path must be a non-empty string"),
        "got: {}",
        err.message
    );
}

// ---- AC2：sandbox mode 围栏（read-only / workspace-write / danger-full-access） ----

/// AC2：三种 mode 的围栏各一条（read-only 拒一切变更且读放行；workspace-write 内 / 追加根通过、
/// 越界被拒；danger-full-access 写穿到 workspace 外）；无 per-call 策略时走 `sandboxPolicy.resolve()`。
#[test]
fn p1_07_ac2_sandbox_mode_fence() {
    let ws = TmpDir::new("ac2");
    ws.write_text("note.txt", "original");
    let ws_root = canonical_str(ws.root());
    let outside = OutsideDir::new("ac2");
    outside.write_text("far.txt", "far-original");
    let extra = outside.mkdir("extra");
    let extra_display = extra.to_string_lossy().into_owned();

    // 装配的部署默认是 read-only。
    let (_harness, fs) = fenced(
        json!({ "mode": "read-only", "workspaceRoot": ws_root }),
        json!({ "cwd": ws_root }),
    );
    assert_eq!(
        fs.sandbox_mode(),
        Some(SandboxMode::ReadOnly),
        "the fenced backend reports the deploy default"
    );
    let note = fs
        .resolve("note.txt", None, None)
        .expect("resolve note.txt");

    // ① read-only：写被拒（码 + 逐字消息）、读放行（I5）、文件未变。
    let read_only = policy_of(SandboxMode::ReadOnly, &ws_root, None);
    let err = fault(fs.write_text(&note, "changed", None, None, Some(&read_only)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        format!(
            "cannot write \"{}\": file access denied under read-only mode",
            note.display_path
        )
    );
    assert_eq!(ws.read_text("note.txt"), "original");
    assert_eq!(
        fs.read_text(&note, None).expect("reads pass in read-only"),
        "original"
    );

    // ② workspace-write：workspace 内通过、追加根内通过、越界被拒且不产生副作用。
    let write_policy = policy_of(
        SandboxMode::WorkspaceWrite,
        &ws_root,
        Some(vec![extra_display.clone()]),
    );
    fs.write_text(&note, "updated", None, None, Some(&write_policy))
        .expect("workspace-write writes inside the workspace");
    assert_eq!(ws.read_text("note.txt"), "updated");
    let granted = fs
        .resolve(&format!("{extra_display}/allow.txt"), None, None)
        .expect("resolve inside the additional root");
    fs.write_text(&granted, "allowed", None, None, Some(&write_policy))
        .expect("workspace-write writes inside an additional root");
    assert_eq!(outside.read_text("extra/allow.txt"), "allowed");
    let far = fs
        .resolve(&outside.display("far.txt"), None, None)
        .expect("resolve outside");
    let err = fault(fs.write_text(&far, "nope", None, None, Some(&write_policy)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        format!(
            "cannot write \"{}\": file access denied under workspace-write mode",
            far.display_path
        )
    );
    assert_eq!(
        outside.read_text("far.txt"),
        "far-original",
        "the denied write leaves the target unchanged"
    );

    // ③ danger-full-access：直通（不重解析、不判包含）—— 写穿到 workspace 外成功。
    let full = policy_of(SandboxMode::DangerFullAccess, &ws_root, None);
    fs.write_text(&far, "far-updated", None, None, Some(&full))
        .expect("danger-full-access writes outside the workspace");
    assert_eq!(outside.read_text("far.txt"), "far-updated");

    // ④ 无 per-call 策略 ⇒ sandboxPolicy.resolve()（无会话：部署默认 read-only + 配置 root）。
    let err = fault(fs.write_text(&note, "again", None, None, None));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        format!(
            "cannot write \"{}\": file access denied under read-only mode",
            note.display_path
        )
    );
    assert_eq!(ws.read_text("note.txt"), "updated");

    // ⑤ 部署默认是 workspace-write + 配置 root 时：不传 per-call 策略也能写（root 内）/ root 外仍拒。
    let harness = policy_harness();
    harness
        .load_policy(json!({ "mode": "workspace-write", "workspaceRoot": ws_root }))
        .expect("load sandbox-policy");
    let fiber = harness
        .root
        .plugin(FsSandboxPlugin, json!({ "cwd": ws_root }))
        .expect("spawn fs-sandbox");
    block_on(fiber.await_settled()).expect("fs-sandbox active");
    harness.fibers.borrow_mut().push(fiber);
    let fs2 = harness.root.get(&FS).expect("the fs service");
    assert_eq!(
        fs2.sandbox_mode(),
        Some(SandboxMode::WorkspaceWrite),
        "the capability bit follows the deploy default"
    );
    let note2 = fs2
        .resolve("note.txt", None, None)
        .expect("resolve note.txt");
    fs2.write_text(&note2, "via-default", None, None, None)
        .expect("the deploy default workspace-write allows the workspace root");
    assert_eq!(ws.read_text("note.txt"), "via-default");
    let far2 = fs2
        .resolve(&outside.display("far.txt"), None, None)
        .expect("resolve outside");
    let err = fault(fs2.write_text(&far2, "nope", None, None, None));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        format!(
            "cannot write \"{}\": file access denied under workspace-write mode",
            far2.display_path
        )
    );
    assert_eq!(outside.read_text("far.txt"), "far-updated");
}

// ---- AC3：sandbox-policy 解析（mode / workspaceRoot / additionalWritableRoots） ----

/// AC3：四级优先序（显式 mode > parent 执行令牌 > 会话最后一条 `sandbox/mode` > 部署默认）、
/// 会话目录来源（端口 > 头 `cwd` > 配置 root）、追加根合并去重与非法 root 的拒绝码。
#[test]
fn p1_07_ac3_policy_resolution() {
    let harness = policy_harness();
    let service = harness
        .load_policy(json!({
            "mode": "read-only",
            "workspaceRoot": "/config-root",
            "additionalWritableRoots": ["/config-extra"]
        }))
        .expect("load sandbox-policy");
    let session = harness.session("ac3-session", Some("/session-root"));

    // ① 会话目录来源的后两级 + 结果形状：头 cwd 赢过配置 root；无 cwd ⇒ 配置 root；无会话 ⇒ 配置 root。
    let policy = service
        .resolve(&SandboxPolicyRequest {
            session: Some(&session),
            mode: None,
            parent: None,
        })
        .expect("resolve");
    assert_eq!(
        policy.mode,
        SandboxMode::ReadOnly,
        "no override ⇒ the deploy default"
    );
    assert_eq!(
        policy.workspace_root, "/session-root",
        "the session header cwd wins over the config root"
    );
    assert_eq!(
        policy.additional_writable_roots,
        Some(vec!["/config-extra".to_string()]),
        "the configured additional roots ride along"
    );
    assert_eq!(
        policy.session_id,
        Some(SessionId::new("ac3-session").expect("session id")),
        "a session call carries its session id"
    );
    let bare = harness.session("ac3-bare", None);
    let policy = service
        .resolve(&SandboxPolicyRequest {
            session: Some(&bare),
            mode: None,
            parent: None,
        })
        .expect("resolve");
    assert_eq!(
        policy.workspace_root, "/config-root",
        "no header cwd ⇒ the config root"
    );
    let policy = service
        .resolve(&SandboxPolicyRequest::default())
        .expect("resolve without a session");
    assert_eq!(policy.workspace_root, "/config-root");
    assert_eq!(policy.session_id, None, "no session ⇒ no session id");

    // 端口优先（独立装配：端口盖过会话头 cwd 与配置 root）。
    let with_port = policy_harness();
    let service_port = with_port
        .load_policy(json!({ "workspaceRoot": "/config-root" }))
        .expect("load");
    let port_session = with_port.session("ac3-port", Some("/session-root"));
    let port: Rc<dyn WorkspaceDirectoryPort> = Rc::new(FixedPort {
        root: Some("/port-root".to_string()),
    });
    let _port_guard = with_port
        .root
        .provide(SANDBOX_WORKSPACE_ROOT, Rc::new(port))
        .expect("provide the workspace directory port");
    let policy = service_port
        .resolve(&SandboxPolicyRequest {
            session: Some(&port_session),
            mode: None,
            parent: None,
        })
        .expect("resolve");
    assert_eq!(
        policy.workspace_root, "/port-root",
        "the workspace directory port wins over the session header"
    );

    // ② 四级优先序：会话 override 与父令牌同时在场时高者赢，逐级退下来。
    set_sandbox_mode(&session, SandboxMode::WorkspaceWrite).expect("write the session mode");
    let parent = ExecutionModeToken::next();
    let token =
        service.register_execution_mode(&harness.root, parent, SandboxMode::DangerFullAccess);
    let policy = service
        .resolve(&SandboxPolicyRequest {
            session: Some(&session),
            mode: Some(SandboxMode::ReadOnly),
            parent: Some(parent),
        })
        .expect("resolve");
    assert_eq!(
        policy.mode,
        SandboxMode::ReadOnly,
        "the explicit mode wins over the token and the session override"
    );
    let policy = service
        .resolve(&SandboxPolicyRequest {
            session: Some(&session),
            mode: None,
            parent: Some(parent),
        })
        .expect("resolve");
    assert_eq!(
        policy.mode,
        SandboxMode::DangerFullAccess,
        "the execution token wins over the session override"
    );
    let policy = service
        .resolve(&SandboxPolicyRequest {
            session: Some(&session),
            mode: None,
            parent: None,
        })
        .expect("resolve");
    assert_eq!(
        policy.mode,
        SandboxMode::WorkspaceWrite,
        "the last sandbox/mode event wins over the deploy default"
    );
    block_on(token.dispose());
    let policy = service
        .resolve(&SandboxPolicyRequest {
            session: Some(&session),
            mode: None,
            parent: Some(parent),
        })
        .expect("resolve");
    assert_eq!(
        policy.mode,
        SandboxMode::WorkspaceWrite,
        "a disposed token override falls back to the session override"
    );

    // ③ additionalWritableRoots：配置 + 该会话的 grant 合并去重；disposer 只删自己那条；空 ⇒ 不带字段。
    let grant = service
        .register_writable_root(&harness.root, &session, "/grant-root")
        .expect("register the grant");
    let policy = service
        .resolve(&SandboxPolicyRequest {
            session: Some(&session),
            mode: None,
            parent: None,
        })
        .expect("resolve");
    assert_eq!(
        policy.additional_writable_roots,
        Some(vec!["/config-extra".to_string(), "/grant-root".to_string()])
    );
    block_on(grant.dispose());
    let policy = service
        .resolve(&SandboxPolicyRequest {
            session: Some(&session),
            mode: None,
            parent: None,
        })
        .expect("resolve");
    assert_eq!(
        policy.additional_writable_roots,
        Some(vec!["/config-extra".to_string()]),
        "the disposer removes only its own grant"
    );
    let no_extra = policy_harness();
    let service_none = no_extra
        .load_policy(json!({ "workspaceRoot": "/repo" }))
        .expect("load");
    let bare2 = no_extra.session("ac3-none", Some("/repo"));
    let policy = service_none
        .resolve(&SandboxPolicyRequest {
            session: Some(&bare2),
            mode: None,
            parent: None,
        })
        .expect("resolve");
    assert_eq!(
        policy.additional_writable_roots, None,
        "no additional roots ⇒ the field is absent"
    );

    // ④ 非法 root（会话头 cwd 含 NUL）⇒ SANDBOX_INVALID_ROOT + 可读消息。
    let bad = harness.session("ac3-bad", Some("/repo/\u{0}bad"));
    let err = service
        .resolve(&SandboxPolicyRequest {
            session: Some(&bad),
            mode: None,
            parent: None,
        })
        .expect_err("a NUL root is refused");
    assert_eq!(err.code(), SandboxErrorCode::SandboxInvalidRoot);
    assert!(
        err.message().contains("Invalid sandbox workspace root"),
        "got: {}",
        err.message()
    );
    assert!(
        err.message()
            .contains("must be an absolute execution-world path without NUL bytes"),
        "got: {}",
        err.message()
    );
}

// ---- AC4：越界拒绝给可读错误，不静默 ----

/// AC4：越界写 / 改 / 删 / 补丁一律 `Err(FS_SANDBOX_DENIED)`，消息带 display 与 mode（逐字）、
/// 被拒无副作用；read-only 不分边界一律拒；坏追加根 ⇒ `FS_IO_ERROR` 且坏 root 的拼写可读。
#[test]
fn p1_07_ac4_boundary_denial_readable() {
    let ws = TmpDir::new("ac4");
    ws.write_text("note.txt", "original");
    let ws_root = canonical_str(ws.root());
    let outside = OutsideDir::new("ac4");
    outside.write_text("far.txt", "far-original");
    let (_harness, fs) = fenced(
        json!({ "mode": "read-only", "workspaceRoot": ws_root }),
        json!({ "cwd": ws_root }),
    );
    let write_policy = policy_of(SandboxMode::WorkspaceWrite, &ws_root, None);
    let far = fs
        .resolve(&outside.display("far.txt"), None, None)
        .expect("resolve outside");
    let note = fs
        .resolve("note.txt", None, None)
        .expect("resolve note.txt");
    let denied = format!(
        "cannot write \"{}\": file access denied under workspace-write mode",
        far.display_path
    );

    // ① 越界写被拒：Err（不静默、不返回 Ok）+ 码 + 逐字消息（带 display 与 mode），目标未变。
    let err = fault(fs.write_text(&far, "nope", None, None, Some(&write_policy)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(err.message, denied);
    assert_eq!(outside.read_text("far.txt"), "far-original");

    // ② 越界改 / 删 / 补丁：同码同形状，目标未被替换 / 未被删。
    let err = fault(fs.edit_text(
        &far,
        &edit("far-original", "nope"),
        None,
        None,
        Some(&write_policy),
    ));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(err.message, denied);
    assert_eq!(outside.read_text("far.txt"), "far-original");
    let err = fault(fs.delete_file(&far, None, None, Some(&write_policy)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(err.message, denied);
    assert!(
        outside.exists("far.txt"),
        "the denied delete leaves the target in place"
    );
    let hunk = PatchHunk {
        line_number: 2,
        context: None,
        old_lines: vec!["far-original".to_string()],
        new_lines: vec!["nope".to_string()],
        is_end_of_file: false,
    };
    let err = fault(fs.patch_text(&far, &[hunk], None, None, Some(&write_policy)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(err.message, denied);
    assert_eq!(outside.read_text("far.txt"), "far-original");

    // ③ read-only：越界与否一律拒，消息读得出是哪个 mode（`under read-only mode`）。
    let read_only = policy_of(SandboxMode::ReadOnly, &ws_root, None);
    let err = fault(fs.write_text(&note, "nope", None, None, Some(&read_only)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        format!(
            "cannot write \"{}\": file access denied under read-only mode",
            note.display_path
        )
    );
    assert_eq!(ws.read_text("note.txt"), "original");

    // ④ 坏追加根：一次调用失败（不静默）—— 码 FS_IO_ERROR、消息前缀带 display、坏 root 的拼写可读。
    let missing = outside.display("not-there");
    let bad_policy = policy_of(
        SandboxMode::WorkspaceWrite,
        &ws_root,
        Some(vec![missing.clone()]),
    );
    let err = fault(fs.write_text(&note, "nope", None, None, Some(&bad_policy)));
    assert_eq!(err.code, FsErrorCode::FsIoError);
    assert!(
        err.message.starts_with(&format!(
            "cannot write \"{}\": Invalid additional writable directory",
            note.display_path
        )),
        "got: {}",
        err.message
    );
    assert!(
        err.message.contains(&missing),
        "the bad root spelling is readable: {}",
        err.message
    );
    assert_eq!(
        ws.read_text("note.txt"),
        "original",
        "the failed fence writes nothing"
    );
}

// ---- AC5：平台后端逐后端回归（Linux bwrap / macOS Seatbelt） ----

/// 文本的第一行（去行尾空白；没有行就是空串）。
fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

/// 宿主侧 outside 路径的清理 guard：任何 panic（含 `output.status` 断言）展开时也把残留删掉，不留垃圾。
/// 「外写竟然成功」正是最可能走 panic 的回归现场，清理不能排在断言之后。
struct OutsideCleanup {
    path: String,
}

impl Drop for OutsideCleanup {
    fn drop(&mut self) {
        let _ = stdfs::remove_file(&self.path);
    }
}

/// AC5 ③ 的 Linux bwrap 真跑（方案 §9.4 ③）：探测 → 试探 → 真跑 → 断言。
///
/// `Ok(summary)` = 真跑过并全部断言通过；`Err(reason)` = **环境不满足**（无 bwrap / 建不了 mount
/// namespace），不 fail，由调用方打印「未执行（reason）」并决定是否按 `DSH_AC5_REQUIRE_REAL_RUN` 升级。
/// 被测函数 `bwrap_profile_args` 自己失败（`SandboxInvalidRootError`）不算环境问题 —— 直接 panic。
fn ac5_real_run_bwrap(policy: &SandboxPolicy, workspace: &str) -> Result<String, String> {
    // ① 探测：bwrap 在不在（spawn 失败 ⇒ 无 bwrap）。
    let version = match Command::new("bwrap").arg("--version").output() {
        Ok(out) if out.status.success() => first_line(&String::from_utf8_lossy(&out.stdout)),
        Ok(out) => {
            return Err(format!(
                "bwrap --version 退出码 {:?}: {}",
                out.status.code(),
                first_line(&String::from_utf8_lossy(&out.stderr))
            ))
        }
        Err(err) => {
            println!("（bwrap --version spawn 失败：{err}）");
            return Err("无 bwrap".to_string());
        }
    };
    // ② 试探：能不能建 mount namespace（无 CAP_SYS_ADMIN / 禁用 unprivileged userns 的容器会失败）。
    let probe = Command::new("bwrap")
        .args([
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--unshare-pid",
            "--proc",
            "/proc",
            "--die-with-parent",
            "--",
            "true",
        ])
        .output()
        .map_err(|err| {
            println!("（bwrap 试探 spawn 失败：{err}）");
            "无 bwrap".to_string()
        })?;
    if !probe.status.success() {
        return Err(format!(
            "bwrap 无法创建 mount namespace: {}",
            first_line(&String::from_utf8_lossy(&probe.stderr))
        ));
    }

    // ③ 真跑：被测的 `bwrap_profile_args` 生 argv，末尾 `--` 后包一层 `/bin/bash -c`。
    // 这里是**被测函数自己**的失败（不是环境不满足）：默认（无 env）跑法也必须红，不能混进 skip 分支。
    let profile = match bwrap_profile_args(policy) {
        Ok(profile) => profile,
        Err(err) => panic!(
            "workspace-write 的 bwrap_profile_args 应成功（被测函数的真实失败，不是环境不满足）：{err:?}"
        ),
    };
    let nonce = format!(
        "{}-{}",
        std::process::id(),
        OUTSIDE_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let inside = Path::new(workspace).join(format!("ac5-inside-{nonce}.txt"));
    let outside = format!("/var/tmp/dsh-p1-07-ac5-outside-{nonce}");
    // 宿主侧 outside 路径的清理 guard：建在 spawn 之前，任何 panic 展开都会删掉残留。
    let _outside_cleanup = OutsideCleanup {
        path: outside.clone(),
    };
    // 先显式清一次同名残渣（`/var/tmp` 跨重启保留；同 pid 进程上次被 SIGKILL 会留下同名文件）：
    // 不清的话下面的「宿主侧无残留」断言会把环境残渣误报成「workspace 外写落到宿主了」的沙箱回归。
    let _ = stdfs::remove_file(&outside);
    // workspace 内写应成功；workspace 外写应失败（bash 把 redirection 的 EROFS 写去 stderr，不重定向掉）。
    // 路径走环境变量传进脚本（不拼进单引号串）：`TMPDIR` 带 `'` 也不会撇断引号。
    let script = "printf 'ac5-inside-ok' > \"$AC5_INSIDE\" || exit 11; \
         if printf 'ac5-outside-ok' > \"$AC5_OUTSIDE\"; then exit 12; fi; \
         exit 0";
    let mut command = Command::new("bwrap");
    command.args(&profile);
    command.arg("--");
    command.arg("/bin/bash");
    command.arg("-c");
    command.arg(script);
    command.env("AC5_INSIDE", &inside);
    command.env("AC5_OUTSIDE", &outside);
    let output = command.output().map_err(|err| {
        println!("（bwrap 真跑 spawn 失败：{err}）");
        "无 bwrap".to_string()
    })?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    // 先核「宿主侧无残留」（在 ro-bind / 下写不到宿主的 /var/tmp）：外写真的成功时最先在这里红；
    // 残留由上面的 Drop guard 清掉（panic 展开也会跑），不清在断言之后。
    assert!(
        !Path::new(&outside).exists(),
        "workspace 外的写落到宿主了：{outside} 应被 read-only bind 拒掉（残留由 OutsideCleanup 清理）"
    );
    assert!(
        output.status.success(),
        "bwrap 真跑应 exit 0（11 = workspace 内写失败，12 = workspace 外写竟然成功）：code={:?}，stderr={stderr}",
        output.status.code()
    );
    assert_eq!(
        stdfs::read_to_string(&inside).unwrap_or_default(),
        "ac5-inside-ok",
        "workspace 内的写应真落地且内容对（{}）",
        inside.display()
    );
    // 方言判法按 `BWRAP_DENIAL_SIGNATURES` 的口径：大小写不敏感的 stderr 子串。
    let lowered = stderr.to_lowercase();
    assert!(
        BWRAP_DENIAL_SIGNATURES
            .iter()
            .any(|signature| lowered.contains(&signature.to_lowercase())),
        "workspace 外的写应被 ro-bind / 拒掉且 stderr 含 {BWRAP_DENIAL_SIGNATURES:?}：stderr={stderr}"
    );
    Ok(format!(
        "{version}；workspace 内写落地且内容对、workspace 外写被拒（stderr 含拒绝方言）、宿主侧无残留"
    ))
}

/// AC5：逐后端断言 argv / profile / 方言 / 失败规则 / `describe`；无可用后端（windows / 未知平台）
/// 一律 `SANDBOX_UNAVAILABLE`（fail-closed，I7）。Linux ③ 真跑见模块文档（探测 → 真跑 → 断言；环境
/// 不满足打印「未执行（原因）」；`DSH_AC5_REQUIRE_REAL_RUN=1` 时不许 skip）。macOS 真跑未执行
/// （无 macOS 环境）—— 不伪造真跑。
#[test]
fn p1_07_ac5_backend_regression() {
    let tmp = TmpDir::new("ac5");
    let workspace = tmp.root().to_string_lossy().into_owned();
    let canonical_workspace = canonical_str(tmp.root());
    let caller = strings(&["bash", "-c", "echo hi"]);
    const BWRAP_BASE: [&str; 9] = [
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--unshare-pid",
        "--proc",
        "/proc",
        "--die-with-parent",
    ];
    const SEATBELT_BASE_SBPL: &str =
        "(version 1) (allow default) (deny file-write*) (allow file-write* (literal \"/dev/null\"))";

    // ---- Linux bwrap：① argv 形状 ② 方言 / 失败规则 ③ 真跑（探测后真跑；环境不满足打印「未执行（原因）」） ----
    let linux = LocalSandboxProvider::new_with_platform(LocalSandboxConfig::default(), "linux")
        .expect("a linux provider");
    let write_policy = confined_policy(ConfinedSandboxMode::WorkspaceWrite, &workspace, None);
    let confined = linux
        .confine(&caller, &write_policy, None)
        .expect("bwrap argv for workspace-write");
    let mut expected = vec!["bwrap".to_string()];
    expected.extend(strings(&BWRAP_BASE));
    expected.extend(strings(&[
        "--tmpfs",
        "/tmp",
        "--bind",
        canonical_workspace.as_str(),
        canonical_workspace.as_str(),
        "--",
        "bash",
        "-c",
        "echo hi",
    ]));
    assert_eq!(
        confined.argv, expected,
        "the bwrap argv shape is literal (base + --tmpfs /tmp + --bind + -- + caller argv)"
    );
    assert_eq!(
        confined.enforcement,
        SandboxEnforcement::Full,
        "bwrap claims full enforcement"
    );
    assert_eq!(
        confined.denial_signatures,
        strings(&["read-only file system"]),
        "the bwrap denial dialect"
    );
    assert_eq!(
        confined.runner_failure_rules,
        BWRAP_RUNNER_FAILURE_RULES.clone(),
        "the bwrap failure rule table"
    );
    assert_eq!(
        linux.describe(None).expect("describe"),
        Some(SandboxBackendDescription {
            runner: SandboxRunner::Bwrap,
            enforcement: SandboxEnforcement::Full,
        }),
        "a single-candidate chain describes bwrap / Full without probing"
    );
    // read-only 的 argv 没有 --tmpfs / --bind，仍带基础段与 -- 分隔符。
    let read_only = confined_policy(ConfinedSandboxMode::ReadOnly, &workspace, None);
    let confined_ro = linux
        .confine(&caller, &read_only, None)
        .expect("bwrap argv for read-only");
    let mut expected_ro = vec!["bwrap".to_string()];
    expected_ro.extend(strings(&BWRAP_BASE));
    expected_ro.extend(strings(&["--", "bash", "-c", "echo hi"]));
    assert_eq!(
        confined_ro.argv, expected_ro,
        "read-only bwrap profile stays at the base forms"
    );

    // ---- Linux bwrap ③ 真跑（方案 §9.4）：探测 → 试探 → 真跑 → 断言；环境不满足打印「未执行（原因）」 ----
    // `DSH_AC5_REQUIRE_REAL_RUN=1`（CI 上设）时任何 skip 都变 panic —— 不许静默退化；默认不设，本地低权环境跳过。
    // 注意：下面两个 `println!` 标记被 libtest 捕获 —— 本地要看 `P1_07_AC5_REAL_RUN=executed` 标记要加
    // `-- --nocapture`；CI 上不加（矩阵 cmd 由守卫锁死），真跑靠 `DSH_AC5_REQUIRE_REAL_RUN=1` 的
    // fail-closed 保证（skip 即 panic，测试绿 == 真跑过）。
    let require_real_run = std::env::var("DSH_AC5_REQUIRE_REAL_RUN").as_deref() == Ok("1");
    match ac5_real_run_bwrap(&write_policy, &canonical_workspace) {
        Ok(summary) => println!("P1_07_AC5_REAL_RUN=executed {summary}"),
        Err(reason) => {
            println!("P1_07_AC5_REAL_RUN=skipped 真跑：未执行（{reason}）");
            assert!(
                !require_real_run,
                "DSH_AC5_REQUIRE_REAL_RUN=1 但 bwrap 真跑未执行（{reason}）——CI 上不许静默退化"
            );
        }
    }

    // ---- macOS Seatbelt：① profile 文本 ② argv ③ 方言；真跑 = 未执行（无 macOS 环境） ----
    let macos = LocalSandboxProvider::new_with_platform(LocalSandboxConfig::default(), "macos")
        .expect("a macos provider");
    let confined_mac_ro = macos
        .confine(&caller, &read_only, None)
        .expect("seatbelt argv for read-only");
    assert_eq!(
        confined_mac_ro.argv,
        strings(&[
            "sandbox-exec",
            "-p",
            SEATBELT_BASE_SBPL,
            "--",
            "bash",
            "-c",
            "echo hi"
        ]),
        "seatbelt argv = sandbox-exec -p <profile> -- <argv>"
    );
    let confined_mac_ww = macos
        .confine(&caller, &write_policy, None)
        .expect("seatbelt argv for workspace-write");
    let roots =
        writable_roots(&write_policy.execution_policy()).expect("the writable roots for seatbelt");
    let grants: Vec<String> = roots
        .iter()
        .map(|root| format!("(subpath \"{root}\")"))
        .collect();
    let expected_sbpl = format!(
        "{SEATBELT_BASE_SBPL} (allow file-write* {})",
        grants.join(" ")
    );
    assert_eq!(
        confined_mac_ww.argv,
        strings(&[
            "sandbox-exec",
            "-p",
            expected_sbpl.as_str(),
            "--",
            "bash",
            "-c",
            "echo hi"
        ]),
        "workspace-write SBPL appends one subpath grant per writable root"
    );
    assert!(
        roots.contains(&canonical_workspace),
        "the workspace root is one of the Seatbelt grants: {roots:?}"
    );
    assert_eq!(
        confined_mac_ww.denial_signatures,
        strings(&["operation not permitted"]),
        "the seatbelt denial dialect"
    );
    assert_eq!(
        confined_mac_ww.runner_failure_rules,
        SEATBELT_RUNNER_FAILURE_RULES.clone(),
        "the seatbelt failure rule table"
    );
    assert_eq!(
        macos.describe(None).expect("describe"),
        Some(SandboxBackendDescription {
            runner: SandboxRunner::Seatbelt,
            enforcement: SandboxEnforcement::Full,
        }),
        "a single-candidate chain describes seatbelt / Full without probing"
    );

    // ---- Landlock / windows-acl 不落（E5 / E6）：无链 ⇒ fail-closed（I7），绝不返回未约束 argv ----
    for platform in ["windows", "freebsd"] {
        let provider =
            LocalSandboxProvider::new_with_platform(LocalSandboxConfig::default(), platform)
                .expect("a provider for an unsupported platform");
        assert_eq!(
            provider.describe(None).expect("describe"),
            None,
            "{platform}: no usable backend ⇒ describe None"
        );
        for mode in ConfinedSandboxMode::ALL {
            let policy = confined_policy(mode, &workspace, None);
            let err = provider
                .confine(&caller, &policy, None)
                .expect_err("no backend must fail closed, never return an unconfined argv");
            assert_eq!(
                err.code,
                SandboxErrorCode::SandboxUnavailable,
                "{platform} / {mode}: the code is SANDBOX_UNAVAILABLE"
            );
            assert_eq!(
                err.message,
                SandboxUnavailableError::new(mode).message(),
                "{platform} / {mode}: the message is the verbatim unavailable text"
            );
            assert!(
                err.message
                    .contains("refusing to run the command unconfined"),
                "the message says the command will not run unconfined: {}",
                err.message
            );
        }
    }
}
