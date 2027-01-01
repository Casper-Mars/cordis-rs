//! P1-07 / T3 的 11 条具名用例（`docs/parity-p1.md` §9.7 的 **P107-B34…B44**；用例名逐字）。
//!
//! 覆盖面：模式与 runner 闭集（B34）/ 三类可写根（B35 / B36）/ canonical（B37）/ 三个诊断函数
//! （B38 / B39 / B40）/ 不可用消息（B41）/ 升级梯子与校验（B42）/ 三条模型可见文案与三族 schema
//! 字段（B43）/ bwrap profile 与它的两张表（B44）。
//!
//! 末尾的 `p107_fault_conversion_and_error_code_domains` 是**覆盖债补的辅助断言**（不是账本行，不改 B34–B44
//! 的口径）：准备 / 升级两个错误的码域与 `SandboxFault::from` 转码 + 相对拼写走 `roots.rs` 的相对变体支
//! （④ 用测试进程 cwd 下真实存在的 `src`，整句按 `canonical_path("src")` 比等值）。
//!
//! 判法口径（方案 §9.5）：**码稳定 + 逐字文案** —— 沙箱侧的消息与升级文案是模型可见契约，所以整句比；
//! canonical 与临时目录按「包含关系 + 去重」比，不假设宿主上 `/tmp` 一定是某个物理路径。

use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_core::ServiceKey;
use dsh_core::cancel::CancelToken;
use dsh_core::sandbox::{
    bwrap_profile_args, canonical_path, classify_runner_failure, escalation_hint_marker,
    is_runner_spawn_failure, matches_signature, sandbox_denial_marker,
    sandbox_permissions_description, validate_escalation_args, wider_modes,
    workspace_writable_roots, writable_roots, ConfinedArgv, ConfinedSandboxMode,
    EscalationSchemaFields, RunnerFailureRule, SandboxEnforcement, SandboxErrorCode,
    SandboxEscalationError, SandboxExecutionPolicy, SandboxFault, SandboxInvalidRootError,
    SandboxMode, SandboxPolicy, SandboxPreparationError, SandboxProvider, SandboxUnavailableError,
    BWRAP_DENIAL_SIGNATURES, BWRAP_RUNNER_FAILURE_RULES, ESCALATION_SCHEMA_FIELDS,
    ESCALATION_TARGETS, SANDBOX, SANDBOX_RUNNERS, WIDER_MODES,
};

