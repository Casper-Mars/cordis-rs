//! P1-07 / T4 的 9 条具名用例（`docs/parity-p1.md` §9.7 的 **P107-B45…B53**；用例名逐字）。
//!
//! | 用例 | 账本行 | 判据 |
//! |---|---|---|
//! | [`p107_b45_platform_chain`] | P107-B45 | 平台链：`linux` ⇒ `[bwrap]`、`macos` ⇒ `[seatbelt]`、其余（含 `windows`）⇒ 空；单候选选中**不探针**；选择只缓存一次；+ I8 的源码断言（只扫代码行、注释跳过；表完备性运行期互比；不碰进程 / 文件系统 API、不 `use` 服务模块） |
//! | [`p107_b46_unavailable_fails_closed`] | P107-B46 | 无可用后端 ⇒ `confine` 回 `SANDBOX_UNAVAILABLE`，**绝不**返回未约束 argv（两种 confined mode 各一次） |
//! | [`p107_b47_confine_result`] | P107-B47 | 一条完整 argv（runner + profile + `--` + 调用方 argv）+ 四个字段；坏追加根在返回 argv 之前就被拒 |
//! | [`p107_b48_canonical_and_describe`] | P107-B48 | `confine` 先 canonical 化 `workspace_root`（符号链 root 被规范化）；`describe` 的五个分支 |
//! | [`p107_b49_seatbelt_profile`] | P107-B49 | SBPL 文本 / argv（有 / 无 roots 两条）逐字：`sandbox-exec -p <profile> --` |
//! | [`p107_b50_denial_and_failure_tables`] | P107-B50 | 方言表与失败规则表五档（bwrap / landlock / seatbelt / windows-acl / runnerCommand） |
//! | [`p107_b51_sandbox_local_config`] | P107-B51 | 配置三键缺省 + 四条校验（消息逐字）+ 插件加载失败 / 服务 provide |
//! | [`p107_b52_runner_command_override`] | P107-B52 | `runnerCommand` 覆写：不探针、enforcement `Full`、argv = runnerCommand + bwrap profile + `--`、失败规则 = 配置签名 |
//! | [`p107_b53_enforcement_table`] | P107-B53 | 静态 enforcement 表四格：bwrap / landlock / seatbelt = `Full`、windows-acl = `Partial` |
//!
//! 判法口径（方案 §9.5）：argv / SBPL 文本 / 配置消息逐字比；canonical 与临时目录按「canonical 后的拼写」
//! 比，不假设宿主上 `/tmp` 一定是某个物理路径。

mod support;

use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_core::{Context, CordisError, ErrorCode, Plugin};
use dsh_core::sandbox::{
    canonical_path, classify_runner_failure, writable_roots, ConfinedArgv, ConfinedSandboxMode,
    RunnerFailureRule, SandboxBackendDescription, SandboxEnforcement, SandboxErrorCode,
    SandboxPolicy, SandboxProvider, SandboxRunner, SandboxUnavailableError,
    BWRAP_DENIAL_SIGNATURES, BWRAP_RUNNER_FAILURE_RULES, SANDBOX,
};
use dsh_core::sandbox_local::{
    denial_signatures, platform_chain, runner_failure_rules, seatbelt_profile_args,
    static_enforcement, LocalSandboxConfig, LocalSandboxProvider, SandboxLocalPlugin,
    ERR_COMMAND_WITHOUT_SIGNATURES, ERR_PROBE_TIMEOUT, ERR_SIGNATURES_WITHOUT_COMMAND,
    ERR_SIGNATURE_SHAPE, LANDLOCK_RUNNER_FAILURE_RULES, PLUGIN_NAME,
    RUNNER_COMMAND_DENIAL_SIGNATURES, SEATBELT_RUNNER_FAILURE_RULES,
    WINDOWS_ACL_RUNNER_FAILURE_RULES,
};
use serde_json::json;
use support::runtime::block_on;

/// 每个用例一个独立的临时根（用例名 + 进程 id；并行跑也不撞；上一次失败留下的残渣先清掉）。
fn scratch(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("dsh-core-p107-sl-{tag}-{}", std::process::id()));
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

/// 一列 `String`。
fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

/// 一份围栏策略（`mode` 是 2 值闭集；`session_id` 缺省 `None`）。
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

/// 一份静态描述。
fn description(
    runner: SandboxRunner,
    enforcement: SandboxEnforcement,
) -> SandboxBackendDescription {
    SandboxBackendDescription {
        runner,
        enforcement,
    }
}

/// 缺省配置 + 注入平台名的后端。
fn provider_for(platform: &str) -> LocalSandboxProvider {
    LocalSandboxProvider::new_with_platform(LocalSandboxConfig::default(), platform)
        .expect("a default-config provider")
}

/// bwrap 的基础段（§6.6：5 个开关 / 9 个 token，恒在）。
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

/// Seatbelt 的基础四式（§6.6 逐字；没有可写根时整个 SBPL 就是它）。
const SEATBELT_BASE_SBPL: &str =
    "(version 1) (allow default) (deny file-write*) (allow file-write* (literal \"/dev/null\"))";

