//! `sandbox_local`：本地平台的沙箱后端（P1-07 / T4；方案 v1.0 §4.1 / §5.3 / §6.6 / §7.5 / §8 I7·I8）。
//!
//! 对应上游 `packages/sandbox/sandbox-local/src/{index,profiles}.ts`（去 Windows ACL 与 Landlock 档）。
//!
//! | 文件 | 内容 |
//! |---|---|
//! | 本文件 | [`LocalSandboxProvider`]（+ `impl SandboxProvider`）、[`LocalSandboxConfig`]（校验四条）、平台链 [`platform_chain`]、方言表 [`denial_signatures`]、失败规则表 [`runner_failure_rules`]、静态 enforcement 表 [`static_enforcement`]、插件 [`SandboxLocalPlugin`]（名 `sandbox-local`） |
//! | [`profiles`] | [`seatbelt_profile_args`]：`sandbox-exec -p <SBPL>`（SBPL 逐字照 §6.6）；Landlock 的 profile 构造不落（E5） |
//!
//! 账本行（`docs/parity-p1.md` §9.7，**由 T7 落**）：`P107-B45`…`P107-B53`；用例在
//! `crates/dsh-core/tests/p107_sandbox_local.rs`（9 条具名用例逐字）。
//!
//! ## 语义（§6.6 / §7.5）
//!
//! - **平台链**（按平台、不探针）：`linux` ⇒ `[bwrap]`；`macos` ⇒ `[seatbelt]`；其余（含 `windows`）⇒ 空。
//!   平台词汇 = [`std::env::consts::OS`] 的取值（D-P1-07-22）。选择结果**只缓存一次**（`Unavailable` 也
//!   缓存，D-P1-07-20）；链长 1 ⇒ 直接选中（不探针）；链长 > 1 的探针分支保留但 P1 没有产者（E16）。
//! - **`confine`**：先把策略的 `workspace_root` canonical 化（D-P1-07-19）；配了 `runnerCommand` ⇒
//!   `[..runner_command, ..bwrap_profile_args(policy), "--", ..argv]` + `Full` + 方言两串 + 配置签名；
//!   否则按选中的 runner ⇒ `[runner, ..profile_args, "--", ..argv]` + 该档的方言 / 失败规则 / enforcement；
//!   无可用后端 ⇒ `Err(SandboxUnavailableError)`（**绝不返回未约束 argv**，I7）。
//! - **`describe`**（§6.6 的五个分支）：配了 `runnerCommand` ⇒ `None`；`Unavailable` ⇒ `None`；已选 ⇒
//!   `Some`；未选且链长 1 ⇒ `Some({runner, 静态 enforcement})`；未选且链长 ≠ 1 ⇒ `None`。
//! - **配置校验**四条，消息逐字（§6.6 / §5.3）：签名的成对两条、签名非空单行、`probeTimeoutMs` 正数。
//!
//! ## 公开面（测试与 P1-08 消费；改字面量 = 改契约）
//!
//! 本模块的常量、两张表、平台链、静态表与构造口是**公开面**，不是内部实现：
//! [`PLUGIN_NAME`] / [`BWRAP_PROGRAM`] / [`SEATBELT_PROGRAM`] / [`DEFAULT_PROBE_TIMEOUT_MS`]、四条配置消息
//! [`ERR_SIGNATURES_WITHOUT_COMMAND`] / [`ERR_COMMAND_WITHOUT_SIGNATURES`] / [`ERR_SIGNATURE_SHAPE`] /
//! [`ERR_PROBE_TIMEOUT`]、方言表（[`LANDLOCK_DENIAL_SIGNATURES`] / [`SEATBELT_DENIAL_SIGNATURES`] /
//! [`WINDOWS_ACL_DENIAL_SIGNATURES`] / [`RUNNER_COMMAND_DENIAL_SIGNATURES`] 与 [`denial_signatures`]）、
//! 失败规则表（[`LANDLOCK_RUNNER_FAILURE_RULES`] / [`SEATBELT_RUNNER_FAILURE_RULES`] /
//! [`WINDOWS_ACL_RUNNER_FAILURE_RULES`] 与 [`runner_failure_rules`]）、[`platform_chain`] /
//! [`static_enforcement`]、[`LocalSandboxConfig`] / [`LocalSandboxProvider`] / [`SandboxLocalPlugin`]。
//! 断言（`tests/p107_sandbox_local.rs` 的 B45–B53）与 P1-08 都认这些字面量，**删一个常量 / 改一个签名 =
//! 改契约**。
//!
//! [`seatbelt_profile_args`] 有**两条路径**：根转出（`sandbox_local::seatbelt_profile_args`）与子模块
//! （`sandbox_local::profiles::seatbelt_profile_args`）—— 它们是同一个函数，**两条都保留**，不要当内部
//! 实现删掉其中一处（`mod.rs` 的 `pub use profiles::seatbelt_profile_args;` 与 `profiles.rs` 的定义是配套的）。
//!
//! ## 边界
//!
//! - **依赖面**（I4 / I8，方案 §4.2 / §8）：只 `use` `crate::sandbox` 的值层与 `crate::cancel::CancelToken`；
//!   一个 `fs*` 模块都不 `use`，**服务模块一个都不 `use`**（`tools` / `system_prompt` /
//!   `session_projection` / `session_store` / `session_data` / `agent*` / `llm*` / `sandbox_policy`）；
//!   不碰进程 API（**P1 不 spawn 任何进程**，E16）也不直接碰文件系统（canonical / 根的推导在
//!   `sandbox::roots` 里）。**正文（含注释）里不要写那两个模块路径的字面量**：`scripts/check-deps.sh`
//!   第 6 条对 `src/sandbox_local/` 没有白名单（`src/sandbox/` 才有），注释里写也会红 —— 说「不碰进程 API /
//!   不直接碰文件系统」即可（测试侧的 I8 源码断言已按行跳过注释，见 `tests/p107_sandbox_local.rs`）。
//! - **不落**：Landlock 档（E5）、Windows ACL 档（E6）、探针执行（E16）、ACL 诊断 skill（E6）。
//!   `landlock` / `windows-acl` 两档的方言与失败规则表**照写**（B50 / B53 断言表内容）但不可路由。
//! - **`confine` 不读 `cancel`**：本接缝的错误面只有 `SandboxFault`（`SandboxErrorCode` 那 8 个码，没有
//!   取消码 —— 与 T3 的 `SandboxProvider` 接缝同口径）；`confine` 只做纯 argv 拼装、不 spawn，真 spawn 前的
//!   取消检查在消费者（P1-08）那边。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::LazyLock;