/// 每个用例一个独立的临时根（用例名 + 进程 id；并行跑也不撞；上一次失败留下的残渣先清掉）。
fn scratch(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("dsh-core-p107-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("a fresh temp root");
    root
}

/// 临时目录里建一个真目录并回它的拼写（`to_string_lossy` 的形态）。
fn dir_under(root: &Path, name: &str) -> String {
    let path = root.join(name);
    std::fs::create_dir_all(&path).expect("a temp directory");
    path.to_string_lossy().into_owned()
}

/// 一份执行策略（4 字段；`session_id` 缺省 `None`）。
fn execution_policy(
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

/// 一份围栏策略（`mode` 收窄成 2 值闭集）。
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

/// 一列 `String`（策略的追加根 / 签名表用）。
fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

// ---- P107-B34：模式与 runner 闭集（判法：三个闭集的规模与取值）+ I2 的源码断言 ----

/// sandbox 模块的 7 个源文件（`include_str!` 编译期读入，测试期不碰盘）。
///
/// **新增 `src/sandbox/` 源文件必须同步此表**（数组长度写死）：漏加就是 I2 源码断言静默漏检，
/// 所以改目录布局时先改这里。
const SANDBOX_SOURCES: [(&str, &str); 7] = [
    ("mod.rs", include_str!("../src/sandbox/mod.rs")),
    ("values.rs", include_str!("../src/sandbox/values.rs")),
    ("provider.rs", include_str!("../src/sandbox/provider.rs")),
    ("roots.rs", include_str!("../src/sandbox/roots.rs")),
    (
        "diagnostics.rs",
        include_str!("../src/sandbox/diagnostics.rs"),
    ),
    (
        "escalation.rs",
        include_str!("../src/sandbox/escalation.rs"),
    ),
    ("bwrap.rs", include_str!("../src/sandbox/bwrap.rs")),
];

/// 方案 v1.3 §1.5 的源码断言名单：sandbox 正文里一个都不许出现。
const FORBIDDEN_PATHS: [&str; 7] = [
    "crate::sandbox_policy",
    "crate::tools",
    "crate::system_prompt",
    "crate::session_projection",
    "crate::session_store",
    "crate::agent",
    "crate::llm",
];

/// I2 的唯一例外：`session` 只以 `SessionId` 值类型出现，就这一行。
const SESSION_IMPORT: &str = "use crate::session::SessionId;";

#[test]
fn p107_b34_mode_vocab() {
    // ① SandboxMode：3 值闭集，拼写逐字。
    assert_eq!(SandboxMode::ALL.len(), 3, "SandboxMode 是 3 值闭集");
    assert_eq!(
        SandboxMode::ALL.map(|mode| mode.as_str()),
        ["read-only", "workspace-write", "danger-full-access"]
    );
    for mode in SandboxMode::ALL {
        assert_eq!(SandboxMode::parse(mode.as_str()), Some(mode), "拼写往返");
        assert_eq!(mode.to_string(), mode.as_str(), "Display 与拼写同");
    }
    assert_eq!(SandboxMode::parse("yolo"), None, "闭集外不发明默认值");

    // ② ConfinedSandboxMode：2 值闭集 = 去掉 danger-full-access。
    assert_eq!(
        ConfinedSandboxMode::ALL.len(),
        2,
        "ConfinedSandboxMode 是 2 值闭集"
    );
    assert_eq!(
        ConfinedSandboxMode::ALL.map(|mode| mode.as_str()),
        ["read-only", "workspace-write"]
    );
    assert_eq!(
        ConfinedSandboxMode::parse("danger-full-access"),
        None,
        "不围栏的模式不是 confined 词"
    );
    assert_eq!(SandboxMode::DangerFullAccess.confined(), None);
    assert_eq!(
        SandboxMode::WorkspaceWrite
            .confined()
            .map(|mode| mode.mode()),
        Some(SandboxMode::WorkspaceWrite),
        "收窄再放宽回到原点"
    );

    // ③ SANDBOX_RUNNERS：4 值闭集，逐字同上游。
    assert_eq!(SANDBOX_RUNNERS.len(), 4);
    assert_eq!(
        SANDBOX_RUNNERS,
        ["bwrap", "landlock", "seatbelt", "windows-acl"]
    );
    assert_eq!(
        dsh_core::sandbox::SandboxRunner::ALL.map(|runner| runner.as_str()),
        SANDBOX_RUNNERS,
        "类型化的 runner 闭集与常量表同序同值"
    );

    // ④ 升级目标闭集：2 值（read-only 是地板）。
    assert_eq!(ESCALATION_TARGETS.len(), 2);
    assert_eq!(
        ESCALATION_TARGETS,
        [SandboxMode::WorkspaceWrite, SandboxMode::DangerFullAccess]
    );

    // ⑤ 围栏完整度闭集：2 值。
    assert_eq!(SandboxEnforcement::ALL.len(), 2);
    assert_eq!(
        SandboxEnforcement::ALL.map(|enforcement| enforcement.as_str()),
        ["full", "partial"]
    );

    // ⑥ 沙箱侧错误码：8 个，逐字同方案 §5.5。
    assert_eq!(SandboxErrorCode::ALL.len(), 8, "沙箱侧 8 个码");
    assert_eq!(
        SandboxErrorCode::ALL.map(|code| code.as_str()),
        [
            "SANDBOX_UNAVAILABLE",
            "SANDBOX_PREPARATION_FAILED",
            "SANDBOX_INVALID_TEMP_ROOT",
            "SANDBOX_INVALID_ROOT",
            "SANDBOX_ESCALATION_INVALID_ARGUMENT",
            "SANDBOX_ESCALATION_UNAVAILABLE",
            "SANDBOX_ESCALATION_REJECTED",
            "SANDBOX_ESCALATION_CANCELLED",
        ]
    );

    // ⑦ 服务键的形态（M1 已核过的同形写法）：ServiceKey<Rc<dyn SandboxProvider>> + 名字 sandbox。
    let key: ServiceKey<Rc<dyn SandboxProvider>> = SANDBOX;
    assert_eq!(key.name(), "sandbox");

    // ⑧ 源码断言（方案 v1.3 §1.5）：sandbox 正文不出现任何服务模块路径；crate::session 只以
    //    SessionId 值类型出现，且全文只有 values.rs 那一行 use。
    for (file, source) in SANDBOX_SOURCES {
        for (number, line) in source.lines().enumerate() {
            for forbidden in FORBIDDEN_PATHS {
                assert!(
                    !line.contains(forbidden),
                    "src/sandbox/{file}:{} 引用了服务模块 {forbidden}: {line}",
                    number + 1
                );
            }
        }
        let session_lines: Vec<&str> = source
            .lines()
            .filter(|line| line.contains("crate::session"))
            .map(str::trim)
            .collect();
        if file == "values.rs" {
            assert_eq!(
                session_lines,
                vec![SESSION_IMPORT],
                "values.rs 只许一行 use crate::session::SessionId;（I2 的唯一例外）"
            );
        } else {
            assert!(
                session_lines.is_empty(),
                "src/sandbox/{file} 不许碰 session（I2；例外只给 values.rs 的 SessionId）: {session_lines:?}"
            );
        }
    }
}

// ---- P107-B35：workspaceWritableRoots（判法：序列 + 码 + 消息）----

#[test]
fn p107_b35_workspace_roots() {
    let root = scratch("b35");
    let workspace = dir_under(&root, "workspace");
    let extra = dir_under(&root, "extra");

    // ① read-only ⇒ 空（追加根即使在也不消费）。
    let read_only = execution_policy(SandboxMode::ReadOnly, &workspace, Some(strings(&[&extra])));
    assert_eq!(
        workspace_writable_roots(&read_only).expect("read-only 不校验追加根"),
        Vec::<String>::new(),
        "read-only 没有任何可写根"
    );

    // ② workspace-write ⇒ [canonical(workspace)] + 追加根（canonical）。
    let write = execution_policy(
        SandboxMode::WorkspaceWrite,
        &workspace,
        Some(strings(&[&extra])),
    );
    assert_eq!(
        workspace_writable_roots(&write).expect("两条根都合法"),
        vec![canonical_path(&workspace), canonical_path(&extra)],
        "workspace 根在前、追加根在后，各自 canonical"
    );

    // ③ 去重：追加根就是 workspace 本身 ⇒ 只剩一条。
    let duplicate = execution_policy(
        SandboxMode::WorkspaceWrite,
        &workspace,
        Some(strings(&[&workspace])),
    );
    assert_eq!(
        workspace_writable_roots(&duplicate).expect("重复根不算坏根"),
        vec![canonical_path(&workspace)],
        "去重后只剩一条"
    );

    // ④ 坏追加根之一：不存在 ⇒ SANDBOX_INVALID_ROOT + Invalid additional writable directory "…": …
    let missing = root.join("missing").to_string_lossy().into_owned();
    let bad = execution_policy(
        SandboxMode::WorkspaceWrite,
        &workspace,
        Some(strings(&[&missing])),
    );
    let error = workspace_writable_roots(&bad).expect_err("不存在的追加根要拒");
    assert_eq!(error.code(), SandboxErrorCode::SandboxInvalidRoot);
    assert_eq!(error.path(), missing, "被拒的是调用方拼写");
    assert!(
        error.message().starts_with(&format!(
            "Invalid additional writable directory \"{missing}\": cannot read the directory: "
        )),
        "消息形状逐字（subject 缺省 additional writable directory）：{}",
        error.message()
    );

    // ⑤ 坏追加根之二：是个文件（不是目录）⇒ detail = expected an existing directory。
    let file = root.join("a-file.txt");
    std::fs::write(&file, b"x").expect("a temp file");
    let file = file.to_string_lossy().into_owned();
    let bad = execution_policy(
        SandboxMode::WorkspaceWrite,
        &workspace,
        Some(strings(&[&file])),
    );
    let error = workspace_writable_roots(&bad).expect_err("非目录的追加根要拒");
    assert_eq!(error.code(), SandboxErrorCode::SandboxInvalidRoot);
    assert_eq!(
        error.message(),
        format!("Invalid additional writable directory \"{file}\": expected an existing directory"),
        "非目录的 detail 逐字"
    );

    // ⑥ 坏追加根之三：符号链（拼写与物理路径不同）⇒ 指名物理路径、符号链授予不支持。
    #[cfg(unix)]
    {
        let link = root.join("link-to-extra");
        std::os::unix::fs::symlink(&extra, &link).expect("a symlink to the extra root");
        let link = link.to_string_lossy().into_owned();
        let bad = execution_policy(
            SandboxMode::WorkspaceWrite,
            &workspace,
            Some(strings(&[&link])),
        );
        let error = workspace_writable_roots(&bad).expect_err("符号链的追加根要拒");
        assert_eq!(error.code(), SandboxErrorCode::SandboxInvalidRoot);
        let physical = canonical_path(&extra);
        assert!(
            error.message().contains(&format!(
                "use the physical directory path \"{physical}\"; symlinked grants are not supported"
            )),
            "符号链的 detail 逐字并点名物理路径：{}",
            error.message()
        );
    }

    // ⑦ 自带 subject 的形态（给 sandbox_policy 的 workspace 根用）：Invalid <subject> "…": …
    let other = SandboxInvalidRootError::new("/x", "the detail", Some("sandbox workspace root"));
    assert_eq!(other.code(), SandboxErrorCode::SandboxInvalidRoot);
    assert_eq!(
        other.message(),
        "Invalid sandbox workspace root \"/x\": the detail"
    );
}

// ---- P107-B36：writableRoots（判法：包含关系）----

#[test]
fn p107_b36_writable_roots() {
    let root = scratch("b36");
    let workspace = dir_under(&root, "workspace");
    let extra = dir_under(&root, "extra");

    // ① read-only ⇒ 空；danger-full-access 也不推导（不围栏、无白名单）。
    for mode in [SandboxMode::ReadOnly, SandboxMode::DangerFullAccess] {
        let policy = execution_policy(mode, &workspace, Some(strings(&[&extra])));
        assert_eq!(
            writable_roots(&policy).expect("非 workspace-write 不校验追加根"),
            Vec::<String>::new(),
            "{mode} 没有可写根"
        );
    }

    // ② workspace-write ⇒ workspace 根 + 追加根 + canonical(/tmp) + canonical(平台临时目录)。
    let policy = execution_policy(
        SandboxMode::WorkspaceWrite,
        &workspace,
        Some(strings(&[&extra])),
    );
    let roots = writable_roots(&policy).expect("两条根都合法");
    assert_eq!(
        roots.first(),
        Some(&canonical_path(&workspace)),
        "workspace 根在最前"
    );
    assert!(roots.contains(&canonical_path(&extra)), "追加根在结果里");
    assert!(
        roots.contains(&canonical_path("/tmp")),
        "宿主 /tmp 在结果里"
    );
    let platform_temp = canonical_path(&std::env::temp_dir().to_string_lossy());
    assert!(
        roots.contains(&platform_temp),
        "平台临时目录 {platform_temp} 在结果里：{roots:?}"
    );

    // ③ 去重：结果里没有重复项（临时目录与 /tmp 在 Linux 上常常是同一个）。
    let mut unique = roots.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), roots.len(), "结果已去重：{roots:?}");
}