/// `sandbox_local` 的源文件（`include_str!` 编译期读入；断言只扫**代码行**，注释行跳过）。
///
/// **新增 `src/sandbox_local/` 源文件必须同步此表**。漏改数组不再是静默漏检：
/// [`assert_source_table_is_exhaustive`] 会在运行期拿 `read_dir(src/sandbox_local)` 的 `.rs` 文件集合与本表
/// 的 name 集合互比，不等即红。
///
/// 注：断言跳过注释行，但 `scripts/check-deps.sh` 第 6 条对 `src/sandbox_local/` 没有白名单（`src/sandbox/`
/// 才有），所以源文件注释里也别写被禁的两个模块路径字面量 —— 否则门禁会先红。
const SANDBOX_LOCAL_SOURCES: [(&str, &str); 2] = [
    ("mod.rs", include_str!("../src/sandbox_local/mod.rs")),
    (
        "profiles.rs",
        include_str!("../src/sandbox_local/profiles.rs"),
    ),
];

/// I8 / I4 的源码断言名单（方案 §8）：一个都不许在 `sandbox_local` 的正文里出现。
const FORBIDDEN_SOURCE_MARKERS: [&str; 14] = [
    "std::process",
    "std::fs",
    "crate::fs",
    "crate::fs_local",
    "crate::fs_sandbox",
    "crate::fs_patch",
    "crate::tools",
    "crate::system_prompt",
    "crate::session_projection",
    "crate::session_store",
    "crate::session_data",
    "crate::agent",
    "crate::llm",
    "crate::sandbox_policy",
];