use cordis_core::{Context, CordisError, ErrorCode, LocalBoxFuture, Plugin};
use serde_json::Value as JsonValue;

use crate::cancel::CancelToken;
use crate::sandbox::{
    bwrap_profile_args, canonical_path, ConfinedArgv, RunnerFailureRule, SandboxBackendDescription,
    SandboxEnforcement, SandboxFault, SandboxPolicy, SandboxProvider, SandboxRunner,
    SandboxUnavailableError, BWRAP_DENIAL_SIGNATURES, BWRAP_RUNNER_FAILURE_RULES, SANDBOX,
};
pub mod profiles;

pub use profiles::seatbelt_profile_args;

/// 插件名（§5.3 / §6.6）：`sandbox-local`。
pub const PLUGIN_NAME: &str = "sandbox-local";

/// `bwrap` 的可执行名（上游 `BWRAP_PROGRAM`）。
pub const BWRAP_PROGRAM: &str = "bwrap";

/// Seatbelt 的可执行名（上游 `seatbeltExec` 的缺省 `sandbox-exec`）。
pub const SEATBELT_PROGRAM: &str = "sandbox-exec";

/// 配置 `probeTimeoutMs` 的缺省（§5.3：`5000`）。
pub const DEFAULT_PROBE_TIMEOUT_MS: u64 = 5_000;

/// 配置校验消息 ①（§6.6，逐字）：没配 `runnerCommand` 却给了 `runnerFailureSignatures`。
pub const ERR_SIGNATURES_WITHOUT_COMMAND: &str =
    "sandbox-local: runnerFailureSignatures requires runnerCommand";

/// 配置校验消息 ②（§6.6，逐字）：配了 `runnerCommand` 却没有 `runnerFailureSignatures`。
pub const ERR_COMMAND_WITHOUT_SIGNATURES: &str =
    "sandbox-local: runnerCommand requires at least one runnerFailureSignatures entry";

