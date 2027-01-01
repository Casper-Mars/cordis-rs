//! P1-07 / T5 的 7 条具名用例（方案 v1.0 §9.1 / 附录 A 的 **P107-B28…B33**（6 条）+ v1.1 §7 的
//! **P107-B72**；用例名逐字 = 账本的用例列，T7 登记账本时按名比对；证据形态 L2）。
//!
//! | 用例 | 账本行 | 判据 |
//! |---|---|---|
//! | [`p107_b28_read_only_fence`] | P107-B28 | read-only 拒一切变更：码 `FS_SANDBOX_DENIED` + 消息逐字；写 / 改 / 写字节各一条被拒、目标未变；读照放行（I5） |
//! | [`p107_b29_full_access_passthrough`] | P107-B29 | danger-full-access 直通：写穿到 workspace 外成功（不重解析、不判包含）；读照放行 |
//! | [`p107_b30_workspace_write_fence`] | P107-B30 | workspace 内通过、追加根内通过、workspace 外被拒（消息逐字、文件不变）；fresh 重解析两条（用 fresh 委托 / 换链后越界被拒）；读照放行 |
//! | [`p107_b31_containment_identity`] | P107-B31 | 父子 / 兄弟 / 自身 / 符号链别名（身份回溯）/ 根缺失五条 + stat 失败按 errno 归类 |
//! | [`p107_b32_default_policy_fence`] | P107-B32 | 无 per-call policy 时走 `sandboxPolicy.resolve()`：默认 read-only 拒、默认 workspace-write + 配置 root 通过（root 外仍拒） |
//! | [`p107_b33_fence_capability`] | P107-B33 | 裸后端能力位 `None`、沙箱后端 = 部署默认模式；沙箱后端配置面 = fs-local 两字段；I2 / I4 / I8 源码断言 |
//! | [`p107_b72_fence_delete_move_patch`] | P107-B72 | delete / patch / move 源 / move 目标各一条被拒 + 无副作用（I18）；workspace 内三个入口正对照 |
//!
//! 判法口径（方案 §9.5）：码 + 关键片段；**§6.5 的拒绝消息逐字**（`cannot write "<display>": file access
//! denied under <mode> mode`）—— 它是模型可见的契约。路径断言用 `TmpDir` / `OutsideDir` 拼。
//!
//! `OutsideDir` 是这份用例私有的夹具：workspace-write 的 `writable_roots` 恒含 `/tmp` 与平台临时目录，
//! 所以「越界」样本必须落在临时区之外（`/var/tmp` 或 `$HOME` 下的私有目录；跑完删掉）。

mod support;

use std::fs as stdfs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use cordis_core::{Context, ErrorCode as KernelErrorCode, Plugin};
use dsh_core::fs::{
    FileSystem, FsEditRequest, FsErrorCode, FsFault, MoveOptions, WriteOperation, FS,
};
use dsh_core::fs_local::{
    FsLocalPlugin, LocalFileSystemConfig, PLUGIN_NAME as FS_LOCAL_PLUGIN_NAME,
};
use dsh_core::fs_patch::PatchHunk;
use dsh_core::fs_sandbox::{is_path_under, FsSandboxPlugin, SandboxedFileSystem, PLUGIN_NAME};
use dsh_core::sandbox::{SandboxExecutionPolicy, SandboxMode};
use serde_json::{json, Value};
use support::agent_session::{policy_harness, PolicyHarness};
use support::fs_tmp::TmpDir;
use support::runtime::block_on;

/// 服务表里拿回来的 fs 服务（`ServiceKey<Rc<dyn FileSystem>>` 的 `get` 再包一层 `Rc`）。
type FsService = Rc<Rc<dyn FileSystem>>;

/// 进程内计数器（OutsideDir 的唯一后缀：并行跑多个用例也不撞）。
static OUTSIDE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// `fs-local` 的 `diffBasisMaxBytes` 越界消息（§5.3 逐字；本用例里写死字面量，不从模块常量取）。
const ERR_DIFF_BASIS_MAX_BYTES: &str =
    "fs-local: diffBasisMaxBytes must be a positive safe integer no greater than 1073741824";

/// 临时根 / 目录的绝对拼写（canonical：符号链祖先解开后的那个路径，与围栏比较的口径一致）。
fn canonical_str(path: &Path) -> String {
    stdfs::canonicalize(path)
        .expect("canonicalize a fixture path")
        .to_string_lossy()
        .into_owned()
}