// ---- P107-B37：canonicalPath（判法：字符串）----

#[test]
fn p107_b37_canonical_path() {
    let root = scratch("b37");
    let real = dir_under(&root, "real");

    // ① 存在的路径被规范化：结果 = 物理路径。
    assert_eq!(
        canonical_path(&real),
        std::fs::canonicalize(&real)
            .expect("the temp directory exists")
            .to_string_lossy()
            .into_owned(),
        "canonical_path 就是 realpath 的结果"
    );
    // 尾分隔符不影响结果（realpath 归一它）。
    assert_eq!(canonical_path(&format!("{real}/")), canonical_path(&real));

    // ② 不存在的路径 ⇒ 原样返回（不发明兜底路径）。
    let missing = root.join("nope/nested").to_string_lossy().into_owned();
    assert_eq!(canonical_path(&missing), missing, "缺失路径原样返回");

    // ③ 符号链祖先：解析后与目标一致、且不等于原拼写。
    #[cfg(unix)]
    {
        let link = root.join("link-to-real");
        std::os::unix::fs::symlink(&real, &link).expect("a symlink to the real directory");
        let link = link.to_string_lossy().into_owned();
        assert_eq!(
            canonical_path(&link),
            canonical_path(&real),
            "符号链解析到同一个物理路径"
        );
        assert_ne!(canonical_path(&link), link, "解析后不再是原拼写");
    }
}