/// I8 / I4 源码断言的表完备性校验（运行期）：`src/sandbox_local/` 下的 `.rs` 文件集合必须与
/// [`SANDBOX_LOCAL_SOURCES`] 的 name 集合**逐项相等**。
///
/// 为什么要有这一条：`SANDBOX_LOCAL_SOURCES` 是 `include_str!` 的定长数组，将来目录里多一个 `.rs` 而忘了
/// 改数组时，源码断言会**静默漏检**那个文件 —— 这里把「漏检」变成 `assert!` 红。
fn assert_source_table_is_exhaustive() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("sandbox_local");
    let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
        .expect("src/sandbox_local is readable")
        .map(|entry| {
            entry
                .expect("a directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.ends_with(".rs"))
        .collect();
    on_disk.sort();
    let mut listed: Vec<String> = SANDBOX_LOCAL_SOURCES
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect();
    listed.sort();
    assert_eq!(
        listed, on_disk,
        "SANDBOX_LOCAL_SOURCES must list every src/sandbox_local/*.rs file (no silent gaps in the I8 source assertion)"
    );
}

/// 一行源码的**代码部分**：`//` 起头与行尾注释都跳过（模块正文没有含 `//` 的字符串字面量，朴素切分即可）。
fn code_part(line: &str) -> &str {
    line.split("//").next().unwrap_or("")
}

// ---- P107-B45：平台链选择（判法：选中结果 / Unavailable）+ I8 的源码断言 ----

#[test]
fn p107_b45_platform_chain() {
    // ① 平台链表逐格：linux ⇒ [bwrap]、macos ⇒ [seatbelt]、其余（含 windows）⇒ 空。
    assert_eq!(
        platform_chain("linux"),
        [SandboxRunner::Bwrap].as_slice(),
        "linux 的链只有 bwrap（landlock 不落，E5）"
    );
    assert_eq!(
        platform_chain("macos"),
        [SandboxRunner::Seatbelt].as_slice(),
        "macos 的链只有 seatbelt"
    );
    assert!(
        platform_chain("windows").is_empty(),
        "windows 的链是空的（Windows ACL 不落，E6）"
    );
    assert!(
        platform_chain("freebsd").is_empty(),
        "未知平台没有链（按平台、不猜）"
    );

    let root = scratch("b45");
    let workspace = dir_under(&root, "workspace");
    let policy = confined_policy(ConfinedSandboxMode::ReadOnly, &workspace, None);
    let caller = strings(&["echo", "hi"]);

    // ② linux：单候选直接选中（**不探针** —— 本机 / CI 容器没有 bwrap 也照样给出 bwrap argv）。
    let linux = provider_for("linux");
    assert_eq!(
        linux.describe(None).expect("describe is infallible"),
        Some(description(SandboxRunner::Bwrap, SandboxEnforcement::Full)),
        "未选且链长 1 ⇒ describe 直接报 bwrap / Full"
    );
    let confined = linux
        .confine(&caller, &policy, None)
        .expect("a single-candidate chain is selected without probing");
    assert_eq!(confined.argv[0], "bwrap", "linux 的 argv[0] 是 bwrap");
    assert_eq!(
        confined.enforcement,
        SandboxEnforcement::Full,
        "bwrap 的静态 enforcement 是 full"
    );

    // ③ 选择结果只缓存一次：同一 provider 重复 confine 结果一致；选中之后 describe 仍是同一份。
    let again = linux.confine(&caller, &policy, None).expect("cached");
    assert_eq!(confined, again, "the chain verdict is cached and stable");
    assert_eq!(
        linux.describe(None).expect("describe"),
        Some(description(SandboxRunner::Bwrap, SandboxEnforcement::Full))
    );

    // ④ macos：单候选直接选中，argv[0] 是 sandbox-exec。
    let macos = provider_for("macos");
    let seatbelt = macos
        .confine(&caller, &policy, None)
        .expect("macos selects seatbelt without probing");
    assert_eq!(seatbelt.argv[0], "sandbox-exec");
    assert_eq!(
        macos.describe(None).expect("describe"),
        Some(description(
            SandboxRunner::Seatbelt,
            SandboxEnforcement::Full
        ))
    );

    // ⑤ windows / 未知平台：空链 ⇒ describe None（confine 的 fail-closed 在 B46）。
    assert_eq!(
        provider_for("windows").describe(None).expect("describe"),
        None
    );
    assert_eq!(
        provider_for("freebsd").describe(None).expect("describe"),
        None
    );

    // ⑥ 接缝侧：本地后端可以当 `Rc<dyn SandboxProvider>` 用。
    let boxed: Rc<dyn SandboxProvider> = Rc::new(provider_for("linux"));
    let via_trait = boxed
        .confine(&caller, &policy, None)
        .expect("the trait object wraps like the concrete provider");
    assert_eq!(via_trait.argv[0], "bwrap");

    // ⑦ I8 / I4 的源码断言（方案 §8）：sandbox_local 的**代码行**不碰进程 API（P1 不 spawn）、不碰文件
    //    系统 API、不 `use` 任何 fs* 模块与服务模块。注释行（`//`、`///`、`//!`）与行尾注释跳过 —— 文档里
    //    说明「不碰什么」不算代码命中；判据本身（14 个禁词）一个字没放宽。
    assert_source_table_is_exhaustive();
    for (name, source) in SANDBOX_LOCAL_SOURCES {
        for (index, line) in source.lines().enumerate() {
            let code = code_part(line);
            if code.trim().is_empty() {
                continue;
            }
            for marker in FORBIDDEN_SOURCE_MARKERS {
                assert!(
                    !code.contains(marker),
                    "{name}:{} code must not contain {marker} (I4 / I8): {code}",
                    index + 1
                );
            }
        }
    }
}

// ---- P107-B46：无可用后端 ⇒ confine 回 SANDBOX_UNAVAILABLE（不返回未约束 argv） ----

#[test]
fn p107_b46_unavailable_fails_closed() {
    let root = scratch("b46");
    let workspace = dir_under(&root, "workspace");
    let caller = strings(&["bash", "-c", "echo hi"]);

    for platform in ["windows", "freebsd"] {
        let provider = provider_for(platform);
        for mode in ConfinedSandboxMode::ALL {
            let policy = confined_policy(mode, &workspace, None);
            let fault = provider
                .confine(&caller, &policy, None)
                .expect_err("no backend must fail closed, never return an unconfined argv");
            assert_eq!(
                fault.code,
                SandboxErrorCode::SandboxUnavailable,
                "{platform} / {mode}: the code is SANDBOX_UNAVAILABLE"
            );
            assert_eq!(
                fault.message,
                SandboxUnavailableError::new(mode).message(),
                "{platform} / {mode}: the message is the verbatim unavailable text"
            );
            assert!(
                fault
                    .message
                    .contains("refusing to run the command unconfined"),
                "the message says the command will not run unconfined"
            );
        }
        // Unavailable 也缓存：第二次仍 fail-closed，describe 仍 None。
        assert_eq!(provider.describe(None).expect("describe"), None);
        assert!(
            provider
                .confine(
                    &caller,
                    &confined_policy(ConfinedSandboxMode::ReadOnly, &workspace, None),
                    None
                )
                .is_err(),
            "a cached unavailable verdict stays fail-closed"
        );
    }
}

// ---- P107-B47：confine 结果（argv + 四个字段） ----

#[test]
fn p107_b47_confine_result() {
    let root = scratch("b47");
    let workspace = dir_under(&root, "workspace");
    let canonical_workspace = canonical_path(&workspace);
    let caller = strings(&["bash", "-c", "echo hello"]);
    let provider = provider_for("linux");

    // ① workspace-write：基础段 + --tmpfs /tmp + 每个 root 的 --bind + -- 分隔符 + 调用方 argv。
    let policy = confined_policy(ConfinedSandboxMode::WorkspaceWrite, &workspace, None);
    let confined: ConfinedArgv = provider
        .confine(&caller, &policy, None)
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
        "echo hello",
    ]));
    assert_eq!(confined.argv, expected, "the full argv sequence is literal");
    assert_eq!(
        confined.enforcement,
        SandboxEnforcement::Full,
        "bwrap claims full enforcement"
    );
    assert_eq!(
        confined.denial_signatures,
        strings(&["read-only file system"]),
        "the denial dialect is bwrap's"
    );
    assert_eq!(
        confined.runner_failure_rules,
        BWRAP_RUNNER_FAILURE_RULES.clone(),
        "the failure rule table is bwrap's"
    );

    // ② read-only：基础段里没有 --tmpfs / --bind。
    let read_only = confined_policy(ConfinedSandboxMode::ReadOnly, &workspace, None);
    let confined_ro = provider
        .confine(&caller, &read_only, None)
        .expect("bwrap argv for read-only");
    let mut expected_ro = vec!["bwrap".to_string()];
    expected_ro.extend(strings(&BWRAP_BASE));
    expected_ro.extend(strings(&["--", "bash", "-c", "echo hello"]));
    assert_eq!(confined_ro.argv, expected_ro);
    assert_eq!(confined_ro.enforcement, SandboxEnforcement::Full);

    // ③ 坏追加根（不存在）：在返回任何 argv 之前就被拒（§7.5：不返回 argv）。
    let missing = root.join("not-there").to_string_lossy().into_owned();
    let bad_policy = confined_policy(
        ConfinedSandboxMode::WorkspaceWrite,
        &workspace,
        Some(vec![missing.clone()]),
    );
    let fault = provider
        .confine(&caller, &bad_policy, None)
        .expect_err("a missing extra root is refused before any argv is returned");
    assert_eq!(fault.code, SandboxErrorCode::SandboxInvalidRoot);
    assert!(
        fault.message.starts_with(&format!(
            "Invalid additional writable directory {missing:?}: cannot read the directory: "
        )),
        "unexpected refusal message: {}",
        fault.message
    );
}

