//! 段序与 context 序的常量表 + 码元名序（方案 §4.1 / §5.1 / §6.1；账本 P104-B2 / B7）。
//!
//! - [`PromptSectionOrder`]：33 个段位置，名字与数字**逐字取自上游 `SECTION_ORDERS``（`index.ts`）；
//! - [`PromptContextOrder`]：8 个 context 位置，取自上游 `CONTEXT_ORDERS`；
//! - [`compare_names`]：**UTF-16 码元序**（JS `String` 口径，D-P1-04-10）——locale 无关，
//!   每台机器上的顺序一致；补充平面的字符按代理对（0xD800–0xDFFF）比，与 UTF-8 字节序不同；
//! - [`compare_section_order`]：段排序用 `f64::total_cmp`（NaN 也有确定位置），再退化到名字。
//!
//! 本文件是值层：不 `use` 服务 / 注册表面，不碰 `Context` 与会话。

use std::cmp::Ordering;

/// 段位置名（上游 `SECTION_ORDERS` 的 33 个键）与它的数值位置。
///
/// 数字**逐字**取自上游表（如 `HARNESS_IDENTITY = -1000`、`DEPLOYMENT_PERSONA_SUFFIX = 10200`）；
/// 变体名是上游键名的 UpperCamel 形（`TOOL_BASH` → `ToolBash`），[`PromptSectionOrder::as_str`]
/// 给回上游键名。`P1-04` 的 `guidance` 段落用 `order` 字段里的**键名字符串**走
/// [`PromptSectionOrder::from_name`] 查表（方案 §4.4 ③）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptSectionOrder {
    /// `HARNESS_IDENTITY = -1000`。
    HarnessIdentity,
    /// `DEPLOYMENT_PERSONA_PREFIX = 0`。
    DeploymentPersonaPrefix,
    /// `BEHAVIOR_PROGRESS_UPDATES = 100`。
    BehaviorProgressUpdates,
    /// `PLAN_POLICY = 500`。
    PlanPolicy,
    /// `TEAM_POLICY = 600`。
    TeamPolicy,
    /// `PTC_ONLY = 800`。
    PtcOnly,
    /// `FILE_REFERENCE = 900`。
    FileReference,
    /// `TOOL_BASH = 1000`。
    ToolBash,
    /// `TOOL_PWSH = 1010`。
    ToolPwsh,
    /// `TOOL_READ = 1100`。
    ToolRead,
    /// `TOOL_WRITE = 1200`。
    ToolWrite,
    /// `TOOL_EDIT = 1300`。
    ToolEdit,
    /// `TOOL_APPLY_PATCH = 1350`。
    ToolApplyPatch,
    /// `TOOL_GLOB = 1400`。
    ToolGlob,
    /// `TOOL_GREP = 1500`。
    ToolGrep,
    /// `TOOL_JOBS = 1600`。
    ToolJobs,
    /// `TOOL_PTY = 1700`。
    ToolPty,
    /// `TOOL_PTY_PANEL = 1710`。
    ToolPtyPanel,
    /// `TOOL_WEB_SEARCH = 2000`。
    ToolWebSearch,
    /// `TOOL_WEB_FETCH = 2100`。
    ToolWebFetch,
    /// `TOOL_LSP = 2200`。
    ToolLsp,
    /// `TOOL_SESSION_QUERY = 2300`。
    ToolSessionQuery,
    /// `TOOL_GOAL = 2400`。
    ToolGoal,
    /// `TOOL_SCHEDULE = 2500`。
    ToolSchedule,
    /// `TOOL_SUBAGENT = 2800`。
    ToolSubagent,
    /// `TOOL_REPORT = 2900`。
    ToolReport,
    /// `TOOL_COMPUTER_USE = 3000`。
    ToolComputerUse,
    /// `MCP_SERVERS = 3100`。
    McpServers,
    /// `TOOLS_SDK = 5000`。
    ToolsSdk,
    /// `DELIVERABLE_FILE_REFERENCES = 9000`。
    DeliverableFileReferences,
    /// `HARNESS_SOURCE = 10000`。
    HarnessSource,
    /// `WEB_SURFACE = 10100`。
    WebSurface,
    /// `DEPLOYMENT_PERSONA_SUFFIX = 10200`。
    DeploymentPersonaSuffix,
}

