//! 升级词汇（方案 §6.6 的「升级词汇」；上游 `escalation.ts` 的**词汇那一半**）。
//!
//! 两个围栏家族（bash 的 `tool-bash` 与文件操作的 `tool-fs`）共用这一份词汇：加宽梯子、参数成对校验、
//! 三条模型可见文案、三族 schema 字段。**一个家**是让两个家族的审批序与逐字文案不漂开的手段。
//!
//! 本单元**不做**：`approveEscalation` 编排与 `locales` 三语展示文案（归 P1-09 —— 它才有审批服务；
//! 例外 E7）。四个升级码在 [`crate::sandbox::SandboxErrorCode`] 里。
//!
//! **I2**：本模块不 `use` 任何服务模块，也不碰 `session`。

use crate::sandbox::values::{SandboxErrorCode, SandboxEscalationError, SandboxMode};

/// **严格更宽**的梯子（上游 `WIDER_MODES`）：键 = 调用当前的有效模式，值 = 它可以升级到的模式。
///
/// 梯子在执行期查（不是烘进工具 schema）—— schema 的 enum 是 [`ESCALATION_TARGETS`]（注册表全局），
/// 有效模式却是每调用的真值。
///
/// `danger-full-access` 不在表里（它无可升级）。
pub const WIDER_MODES: [(SandboxMode, &[SandboxMode]); 2] = [
    (
        SandboxMode::ReadOnly,
        &[SandboxMode::WorkspaceWrite, SandboxMode::DangerFullAccess],
    ),
    (
        SandboxMode::WorkspaceWrite,
        &[SandboxMode::DangerFullAccess],
    ),
];

/// 查梯子：当前模式可以升级到的模式（表里没有 ⇒ 空 —— `danger-full-access` 与闭集外的值）。
pub fn wider_modes(mode: SandboxMode) -> &'static [SandboxMode] {
    WIDER_MODES
        .iter()
        .find(|(from, _)| *from == mode)
        .map(|(_, targets)| *targets)
        .unwrap_or(&[])
}

/// 升级目标的闭集词汇（上游 `ESCALATION_TARGETS`）：**2 值**，一个调用可能升级到的全部模式。
///
/// `read-only` 是地板（没有东西升级到它）。只要挂载的能力围栏就 advertise 这个 enum —— 把它裁成
/// 「比部署默认更宽的那几档」会让有效模式在默认之下的会话（例如默认 `danger-full-access` 而会话被
/// 收窄）没有把手。
pub const ESCALATION_TARGETS: [SandboxMode; 2] =
    [SandboxMode::WorkspaceWrite, SandboxMode::DangerFullAccess];

/// 校验 schema 表达不出来的那对升级参数（上游 `validateEscalationArgs`）：`sandbox_permissions` 与
/// `justification` **必须同行**，且 justification 必须是非空的一句话。
///
/// 三条消息**逐字**（码恒 `SANDBOX_ESCALATION_INVALID_ARGUMENT`）：
///
/// 1. 给了 `sandbox_permissions` 没给 `justification` ⇒
///    `invalid escalation: sandbox_permissions requires a justification`；
/// 2. 给了 `justification` 没给 `sandbox_permissions` ⇒
///    `invalid escalation: justification is only valid together with sandbox_permissions`；
/// 3. `justification` 只有空白 ⇒ `invalid justification: expected a non-empty sentence`。
pub fn validate_escalation_args(
    sandbox_permissions: Option<&str>,
    justification: Option<&str>,
) -> Result<(), SandboxEscalationError> {
    if sandbox_permissions.is_some() && justification.is_none() {
        return Err(escalation_error(
            "invalid escalation: sandbox_permissions requires a justification",
        ));
    }
    if justification.is_some() && sandbox_permissions.is_none() {
        return Err(escalation_error(
            "invalid escalation: justification is only valid together with sandbox_permissions",
        ));
    }
    if justification.is_some_and(|value| value.trim().is_empty()) {
        return Err(escalation_error(
            "invalid justification: expected a non-empty sentence",
        ));
    }
    Ok(())
}

/// 一条 `SANDBOX_ESCALATION_INVALID_ARGUMENT` 错误（注释里那条消息是模型可见文案，逐字）。
fn escalation_error(message: &str) -> SandboxEscalationError {
    SandboxEscalationError::new(SandboxErrorCode::SandboxEscalationInvalidArgument, message)
}

/// **模型可见**的拒绝标记（上游 `sandboxDenialMarker`）：两个围栏家族都教、都用同一条词汇，于是模型
/// 无论被内核拒了一次 bash 文件效果、还是被文件围栏拒了一次变更，认出的都是同一行。
///
/// 逐字：`[sandbox: file access denied under <mode> mode]`。
pub fn sandbox_denial_marker(mode: SandboxMode) -> String {
    format!("[sandbox: file access denied under {mode} mode]")
}