/// 配置校验消息 ③（§6.6，逐字）：签名里有一条空 / 只有空白 / 跨行。
pub const ERR_SIGNATURE_SHAPE: &str =
    "sandbox-local: runnerFailureSignatures entries must be non-empty single-line strings";

/// 配置校验消息 ④（§6.6，逐字）：`probeTimeoutMs` 不是正的有限数。
pub const ERR_PROBE_TIMEOUT: &str =
    "sandbox-local: probeTimeoutMs must be a positive finite number";

/// Landlock 的拒绝方言（§6.6 的方言表；P1 不做这一档 —— E5，表内容仍写全，B50）。
pub const LANDLOCK_DENIAL_SIGNATURES: [&str; 1] = ["permission denied"];

/// Seatbelt 的拒绝方言（§6.6 的方言表，B50）。
pub const SEATBELT_DENIAL_SIGNATURES: [&str; 1] = ["operation not permitted"];

/// Windows ACL runner 的拒绝方言（§6.6 的方言表，四条；P1 不做这一档 —— E6）。
pub const WINDOWS_ACL_DENIAL_SIGNATURES: [&str; 4] = [
    "access is denied",
    "access to the path",
    "permission denied",
    "operation not permitted",
];

/// `runnerCommand` 覆写档的拒绝方言（§6.6 的方言表，两串，B50）。
pub const RUNNER_COMMAND_DENIAL_SIGNATURES: [&str; 2] =
    ["read-only file system", "permission denied"];

/// Landlock 的结构化失败规则（§6.6 的失败规则表；E5）：退出码 `125` + 致命签名 `landlock-run: `
/// + 信息行 `landlock-run: partial enforcement (older Landlock ABI)`。
pub static LANDLOCK_RUNNER_FAILURE_RULES: LazyLock<Vec<RunnerFailureRule>> = LazyLock::new(|| {
    vec![RunnerFailureRule {
        allowed_exit_codes: Some(vec![125]),
        fatal_signatures: vec!["landlock-run: ".to_string()],
        informational_lines: Some(vec![
            "landlock-run: partial enforcement (older Landlock ABI)".to_string(),
        ]),
    }]
});

/// Seatbelt 的结构化失败规则（§6.6 的失败规则表，B50）：一条规则、致命签名 `sandbox-exec: `、
/// **无退出码门**（`sandbox-exec` 没有为自己保留失败退出状态）。
pub static SEATBELT_RUNNER_FAILURE_RULES: LazyLock<Vec<RunnerFailureRule>> = LazyLock::new(|| {
    vec![RunnerFailureRule {
        allowed_exit_codes: None,
        fatal_signatures: vec!["sandbox-exec: ".to_string()],
        informational_lines: None,
    }]
});

/// Windows ACL runner 的结构化失败规则（§6.6 的失败规则表；E6）：退出码 `127` + 致命签名
/// `windows-acl-run: `、无信息行。
pub static WINDOWS_ACL_RUNNER_FAILURE_RULES: LazyLock<Vec<RunnerFailureRule>> =
    LazyLock::new(|| {
        vec![RunnerFailureRule {
            allowed_exit_codes: Some(vec![127]),
            fatal_signatures: vec!["windows-acl-run: ".to_string()],
            informational_lines: None,
        }]
    });

/// 平台链（§6.6 的平台链表，B45）：`linux` ⇒ `[bwrap]`；`macos` ⇒ `[seatbelt]`；其余（含 `windows`）
/// ⇒ 空。
///
/// 平台词汇 = [`std::env::consts::OS`] 的取值（D-P1-07-22）——上游 `process.platform` 的 `darwin` /
/// `win32` 不是这里的拼写（本仓在入口处就用 OS 的拼写，不做映射表）。P1 只落有产者的两档：
/// Linux 链里没有 `landlock`（E5），Windows 链是空的（E6）。
pub fn platform_chain(platform: &str) -> &'static [SandboxRunner] {
    /// `linux` 的链（单候选 ⇒ 不探针）。
    const LINUX_CHAIN: [SandboxRunner; 1] = [SandboxRunner::Bwrap];
    /// `macos` 的链（单候选 ⇒ 不探针）。
    const MACOS_CHAIN: [SandboxRunner; 1] = [SandboxRunner::Seatbelt];
    /// 其余平台的链：空（`confine` 在那上面 fail-closed）。
    const EMPTY_CHAIN: [SandboxRunner; 0] = [];
    match platform {
        "linux" => &LINUX_CHAIN,
        "macos" => &MACOS_CHAIN,
        _ => &EMPTY_CHAIN,
    }
}