// ---- P107-B48：confine 先 canonical 化 workspaceRoot；describe 的五个分支 ----

#[test]
fn p107_b48_canonical_and_describe() {
    let root = scratch("b48");
    let workspace = dir_under(&root, "workspace");
    let caller = strings(&["bash", "-c", "echo hi"]);
    let read_only = confined_policy(ConfinedSandboxMode::ReadOnly, &workspace, None);

    // ① canonical：符号链拼写的 workspace_root 在 argv 里变成物理路径（workspace-write 的 --bind 可见）。
    #[cfg(unix)]
    {
        let real = dir_under(&root, "real-workspace");
        let link = root.join("link-workspace");
        std::os::unix::fs::symlink(&real, &link).expect("a symlink to the workspace root");
        let link_spelling = link.to_string_lossy().into_owned();
        let canonical_real = canonical_path(&real);
        let policy = confined_policy(ConfinedSandboxMode::WorkspaceWrite, &link_spelling, None);
        let confined = provider_for("linux")
            .confine(&caller, &policy, None)
            .expect("bwrap argv for a symlinked workspace root");
        let mut expected = vec!["bwrap".to_string()];
        expected.extend(strings(&BWRAP_BASE));
        expected.extend(strings(&[
            "--tmpfs",
            "/tmp",
            "--bind",
            canonical_real.as_str(),
            canonical_real.as_str(),
            "--",
            "bash",
            "-c",
            "echo hi",
        ]));
        assert_eq!(
            confined.argv, expected,
            "confine canonicalizes workspace_root before building the profile"
        );
        assert!(
            !confined.argv.iter().any(|token| token == &link_spelling),
            "the symlink spelling never reaches the argv"
        );
    }

    // ② describe 分支一：配了 runnerCommand ⇒ None（操作者的 runner 没有内置身份）。
    let override_provider = LocalSandboxProvider::new_with_platform(
        LocalSandboxConfig {
            runner_command: strings(&["my-runner"]),
            runner_failure_signatures: strings(&["my-runner: "]),
            probe_timeout_ms: 5_000,
        },
        "linux",
    )
    .expect("a valid override provider");
    assert_eq!(
        override_provider.describe(None).expect("describe"),
        None,
        "runnerCommand ⇒ None"
    );

    // ③ describe 分支二：Unavailable ⇒ None。
    assert_eq!(
        provider_for("windows").describe(None).expect("describe"),
        None,
        "unavailable ⇒ None"
    );

    // ④ describe 分支三：已选 ⇒ Some（confine 之后仍是同一份静态描述）。
    let linux = provider_for("linux");
    linux
        .confine(&caller, &read_only, None)
        .expect("a confining call selects bwrap");
    assert_eq!(
        linux.describe(None).expect("describe"),
        Some(description(SandboxRunner::Bwrap, SandboxEnforcement::Full)),
        "selected ⇒ Some"
    );

    // ⑤ describe 分支四：未选且链长 1 ⇒ Some（没有 confine 过也报静态事实）。
    assert_eq!(
        provider_for("linux").describe(None).expect("describe"),
        Some(description(SandboxRunner::Bwrap, SandboxEnforcement::Full)),
        "unselected, chain length 1 ⇒ Some"
    );
    assert_eq!(
        provider_for("macos").describe(None).expect("describe"),
        Some(description(
            SandboxRunner::Seatbelt,
            SandboxEnforcement::Full
        )),
        "unselected, chain length 1 ⇒ Some (macos)"
    );

    // ⑥ describe 分支五：未选且链长 ≠ 1（空链）⇒ None。
    assert_eq!(
        provider_for("freebsd").describe(None).expect("describe"),
        None,
        "unselected, chain length 0 ⇒ None"
    );
}

// ---- P107-B49：Seatbelt profile 文本与 argv（有 / 无 roots 两条） ----