/// 一份 per-call 策略（无会话）。
fn make_policy(
    mode: SandboxMode,
    workspace_root: &str,
    additional: Option<Vec<String>>,
) -> SandboxExecutionPolicy {
    SandboxExecutionPolicy {
        mode,
        workspace_root: workspace_root.to_string(),
        additional_writable_roots: additional,
        session_id: None,
    }
}

/// 装一套带围栏的装配：`sandbox-policy`（配置 `policy_config`）+ `fs-sandbox`（配置 `fs_config`）。
///
/// 返回装配句柄（保活 fiber）与 `fs` 服务。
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

/// 一次失败（否则 panic）。
fn fault<T: std::fmt::Debug>(result: Result<T, FsFault>) -> FsFault {
    result.expect_err("expected a failure")
}

/// 一条编辑请求。
fn edit(old: &str, new: &str) -> FsEditRequest {
    FsEditRequest {
        old_string: old.to_string(),
        new_string: new.to_string(),
        replace_all: false,
    }
}

/// 一条补丁块（1-based 行号写 2；锚 / 旧行 / 新行由调用方给）。
fn hunk(context: Option<&str>, old_lines: &[&str], new_lines: &[&str]) -> PatchHunk {
    PatchHunk {
        line_number: 2,
        context: context.map(str::to_string),
        old_lines: old_lines.iter().map(|line| line.to_string()).collect(),
        new_lines: new_lines.iter().map(|line| line.to_string()).collect(),
        is_end_of_file: false,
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
        let temp_canon = stdfs::canonicalize(&temp).unwrap_or(temp.clone());
        let plain_tmp_canon = stdfs::canonicalize(&plain_tmp).unwrap_or(plain_tmp.clone());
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
                "dsh-core-p107-sb-{tag}-{}-{index}",
                std::process::id()
            ));
            let _ = stdfs::remove_dir_all(&root);
            if stdfs::create_dir_all(&root).is_ok() {
                return OutsideDir { root };
            }
        }
        panic!("no writable directory outside the temp area is available for the out-of-bounds fixture");
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn display(&self, name: &str) -> String {
        self.path(name).to_string_lossy().into_owned()
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path(name);
        if let Some(parent) = path.parent() {
            stdfs::create_dir_all(parent).expect("a parent directory for a fixture file");
        }
        stdfs::write(&path, bytes).expect("write a fixture file");
        path
    }

    fn write_text(&self, name: &str, text: &str) -> PathBuf {
        self.write(name, text.as_bytes())
    }

    fn read(&self, name: &str) -> Vec<u8> {
        stdfs::read(self.path(name)).expect("read a fixture file")
    }

    fn read_text(&self, name: &str) -> String {
        String::from_utf8(self.read(name)).expect("a UTF-8 fixture file")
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

/// 围栏拒绝消息（§6.5 的逐字契约：`cannot write "<display>": file access denied under <mode> mode`）。
fn denial_message(display_path: &str, mode: &str) -> String {
    format!("cannot write \"{display_path}\": file access denied under {mode} mode")
}

// ---- P107-B28：read-only 拒一切变更（读照放行） ----

/// P107-B28：`fs-sandbox` 的 `read-only`：拒一切变更，码 `FS_SANDBOX_DENIED`，消息逐字
/// `cannot write "<display>": file access denied under read-only mode`；读照放行（I5）。
/// 被拒时目标是 `Err`（不静默，I6）且文件内容不变。
#[test]
fn p107_b28_read_only_fence() {
    let ws = TmpDir::new("b28");
    ws.write_text("note.txt", "original");
    let ws_root = canonical_str(ws.root());
    let (_harness, fs) = fenced(
        json!({ "mode": "read-only", "workspaceRoot": ws_root }),
        json!({ "cwd": ws_root }),
    );
    let policy = make_policy(SandboxMode::ReadOnly, &ws_root, None);
    let target = fs
        .resolve("note.txt", None, None)
        .expect("resolve note.txt");

    // ① 写被拒：码 + 逐字消息 + 文件未变。
    let err = fault(fs.write_text(&target, "changed", None, None, Some(&policy)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        denial_message(&target.display_path, "read-only")
    );
    assert_eq!(ws.read_text("note.txt"), "original");

    // ② 改被拒：同码 + 同一条消息形状 + 文件未变。
    let err = fault(fs.edit_text(
        &target,
        &edit("original", "changed"),
        None,
        None,
        Some(&policy),
    ));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        denial_message(&target.display_path, "read-only")
    );
    assert_eq!(ws.read_text("note.txt"), "original");

    // ③ 写字节也被拒（「拒一切变更」；默认实现的 write_bytes 不会被走到）。
    let err = fault(fs.write_bytes(&target, b"raw", None, None, Some(&policy)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        denial_message(&target.display_path, "read-only")
    );
    assert_eq!(ws.read("note.txt"), b"original");

    // ④ 新建也不许（目标不存在也一样被拒，且盘上不出现）。
    let absent = fs.resolve("new.txt", None, None).expect("resolve absent");
    let err = fault(fs.write_text(&absent, "x", None, None, Some(&policy)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        denial_message(&absent.display_path, "read-only")
    );
    assert!(!ws.exists("new.txt"));

    // ⑤ 读照放行（I5：读路径永不因围栏被拒）。
    assert_eq!(
        fs.read_text(&target, None)
            .expect("read passes in read-only"),
        "original"
    );
}

// ---- P107-B29：danger-full-access 直通 ----

/// P107-B29：`danger-full-access`：直通（不重解析、不判包含）—— 写穿到 workspace 外成功；读照放行。
/// per-call 策略压过部署默认（装配的部署默认是 read-only）。
#[test]
fn p107_b29_full_access_passthrough() {
    let ws = TmpDir::new("b29");
    let outside = OutsideDir::new("b29");
    outside.write_text("far.txt", "far-original");
    let ws_root = canonical_str(ws.root());
    let (_harness, fs) = fenced(
        json!({ "mode": "read-only", "workspaceRoot": ws_root }),
        json!({ "cwd": ws_root }),
    );
    let policy = make_policy(SandboxMode::DangerFullAccess, &ws_root, None);

    // ① 覆盖 workspace 外的既有文件（不重解析、不判包含）。
    let far = fs
        .resolve(&outside.display("far.txt"), None, None)
        .expect("resolve outside");
    let outcome = fs
        .write_text(&far, "far-updated", None, None, Some(&policy))
        .expect("danger-full-access writes outside the workspace");
    assert_eq!(outcome.operation, WriteOperation::Update);
    assert_eq!(outside.read_text("far.txt"), "far-updated");

    // ② 在 workspace 外新建。
    let created = fs
        .resolve(&outside.display("created.txt"), None, None)
        .expect("resolve new outside");
    let outcome = fs
        .write_text(&created, "brand-new", None, None, Some(&policy))
        .expect("danger-full-access creates outside the workspace");
    assert_eq!(outcome.operation, WriteOperation::Create);
    assert_eq!(outside.read_text("created.txt"), "brand-new");

    // ③ 读照放行（I5）。
    assert_eq!(
        fs.read_text(&far, None).expect("read passes"),
        "far-updated"
    );
}

// ---- P107-B30：workspace-write 的 fresh 重解析 + 包含判定 ----

/// P107-B30：`workspace-write`：先重新 resolve（fresh）再按 `writable_roots` 判包含；越界 ⇒
/// `FS_SANDBOX_DENIED`（`under workspace-write mode`）；被拒时目标不被替换。
///
/// 覆盖：workspace 内通过、追加根内通过、workspace 外被拒（文件不变）、**fresh 重解析两条**（判过之后用
/// fresh target 委托；换链后越界被拒且两边都不落盘）、读照放行（I5）。
#[test]
fn p107_b30_workspace_write_fence() {
    let ws = TmpDir::new("b30");
    let extra = TmpDir::new("b30-extra");
    let outside = OutsideDir::new("b30");
    ws.write_text("inside.txt", "inside-original");
    extra.write_text("extra.txt", "extra-original");
    outside.write_text("outside.txt", "outside-original");
    let ws_root = canonical_str(ws.root());
    let extra_root = canonical_str(extra.root());
    let outside_root = canonical_str(outside.root());
    let (_harness, fs) = fenced(
        json!({ "mode": "read-only", "workspaceRoot": ws_root }),
        json!({ "cwd": ws_root }),
    );
    let policy = make_policy(
        SandboxMode::WorkspaceWrite,
        &ws_root,
        Some(vec![extra_root.clone()]),
    );

    // ① workspace 内通过。
    let inside = fs
        .resolve("inside.txt", None, None)
        .expect("resolve inside");
    let outcome = fs
        .write_text(&inside, "inside-updated", None, None, Some(&policy))
        .expect("workspace-write allows the workspace root");
    assert_eq!(outcome.operation, WriteOperation::Update);
    assert_eq!(ws.read_text("inside.txt"), "inside-updated");

    // ② 追加根内通过。
    let extra_target = fs
        .resolve(&extra.display("extra.txt"), None, None)
        .expect("resolve extra");
    fs.write_text(&extra_target, "extra-updated", None, None, Some(&policy))
        .expect("workspace-write allows an additional writable root");
    assert_eq!(extra.read_text("extra.txt"), "extra-updated");

    // ③ workspace 外被拒：码 + 逐字消息 + 目标不被替换。
    let outside_target = fs
        .resolve(&outside.display("outside.txt"), None, None)
        .expect("resolve outside");
    let err = fault(fs.write_text(&outside_target, "hacked", None, None, Some(&policy)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        denial_message(&outside_target.display_path, "workspace-write")
    );
    assert_eq!(outside.read_text("outside.txt"), "outside-original");

    // ④ 读照放行（I5）：越界目标也能读。
    assert_eq!(
        fs.read_text(&outside_target, None)
            .expect("read passes in workspace-write"),
        "outside-original"
    );

    // ⑤ fresh 重解析（判过之后**用 fresh 委托**）：resolve 时链指向 workspace 外（stale 目标在界外），
    //    随后把链改指 workspace 内 —— 围栏重新 resolve 得到界内的 fresh target，写入落在 fresh 上。
    //    （若拿 stale 委托，这道写会被包含判定拒掉。）
    let link = ws.path("link");
    symlink(outside.root(), &link).expect("link -> outside");
    let stale_out = fs
        .resolve(&ws.display("link/fresh.txt"), None, None)
        .expect("resolve through the link");
    assert!(
        stale_out.target_key.as_str().starts_with(&outside_root),
        "the stale key is outside the workspace: {}",
        stale_out.target_key
    );
    stdfs::remove_file(&link).expect("remove the link");
    let inner = ws.mkdir("inner");
    symlink(&inner, &link).expect("link -> inner");
    let outcome = fs
        .write_text(&stale_out, "fresh", None, None, Some(&policy))
        .expect("the fence re-resolves and delegates with the fresh target");
    assert_eq!(outcome.operation, WriteOperation::Create);
    assert_eq!(ws.read_text("inner/fresh.txt"), "fresh");
    assert!(
        !outside.exists("fresh.txt"),
        "nothing may be written through the stale target"
    );

    // ⑥ fresh 重解析的反面：resolve 时链指向 workspace 内，随后改指 workspace 外 ⇒ 围栏的 fresh 重解析
    //    看到越界 ⇒ 拒；两边都没有文件（stale 判包含会放行，这条断言证明判的是 fresh）。
    let link2 = ws.path("link2");
    symlink(&inner, &link2).expect("link2 -> inner");
    let stale_in = fs
        .resolve(&ws.display("link2/swapped.txt"), None, None)
        .expect("resolve inside");
    assert!(
        stale_in.target_key.as_str().starts_with(&ws_root),
        "the stale key is inside the workspace: {}",
        stale_in.target_key
    );
    stdfs::remove_file(&link2).expect("remove the link");
    symlink(outside.root(), &link2).expect("link2 -> outside");
    let err = fault(fs.write_text(&stale_in, "swapped", None, None, Some(&policy)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        denial_message(&stale_in.display_path, "workspace-write")
    );
    assert!(!ws.exists("inner/swapped.txt"));
    assert!(!outside.exists("swapped.txt"));

    // ⑦ 坏追加根（不存在）⇒ 一次调用失败（不静默）：FS_IO_ERROR + 逐字消息带坏 root 的拼写；
    //    workspace 内目标也一样被拦（roots 先算，算不出来就不放行）。
    let bad_root = format!("{outside_root}/no-such-extra-root");
    let bad_policy = make_policy(
        SandboxMode::WorkspaceWrite,
        &ws_root,
        Some(vec![bad_root.clone()]),
    );
    let inside_again = fs
        .resolve("inside.txt", None, None)
        .expect("resolve inside again");
    let err = fault(fs.write_text(&inside_again, "never", None, None, Some(&bad_policy)));
    assert_eq!(err.code, FsErrorCode::FsIoError, "{err}");
    assert!(
        err.message
            .starts_with(&format!("cannot write \"{}\": ", inside_again.display_path)),
        "{}",
        err.message
    );
    assert!(
        err.message
            .contains("Invalid additional writable directory"),
        "{}",
        err.message
    );
    assert!(err.message.contains(&bad_root), "{}", err.message);
    assert_eq!(ws.read_text("inside.txt"), "inside-updated");
}

// ---- P107-B31：包含判定 is_path_under ----

/// P107-B31：包含判定 `is_path_under`：词法快路径；别名走 `(dev, ino)` 身份回溯；根缺失 ⇒ `false`；
/// stat 失败 ⇒ errno 归类。五条：父子 / 兄弟 / 自身 / 别名 / 根缺失（+ 一条 errno 归类）。
#[test]
fn p107_b31_containment_identity() {
    let tmp = TmpDir::new("b31");
    let real = tmp.mkdir("real");
    let real_root = canonical_str(&real);

    // ① 父子：直接子项与更深的孙项（词法快路径：root + 分隔符前缀）。
    assert!(
        is_path_under(&format!("{real_root}/child.txt"), &real_root).expect("lexical child"),
        "a direct child is under the root"
    );
    assert!(
        is_path_under(&format!("{real_root}/a/b/c"), &real_root).expect("lexical grandchild"),
        "a deep descendant is under the root"
    );

    // ② 兄弟（前缀陷阱：/a/bc 不在 /a/b 下面）与不相关路径。
    let sibling = format!("{real_root}-sibling/file.txt");
    assert!(
        !is_path_under(&sibling, &real_root).expect("sibling"),
        "a sibling sharing the prefix is not under the root"
    );
    assert!(
        !is_path_under("/definitely/not/under/the/root", &real_root).expect("unrelated"),
        "an unrelated path is not under the root"
    );

    // ③ 自身：path == root。
    assert!(
        is_path_under(&real_root, &real_root).expect("self"),
        "the root is under itself"
    );

    // ④ 别名（符号链祖先 + 缺失后缀）：拼写不在词法前缀下，走 (dev, ino) 身份回溯。
    let alias = tmp.path("alias");
    symlink(&real, &alias).expect("alias -> real");
    let alias_root = alias.to_string_lossy().into_owned();
    assert_ne!(
        alias_root, real_root,
        "the alias spelling differs from the physical root"
    );
    assert!(
        is_path_under(&format!("{alias_root}/missing/leaf.txt"), &real_root)
            .expect("identity through a symlink ancestor"),
        "a missing-suffix path under a symlink alias resolves by identity"
    );
    tmp.write_text("real/inside.txt", "x");
    assert!(
        is_path_under(&format!("{alias_root}/inside.txt"), &real_root).expect("identity on a file"),
        "an existing file under a symlink alias resolves by identity"
    );

    // ⑤ 根缺失 ⇒ false（非词法前缀时不会先走快路径）；词法前缀命中时快路径先于 stat ⇒ true。
    let missing_root = tmp.display("no-such-root");
    assert!(
        !is_path_under(&tmp.display("other/file.txt"), &missing_root).expect("missing root"),
        "a missing root contains nothing"
    );
    assert!(
        is_path_under(&format!("{missing_root}/child"), &missing_root)
            .expect("lexical fast path before stat"),
        "the lexical fast path does not stat the root"
    );

    // ⑥ stat 失败按 errno 归类（不是「缺失」就显式失败，不静默当 false）：
    //    符号链环 ⇒ ELOOP（Linux 40 / macOS 62，不是 ENOENT / ENOTDIR）。
    let loop_a = tmp.path("loop-a");
    let loop_b = tmp.path("loop-b");
    symlink(&loop_b, &loop_a).expect("loop-a -> loop-b");
    symlink(&loop_a, &loop_b).expect("loop-b -> loop-a");
    let loop_root = loop_a.to_string_lossy().into_owned();
    let err = fault(is_path_under(&tmp.display("other/file.txt"), &loop_root).map(|_| ()));
    assert_eq!(err.code, FsErrorCode::FsIoError, "{err}");
    assert!(
        err.message
            .starts_with(&format!("cannot stat \"{loop_root}\": ")),
        "the message names the path whose stat failed: {}",
        err.message
    );
    assert!(
        err.message.contains("symbolic links"),
        "the message keeps the underlying errno text: {}",
        err.message
    );

    // 上溯途中的非缺失失败同样显式失败（path 的祖先链上有符号链环）。
    let err = fault(is_path_under(&format!("{loop_root}/child.txt"), &real_root).map(|_| ()));
    assert_eq!(err.code, FsErrorCode::FsIoError, "{err}");
    assert!(
        err.message.starts_with("cannot stat "),
        "an ancestor stat failure is classified, not swallowed: {}",
        err.message
    );
}

// ---- P107-B32：没有 per-call policy 时用 sandboxPolicy.resolve() ----

/// P107-B32：没有 per-call policy 时用 `sandboxPolicy.resolve()`（无会话：部署默认 + 配置 root）：
/// 部署默认 `read-only` 时写被拒；默认 `workspace-write` + 配置 root 时写通过（root 外仍被拒）。
#[test]
fn p107_b32_default_policy_fence() {
    let ws = TmpDir::new("b32");
    ws.write_text("note.txt", "original");
    let ws_root = canonical_str(ws.root());

    // ① 部署默认 read-only：per-call 策略省略 ⇒ resolve() 回部署默认 ⇒ 写被拒（码 + 片段 + 文件不变）。
    {
        let (_harness, fs) = fenced(
            json!({ "mode": "read-only", "workspaceRoot": ws_root }),
            json!({ "cwd": ws_root }),
        );
        let target = fs.resolve("note.txt", None, None).expect("resolve");
        let err = fault(fs.write_text(&target, "changed", None, None, None));
        assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
        assert_eq!(
            err.message,
            denial_message(&target.display_path, "read-only")
        );
        assert_eq!(ws.read_text("note.txt"), "original");
    }

    // ② 部署默认 workspace-write + 配置 root：写通过；root 外仍被拒（默认策略也判包含）。
    let outside = OutsideDir::new("b32");
    outside.write_text("far.txt", "far-original");
    {
        let (_harness, fs) = fenced(
            json!({ "mode": "workspace-write", "workspaceRoot": ws_root }),
            json!({ "cwd": ws_root }),
        );
        let target = fs.resolve("note.txt", None, None).expect("resolve");
        fs.write_text(&target, "default-workspace", None, None, None)
            .expect("default workspace-write allows the configured root");
        assert_eq!(ws.read_text("note.txt"), "default-workspace");

        let far = fs
            .resolve(&outside.display("far.txt"), None, None)
            .expect("resolve outside");
        let err = fault(fs.write_text(&far, "escape", None, None, None));
        assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
        assert_eq!(
            err.message,
            denial_message(&far.display_path, "workspace-write")
        );
        assert_eq!(outside.read_text("far.txt"), "far-original");
    }
}

// ---- P107-B33：能力位 sandboxMode + 配置面 + 源码断言 ----

/// P107-B33：`fs` 的能力位 `sandboxMode`：裸后端 ⇒ 无；沙箱后端 ⇒ 部署默认模式；沙箱后端配置面 =
/// `fs-local` 两字段。两个插件各装一次，两个断言（+ I2 / I4 / I8 的源码断言）。
#[test]
fn p107_b33_fence_capability() {
    let ws = TmpDir::new("b33");
    ws.write_text("note.txt", "seed");
    let ws_root = canonical_str(ws.root());

    // ① 裸后端（只装 fs-local）：能力位 = None，且它不是沙箱后端。
    {
        let root = Context::root();
        let fiber = root
            .plugin(FsLocalPlugin, json!({ "cwd": ws_root }))
            .expect("load fs-local");
        block_on(fiber.await_settled()).expect("fs-local active");
        let bare = root.get(&FS).expect("the fs service is provided");
        assert_eq!(
            bare.sandbox_mode(),
            None,
            "the bare local backend exposes no sandbox mode"
        );
        assert_eq!(FsLocalPlugin.name(), "fs-local");
        assert_eq!(FS_LOCAL_PLUGIN_NAME, "fs-local");
    }

    // ② 沙箱后端（sandbox-policy + fs-sandbox）：能力位 = 部署默认模式（两种部署默认各验一次）。
    {
        let (_harness, fs) = fenced(
            json!({ "mode": "workspace-write", "workspaceRoot": ws_root }),
            json!({ "cwd": ws_root }),
        );
        assert_eq!(fs.sandbox_mode(), Some(SandboxMode::WorkspaceWrite));
        assert_eq!(FsSandboxPlugin.name(), "fs-sandbox");
        assert_eq!(PLUGIN_NAME, "fs-sandbox");
    }
    {
        let (_harness, fs) = fenced(
            json!({ "mode": "read-only", "workspaceRoot": ws_root }),
            json!({ "cwd": ws_root }),
        );
        assert_eq!(fs.sandbox_mode(), Some(SandboxMode::ReadOnly));
    }

    // ③ 配置面 = fs-local 两字段：cwd 生效（相对路径按配置 cwd 解析）。
    {
        let (_harness, fs) = fenced(
            json!({ "mode": "read-only", "workspaceRoot": ws_root }),
            json!({ "cwd": ws_root, "diffBasisMaxBytes": 4096 }),
        );
        let target = fs
            .resolve("relative.txt", None, None)
            .expect("resolve a relative path against the configured cwd");
        assert_eq!(target.display_path, format!("{ws_root}/relative.txt"));
    }

    // ④ diffBasisMaxBytes 越界 ⇒ 加载失败（plugin.invalid，消息逐字同 fs-local），服务不 provide。
    {
        let harness = policy_harness();
        harness
            .load_policy(json!({ "mode": "read-only", "workspaceRoot": ws_root }))
            .expect("sandbox-policy active");
        let fiber = harness
            .root
            .plugin(FsSandboxPlugin, json!({ "diffBasisMaxBytes": 0 }))
            .expect("the fiber spawns; the failure shows up in its settle result");
        let error = block_on(fiber.await_settled())
            .expect_err("an illegal diffBasisMaxBytes fails the plugin load");
        assert_eq!(error.code, KernelErrorCode::PluginInvalid);
        assert_eq!(error.message, ERR_DIFF_BASIS_MAX_BYTES);
        assert!(
            harness.root.get(&FS).is_none(),
            "a failed plugin provides no fs service"
        );
    }

    // ④b 构造口：上下文里没有 sandboxPolicy 服务 ⇒ 构造失败（plugin.invalid，fail-closed，
    //    不静默当成某个默认模式）。
    let error = SandboxedFileSystem::new(&Context::root(), LocalFileSystemConfig::default())
        .expect_err("the constructor requires the sandboxPolicy service");
    assert_eq!(error.code, KernelErrorCode::PluginInvalid);
    assert!(
        error.message.contains("sandboxPolicy"),
        "the message names the missing service: {}",
        error.message
    );

    // ⑤ 源码断言（I2 / I4 / I8）：fs_sandbox 的代码行不引用服务模块（tools / system_prompt /
    //    session* / agent* / llm*）；进程与网络 API 一字不落；std::fs 只出现在 containment.rs
    //    （白名单面，正面证据：扫到）。
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("fs_sandbox");
    let mut files: Vec<PathBuf> = stdfs::read_dir(&dir)
        .expect("read the fs_sandbox directory")
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "the fs_sandbox source directory must hold at least one file: {files:?}"
    );
    let forbidden = [
        "crate::tools",
        "crate::system_prompt",
        "crate::session",
        "crate::agent",
        "crate::llm",
        concat!("std::", "process"),
        concat!("std::", "net"),
    ];
    let mut std_fs_files: Vec<String> = Vec::new();
    let mut std_fs_mentions = 0usize;
    for file in &files {
        let text = stdfs::read_to_string(file).expect("read an fs_sandbox source file");
        for (index, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for needle in forbidden {
                assert!(
                    !line.contains(needle),
                    "{}:{} must not mention {needle}: {}",
                    file.display(),
                    index + 1,
                    line.trim()
                );
            }
            if line.contains("std::fs") {
                std_fs_mentions += 1;
                let name = file
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if !std_fs_files.contains(&name) {
                    std_fs_files.push(name);
                }
            }
        }
    }
    assert!(
        std_fs_mentions > 0,
        "fs_sandbox does use std::fs (positive control for the whitelist)"
    );
    assert_eq!(
        std_fs_files,
        vec!["containment.rs".to_string()],
        "std::fs is confined to the containment module (whitelist face)"
    );
}

// ---- P107-B72：围栏覆盖 delete / patch / move（源与目标各判一次，被拒无副作用） ----

/// P107-B72：`fs-sandbox` 的围栏覆盖 `delete_file` / `patch_text` / `move_file`（`move_file` **源与
/// 目标各判一次**）；被拒时**无副作用**（目标未发布、源未删 —— 不变式 I18）。
///
/// 四个入口各一条被拒（delete / patch / move 源 / move 目标），其中「只有目标越界」单独断言
/// 「源仍在、目标未建」；末尾是 workspace 内三个入口的正对照。
#[test]
fn p107_b72_fence_delete_move_patch() {
    let ws = TmpDir::new("b72");
    let outside = OutsideDir::new("b72");
    ws.write_text("inside.txt", "inside-original");
    ws.write_text("patch-in.txt", "line one\nline two\nline three\n");
    ws.write_text("source-in.txt", "move-source");
    outside.write_text("outside.txt", "outside-original");
    outside.write_text("move-source-out.txt", "outside-source");
    let ws_root = canonical_str(ws.root());
    let (_harness, fs) = fenced(
        json!({ "mode": "read-only", "workspaceRoot": ws_root }),
        json!({ "cwd": ws_root }),
    );
    let policy = make_policy(SandboxMode::WorkspaceWrite, &ws_root, None);

    // ① delete_file 越界被拒：码 + 消息 + 文件仍在、内容不变。
    let outside_target = fs
        .resolve(&outside.display("outside.txt"), None, None)
        .expect("resolve outside");
    let err = fault(fs.delete_file(&outside_target, None, None, Some(&policy)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        denial_message(&outside_target.display_path, "workspace-write")
    );
    assert_eq!(outside.read_text("outside.txt"), "outside-original");

    // ② patch_text 越界被拒：码 + 消息 + 内容不变。
    let patch_hunks = vec![hunk(Some("line one"), &["line two"], &["line TWO"])];
    let outside_patch = fs
        .resolve(&outside.display("outside-patch.txt"), None, None)
        .expect("resolve an absent patch target");
    let err = fault(fs.patch_text(&outside_patch, &patch_hunks, None, None, Some(&policy)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        denial_message(&outside_patch.display_path, "workspace-write")
    );
    assert!(
        !outside.exists("outside-patch.txt"),
        "a denied patch publishes nothing"
    );
    // 对界外既有文件也一样：内容不变（用同一个入口，目标换成 present 的文件）。
    let err = fault(fs.patch_text(&outside_target, &patch_hunks, None, None, Some(&policy)));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(outside.read_text("outside.txt"), "outside-original");

    // ③ move_file 源越界被拒：源仍在、目标未建。
    let out_source = fs
        .resolve(&outside.display("move-source-out.txt"), None, None)
        .expect("resolve an out-of-bounds source");
    let in_dest = fs
        .resolve("moved-in.txt", None, None)
        .expect("resolve an in-bounds destination");
    let err = fault(fs.move_file(
        &out_source,
        &in_dest,
        &MoveOptions::default(),
        None,
        Some(&policy),
    ));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        denial_message(&out_source.display_path, "workspace-write")
    );
    assert_eq!(outside.read_text("move-source-out.txt"), "outside-source");
    assert!(
        !ws.exists("moved-in.txt"),
        "a denied move publishes no destination"
    );

    // ④ move_file 只有目标越界（源在 workspace 内、目标在界外）：源仍在、目标未建（I18）。
    let in_source = fs
        .resolve("source-in.txt", None, None)
        .expect("resolve an in-bounds source");
    let out_dest = fs
        .resolve(&outside.display("moved-out.txt"), None, None)
        .expect("resolve an out-of-bounds destination");
    let err = fault(fs.move_file(
        &in_source,
        &out_dest,
        &MoveOptions::default(),
        None,
        Some(&policy),
    ));
    assert_eq!(err.code, FsErrorCode::FsSandboxDenied);
    assert_eq!(
        err.message,
        denial_message(&out_dest.display_path, "workspace-write")
    );
    assert_eq!(ws.read_text("source-in.txt"), "move-source");
    assert!(
        !outside.exists("moved-out.txt"),
        "a denied move publishes no destination"
    );

    // ⑤ 正对照（界内三个入口都放行）：被拒来自围栏，不是操作本身失败。
    let inside = fs
        .resolve("inside.txt", None, None)
        .expect("resolve inside");
    let deleted = fs
        .delete_file(&inside, None, None, Some(&policy))
        .expect("an in-workspace delete is allowed");
    assert_eq!(deleted.before.as_deref(), Some("inside-original"));
    assert!(!ws.exists("inside.txt"));

    let patch_target = fs
        .resolve("patch-in.txt", None, None)
        .expect("resolve a patch target");
    let patched = fs
        .patch_text(&patch_target, &patch_hunks, None, None, Some(&policy))
        .expect("an in-workspace patch is allowed");
    assert_eq!(patched.after, "line one\nline TWO\nline three\n");
    assert_eq!(
        ws.read_text("patch-in.txt"),
        "line one\nline TWO\nline three\n"
    );

    ws.write_text("source-in2.txt", "second-source");
    let in_source2 = fs
        .resolve("source-in2.txt", None, None)
        .expect("resolve a second source");
    let in_dest2 = fs
        .resolve("moved-in2.txt", None, None)
        .expect("resolve a second destination");
    let moved = fs
        .move_file(
            &in_source2,
            &in_dest2,
            &MoveOptions::default(),
            None,
            Some(&policy),
        )
        .expect("an in-workspace move is allowed");
    assert!(moved.source_deleted);
    assert_eq!(ws.read_text("moved-in2.txt"), "second-source");
    assert!(!ws.exists("source-in2.txt"));
}