impl PromptSectionOrder {
    /// 全部 33 个位置（上游表的声明序 = 数值升序）。
    pub const ALL: [PromptSectionOrder; 33] = [
        PromptSectionOrder::HarnessIdentity,
        PromptSectionOrder::DeploymentPersonaPrefix,
        PromptSectionOrder::BehaviorProgressUpdates,
        PromptSectionOrder::PlanPolicy,
        PromptSectionOrder::TeamPolicy,
        PromptSectionOrder::PtcOnly,
        PromptSectionOrder::FileReference,
        PromptSectionOrder::ToolBash,
        PromptSectionOrder::ToolPwsh,
        PromptSectionOrder::ToolRead,
        PromptSectionOrder::ToolWrite,
        PromptSectionOrder::ToolEdit,
        PromptSectionOrder::ToolApplyPatch,
        PromptSectionOrder::ToolGlob,
        PromptSectionOrder::ToolGrep,
        PromptSectionOrder::ToolJobs,
        PromptSectionOrder::ToolPty,
        PromptSectionOrder::ToolPtyPanel,
        PromptSectionOrder::ToolWebSearch,
        PromptSectionOrder::ToolWebFetch,
        PromptSectionOrder::ToolLsp,
        PromptSectionOrder::ToolSessionQuery,
        PromptSectionOrder::ToolGoal,
        PromptSectionOrder::ToolSchedule,
        PromptSectionOrder::ToolSubagent,
        PromptSectionOrder::ToolReport,
        PromptSectionOrder::ToolComputerUse,
        PromptSectionOrder::McpServers,
        PromptSectionOrder::ToolsSdk,
        PromptSectionOrder::DeliverableFileReferences,
        PromptSectionOrder::HarnessSource,
        PromptSectionOrder::WebSurface,
        PromptSectionOrder::DeploymentPersonaSuffix,
    ];