#[test]
fn p107_b49_seatbelt_profile() {
    let root = scratch("b49");
    let workspace = dir_under(&root, "workspace");
    let caller = strings(&["bash", "-c", "echo hi"]);

    // ① read-only（没有可写根）：SBPL 就是基础四式；argv = sandbox-exec -p <profile> -- <argv>。
    let read_only = confined_policy(ConfinedSandboxMode::ReadOnly, &workspace, None);
    let args = seatbelt_profile_args(&read_only).expect("seatbelt args for read-only");
    assert_eq!(
        args,
        strings(&["-p", SEATBELT_BASE_SBPL]),
        "read-only SBPL is the four base forms, literally"
    );
    let confined_ro = provider_for("macos")
        .confine(&caller, &read_only, None)
        .expect("seatbelt argv for read-only");
    assert_eq!(
        confined_ro.argv,
        strings(&[
            "sandbox-exec",
            "-p",
            SEATBELT_BASE_SBPL,
            "--",
            "bash",
            "-c",
            "echo hi"
        ]),
        "argv = sandbox-exec -p <profile> -- <argv>"
    );

    // ② workspace-write（有可写根）：追加一条 (allow file-write* (subpath …) …)，根来自 writable_roots。
    let write_policy = confined_policy(ConfinedSandboxMode::WorkspaceWrite, &workspace, None);
    let roots = writable_roots(&write_policy.execution_policy()).expect("the writable roots");
    let canonical_workspace = canonical_path(&workspace);
    assert!(
        roots.contains(&canonical_workspace),
        "the workspace root is one of the Seatbelt grants: {roots:?}"
    );
    let grants: Vec<String> = roots
        .iter()
        .map(|root| format!("(subpath \"{root}\")"))
        .collect();
    let expected_sbpl = format!(
        "{SEATBELT_BASE_SBPL} (allow file-write* {})",
        grants.join(" ")
    );
    let args = seatbelt_profile_args(&write_policy).expect("seatbelt args for workspace-write");
    assert_eq!(
        args,
        strings(&["-p", expected_sbpl.as_str()]),
        "workspace-write SBPL appends one subpath grant per writable root"
    );
    assert!(
        args[1].starts_with(SEATBELT_BASE_SBPL),
        "the four base forms come first"
    );
    let confined = provider_for("macos")
        .confine(&caller, &write_policy, None)
        .expect("seatbelt argv for workspace-write");
    assert_eq!(
        confined.argv,
        strings(&[
            "sandbox-exec",
            "-p",
            expected_sbpl.as_str(),
            "--",
            "bash",
            "-c",
            "echo hi"
        ])
    );
    assert_eq!(
        confined.denial_signatures,
        strings(&["operation not permitted"]),
        "the Seatbelt dialect is part of the same wrap"
    );
}

// ---- P107-B50：方言表与失败规则表（五档） ----

#[test]
fn p107_b50_denial_and_failure_tables() {
    // ① 方言表五档（§6.6 逐字；后两档不可路由但表内容照断言）。
    assert_eq!(
        denial_signatures(SandboxRunner::Bwrap).to_vec(),
        vec!["read-only file system"]
    );
    assert_eq!(
        denial_signatures(SandboxRunner::Bwrap),
        BWRAP_DENIAL_SIGNATURES.as_slice(),
        "the bwrap dialect is the seam's constant"
    );
    assert_eq!(
        denial_signatures(SandboxRunner::Landlock).to_vec(),
        vec!["permission denied"]
    );
    assert_eq!(
        denial_signatures(SandboxRunner::Seatbelt).to_vec(),
        vec!["operation not permitted"]
    );
    assert_eq!(
        denial_signatures(SandboxRunner::WindowsAcl).to_vec(),
        vec![
            "access is denied",
            "access to the path",
            "permission denied",
            "operation not permitted"
        ]
    );
    assert_eq!(
        RUNNER_COMMAND_DENIAL_SIGNATURES.to_vec(),
        vec!["read-only file system", "permission denied"]
    );

    // ② 失败规则表五档。
    let bwrap = runner_failure_rules(SandboxRunner::Bwrap);
    assert_eq!(bwrap, BWRAP_RUNNER_FAILURE_RULES.as_slice());
    assert_eq!(bwrap.len(), 1);
    assert_eq!(bwrap[0].allowed_exit_codes, None, "bwrap has no exit gate");
    assert_eq!(bwrap[0].fatal_signatures, vec!["bwrap: "]);
    assert_eq!(bwrap[0].informational_lines, None);

    let landlock = runner_failure_rules(SandboxRunner::Landlock);
    assert_eq!(landlock, LANDLOCK_RUNNER_FAILURE_RULES.as_slice());
    assert_eq!(landlock.len(), 1);
    assert_eq!(landlock[0].allowed_exit_codes, Some(vec![125]));
    assert_eq!(landlock[0].fatal_signatures, vec!["landlock-run: "]);
    assert_eq!(
        landlock[0].informational_lines,
        Some(vec![
            "landlock-run: partial enforcement (older Landlock ABI)".to_string()
        ])
    );

    let seatbelt = runner_failure_rules(SandboxRunner::Seatbelt);
    assert_eq!(seatbelt, SEATBELT_RUNNER_FAILURE_RULES.as_slice());
    assert_eq!(seatbelt.len(), 1);
    assert_eq!(seatbelt[0].allowed_exit_codes, None);
    assert_eq!(seatbelt[0].fatal_signatures, vec!["sandbox-exec: "]);
    assert_eq!(seatbelt[0].informational_lines, None);

    let windows = runner_failure_rules(SandboxRunner::WindowsAcl);
    assert_eq!(windows, WINDOWS_ACL_RUNNER_FAILURE_RULES.as_slice());
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].allowed_exit_codes, Some(vec![127]));
    assert_eq!(windows[0].fatal_signatures, vec!["windows-acl-run: "]);
    assert_eq!(windows[0].informational_lines, None);

    // ③ 表真的能被诊断函数吃：landlock 的信息行不是 runner 失败；退出码门 125 生效。
    assert_eq!(
        classify_runner_failure(
            Some(125),
            "landlock-run: partial enforcement (older Landlock ABI)\n",
            landlock
        ),
        None,
        "the informational line alone is not a runner failure"
    );
    assert_eq!(
        classify_runner_failure(Some(125), "landlock-run: unusable\n", landlock),
        Some("landlock-run: unusable".to_string())
    );
    assert_eq!(
        classify_runner_failure(Some(1), "landlock-run: unusable\n", landlock),
        None,
        "the exit-code gate admits only 125"
    );

    // ④ 落在 confine 结果上：bwrap / seatbelt / runnerCommand 三档各自带自己那套表。
    let root = scratch("b50");
    let workspace = dir_under(&root, "workspace");
    let caller = strings(&["bash", "-c", "echo hi"]);
    let read_only = confined_policy(ConfinedSandboxMode::ReadOnly, &workspace, None);

    let linux = provider_for("linux")
        .confine(&caller, &read_only, None)
        .expect("bwrap wrap");
    assert_eq!(linux.denial_signatures, strings(&["read-only file system"]));
    assert_eq!(linux.runner_failure_rules, bwrap.to_vec());

    let macos = provider_for("macos")
        .confine(&caller, &read_only, None)
        .expect("seatbelt wrap");
    assert_eq!(
        macos.denial_signatures,
        strings(&["operation not permitted"])
    );
    assert_eq!(macos.runner_failure_rules, seatbelt.to_vec());

    let override_provider = LocalSandboxProvider::new_with_platform(
        LocalSandboxConfig {
            runner_command: strings(&["my-runner"]),
            runner_failure_signatures: strings(&["my-runner: ", "denied by wrapper"]),
            probe_timeout_ms: 5_000,
        },
        "linux",
    )
    .expect("a valid override provider");
    let overridden = override_provider
        .confine(&caller, &read_only, None)
        .expect("runnerCommand wrap");
    assert_eq!(
        overridden.denial_signatures,
        strings(&["read-only file system", "permission denied"]),
        "the runnerCommand dialect is the two-string table"
    );
    assert_eq!(
        overridden.runner_failure_rules,
        vec![RunnerFailureRule {
            allowed_exit_codes: None,
            fatal_signatures: strings(&["my-runner: ", "denied by wrapper"]),
            informational_lines: None,
        }],
        "the runnerCommand failure rule is the configured signatures"
    );
}