// ---- P107-B38：classifyRunnerFailure（判法：返回的行）----

#[test]
fn p107_b38_classify_runner_failure() {
    let bwrap_rules = BWRAP_RUNNER_FAILURE_RULES.as_slice();

    // ① 命中：非零退出 + 致命签名 ⇒ 返回该行原文（多行 stderr 里取首个命中行）。
    assert_eq!(
        classify_runner_failure(
            Some(1),
            "setting up uid map\nbwrap: No permissions to create a new namespace\n",
            bwrap_rules
        ),
        Some("bwrap: No permissions to create a new namespace".to_string())
    );
    assert_eq!(
        classify_runner_failure(
            Some(1),
            "bwrap: setting up uid map: Permission denied\n",
            bwrap_rules
        ),
        Some("bwrap: setting up uid map: Permission denied".to_string())
    );
    // CRLF 行尾也算一行（上游 split /\r?\n/ 的对应物）。
    assert_eq!(
        classify_runner_failure(Some(1), "noise\r\nbwrap: crlf line\r\n", bwrap_rules),
        Some("bwrap: crlf line".to_string())
    );

    // ② 退出码门：给了 allowed_exit_codes 而不含当前码 ⇒ 跳过这条规则。
    let gated = vec![RunnerFailureRule {
        allowed_exit_codes: Some(vec![125]),
        fatal_signatures: strings(&["landlock-run: "]),
        informational_lines: None,
    }];
    assert_eq!(
        classify_runner_failure(Some(1), "landlock-run: boom\n", &gated),
        None,
        "退出码不在门内 ⇒ 不判 runner 失败"
    );
    assert_eq!(
        classify_runner_failure(Some(125), "landlock-run: boom\n", &gated),
        Some("landlock-run: boom".to_string()),
        "退出码在门内 ⇒ 命中"
    );

    // ③ 信息行按整行排除；旁边的合法致命签名照样生效；纯空白签名不算证据。
    let landlock = vec![RunnerFailureRule {
        allowed_exit_codes: Some(vec![125]),
        fatal_signatures: strings(&["landlock-run: ", "   "]),
        informational_lines: Some(strings(&[
            "landlock-run: partial enforcement (older Landlock ABI)",
        ])),
    }];
    assert_eq!(
        classify_runner_failure(
            Some(125),
            "landlock-run: partial enforcement (older Landlock ABI)\n",
            &landlock
        ),
        None,
        "整行相等的信息行被摘掉（不因含致命前缀而误判）"
    );
    assert_eq!(
        classify_runner_failure(
            Some(125),
            "landlock-run: partial enforcement (older Landlock ABI)\nlandlock-run: fatal thing\n",
            &landlock
        ),
        Some("landlock-run: fatal thing".to_string()),
        "摘掉信息行之后，下一行的致命签名照样命中"
    );

    // ④ 大小写不敏感：签名归一；返回的是原文那一行。
    assert_eq!(
        classify_runner_failure(Some(1), "BWRAP: Bad things happened\n", bwrap_rules),
        Some("BWRAP: Bad things happened".to_string())
    );

    // ⑤ 零退出 / 信号终止（无退出码）/ 无规则 ⇒ 一律 None。
    assert_eq!(
        classify_runner_failure(Some(0), "bwrap: nope\n", bwrap_rules),
        None,
        "退出 0 不判 runner 失败"
    );
    assert_eq!(
        classify_runner_failure(None, "bwrap: nope\n", bwrap_rules),
        None,
        "信号终止（无退出码）不判 runner 失败"
    );
    assert_eq!(
        classify_runner_failure(Some(1), "bwrap: nope\n", &[]),
        None,
        "没有规则就没有证据"
    );
}

