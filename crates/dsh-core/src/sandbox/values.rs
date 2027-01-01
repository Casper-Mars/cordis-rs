//! `sandbox` 的值层与错误面（P1-07 / T3；方案 v1.0 §4.4 ① / §5.5 / §6.6 + v1.3 §2 的 I2 例外）。
//!
//! 对应上游 `@deepseek-ai/dsh-sandbox` 的 `index.ts` 与 `roots.ts` 的错误面：
//!
//! - **闭集词汇**：[`SandboxMode`]（3 值）、[`ConfinedSandboxMode`]（2 值）、[`SANDBOX_RUNNERS`]（4 值）
//!   与 [`SandboxRunner`]、[`SandboxEnforcement`]（2 值）；
//! - **策略**：[`SandboxExecutionPolicy`]（`mode: SandboxMode`）与 [`SandboxPolicy`]（`mode` 收窄成
//!   `ConfinedSandboxMode`，逐字段照方案 §6.6 第 381 行）；
//! - **接缝的值**：[`RunnerFailureRule`] / [`ConfinedArgv`] / [`SandboxBackendDescription`]；
//! - **错误面**：[`SandboxErrorCode`] **8 个码**（逐字同方案 §5.5，**不进** `error.rs` 的 37 条
//!   `session.*` 码表 —— 例外 E17）+ 四个具名错误类型（[`SandboxUnavailableError`] /
//!   [`SandboxPreparationError`] / [`SandboxInvalidRootError`] / [`SandboxEscalationError`]）+
//!   接缝的扁平错误面 [`SandboxFault`]（`code` + `message`，方案 §4.4 ①）。
//!
//! **`session` 的唯一合法用法**（方案 v1.3 §2 的 I2 精确例外）：本模块只 `use` `SessionId` 这一个值类型
//! （拿来做策略字段），不做任何 `session` 的函数 / 事件 / 校验调用，也不 `use` 任何服务模块。

use std::fmt;

use crate::session::SessionId;

/// 文件效果模式（上游 `SandboxMode`）：**3 值闭集**。
///
/// `read-only` 只允许必需的写目标（如 `/dev/null`）；`workspace-write` 还允许 workspace、显式追加根
/// 与后端定义的临时区；`danger-full-access` 不做围栏。网络与进程可见性不在这个词汇里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SandboxMode {
    /// `read-only`。
    ReadOnly,
    /// `workspace-write`。
    WorkspaceWrite,
    /// `danger-full-access`（不围栏）。
    DangerFullAccess,
}

impl SandboxMode {
    /// 闭集三值（顺序 = 方案 §6.6 的阶梯序：窄 → 宽）。
    pub const ALL: [SandboxMode; 3] = [
        SandboxMode::ReadOnly,
        SandboxMode::WorkspaceWrite,
        SandboxMode::DangerFullAccess,
    ];

    /// 线上的字符串拼写（`read-only` / `workspace-write` / `danger-full-access`）。
    pub const fn as_str(&self) -> &'static str {
        match self {
            SandboxMode::ReadOnly => "read-only",
            SandboxMode::WorkspaceWrite => "workspace-write",
            SandboxMode::DangerFullAccess => "danger-full-access",
        }
    }

    /// 从拼写解析：闭集外的字符串 ⇒ `None`（不发明默认值）。
    pub fn parse(value: &str) -> Option<Self> {
        SandboxMode::ALL
            .into_iter()
            .find(|mode| mode.as_str() == value)
    }

    /// 收窄成 [`ConfinedSandboxMode`]：`danger-full-access` ⇒ `None`。
    pub const fn confined(&self) -> Option<ConfinedSandboxMode> {
        match self {
            SandboxMode::ReadOnly => Some(ConfinedSandboxMode::ReadOnly),
            SandboxMode::WorkspaceWrite => Some(ConfinedSandboxMode::WorkspaceWrite),
            SandboxMode::DangerFullAccess => None,
        }
    }
}

impl fmt::Display for SandboxMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 可围栏的模式（上游 `ConfinedSandboxMode`）：**2 值闭集** = `SandboxMode` 去掉 `danger-full-access`。
///
/// 它是 [`SandboxPolicy`] 的 `mode` 类型：不围栏的 `danger-full-access` 不该出现在「要围栏」的策略里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ConfinedSandboxMode {
    /// `read-only`。
    ReadOnly,
    /// `workspace-write`。
    WorkspaceWrite,
}