    /// 上游键名（`HARNESS_IDENTITY` / `TOOL_BASH` / …）。
    pub const fn as_str(self) -> &'static str {
        match self {
            PromptSectionOrder::HarnessIdentity => "HARNESS_IDENTITY",
            PromptSectionOrder::DeploymentPersonaPrefix => "DEPLOYMENT_PERSONA_PREFIX",
            PromptSectionOrder::BehaviorProgressUpdates => "BEHAVIOR_PROGRESS_UPDATES",
            PromptSectionOrder::PlanPolicy => "PLAN_POLICY",
            PromptSectionOrder::TeamPolicy => "TEAM_POLICY",
            PromptSectionOrder::PtcOnly => "PTC_ONLY",
            PromptSectionOrder::FileReference => "FILE_REFERENCE",
            PromptSectionOrder::ToolBash => "TOOL_BASH",
            PromptSectionOrder::ToolPwsh => "TOOL_PWSH",
            PromptSectionOrder::ToolRead => "TOOL_READ",
            PromptSectionOrder::ToolWrite => "TOOL_WRITE",
            PromptSectionOrder::ToolEdit => "TOOL_EDIT",
            PromptSectionOrder::ToolApplyPatch => "TOOL_APPLY_PATCH",
            PromptSectionOrder::ToolGlob => "TOOL_GLOB",
            PromptSectionOrder::ToolGrep => "TOOL_GREP",
            PromptSectionOrder::ToolJobs => "TOOL_JOBS",
            PromptSectionOrder::ToolPty => "TOOL_PTY",
            PromptSectionOrder::ToolPtyPanel => "TOOL_PTY_PANEL",
            PromptSectionOrder::ToolWebSearch => "TOOL_WEB_SEARCH",
            PromptSectionOrder::ToolWebFetch => "TOOL_WEB_FETCH",
            PromptSectionOrder::ToolLsp => "TOOL_LSP",
            PromptSectionOrder::ToolSessionQuery => "TOOL_SESSION_QUERY",
            PromptSectionOrder::ToolGoal => "TOOL_GOAL",
            PromptSectionOrder::ToolSchedule => "TOOL_SCHEDULE",
            PromptSectionOrder::ToolSubagent => "TOOL_SUBAGENT",
            PromptSectionOrder::ToolReport => "TOOL_REPORT",
            PromptSectionOrder::ToolComputerUse => "TOOL_COMPUTER_USE",
            PromptSectionOrder::McpServers => "MCP_SERVERS",
            PromptSectionOrder::ToolsSdk => "TOOLS_SDK",
            PromptSectionOrder::DeliverableFileReferences => "DELIVERABLE_FILE_REFERENCES",
            PromptSectionOrder::HarnessSource => "HARNESS_SOURCE",
            PromptSectionOrder::WebSurface => "WEB_SURFACE",
            PromptSectionOrder::DeploymentPersonaSuffix => "DEPLOYMENT_PERSONA_SUFFIX",
        }
    }

    /// 数值位置（`f64`：与 `PromptSection.order` 同型）。
    pub const fn order(self) -> f64 {
        match self {
            PromptSectionOrder::HarnessIdentity => -1000.0,
            PromptSectionOrder::DeploymentPersonaPrefix => 0.0,
            PromptSectionOrder::BehaviorProgressUpdates => 100.0,
            PromptSectionOrder::PlanPolicy => 500.0,
            PromptSectionOrder::TeamPolicy => 600.0,
            PromptSectionOrder::PtcOnly => 800.0,
            PromptSectionOrder::FileReference => 900.0,
            PromptSectionOrder::ToolBash => 1000.0,
            PromptSectionOrder::ToolPwsh => 1010.0,
            PromptSectionOrder::ToolRead => 1100.0,
            PromptSectionOrder::ToolWrite => 1200.0,
            PromptSectionOrder::ToolEdit => 1300.0,
            PromptSectionOrder::ToolApplyPatch => 1350.0,
            PromptSectionOrder::ToolGlob => 1400.0,
            PromptSectionOrder::ToolGrep => 1500.0,
            PromptSectionOrder::ToolJobs => 1600.0,
            PromptSectionOrder::ToolPty => 1700.0,
            PromptSectionOrder::ToolPtyPanel => 1710.0,
            PromptSectionOrder::ToolWebSearch => 2000.0,
            PromptSectionOrder::ToolWebFetch => 2100.0,
            PromptSectionOrder::ToolLsp => 2200.0,
            PromptSectionOrder::ToolSessionQuery => 2300.0,
            PromptSectionOrder::ToolGoal => 2400.0,
            PromptSectionOrder::ToolSchedule => 2500.0,
            PromptSectionOrder::ToolSubagent => 2800.0,
            PromptSectionOrder::ToolReport => 2900.0,
            PromptSectionOrder::ToolComputerUse => 3000.0,
            PromptSectionOrder::McpServers => 3100.0,
            PromptSectionOrder::ToolsSdk => 5000.0,
            PromptSectionOrder::DeliverableFileReferences => 9000.0,
            PromptSectionOrder::HarnessSource => 10000.0,
            PromptSectionOrder::WebSurface => 10100.0,
            PromptSectionOrder::DeploymentPersonaSuffix => 10200.0,
        }
    }

    /// 按上游键名查（`from_name("TOOL_BASH")`）；不在表里 ⇒ `None`（`guidance` 的未知名字
    /// 由调用方转成 [`crate::system_prompt::fault::PromptFault::UnknownSectionOrder`]）。
    pub fn from_name(name: &str) -> Option<Self> {
        PromptSectionOrder::ALL
            .into_iter()
            .find(|order| order.as_str() == name)
    }
}