// ---- P107-B39：matchesSignature（判法：布尔）----

#[test]
fn p107_b39_matches_signature() {
    // ① 非零退出 + 大小写不敏感子串命中 ⇒ true。
    assert!(matches_signature(
        Some(1),
        "write failed: Read-only file system (os error 30)",
        &BWRAP_DENIAL_SIGNATURES
    ));
    assert!(
        matches_signature(Some(1), "READ-ONLY FILE SYSTEM", &BWRAP_DENIAL_SIGNATURES),
        "stderr 大写也命中"
    );

    // ② 未命中 ⇒ false。
    assert!(
        !matches_signature(Some(1), "permission denied", &BWRAP_DENIAL_SIGNATURES),
        "不是这档方言的文案不算拒绝"
    );

    // ③ 零退出 / 信号终止 ⇒ false（哪怕文案命中）。
    assert!(!matches_signature(
        Some(0),
        "read-only file system",
        &BWRAP_DENIAL_SIGNATURES
    ));
    assert!(
        !matches_signature(None, "read-only file system", &BWRAP_DENIAL_SIGNATURES),
        "信号终止（退出码 None）⇒ false"
    );

    // ④ 也吃 ConfinedArgv 的方言形态（Vec<String>）。
    let owned = strings(&["permission denied"]);
    assert!(matches_signature(Some(2), "Permission Denied\n", &owned));
}

// ---- P107-B40：isRunnerSpawnFailure（判法：布尔；两条真 / 三条假，E10）----

#[test]
fn p107_b40_runner_spawn_failure() {
    let root = scratch("b40");
    let workdir = PathBuf::from(dir_under(&root, "cwd"));

    // 真 ①：runner 不在（NotFound）+ 可进入的 workdir + 给了 runner 程序名。
    let not_found = std::io::Error::from(std::io::ErrorKind::NotFound);
    assert!(is_runner_spawn_failure(&not_found, Some("bwrap"), &workdir));
    // 真 ②：runner 起不来（PermissionDenied）。
    let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    assert!(is_runner_spawn_failure(&denied, Some("bwrap"), &workdir));

    // 假 ①：workdir 不可进入（不存在）。
    let missing = root.join("no-such-cwd");
    assert!(
        !is_runner_spawn_failure(&not_found, Some("bwrap"), &missing),
        "workdir 进不去 ⇒ 不能把拒绝归给 runner"
    );
    // 假 ①b：workdir 是个文件而不是目录。
    let file = root.join("cwd-is-a-file");
    std::fs::write(&file, b"x").expect("a temp file");
    assert!(!is_runner_spawn_failure(&not_found, Some("bwrap"), &file));

    // 假 ②：kind 不是那两个（命令自己失败，不是 runner 解析失败）。
    let other = std::io::Error::new(std::io::ErrorKind::InvalidInput, "bad file descriptor");
    assert!(!is_runner_spawn_failure(&other, Some("bwrap"), &workdir));

    // 假 ③：没给 runner 程序名 ⇒ 无从归因。
    assert!(!is_runner_spawn_failure(&not_found, None, &workdir));
}

// ---- P107-B41：SANDBOX_UNAVAILABLE 的消息逐字（判法：两种 confined mode 各构造一次 + 一次 with_detail；
// 方案 v1.4 §3 的 B41 行：构造口只吃 confined mode（2 值））----

/// 上游 SandboxUnavailableError 的正文（模式值代入；引文里的平台提示在 P1 不改，E5 / E6）。
const UNAVAILABLE_BODY: &str = "is requested but no sandbox backend is usable on this host; refusing to run the command unconfined. Install bubblewrap or run a Landlock-enforcing kernel (Linux), ensure sandbox-exec is usable (macOS), or ensure the ACL restricted-token runner can start (Windows) — otherwise switch the consumer to danger-full-access.";

/// 没有可用后端时的替身 provider：confine fail-closed，describe 走 trait 的默认实现。
struct StubSandbox;

impl SandboxProvider for StubSandbox {
    fn confine(
        &self,
        argv: &[String],
        policy: &SandboxPolicy,
        cancel: Option<&CancelToken>,
    ) -> Result<ConfinedArgv, SandboxFault> {
        let _ = (argv, cancel);
        Err(SandboxUnavailableError::new(policy.mode).into())
    }
}