/// 一档 runner 的拒绝方言（§6.6 的方言表，B50）：`bwrap` 档直接转出 `sandbox::BWRAP_DENIAL_SIGNATURES`。
pub fn denial_signatures(runner: SandboxRunner) -> &'static [&'static str] {
    match runner {
        SandboxRunner::Bwrap => &BWRAP_DENIAL_SIGNATURES,
        SandboxRunner::Landlock => &LANDLOCK_DENIAL_SIGNATURES,
        SandboxRunner::Seatbelt => &SEATBELT_DENIAL_SIGNATURES,
        SandboxRunner::WindowsAcl => &WINDOWS_ACL_DENIAL_SIGNATURES,
    }
}

/// 一档 runner 的结构化失败规则（§6.6 的失败规则表，B50）：`bwrap` 档直接转出
/// `sandbox::BWRAP_RUNNER_FAILURE_RULES`。
pub fn runner_failure_rules(runner: SandboxRunner) -> &'static [RunnerFailureRule] {
    match runner {
        SandboxRunner::Bwrap => &BWRAP_RUNNER_FAILURE_RULES,
        SandboxRunner::Landlock => &LANDLOCK_RUNNER_FAILURE_RULES,
        SandboxRunner::Seatbelt => &SEATBELT_RUNNER_FAILURE_RULES,
        SandboxRunner::WindowsAcl => &WINDOWS_ACL_RUNNER_FAILURE_RULES,
    }
}

/// 静态 enforcement 表（§6.6，B53）：`bwrap` / `landlock` / `seatbelt` = `Full`；`windows-acl` =
/// `Partial`（表四格都写全，后两档不可路由 —— E5 / E6）。
pub const fn static_enforcement(runner: SandboxRunner) -> SandboxEnforcement {
    match runner {
        SandboxRunner::Bwrap | SandboxRunner::Landlock | SandboxRunner::Seatbelt => {
            SandboxEnforcement::Full
        }
        SandboxRunner::WindowsAcl => SandboxEnforcement::Partial,
    }
}

/// `sandbox-local` 的配置（§5.3）：三字段，缺省 `[]` / `[]` / `5000`（键 `runnerCommand` /
/// `runnerFailureSignatures` / `probeTimeoutMs`）。
///
/// 空 `runner_command` = 用平台链；非空 = `runnerCommand` 覆写（操作者的断言，不探针）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSandboxConfig {
    /// 覆写 runner 的 argv 前缀（空 = 用平台链）。bwrap 兼容的 profile 参数由本模块追加。
    pub runner_command: Vec<String>,
    /// `runner_command` 起得来但拒了它的 profile 时，stderr 上会出现的签名（大小写不敏感子串）。
    /// 与 `runner_command` **必须成对**：有命令就要至少一条，有签名就要有命令。
    pub runner_failure_signatures: Vec<String>,
    /// 每次功能探针的超时（毫秒；必须 > 0）。P1 不跑探针（单候选链，E16），字段保留。
    ///
    /// **域口径**：本仓收 `u64` 全域（`from_value` 接受 `1..=u64::MAX` 的整数）；上游是 JS 的**安全整数域**
    /// （`z.natural()`）。**P1 只存不用**（E16：不跑探针），所以本轮**不收口**（收口会借用消息 ④「must be a
    /// positive finite number」，语义不贴）；批次 2 若真要拿它做超时，再按安全整数域收紧并把消息单独定。
    pub probe_timeout_ms: u64,
}

impl Default for LocalSandboxConfig {
    fn default() -> Self {
        LocalSandboxConfig {
            runner_command: Vec::new(),
            runner_failure_signatures: Vec::new(),
            probe_timeout_ms: DEFAULT_PROBE_TIMEOUT_MS,
        }
    }
}