/// 同一轮的**升级提示**（上游 `escalationHintMarker`）：随拒绝一起回来，提示就挂在决策点上，不指望
/// 模型记得工具描述里的话。
///
/// `subject` 是家族对被拒动作的名词（bash 用 `command`、文件变更用 `operation`、PTC 用 `program`）。
///
/// 逐字：`[sandbox: escalation available — retry this exact <subject> once with sandbox_permissions
/// (the narrowest wider mode that suffices) + justification; the approval prompt asks the user]`。
pub fn escalation_hint_marker(subject: &str) -> String {
    format!(
        "[sandbox: escalation available — retry this exact {subject} once with sandbox_permissions \
         (the narrowest wider mode that suffices) + justification; the approval prompt asks the user]"
    )
}

/// **模型可见**的 `sandbox_permissions` 参数描述（上游 `sandboxPermissionsDescription`）：每个围栏家族
/// 都带这份升级规则。
///
/// `subject` 同 [`escalation_hint_marker`]。
///
/// 逐字：`The narrowest wider sandbox mode for a one-shot retry of the exact <subject> the sandbox
/// just denied; the retry asks the user for approval.`
pub fn sandbox_permissions_description(subject: &str) -> String {
    format!(
        "The narrowest wider sandbox mode for a one-shot retry of the exact {subject} the sandbox \
         just denied; the retry asks the user for approval."
    )
}

/// 一族工具的升级参数 schema 字段（上游 `EscalationSchemaFields` 的三族之一）。
///
/// `sandbox_permissions` 的 enum 钉住闭集目标词汇（[`ESCALATION_TARGETS`]），「严格更宽」的判定在每次
/// 调用的执行期做（见 [`WIDER_MODES`]）。两条描述**逐字**。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EscalationSchemaFields {
    /// 家族名：`command`（bash 家族）/ `operation`（文件操作家族）/ `program`（PTC `run_code`）。
    pub family: &'static str,
    /// 该家族在提示 / 拒绝 / 参数描述文案里的 `subject`（`command` / `operation` / `program`）。
    ///
    /// 注意：文件操作家族的 subject 是 `operation` 而**不是** `file`；它的 justification 描述里写的是
    /// `file operation`（逐字见下表）。
    pub subject: &'static str,
    /// `sandbox_permissions` 的 enum：恒为闭集 [`ESCALATION_TARGETS`]。
    pub targets: [SandboxMode; 2],
    /// `sandbox_permissions` 的描述（逐字照上游）。
    pub sandbox_permissions_description: &'static str,
    /// `justification` 的描述（逐字照上游；`user’s` 是 U+2019 的全角撇号，与上游同）。
    pub justification_description: &'static str,
}

/// 三族升级 schema 字段（方案 §6.6；上游 `tool-bash` / `tool-fs` / `tool-registry-ptc` 各自的
/// `sandbox_permissions` + `justification` 字段）。
///
/// - **command**：`sandbox_permissions` 的描述来自 [`sandbox_permissions_description`]（·command·）；
/// - **operation**：同上，subject 用 `operation`；
/// - **program**：PTC 的 `sandbox_permissions` 与 `justification` 描述是它自己那份固定文案。
///
/// 表中 `command` / `operation` 两族的 `sandbox_permissions_description` 与
/// [`sandbox_permissions_description`] 函数**必须同步**（上游两处同源）；B43 的逐字断言兜底。
pub const ESCALATION_SCHEMA_FIELDS: [EscalationSchemaFields; 3] = [
    EscalationSchemaFields {
        family: "command",
        subject: "command",
        targets: ESCALATION_TARGETS,
        sandbox_permissions_description:
            "The narrowest wider sandbox mode for a one-shot retry of \
            the exact command the sandbox just denied; the retry asks the user for approval.",
        justification_description: "Required with sandbox_permissions: one sentence for the user \
            explaining why this exact command needs the wider access. Use the language of the \
            user’s current request.",
    },
    EscalationSchemaFields {
        family: "operation",
        subject: "operation",
        targets: ESCALATION_TARGETS,
        sandbox_permissions_description:
            "The narrowest wider sandbox mode for a one-shot retry of \
            the exact operation the sandbox just denied; the retry asks the user for approval.",
        justification_description: "Required with sandbox_permissions: one sentence for the user \
            explaining why this exact file operation needs the wider access. Use the language of \
            the user’s current request.",
    },
    EscalationSchemaFields {
        family: "program",
        subject: "program",
        targets: ESCALATION_TARGETS,
        sandbox_permissions_description: "Wider sandbox mode for this complete program execution; \
            requires justification and approval.",
        justification_description: "Reason this complete program needs wider access, shown to the \
            user for approval. Use the language of the user’s current request.",
    },
];