/// context 位置名（上游 `CONTEXT_ORDERS` 的 8 个键）与它的数值位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptContextOrder {
    /// `WORKING_DIRECTORY = 100`。
    WorkingDirectory,
    /// `OTHER_DIRECTORIES = 105`。
    OtherDirectories,
    /// `SANDBOX_POLICY = 110`。
    SandboxPolicy,
    /// `APPROVAL_POLICY = 115`。
    ApprovalPolicy,
    /// `SUBAGENT_DELEGATION = 120`。
    SubagentDelegation,
    /// `HARNESS_SOURCE = 200`。
    HarnessSource,
    /// `WEB_SURFACE = 210`。
    WebSurface,
    /// `PLUGIN_CLIS = 220`。
    PluginClis,
}

impl PromptContextOrder {
    /// 全部 8 个位置（上游表的声明序 = 数值升序）。
    pub const ALL: [PromptContextOrder; 8] = [
        PromptContextOrder::WorkingDirectory,
        PromptContextOrder::OtherDirectories,
        PromptContextOrder::SandboxPolicy,
        PromptContextOrder::ApprovalPolicy,
        PromptContextOrder::SubagentDelegation,
        PromptContextOrder::HarnessSource,
        PromptContextOrder::WebSurface,
        PromptContextOrder::PluginClis,
    ];

    /// 上游键名（`WORKING_DIRECTORY` / …）。
    pub const fn as_str(self) -> &'static str {
        match self {
            PromptContextOrder::WorkingDirectory => "WORKING_DIRECTORY",
            PromptContextOrder::OtherDirectories => "OTHER_DIRECTORIES",
            PromptContextOrder::SandboxPolicy => "SANDBOX_POLICY",
            PromptContextOrder::ApprovalPolicy => "APPROVAL_POLICY",
            PromptContextOrder::SubagentDelegation => "SUBAGENT_DELEGATION",
            PromptContextOrder::HarnessSource => "HARNESS_SOURCE",
            PromptContextOrder::WebSurface => "WEB_SURFACE",
            PromptContextOrder::PluginClis => "PLUGIN_CLIS",
        }
    }

    /// 数值位置（`f64`：与 `PromptContext.order` 同型）。
    pub const fn order(self) -> f64 {
        match self {
            PromptContextOrder::WorkingDirectory => 100.0,
            PromptContextOrder::OtherDirectories => 105.0,
            PromptContextOrder::SandboxPolicy => 110.0,
            PromptContextOrder::ApprovalPolicy => 115.0,
            PromptContextOrder::SubagentDelegation => 120.0,
            PromptContextOrder::HarnessSource => 200.0,
            PromptContextOrder::WebSurface => 210.0,
            PromptContextOrder::PluginClis => 220.0,
        }
    }

    /// 按上游键名查；不在表里 ⇒ `None`。
    pub fn from_name(name: &str) -> Option<Self> {
        PromptContextOrder::ALL
            .into_iter()
            .find(|order| order.as_str() == name)
    }
}

/// 段位置的数值（上游 `getSectionOrder` 的模块级纯函数形，§4.3）。
pub const fn get_section_order(order: PromptSectionOrder) -> f64 {
    order.order()
}

/// context 位置的数值（上游 `getContextOrder` 的模块级纯函数形，§4.3）。
pub const fn get_context_order(order: PromptContextOrder) -> f64 {
    order.order()
}

/// 名字比较：**UTF-16 码元序**（JS `String` 的 `<` / `>` 口径）。
///
/// 用 `encode_utf16()` 比较而不是 `str::cmp`（UTF-8 字节序）或标量值序：补充平面的字符
/// （如 U+20000）在 UTF-16 里是代理对（0xD840 开头），排在 U+E000–U+FFFF 之前，而 UTF-8 字节序
/// 会把它排到后面——AC4 的逐字对齐要求前者（D-P1-04-10，`token_meter` 同一条口径）。
pub fn compare_names(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// 段排序：`order` 升序（`f64::total_cmp`，NaN 也有确定位置），相等再按名字的码元序。
pub fn compare_section_order(a_order: f64, a_name: &str, b_order: f64, b_name: &str) -> Ordering {
    a_order
        .total_cmp(&b_order)
        .then_with(|| compare_names(a_name, b_name))
}