impl ConfinedSandboxMode {
    /// 闭集两值（窄 → 宽）。
    pub const ALL: [ConfinedSandboxMode; 2] = [
        ConfinedSandboxMode::ReadOnly,
        ConfinedSandboxMode::WorkspaceWrite,
    ];

    /// 线上的字符串拼写（`read-only` / `workspace-write`）。
    pub const fn as_str(&self) -> &'static str {
        match self {
            ConfinedSandboxMode::ReadOnly => "read-only",
            ConfinedSandboxMode::WorkspaceWrite => "workspace-write",
        }
    }

    /// 从拼写解析：`danger-full-access` 与闭集外的字符串 ⇒ `None`。
    pub fn parse(value: &str) -> Option<Self> {
        ConfinedSandboxMode::ALL
            .into_iter()
            .find(|mode| mode.as_str() == value)
    }

    /// 放宽成 [`SandboxMode`]。
    pub const fn mode(&self) -> SandboxMode {
        match self {
            ConfinedSandboxMode::ReadOnly => SandboxMode::ReadOnly,
            ConfinedSandboxMode::WorkspaceWrite => SandboxMode::WorkspaceWrite,
        }
    }
}

impl From<ConfinedSandboxMode> for SandboxMode {
    fn from(mode: ConfinedSandboxMode) -> Self {
        mode.mode()
    }
}

impl fmt::Display for ConfinedSandboxMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 内置围栏 runner 的闭环身份（上游 `SANDBOX_RUNNERS`）：**4 值闭集**，与上游逐字同。
///
/// P1 可选的是 `bwrap` 与 `seatbelt`；`landlock` 与 `windows-acl` 保留词表但无平台后端（E5 / E6）。
pub const SANDBOX_RUNNERS: [&str; 4] = ["bwrap", "landlock", "seatbelt", "windows-acl"];

/// 一个围栏 runner 的身份（[`SANDBOX_RUNNERS`] 的类型化形态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SandboxRunner {
    /// `bwrap`（Linux / bubblewrap）。
    Bwrap,
    /// `landlock`（Linux；P1 无平台后端 —— E5）。
    Landlock,
    /// `seatbelt`（macOS / `sandbox-exec`）。
    Seatbelt,
    /// `windows-acl`（Windows；P1 无平台后端 —— E6）。
    WindowsAcl,
}

impl SandboxRunner {
    /// 闭集四值（顺序同 [`SANDBOX_RUNNERS`]）。
    pub const ALL: [SandboxRunner; 4] = [
        SandboxRunner::Bwrap,
        SandboxRunner::Landlock,
        SandboxRunner::Seatbelt,
        SandboxRunner::WindowsAcl,
    ];

    /// 线上的字符串拼写（`bwrap` / `landlock` / `seatbelt` / `windows-acl`）。
    pub const fn as_str(&self) -> &'static str {
        match self {
            SandboxRunner::Bwrap => "bwrap",
            SandboxRunner::Landlock => "landlock",
            SandboxRunner::Seatbelt => "seatbelt",
            SandboxRunner::WindowsAcl => "windows-acl",
        }
    }

    /// 从拼写解析：闭集外的字符串 ⇒ `None`。
    pub fn parse(value: &str) -> Option<Self> {
        SandboxRunner::ALL
            .into_iter()
            .find(|runner| runner.as_str() == value)
    }
}

impl fmt::Display for SandboxRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 某台主机上一档 runner 的围栏完整度（上游 `SandboxEnforcement`）：**2 值闭集**。
///
/// `Partial` 表示活跃后端或旧内核 ABI 管不住承诺的全部文件效果；要绝对边界的调用方不能把它当
/// `Full`。P1 的静态表是 `bwrap` / `landlock` / `seatbelt` ⇒ `Full`、`windows-acl` ⇒ `Partial`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SandboxEnforcement {
    /// 完整围栏（`full`）。
    Full,
    /// 部分围栏（`partial`）。
    Partial,
}

impl SandboxEnforcement {
    /// 闭集两值。
    pub const ALL: [SandboxEnforcement; 2] =
        [SandboxEnforcement::Full, SandboxEnforcement::Partial];

    /// 线上的字符串拼写（`full` / `partial`）。
    pub const fn as_str(&self) -> &'static str {
        match self {
            SandboxEnforcement::Full => "full",
            SandboxEnforcement::Partial => "partial",
        }
    }

    /// 从拼写解析：闭集外的字符串 ⇒ `None`。
    pub fn parse(value: &str) -> Option<Self> {
        SandboxEnforcement::ALL
            .into_iter()
            .find(|enforcement| enforcement.as_str() == value)
    }
}