#[test]
fn p107_b41_unavailable_message() {
    // ① 两种 confined mode 各构造一次（构造口按上游收窄到 2 值，danger-full-access 在类型上构造不出这条
    //    错误）：码恒 SANDBOX_UNAVAILABLE，消息除模式值外逐字相同。
    assert_eq!(
        ConfinedSandboxMode::ALL.len(),
        2,
        "B41 只构造两种 confined mode"
    );
    let mut bodies: Vec<String> = Vec::new();
    for mode in ConfinedSandboxMode::ALL {
        let error = SandboxUnavailableError::new(mode);
        assert_eq!(error.code(), SandboxErrorCode::SandboxUnavailable);
        let head = format!("sandbox mode \"{}\" ", mode.as_str());
        assert_eq!(
            error.message(),
            format!("{head}{UNAVAILABLE_BODY}"),
            "{mode} 的消息逐字"
        );
        assert!(error
            .message()
            .contains("refusing to run the command unconfined"));
        assert!(error.message().contains("bubblewrap"));
        assert!(error.message().contains("sandbox-exec"));
        bodies.push(
            error
                .message()
                .strip_prefix(&head)
                .expect("消息以模式值开头")
                .to_string(),
        );
    }
    assert_eq!(bodies.len(), 2, "两种 confined mode 各一条");
    assert!(
        bodies.iter().all(|body| body == &bodies[0]),
        "两份消息除模式值外相同"
    );

    // ② 带 runner 失败明细的形态：末尾接 Runner failure: <detail>。
    let with_detail = SandboxUnavailableError::with_detail(
        ConfinedSandboxMode::ReadOnly,
        "bwrap: no permissions",
    );
    assert_eq!(
        with_detail.message(),
        format!(
            "sandbox mode \"read-only\" {UNAVAILABLE_BODY} Runner failure: bwrap: no permissions"
        )
    );

    // ③ 接缝侧：替身 provider 的 describe 走默认实现（Ok(None)），confine 失败面带同一个码与消息。
    let provider: Rc<dyn SandboxProvider> = Rc::new(StubSandbox);
    assert_eq!(
        provider.describe(None).expect("默认 describe 不失败"),
        None,
        "describe 的默认实现回 Ok(None)"
    );
    let policy = confined_policy(ConfinedSandboxMode::ReadOnly, "/workspace", None);
    let fault = provider
        .confine(&strings(&["/bin/true"]), &policy, None)
        .expect_err("没有后端 ⇒ fail-closed");
    assert_eq!(fault.code, SandboxErrorCode::SandboxUnavailable);
    assert_eq!(
        fault.message,
        format!("sandbox mode \"read-only\" {UNAVAILABLE_BODY}")
    );
}

// ---- P107-B42：升级梯子 + validateEscalationArgs 三条（判法：表断言 + 码 + 消息）----

#[test]
fn p107_b42_escalation_ladder() {
    // ① 梯子逐格：read-only → [workspace-write, danger-full-access]；workspace-write → [danger-full-access]。
    assert_eq!(
        WIDER_MODES.len(),
        2,
        "梯子只有两格（danger-full-access 无可升级）"
    );
    assert_eq!(
        wider_modes(SandboxMode::ReadOnly),
        &[SandboxMode::WorkspaceWrite, SandboxMode::DangerFullAccess][..]
    );
    assert_eq!(
        wider_modes(SandboxMode::WorkspaceWrite),
        &[SandboxMode::DangerFullAccess][..]
    );
    assert!(
        wider_modes(SandboxMode::DangerFullAccess).is_empty(),
        "最宽档没有更宽的目标"
    );
    assert_eq!(WIDER_MODES[0].0, SandboxMode::ReadOnly);
    assert_eq!(WIDER_MODES[1].0, SandboxMode::WorkspaceWrite);

    // ② 三条消息逐字 + 码恒 SANDBOX_ESCALATION_INVALID_ARGUMENT。
    let missing_justification = validate_escalation_args(Some("workspace-write"), None)
        .expect_err("给了 sandbox_permissions 没给 justification");
    assert_eq!(
        missing_justification.code(),
        SandboxErrorCode::SandboxEscalationInvalidArgument
    );
    assert_eq!(
        missing_justification.message(),
        "invalid escalation: sandbox_permissions requires a justification"
    );

    let orphan_justification = validate_escalation_args(None, Some("because the build needs it"))
        .expect_err("给了 justification 没给 sandbox_permissions");
    assert_eq!(
        orphan_justification.message(),
        "invalid escalation: justification is only valid together with sandbox_permissions"
    );

    let blank_justification = validate_escalation_args(Some("workspace-write"), Some("   "))
        .expect_err("空 justification 不成句");
    assert_eq!(
        blank_justification.message(),
        "invalid justification: expected a non-empty sentence"
    );

    // ③ 合法组合（都不给 / 成对给且非空）放行。
    assert!(validate_escalation_args(None, None).is_ok());
    assert!(validate_escalation_args(Some("workspace-write"), Some("写构建缓存")).is_ok());
}

// ---- P107-B43：三条模型可见文案 + ESCALATION_SCHEMA_FIELDS 三族（判法：字符串逐字）----