impl LocalSandboxConfig {
    /// 校验四条（§6.6 / B51；消息逐字，码 `plugin.invalid`；非法配置在**加载期**失败 —— I15）。
    ///
    /// 顺序照上游构造器：① 有签名没命令；② 有命令没签名；③ 签名空 / 只有空白 / 跨行；④ `probeTimeoutMs`
    /// 不是正的有限数（Rust 的 `u64` 装不下负数 / 小数 / 非有限数，那些在 [`Self::from_value`] 就按 ④ 拒）。
    ///
    /// # Errors
    ///
    /// [`CordisError`]（`plugin.invalid`），消息是四条之一，逐字。
    pub fn validate(&self) -> Result<(), CordisError> {
        if self.runner_command.is_empty() && !self.runner_failure_signatures.is_empty() {
            return Err(config_error(ERR_SIGNATURES_WITHOUT_COMMAND));
        }
        if !self.runner_command.is_empty() && self.runner_failure_signatures.is_empty() {
            return Err(config_error(ERR_COMMAND_WITHOUT_SIGNATURES));
        }
        if self
            .runner_failure_signatures
            .iter()
            .any(|signature| signature.trim().is_empty() || signature.contains(['\r', '\n']))
        {
            return Err(config_error(ERR_SIGNATURE_SHAPE));
        }
        if self.probe_timeout_ms == 0 {
            return Err(config_error(ERR_PROBE_TIMEOUT));
        }
        Ok(())
    }

    /// 从插件配置值解析（§5.3 的三键）：缺的键走缺省；`null` / `{}` = 全缺省。
    ///
    /// 未知键被忽略（与上游 `z.object` 的剥离语义同；方案只固定这三个键，没给未知键的消息）。
    ///
    /// # Errors
    ///
    /// [`CordisError`]（`plugin.invalid`）：顶层不是对象或 `null` / 字段类型错（消息点名配置键）/
    /// 四条校验之一（消息逐字，见 [`Self::validate`]）。
    pub fn from_value(config: &JsonValue) -> Result<Self, CordisError> {
        let object = match config {
            JsonValue::Null => return Ok(Self::default()),
            JsonValue::Object(object) => object,
            _ => {
                return Err(config_error(
                    "sandbox-local: config must be an object with optional \"runnerCommand\", \"runnerFailureSignatures\" and \"probeTimeoutMs\"",
                ))
            }
        };
        let runner_command = string_array_field(object, "runnerCommand")?;
        let runner_failure_signatures = string_array_field(object, "runnerFailureSignatures")?;
        let probe_timeout_ms = match object.get("probeTimeoutMs") {
            None => DEFAULT_PROBE_TIMEOUT_MS,
            Some(JsonValue::Number(number)) => match number.as_u64() {
                Some(value) => value,
                None => return Err(config_error(ERR_PROBE_TIMEOUT)),
            },
            Some(_) => return Err(config_error(ERR_PROBE_TIMEOUT)),
        };
        let config = LocalSandboxConfig {
            runner_command,
            runner_failure_signatures,
            probe_timeout_ms,
        };
        config.validate()?;
        Ok(config)
    }
}

/// 配置错误（码恒 `plugin.invalid`）。
fn config_error(message: impl Into<String>) -> CordisError {
    CordisError::new(ErrorCode::PluginInvalid, message)
}

/// 取一个「字符串数组」配置键：缺省 `[]`；不是数组 / 数组里有非字符串 ⇒ `plugin.invalid`（点名键）。
fn string_array_field(
    object: &serde_json::Map<String, JsonValue>,
    key: &str,
) -> Result<Vec<String>, CordisError> {
    let invalid = || {
        config_error(format!(
            "sandbox-local: config key \"{key}\" must be an array of strings"
        ))
    };
    match object.get(key) {
        None => Ok(Vec::new()),
        Some(JsonValue::Array(items)) => items
            .iter()
            .map(|item| match item {
                JsonValue::String(text) => Ok(text.clone()),
                _ => Err(invalid()),
            })
            .collect(),
        Some(_) => Err(invalid()),
    }
}

/// 一次选择的结果（D-P1-07-20：缓存一次，`Unavailable` 也缓存）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Selection {
    /// 选中了一档 runner 与它的 enforcement。
    Selected {
        /// 选中的 runner。
        runner: SandboxRunner,
        /// 它的围栏完整度。
        enforcement: SandboxEnforcement,
    },
    /// 平台链里没有可用后端（fail-closed）。
    Unavailable,
}