impl fmt::Display for SandboxEnforcement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 一档已选中（或静态可知）后端的描述（上游 `SandboxBackendDescription`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxBackendDescription {
    /// 选中的 runner 身份。
    pub runner: SandboxRunner,
    /// 它的围栏完整度。
    pub enforcement: SandboxEnforcement,
}

/// 一次能力调用解析出来的完整文件效果策略（上游 `SandboxExecutionPolicy`）：**4 字段**，逐字段照方案
/// §6.6 第 381 行。
///
/// `workspace_root` 在不消费它的模式下也照样带着，调用方可以先解析一次策略、再决定走哪条围栏路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxExecutionPolicy {
    /// 这次执行的文件效果模式。
    pub mode: SandboxMode,
    /// `workspace-write` 可写的绝对根目录。
    pub workspace_root: String,
    /// `workspace-write` 还允许写的显式物理绝对目录；`None` = 没有。
    ///
    /// 每次调用由执行侧校验（缺失 / 非目录 / 符号链一律拒）；`read-only` 与 `danger-full-access` 下
    /// 不授予任何权限。
    pub additional_writable_roots: Option<Vec<String>>,
    /// 调用会话的不透明身份（`None` = 无会话调用，后端退回按调用持有状态）。
    pub session_id: Option<SessionId>,
}

/// 围栏后端的 per-call 策略（上游 `SandboxPolicy`）：[`SandboxExecutionPolicy`] 的同形，
/// **`mode` 收窄成 [`ConfinedSandboxMode`]**（2 值）。
///
/// 每调用携带而非固定在 provider 上：两个消费者可以同时在不同策略下围栏，升级后的重试是更宽策略的新调用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxPolicy {
    /// 这次执行的文件效果模式（不含 `danger-full-access`）。
    pub mode: ConfinedSandboxMode,
    /// `workspace-write` 可写的绝对根目录。
    pub workspace_root: String,
    /// 显式追加的可写物理绝对目录；`None` = 没有。
    pub additional_writable_roots: Option<Vec<String>>,
    /// 调用会话的不透明身份。
    pub session_id: Option<SessionId>,
}

impl SandboxPolicy {
    /// 放宽成 [`SandboxExecutionPolicy`]（把 `mode` 从 2 值升到 3 值闭集）。
    ///
    /// 上游靠结构化类型直接把 `SandboxPolicy` 当 `SandboxExecutionPolicy` 用；Rust 需要显式这一步
    /// （`roots` 的三个函数都吃执行策略）。
    pub fn execution_policy(&self) -> SandboxExecutionPolicy {
        SandboxExecutionPolicy {
            mode: self.mode.mode(),
            workspace_root: self.workspace_root.clone(),
            additional_writable_roots: self.additional_writable_roots.clone(),
            session_id: self.session_id.clone(),
        }
    }
}

/// 一档 runner 的**结构化**失败规则（上游 `RunnerFailureRule`）：一条规则 = 退出码门 + 致命签名 +
/// 信息行排除。
///
/// 消费者先按 `allowed_exit_codes`（若给了）过滤退出码，再按**整行相等**（大小写不敏感）摘掉
/// `informational_lines`，最后在剩下的每一行里按**子串**（大小写不敏感）匹配 `fatal_signatures`。
/// 只看退出状态永远不足以判定 runner 失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerFailureRule {
    /// 这条规则只在这些非零退出码上生效；`None` = 任意非零退出。
    pub allowed_exit_codes: Option<Vec<i32>>,
    /// 在**单行** stderr 上标识致命 runner 诊断的非空子串。
    pub fatal_signatures: Vec<String>,
    /// 按**整行相等**先摘掉的良性 stderr 行。
    pub informational_lines: Option<Vec<String>>,
}

/// 一次 `confine` 的结果（上游 `ConfinedArgv`）：要 spawn 的 argv + 该后端的围栏完整度 + 方言 +
/// 失败规则。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfinedArgv {
    /// 包好的 argv（runner、profile、`--`、调用方原本的 argv）。
    pub argv: Vec<String>,
    /// 选中的后端对这份策略达到的围栏完整度。
    pub enforcement: SandboxEnforcement,
    /// 该后端的**拒绝方言**：被它拒掉的文件效果会在 stderr 上产生的子串（大小写不敏感）。
    ///
    /// 从前端失败里推断拒绝时只比这一档，不比跨后端的并集 —— 并集会声称某后端根本不会产出的拒绝。
    pub denial_signatures: Vec<String>,
    /// 结构化的 runner 失败证据规则：判定顺序是「先过失败规则、再比方言」—— runner 失败意味着命令
    /// 没跑，拒绝意味着围栏正常工作并拦住了它。
    pub runner_failure_rules: Vec<RunnerFailureRule>,
}