#[test]
fn p107_b43_escalation_markers() {
    // ① 拒绝标记：三档 mode 各一条，逐字。
    for mode in SandboxMode::ALL {
        assert_eq!(
            sandbox_denial_marker(mode),
            format!("[sandbox: file access denied under {} mode]", mode.as_str()),
            "{mode} 的拒绝标记逐字"
        );
    }

    // ② 三种 subject × 升级提示 / 参数描述，逐字。
    for subject in ["command", "operation", "program"] {
        assert_eq!(
            escalation_hint_marker(subject),
            format!(
                "[sandbox: escalation available — retry this exact {subject} once with sandbox_permissions (the narrowest wider mode that suffices) + justification; the approval prompt asks the user]"
            )
        );
        assert_eq!(
            sandbox_permissions_description(subject),
            format!(
                "The narrowest wider sandbox mode for a one-shot retry of the exact {subject} the sandbox just denied; the retry asks the user for approval."
            )
        );
    }

    // ③ 三族 schema 字段：族名 + 闭集 enum（恒为 ESCALATION_TARGETS）+ 两条描述逐字。
    assert_eq!(ESCALATION_SCHEMA_FIELDS.len(), 3);
    assert_eq!(
        ESCALATION_SCHEMA_FIELDS.map(|fields| fields.family),
        ["command", "operation", "program"]
    );
    assert_eq!(
        ESCALATION_SCHEMA_FIELDS.map(|fields| fields.subject),
        ["command", "operation", "program"]
    );
    for fields in ESCALATION_SCHEMA_FIELDS {
        assert_eq!(
            fields.targets, ESCALATION_TARGETS,
            "{} 族的 enum 是闭集升级目标",
            fields.family
        );
    }

    let EscalationSchemaFields {
        sandbox_permissions_description: command_permissions,
        justification_description: command_justification,
        ..
    } = ESCALATION_SCHEMA_FIELDS[0];
    assert_eq!(
        command_permissions,
        sandbox_permissions_description("command")
    );
    assert_eq!(
        command_justification,
        "Required with sandbox_permissions: one sentence for the user explaining why this exact command needs the wider access. Use the language of the user’s current request."
    );

    let EscalationSchemaFields {
        sandbox_permissions_description: operation_permissions,
        justification_description: operation_justification,
        ..
    } = ESCALATION_SCHEMA_FIELDS[1];
    assert_eq!(
        operation_permissions,
        sandbox_permissions_description("operation")
    );
    assert_eq!(
        operation_justification,
        "Required with sandbox_permissions: one sentence for the user explaining why this exact file operation needs the wider access. Use the language of the user’s current request."
    );

    let EscalationSchemaFields {
        sandbox_permissions_description: program_permissions,
        justification_description: program_justification,
        ..
    } = ESCALATION_SCHEMA_FIELDS[2];
    assert_eq!(
        program_permissions,
        "Wider sandbox mode for this complete program execution; requires justification and approval."
    );
    assert_eq!(
        program_justification,
        "Reason this complete program needs wider access, shown to the user for approval. Use the language of the user’s current request."
    );
}

// ---- P107-B44：bwrapProfileArgs + bwrap 的两张表（判法：argv 序列）----

/// bwrap 的基础四件（恒在的那一段）。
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

#[test]
fn p107_b44_bwrap_profile() {
    let root = scratch("b44");
    let workspace = dir_under(&root, "workspace");
    let extra = dir_under(&root, "extra");

    // ① read-only：只有基础段（不消费追加根，也不校验它）。
    let missing = root.join("missing").to_string_lossy().into_owned();
    let read_only = confined_policy(
        ConfinedSandboxMode::ReadOnly,
        &workspace,
        Some(strings(&[&missing])),
    );
    assert_eq!(
        bwrap_profile_args(&read_only).expect("read-only 不校验追加根"),
        strings(&BWRAP_BASE),
        "read-only 的 profile 就是基础段"
    );

    // ② workspace-write：基础段 + --tmpfs /tmp + 每个 root 的 --bind <root> <root>。
    let write = confined_policy(
        ConfinedSandboxMode::WorkspaceWrite,
        &workspace,
        Some(strings(&[&extra])),
    );
    let roots = workspace_writable_roots(&write.execution_policy()).expect("两条根都合法");
    let mut expected = strings(&BWRAP_BASE);
    expected.push("--tmpfs".to_string());
    expected.push("/tmp".to_string());
    for root_path in &roots {
        expected.push("--bind".to_string());
        expected.push(root_path.clone());
        expected.push(root_path.clone());
    }
    assert_eq!(
        bwrap_profile_args(&write).expect("两条根都合法"),
        expected,
        "workspace-write 追加临时 /tmp 与各 root 的可写绑定"
    );
    assert!(roots.len() >= 2, "workspace 根与追加根各一条：{roots:?}");

    // ③ 坏追加根 ⇒ 拒（码 SANDBOX_INVALID_ROOT，消息点名被拒的拼写）。
    let bad = confined_policy(
        ConfinedSandboxMode::WorkspaceWrite,
        &workspace,
        Some(strings(&[&missing])),
    );
    let error = bwrap_profile_args(&bad).expect_err("坏追加根要拒");
    assert_eq!(error.code(), SandboxErrorCode::SandboxInvalidRoot);
    assert!(
        error.message().starts_with(&format!(
            "Invalid additional writable directory \"{missing}\": cannot read the directory: "
        )),
        "拒的消息形状逐字：{}",
        error.message()
    );

    // ④ 方言表与失败规则表（bwrap 档）：方言一条；规则一条、无退出码门、致命签名 bwrap: 、无信息行。
    assert_eq!(BWRAP_DENIAL_SIGNATURES, ["read-only file system"]);
    assert_eq!(
        BWRAP_RUNNER_FAILURE_RULES.len(),
        1,
        "bwrap 只有一条失败规则"
    );
    let rule = &BWRAP_RUNNER_FAILURE_RULES[0];
    assert_eq!(
        rule.allowed_exit_codes, None,
        "bwrap 不为自己的失败保留退出码"
    );
    assert_eq!(rule.fatal_signatures, strings(&["bwrap: "]));
    assert_eq!(rule.informational_lines, None);
}