/// 把策略的 `workspace_root` 先 canonical 化（D-P1-07-19 / §7.5）：之后的 profile 与表都用这一份。
fn canonical_policy(policy: &SandboxPolicy) -> SandboxPolicy {
    SandboxPolicy {
        workspace_root: canonical_path(&policy.workspace_root),
        ..policy.clone()
    }
}

/// 本地平台的沙箱后端（上游 `LocalSandboxProvider`）：按平台选 runner、拼 argv、带三张表。
///
/// 建立一份后端：配置在构造期校验完（非法 ⇒ `plugin.invalid`），平台在构造期钉住（`new_with_platform`
/// 是 D-P1-07-21 的注入构造口），选择结果**只缓存一次**（第一次 `confine` / `describe` 需要时算）。
///
/// 它**不** spawn 任何进程（P1：单候选链不探针，E16）；`confine` 只回要 spawn 的 argv。
#[derive(Debug)]
pub struct LocalSandboxProvider {
    config: LocalSandboxConfig,
    platform: String,
    selected: RefCell<Option<Selection>>,
}

impl LocalSandboxProvider {
    /// 按本机平台（[`std::env::consts::OS`]）建一份后端。
    ///
    /// # Errors
    ///
    /// [`CordisError`]（`plugin.invalid`）：配置四条校验之一（见 [`LocalSandboxConfig::validate`]）。
    pub fn new(config: LocalSandboxConfig) -> Result<Self, CordisError> {
        Self::new_with_platform(config, std::env::consts::OS)
    }

    /// 注入平台名的构造口（D-P1-07-21 的测试钩子；与上游 `internals.platform` 同形）。
    ///
    /// 平台词汇 = [`std::env::consts::OS`] 的拼写（`linux` / `macos` / `windows` …）；链的选择见
    /// [`platform_chain`]。
    ///
    /// # Errors
    ///
    /// [`CordisError`]（`plugin.invalid`）：配置四条校验之一。
    pub fn new_with_platform(
        config: LocalSandboxConfig,
        platform: &str,
    ) -> Result<Self, CordisError> {
        config.validate()?;
        Ok(LocalSandboxProvider {
            config,
            platform: platform.to_string(),
            selected: RefCell::new(None),
        })
    }

    /// 注入的平台名。
    pub fn platform(&self) -> &str {
        &self.platform
    }

    /// 这份配置（构造期校验过的那一份）。
    pub fn config(&self) -> &LocalSandboxConfig {
        &self.config
    }

    /// 这次选择（首次算出来就缓存；`Unavailable` 也缓存 —— D-P1-07-20）。
    fn selection(&self) -> Selection {
        if let Some(cached) = *self.selected.borrow() {
            return cached;
        }
        let verdict = self.chain_verdict();
        *self.selected.borrow_mut() = Some(verdict);
        verdict
    }

    /// 走平台链：空链 ⇒ `Unavailable`；单候选不探针直接选中；多候选按序探针（P1 无产者，E16）。
    fn chain_verdict(&self) -> Selection {
        let chain = platform_chain(&self.platform);
        let Some((first, rest)) = chain.split_first() else {
            return Selection::Unavailable;
        };
        if rest.is_empty() {
            return Selection::Selected {
                runner: *first,
                enforcement: static_enforcement(*first),
            };
        }
        for runner in chain {
            if let Some(enforcement) = self.probe_runner(*runner) {
                return Selection::Selected {
                    runner: *runner,
                    enforcement,
                };
            }
        }
        Selection::Unavailable
    }

    /// 一档 runner 的功能探针：**P1 不执行任何探针**（E16 —— 不 spawn 进程、`probe_timeout_ms` 保留
    /// 不用；单候选链根本不走这里，多候选链在本单元没有产者）。恒 `None` ⇒ 万一出现多候选链也
    /// fail-closed，绝不跳过探针直接选中。
    fn probe_runner(&self, _runner: SandboxRunner) -> Option<SandboxEnforcement> {
        None
    }