// ---- P107-B51：配置三键缺省 + 四条校验（消息逐字）+ 插件加载 ----

/// 配置错误断言：码恒 `plugin.invalid`、消息逐字。
fn assert_config_error(result: Result<(), CordisError>, message: &str) {
    let error = result.expect_err("the config is refused");
    assert_eq!(
        error.code,
        ErrorCode::PluginInvalid,
        "the code is plugin.invalid"
    );
    assert_eq!(error.message, message, "the message is verbatim");
}

#[test]
fn p107_b51_sandbox_local_config() {
    // ① 三键缺省：[] / [] / 5000。
    assert_eq!(
        LocalSandboxConfig::default(),
        LocalSandboxConfig {
            runner_command: Vec::new(),
            runner_failure_signatures: Vec::new(),
            probe_timeout_ms: 5_000,
        }
    );
    assert_eq!(
        LocalSandboxConfig::from_value(&json!({})).expect("an empty object is all defaults"),
        LocalSandboxConfig::default()
    );
    assert_eq!(
        LocalSandboxConfig::from_value(&json!(null)).expect("null is no config"),
        LocalSandboxConfig::default()
    );
    assert_eq!(
        LocalSandboxConfig::from_value(&json!({ "probeTimeoutMs": 1234 }))
            .expect("a custom probe timeout")
            .probe_timeout_ms,
        1234
    );
    LocalSandboxConfig::default()
        .validate()
        .expect("the defaults are valid");

    // ② 校验四条，消息逐字（§6.6）。
    //  ① 有签名没命令。
    assert_config_error(
        LocalSandboxConfig {
            runner_command: Vec::new(),
            runner_failure_signatures: strings(&["bwrap: "]),
            probe_timeout_ms: 5_000,
        }
        .validate(),
        ERR_SIGNATURES_WITHOUT_COMMAND,
    );
    assert_eq!(
        ERR_SIGNATURES_WITHOUT_COMMAND,
        "sandbox-local: runnerFailureSignatures requires runnerCommand"
    );
    assert_eq!(
        LocalSandboxConfig::from_value(&json!({ "runnerFailureSignatures": ["bwrap: "] }))
            .expect_err("signatures without a runner are refused")
            .message,
        "sandbox-local: runnerFailureSignatures requires runnerCommand"
    );

    //  ② 有命令没签名。
    assert_config_error(
        LocalSandboxConfig {
            runner_command: strings(&["my-runner"]),
            runner_failure_signatures: Vec::new(),
            probe_timeout_ms: 5_000,
        }
        .validate(),
        ERR_COMMAND_WITHOUT_SIGNATURES,
    );
    assert_eq!(
        ERR_COMMAND_WITHOUT_SIGNATURES,
        "sandbox-local: runnerCommand requires at least one runnerFailureSignatures entry"
    );
    assert_eq!(
        LocalSandboxConfig::from_value(&json!({ "runnerCommand": ["my-runner"] }))
            .expect_err("a runner without signatures is refused")
            .message,
        "sandbox-local: runnerCommand requires at least one runnerFailureSignatures entry"
    );

    //  ③ 签名非空单行。
    for bad in ["", "   ", "two\nlines", "two\rlines"] {
        assert_config_error(
            LocalSandboxConfig {
                runner_command: strings(&["my-runner"]),
                runner_failure_signatures: vec![bad.to_string()],
                probe_timeout_ms: 5_000,
            }
            .validate(),
            ERR_SIGNATURE_SHAPE,
        );
    }
    assert_eq!(
        ERR_SIGNATURE_SHAPE,
        "sandbox-local: runnerFailureSignatures entries must be non-empty single-line strings"
    );
    assert_eq!(
        LocalSandboxConfig::from_value(&json!({
            "runnerCommand": ["my-runner"],
            "runnerFailureSignatures": ["fine: ", " "]
        }))
        .expect_err("a blank signature is refused")
        .message,
        "sandbox-local: runnerFailureSignatures entries must be non-empty single-line strings"
    );

    //  ④ probeTimeoutMs 正数（0 / 负数 / 小数 / 非数字都按 ④ 拒）。
    assert_config_error(
        LocalSandboxConfig {
            runner_command: Vec::new(),
            runner_failure_signatures: Vec::new(),
            probe_timeout_ms: 0,
        }
        .validate(),
        ERR_PROBE_TIMEOUT,
    );
    assert_eq!(
        ERR_PROBE_TIMEOUT,
        "sandbox-local: probeTimeoutMs must be a positive finite number"
    );
    for bad in [json!(0), json!(-1), json!(1.5), json!("5000")] {
        assert_eq!(
            LocalSandboxConfig::from_value(&json!({ "probeTimeoutMs": bad }))
                .expect_err("a non-positive timeout is refused")
                .message,
            "sandbox-local: probeTimeoutMs must be a positive finite number"
        );
    }

    // ③ 类型错（schema 层，消息点名配置键）。
    let type_error = LocalSandboxConfig::from_value(&json!({ "runnerCommand": "bwrap" }))
        .expect_err("a non-array runnerCommand is refused");
    assert_eq!(type_error.code, ErrorCode::PluginInvalid);
    assert!(
        type_error.message.contains("runnerCommand"),
        "the message names the key: {}",
        type_error.message
    );
    assert_eq!(
        LocalSandboxConfig::from_value(&json!([1, 2]))
            .expect_err("a non-object config is refused")
            .code,
        ErrorCode::PluginInvalid
    );

    // ④ 构造口同样校验（直接写结构体也拦得住）。
    assert_config_error(
        LocalSandboxProvider::new_with_platform(
            LocalSandboxConfig {
                runner_command: strings(&["my-runner"]),
                runner_failure_signatures: Vec::new(),
                probe_timeout_ms: 5_000,
            },
            "linux",
        )
        .map(|_| ()),
        ERR_COMMAND_WITHOUT_SIGNATURES,
    );

    // ⑤ 插件：非法配置 ⇒ 加载失败（plugin.invalid，消息逐字），服务不 provide。
    let root = Context::root();
    let fiber = root
        .plugin(
            SandboxLocalPlugin,
            json!({ "runnerFailureSignatures": ["wrapped: "] }),
        )
        .expect("the fiber spawns; the failure shows up in its settle result");
    let error = block_on(fiber.await_settled()).expect_err("invalid config fails the plugin load");
    assert_eq!(error.code, ErrorCode::PluginInvalid);
    assert_eq!(
        error.message,
        "sandbox-local: runnerFailureSignatures requires runnerCommand"
    );
    assert!(
        root.get(&SANDBOX).is_none(),
        "a failed plugin provides no sandbox service"
    );

    // ⑥ 插件：合法配置 ⇒ 服务 provide，名字是 sandbox-local，服务能 confine。
    assert_eq!(SandboxLocalPlugin.name(), "sandbox-local");
    assert_eq!(PLUGIN_NAME, "sandbox-local");
    let root = Context::root();
    let fiber = root
        .plugin(
            SandboxLocalPlugin,
            json!({
                "runnerCommand": ["fake-runner", "--flag"],
                "runnerFailureSignatures": ["fake-runner: "],
                "probeTimeoutMs": 1234
            }),
        )
        .expect("load sandbox-local");
    block_on(fiber.await_settled()).expect("sandbox-local active");
    let service = root.get(&SANDBOX).expect("the sandbox service is provided");
    let workspace = dir_under(&scratch("b51"), "workspace");
    let confined = service
        .confine(
            &strings(&["true"]),
            &confined_policy(ConfinedSandboxMode::ReadOnly, &workspace, None),
            None,
        )
        .expect("the service confines through the configured runner");
    assert_eq!(confined.argv[0], "fake-runner");
    assert_eq!(confined.enforcement, SandboxEnforcement::Full);
}