// ---- 覆盖债补的辅助断言（不是账本行）：准备 / 升级错误的码域与 SandboxFault 转码 ----

#[test]
fn p107_fault_conversion_and_error_code_domains() {
    // ① SandboxPreparationError：码域 2 个（上游 SandboxPreparationErrorCode 2 值），code() / message()
    //    齐备，转成 SandboxFault 后码与消息都不丢。
    for code in [
        SandboxErrorCode::SandboxPreparationFailed,
        SandboxErrorCode::SandboxInvalidTempRoot,
    ] {
        let message = "sandbox-local: could not prepare a private temp directory";
        let error = SandboxPreparationError::new(code, message);
        assert_eq!(error.code(), code);
        assert_eq!(error.message(), message);
        assert_eq!(error.to_string(), message, "Display 就是消息");
        let fault = SandboxFault::from(error.clone());
        assert_eq!(fault.code, code, "转 SandboxFault 后码不变");
        assert_eq!(fault.message, error.message());
    }

    // ② SandboxEscalationError：码域 4 个升级码（上游 SandboxEscalationErrorCode 4 值），同上。
    for code in [
        SandboxErrorCode::SandboxEscalationInvalidArgument,
        SandboxErrorCode::SandboxEscalationUnavailable,
        SandboxErrorCode::SandboxEscalationRejected,
        SandboxErrorCode::SandboxEscalationCancelled,
    ] {
        let message = "the user rejected escalating this command to \"workspace-write\"";
        let error = SandboxEscalationError::new(code, message);
        assert_eq!(error.code(), code);
        assert_eq!(error.message(), message);
        assert_eq!(error.to_string(), message, "Display 就是消息");
        let fault = SandboxFault::from(error.clone());
        assert_eq!(fault.code, code, "转 SandboxFault 后码不变");
        assert_eq!(fault.message, error.message());
    }

    // ③ 另外两个错误类型的 From 也在同一条链上（码不丢）：错误面四个类型都能进 SandboxFault。
    let root = SandboxInvalidRootError::new("/x", "expected an existing directory", None);
    let fault = SandboxFault::from(root.clone());
    assert_eq!(fault.code, SandboxErrorCode::SandboxInvalidRoot);
    assert_eq!(fault.message, root.message());

    let unavailable = SandboxUnavailableError::new(ConfinedSandboxMode::ReadOnly);
    let fault = SandboxFault::from(unavailable.clone());
    assert_eq!(fault.code, SandboxErrorCode::SandboxUnavailable);
    assert_eq!(fault.message, unavailable.message());

    // ④ 相对拼写的追加根走的是「相对变体」那一支（roots.rs 的 `!Path::is_absolute` 分支）：拼写用
    //    `src` —— 它在**测试进程自己的 cwd**（cargo 起集成测试时 cwd = 包根 `crates/dsh-core`）下真实
    //    存在，所以 `canonicalize` 一定成功、绝不会落到「cannot read the directory」那支；整句按
    //    `canonical_path("src")` 拼出来比等值，尾句单独再钉一次（把相对变体那一支删掉这条就会红）。
    let physical = canonical_path("src");
    assert!(
        Path::new(&physical).is_absolute(),
        "相对拼写 src 必须能解析成绝对物理路径（否则这条用例测的是 cannot read 那一支）：{physical}"
    );
    let policy = execution_policy(
        SandboxMode::WorkspaceWrite,
        "/workspace",
        Some(strings(&["src"])),
    );
    let error = workspace_writable_roots(&policy)
        .expect_err("相对拼写一律拒（方案 §6.6 的拼写 == canonical）");
    assert_eq!(error.code(), SandboxErrorCode::SandboxInvalidRoot);
    assert_eq!(error.path(), "src", "被拒的是调用方拼写");
    assert_eq!(
        error.message(),
        format!(
            "Invalid additional writable directory \"src\": use the physical directory path \"{physical}\"; relative grants are not accepted"
        ),
        "整句等值：相对变体那句（既不是 cannot read 那支，也不是 symlinked 那句）"
    );
    assert!(
        error
            .message()
            .ends_with("relative grants are not accepted"),
        "尾句钉死：{}",
        error.message()
    );
}