/// 沙箱侧的错误码（上游 `SANDBOX_UNAVAILABLE` / `SANDBOX_PREPARATION_ERROR_CODES` /
/// `SANDBOX_ESCALATION_ERROR_CODES` + `SANDBOX_INVALID_ROOT`）：**8 个**，逐字同方案 §5.5。
///
/// **不进** `error.rs` 的 37 条 `session.*` 码表（例外 E17；P1-05 的工具码有先例）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SandboxErrorCode {
    /// `SANDBOX_UNAVAILABLE`：请求了 confined 模式但本机没有可用的沙箱后端（fail-closed）。
    SandboxUnavailable,
    /// `SANDBOX_PREPARATION_FAILED`：后端准备宿主状态（私有临时目录等）失败。
    SandboxPreparationFailed,
    /// `SANDBOX_INVALID_TEMP_ROOT`：宿主临时根落在 workspace 里面。
    SandboxInvalidTempRoot,
    /// `SANDBOX_INVALID_ROOT`：workspace 根或追加可写目录不合法。
    SandboxInvalidRoot,
    /// `SANDBOX_ESCALATION_INVALID_ARGUMENT`：升级字段不成对 / justification 空 / 目标不是沙箱模式。
    SandboxEscalationInvalidArgument,
    /// `SANDBOX_ESCALATION_UNAVAILABLE`：没有审批服务 / 没有调用 Agent / 没有审批通道。
    SandboxEscalationUnavailable,
    /// `SANDBOX_ESCALATION_REJECTED`：用户拒了这次升级。
    SandboxEscalationRejected,
    /// `SANDBOX_ESCALATION_CANCELLED`：审批在没决定的情况下结束（调用本身没被取消）。
    SandboxEscalationCancelled,
}

impl SandboxErrorCode {
    /// 闭集八码。
    pub const ALL: [SandboxErrorCode; 8] = [
        SandboxErrorCode::SandboxUnavailable,
        SandboxErrorCode::SandboxPreparationFailed,
        SandboxErrorCode::SandboxInvalidTempRoot,
        SandboxErrorCode::SandboxInvalidRoot,
        SandboxErrorCode::SandboxEscalationInvalidArgument,
        SandboxErrorCode::SandboxEscalationUnavailable,
        SandboxErrorCode::SandboxEscalationRejected,
        SandboxErrorCode::SandboxEscalationCancelled,
    ];

    /// 线上码串（大写词，与上游逐字）。
    pub const fn as_str(&self) -> &'static str {
        match self {
            SandboxErrorCode::SandboxUnavailable => "SANDBOX_UNAVAILABLE",
            SandboxErrorCode::SandboxPreparationFailed => "SANDBOX_PREPARATION_FAILED",
            SandboxErrorCode::SandboxInvalidTempRoot => "SANDBOX_INVALID_TEMP_ROOT",
            SandboxErrorCode::SandboxInvalidRoot => "SANDBOX_INVALID_ROOT",
            SandboxErrorCode::SandboxEscalationInvalidArgument => {
                "SANDBOX_ESCALATION_INVALID_ARGUMENT"
            }
            SandboxErrorCode::SandboxEscalationUnavailable => "SANDBOX_ESCALATION_UNAVAILABLE",
            SandboxErrorCode::SandboxEscalationRejected => "SANDBOX_ESCALATION_REJECTED",
            SandboxErrorCode::SandboxEscalationCancelled => "SANDBOX_ESCALATION_CANCELLED",
        }
    }
}

impl fmt::Display for SandboxErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 沙箱接缝的扁平错误面（方案 §4.4 ①：`{ code, message }`）：`SandboxProvider` 的两个方法用它。
///
/// 四个具名错误类型各自保留自己的形状（不合并 —— 上游就是四个类），并能 `From` 转成本类型
/// （`SandboxFault::from(error)`）；调用方按 `code` 分流。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxFault {
    /// 失败类别。
    pub code: SandboxErrorCode,
    /// 给人与模型看的消息。
    pub message: String,
}