    /// 选中 runner 的 runner 调用（程序 + profile 参数；末尾 `--` 与调用方 argv 之前）。
    ///
    /// `landlock` / `windows-acl` 在 P1 没有平台链产者（E5 / E6）：万一被选中也 fail-closed（I7）。
    fn runner_argv(
        &self,
        runner: SandboxRunner,
        policy: &SandboxPolicy,
    ) -> Result<Vec<String>, SandboxFault> {
        match runner {
            SandboxRunner::Bwrap => {
                let mut argv = vec![BWRAP_PROGRAM.to_string()];
                argv.extend(bwrap_profile_args(policy)?);
                Ok(argv)
            }
            SandboxRunner::Seatbelt => {
                let mut argv = vec![SEATBELT_PROGRAM.to_string()];
                argv.extend(seatbelt_profile_args(policy)?);
                Ok(argv)
            }
            SandboxRunner::Landlock | SandboxRunner::WindowsAcl => {
                Err(SandboxUnavailableError::new(policy.mode).into())
            }
        }
    }
}

impl SandboxProvider for LocalSandboxProvider {
    fn confine(
        &self,
        argv: &[String],
        policy: &SandboxPolicy,
        _cancel: Option<&CancelToken>,
    ) -> Result<ConfinedArgv, SandboxFault> {
        let policy = canonical_policy(policy);
        if !self.config.runner_command.is_empty() {
            let mut wrapped = self.config.runner_command.clone();
            wrapped.extend(bwrap_profile_args(&policy)?);
            wrapped.push("--".to_string());
            wrapped.extend_from_slice(argv);
            return Ok(ConfinedArgv {
                argv: wrapped,
                enforcement: SandboxEnforcement::Full,
                denial_signatures: strings(RUNNER_COMMAND_DENIAL_SIGNATURES),
                runner_failure_rules: vec![RunnerFailureRule {
                    allowed_exit_codes: None,
                    fatal_signatures: self.config.runner_failure_signatures.clone(),
                    informational_lines: None,
                }],
            });
        }
        let Selection::Selected {
            runner,
            enforcement,
        } = self.selection()
        else {
            return Err(SandboxUnavailableError::new(policy.mode).into());
        };
        let mut wrapped = self.runner_argv(runner, &policy)?;
        wrapped.push("--".to_string());
        wrapped.extend_from_slice(argv);
        Ok(ConfinedArgv {
            argv: wrapped,
            enforcement,
            denial_signatures: strings(denial_signatures(runner).iter().copied()),
            runner_failure_rules: runner_failure_rules(runner).to_vec(),
        })
    }

    fn describe(
        &self,
        _cancel: Option<&CancelToken>,
    ) -> Result<Option<SandboxBackendDescription>, SandboxFault> {
        if !self.config.runner_command.is_empty() {
            return Ok(None);
        }
        if let Some(selection) = *self.selected.borrow() {
            return Ok(match selection {
                Selection::Unavailable => None,
                Selection::Selected {
                    runner,
                    enforcement,
                } => Some(SandboxBackendDescription {
                    runner,
                    enforcement,
                }),
            });
        }
        match platform_chain(&self.platform) {
            [runner] => Ok(Some(SandboxBackendDescription {
                runner: *runner,
                enforcement: static_enforcement(*runner),
            })),
            _ => Ok(None),
        }
    }
}

/// 把一列 `&str` 抄成 `Vec<String>`（表 → `ConfinedArgv` 的字段）。
fn strings<'a>(values: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    values.into_iter().map(str::to_string).collect()
}

/// `sandbox-local` 插件（§5.3 / §6.6）：按注入的 [`LocalSandboxConfig`] 提供 [`SANDBOX`] 服务。
///
/// 配置不合法 ⇒ 插件加载失败（`plugin.invalid`，消息是四条之一，逐字）；服务不 provide。服务是插件
/// fiber 的 effect：卸载即退役。
#[derive(Debug, Clone, Copy, Default)]
pub struct SandboxLocalPlugin;

impl Plugin for SandboxLocalPlugin {
    type Config = JsonValue;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: JsonValue,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let config = LocalSandboxConfig::from_value(&config)?;
            let provider = LocalSandboxProvider::new(config)?;
            let service: Rc<dyn SandboxProvider> = Rc::new(provider);
            ctx.provide(SANDBOX, Rc::new(service))?;
            Ok(())
        })
    }
}