// ---- P107-B52：runnerCommand 覆写 ----

#[test]
fn p107_b52_runner_command_override() {
    let config = LocalSandboxConfig {
        runner_command: strings(&["my-runner", "--flag"]),
        runner_failure_signatures: strings(&["my-runner: ", "denied by wrapper"]),
        probe_timeout_ms: 5_000,
    };
    let root = scratch("b52");
    let workspace = dir_under(&root, "workspace");
    let canonical_workspace = canonical_path(&workspace);
    let caller = strings(&["bash", "-c", "echo hi"]);

    // ① windows（平台链是空的）上覆写照样工作 ⇒ 覆写不查平台链、不探针、不选中内置 runner。
    let provider = LocalSandboxProvider::new_with_platform(config.clone(), "windows")
        .expect("an override provider");
    assert_eq!(
        provider.describe(None).expect("describe"),
        None,
        "an operator-supplied runner has no built-in identity"
    );
    let policy = confined_policy(ConfinedSandboxMode::WorkspaceWrite, &workspace, None);
    let confined = provider
        .confine(&caller, &policy, None)
        .expect("runnerCommand wrap without probing");
    let mut expected = strings(&["my-runner", "--flag"]);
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
        "argv = runnerCommand + bwrap profile + -- + caller argv"
    );
    assert_eq!(
        confined.enforcement,
        SandboxEnforcement::Full,
        "a non-empty runnerCommand asserts full enforcement"
    );
    assert_eq!(
        confined.denial_signatures,
        strings(&["read-only file system", "permission denied"]),
        "the runnerCommand dialect is the two-string table"
    );
    assert_eq!(
        confined.runner_failure_rules,
        vec![RunnerFailureRule {
            allowed_exit_codes: None,
            fatal_signatures: strings(&["my-runner: ", "denied by wrapper"]),
            informational_lines: None,
        }],
        "the failure rule is the configured signatures"
    );

    // ② read-only：没有 --tmpfs / --bind，只有基础段。
    let read_only = confined_policy(ConfinedSandboxMode::ReadOnly, &workspace, None);
    let confined_ro = provider
        .confine(&caller, &read_only, None)
        .expect("runnerCommand wrap for read-only");
    let mut expected_ro = strings(&["my-runner", "--flag"]);
    expected_ro.extend(strings(&BWRAP_BASE));
    expected_ro.extend(strings(&["--", "bash", "-c", "echo hi"]));
    assert_eq!(confined_ro.argv, expected_ro);

    // ③ linux 上同一份配置给出同一份 argv（覆写不看平台）。
    let linux =
        LocalSandboxProvider::new_with_platform(config, "linux").expect("override on linux");
    assert_eq!(
        linux.confine(&caller, &policy, None).expect("wrap").argv,
        expected,
        "the override wrap is platform-independent"
    );

    // ④ 覆写仍然校验追加根：坏根在返回 argv 之前被拒（profile 是 bwrap 兼容的）。
    let missing = root.join("not-there").to_string_lossy().into_owned();
    let bad_policy = confined_policy(
        ConfinedSandboxMode::WorkspaceWrite,
        &workspace,
        Some(vec![missing]),
    );
    let fault = provider
        .confine(&caller, &bad_policy, None)
        .expect_err("a bad extra root still fails closed under the override");
    assert_eq!(fault.code, SandboxErrorCode::SandboxInvalidRoot);
}