impl SandboxFault {
    /// 用码与消息造一个失败面。
    pub fn new(code: SandboxErrorCode, message: impl Into<String>) -> Self {
        SandboxFault {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for SandboxFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for SandboxFault {}

/// 没有可用沙箱后端时的错误（上游 `SandboxUnavailableError`）：码 `SANDBOX_UNAVAILABLE` + **逐字消息**。
///
/// 消息里的平台提示（bubblewrap / Landlock / sandbox-exec / ACL runner）在 P1 保留不改 —— 它是给人与
/// 模型看的可用性提示，不承诺本仓已有那几档（E5 / E6）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxUnavailableError {
    message: String,
}

impl SandboxUnavailableError {
    /// 用被请求的模式造一条消息（不带 runner 失败明细）。
    ///
    /// **宽度口径（本仓与上游的唯一差异，只补 doc、不改签名）**：上游构造函数吃
    /// `ConfinedSandboxMode`（2 值）；本仓按方案附录 A 的 **B41 判法**（「三种 mode 各构造一次，三份
    /// 消息除模式值外相同」）保留 **3 值** `SandboxMode`，于是三种模式的文案都能直接断言。
    ///
    /// 真实调用路径**只应传 confined 模式**（`confine` 只在 confined 模式下抛它）：传
    /// `DangerFullAccess` 会得到一条自相矛盾的消息（消息正文自己在劝调用方改用
    /// `danger-full-access`）。要不要按上游收窄成 2 值，由 CTO 定（见 T3 交付回执的勘误建议）。
    pub fn new(mode: SandboxMode) -> Self {
        SandboxUnavailableError {
            message: Self::render(mode, None),
        }
    }

    /// 同 [`SandboxUnavailableError::new`]，但把 runner 失败的明细接在消息末尾（` Runner failure: …`）。
    pub fn with_detail(mode: SandboxMode, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        SandboxUnavailableError {
            message: Self::render(mode, Some(&detail)),
        }
    }

    /// `new` 与 `with_detail` 共用的一份拼装（逐字照上游）。
    fn render(mode: SandboxMode, detail: Option<&str>) -> String {
        let mut message = format!(
            "sandbox mode \"{}\" is requested but no sandbox backend is usable on this host; \
             refusing to run the command unconfined. Install bubblewrap or run a Landlock-enforcing \
             kernel (Linux), ensure sandbox-exec is usable (macOS), or ensure the ACL \
             restricted-token runner can start (Windows) — otherwise switch the consumer to \
             danger-full-access.",
            mode.as_str()
        );
        if let Some(detail) = detail {
            message.push_str(&format!(" Runner failure: {detail}"));
        }
        message
    }

    /// 码：恒 `SANDBOX_UNAVAILABLE`。
    pub fn code(&self) -> SandboxErrorCode {
        SandboxErrorCode::SandboxUnavailable
    }

    /// 逐字消息。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for SandboxUnavailableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SandboxUnavailableError {}

impl From<SandboxUnavailableError> for SandboxFault {
    fn from(error: SandboxUnavailableError) -> Self {
        SandboxFault::new(error.code(), error.message)
    }
}

/// 后端为可围栏模式准备宿主状态失败（上游 `SandboxPreparationError`）：码 + 消息。
///
/// 抛它之前 provider 会把已经准备好的东西回滚掉，命令不跑。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxPreparationError {
    code: SandboxErrorCode,
    message: String,
}

impl SandboxPreparationError {
    /// 用码与消息造一个错误（码取 `SANDBOX_PREPARATION_FAILED` 或 `SANDBOX_INVALID_TEMP_ROOT`）。
    ///
    /// **码域**：上游是两套窄码类型（`SandboxPreparationErrorCode` 2 值 /
    /// `SandboxEscalationErrorCode` 4 值，另两个码各自单值）；方案 §5.5 的码表是 **8 值统一**，
    /// 构造口沿用同一个 `SandboxErrorCode`（R3 签名级决定，不切窄类型），所以用 `debug_assert!`
    /// 在本类型的构造口守住它的码域：收到别的码是调用方的 bug，不是可观察行为。
    pub fn new(code: SandboxErrorCode, message: impl Into<String>) -> Self {
        debug_assert!(
            matches!(
                code,
                SandboxErrorCode::SandboxPreparationFailed | SandboxErrorCode::SandboxInvalidTempRoot
            ),
            "SandboxPreparationError 的码域只有 SANDBOX_PREPARATION_FAILED / SANDBOX_INVALID_TEMP_ROOT，收到 {code}"
        );
        SandboxPreparationError {
            code,
            message: message.into(),
        }
    }

    /// 失败类别。
    pub fn code(&self) -> SandboxErrorCode {
        self.code
    }

    /// 消息（点名准备步骤与安全下一步）。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for SandboxPreparationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SandboxPreparationError {}

impl From<SandboxPreparationError> for SandboxFault {
    fn from(error: SandboxPreparationError) -> Self {
        SandboxFault::new(error.code(), error.message)
    }
}

/// 一条 root 不能被围栏的错误（上游 `SandboxInvalidRootError`）：码 `SANDBOX_INVALID_ROOT` +
/// 消息 `Invalid <subject> "<path>": <detail>`。
///
/// `subject` 缺省 `additional writable directory`（`None` ⇒ 用缺省）；`sandbox_policy` 里 workspace
/// 根的失败用 `Some("sandbox workspace root")`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxInvalidRootError {
    message: String,
    path: String,
}

impl SandboxInvalidRootError {
    /// 造一条 `Invalid <subject> "<path>": <detail>`（`path` 按 JSON 字符串转义，与上游
    /// `JSON.stringify(path)` 同；`subject` 为 `None` ⇒ `additional writable directory`）。
    pub fn new(path: &str, detail: impl Into<String>, subject: Option<&str>) -> Self {
        let subject = subject.unwrap_or("additional writable directory");
        SandboxInvalidRootError {
            message: format!("Invalid {subject} {}: {}", quote(path), detail.into()),
            path: path.to_string(),
        }
    }

    /// 码：恒 `SANDBOX_INVALID_ROOT`。
    pub fn code(&self) -> SandboxErrorCode {
        SandboxErrorCode::SandboxInvalidRoot
    }

    /// 逐字消息（带调用方写的那个拼写）。
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 被拒的那个路径，**按调用方拼写**（不是 canonical 后的）。
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl fmt::Display for SandboxInvalidRootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SandboxInvalidRootError {}

impl From<SandboxInvalidRootError> for SandboxFault {
    fn from(error: SandboxInvalidRootError) -> Self {
        SandboxFault::new(error.code(), error.message)
    }
}

/// 一次升级请求没产出授权（上游 `SandboxEscalationError`）：4 个升级码 + 给模型看的消息。
///
/// 编排（`approveEscalation`）与三语展示文案不在本单元（归 P1-09，E7）；本单元只落码与词汇。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxEscalationError {
    code: SandboxErrorCode,
    message: String,
}

impl SandboxEscalationError {
    /// 用升级码与消息造一个错误。
    ///
    /// **码域**：上游是窄码类型 `SandboxEscalationErrorCode`（4 值）；方案 §5.5 的码表是
    /// **8 值统一**，构造口沿用同一个 `SandboxErrorCode`（R3 签名级决定，不切窄类型），所以用
    /// `debug_assert!` 在构造口守住 4 个升级码的码域。
    pub fn new(code: SandboxErrorCode, message: impl Into<String>) -> Self {
        debug_assert!(
            matches!(
                code,
                SandboxErrorCode::SandboxEscalationInvalidArgument
                    | SandboxErrorCode::SandboxEscalationUnavailable
                    | SandboxErrorCode::SandboxEscalationRejected
                    | SandboxErrorCode::SandboxEscalationCancelled
            ),
            "SandboxEscalationError 的码域只有 4 个升级码，收到 {code}"
        );
        SandboxEscalationError {
            code,
            message: message.into(),
        }
    }

    /// 失败类别（4 个升级码之一）。
    pub fn code(&self) -> SandboxErrorCode {
        self.code
    }

    /// 给模型看的解释与安全下一步。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for SandboxEscalationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SandboxEscalationError {}

impl From<SandboxEscalationError> for SandboxFault {
    fn from(error: SandboxEscalationError) -> Self {
        SandboxFault::new(error.code(), error.message)
    }
}

/// JSON 字符串转义（与上游 `JSON.stringify(<string>)` 同形：`"…"` 包住、引号 / 反斜杠 / 控字符转义）。
///
/// 上游两处消息（`Invalid <subject> ${JSON.stringify(path)}: …` 与
/// `use the physical directory path ${JSON.stringify(physical)}; …`）都用它，这里共用一份。
pub(crate) fn quote(text: &str) -> String {
    serde_json::Value::String(text.to_string()).to_string()
}