// ---- P107-B53：enforcement 静态表（四格） ----

#[test]
fn p107_b53_enforcement_table() {
    // ① 表四格：bwrap / landlock / seatbelt = full；windows-acl = partial。
    assert_eq!(
        static_enforcement(SandboxRunner::Bwrap),
        SandboxEnforcement::Full
    );
    assert_eq!(
        static_enforcement(SandboxRunner::Landlock),
        SandboxEnforcement::Full
    );
    assert_eq!(
        static_enforcement(SandboxRunner::Seatbelt),
        SandboxEnforcement::Full
    );
    assert_eq!(
        static_enforcement(SandboxRunner::WindowsAcl),
        SandboxEnforcement::Partial
    );

    // ② 不可路由的两档也不会进任何平台链（P1 的链只有 bwrap / seatbelt）。
    for platform in ["linux", "macos", "windows", "freebsd", "darwin", "win32"] {
        let chain = platform_chain(platform);
        assert!(
            !chain.contains(&SandboxRunner::Landlock)
                && !chain.contains(&SandboxRunner::WindowsAcl),
            "{platform} must not route to landlock / windows-acl (E5 / E6)"
        );
    }

    // ③ 落在结果上：describe 与 confine 的 enforcement 与静态表一致。
    let root = scratch("b53");
    let workspace = dir_under(&root, "workspace");
    let caller = strings(&["bash", "-c", "echo hi"]);
    let policy = confined_policy(ConfinedSandboxMode::ReadOnly, &workspace, None);

    let linux = provider_for("linux");
    assert_eq!(
        linux.describe(None).expect("describe"),
        Some(description(
            SandboxRunner::Bwrap,
            static_enforcement(SandboxRunner::Bwrap)
        ))
    );
    assert_eq!(
        linux
            .confine(&caller, &policy, None)
            .expect("bwrap wrap")
            .enforcement,
        SandboxEnforcement::Full
    );

    let macos = provider_for("macos");
    assert_eq!(
        macos.describe(None).expect("describe"),
        Some(description(
            SandboxRunner::Seatbelt,
            static_enforcement(SandboxRunner::Seatbelt)
        ))
    );
    assert_eq!(
        macos
            .confine(&caller, &policy, None)
            .expect("seatbelt wrap")
            .enforcement,
        SandboxEnforcement::Full
    );

    // runnerCommand 覆写恒 Full（操作者的断言）。
    let override_provider = LocalSandboxProvider::new_with_platform(
        LocalSandboxConfig {
            runner_command: strings(&["my-runner"]),
            runner_failure_signatures: strings(&["my-runner: "]),
            probe_timeout_ms: 5_000,
        },
        "linux",
    )
    .expect("an override provider");
    assert_eq!(
        override_provider
            .confine(&caller, &policy, None)
            .expect("override wrap")
            .enforcement,
        SandboxEnforcement::Full
    );
}
