//! `sandbox_policy`：文件效果**策略服务**（P1-07 / T6；方案 v1.0 §4.1 / §5.3 / §5.4 / §6.7 / §7.7 / §8 的 I4·I10
//! + v1.2 修订页 §2–§5；账本 P107-B54…B62）。
//!
//! 对应上游 `@deepseek-ai/dsh-sandbox-policy`（`packages/sandbox/sandbox-policy/src/index.ts` 296 行 +
//! `session-mode.ts` 42 行）：把「部署默认 / 会话最后一条 `sandbox/mode` / 父执行令牌 / 显式 mode」收敛成
//! 一份 [`SandboxExecutionPolicy`]，并把当前策略讲给模型听。
//!
//! | 面 | 内容 |
//! |---|---|
//! | 服务 [`SandboxPolicyService`]（键 [`SANDBOX_POLICY`] = `sandboxPolicy`） | 配置三字段的现读面 + `resolve` 四级优先序 + 会话目录来源（端口 → 会话头 `cwd` → 配置 root）+ 两个注册口 + `override_of` |
//! | 配置 [`SandboxPolicyConfig`] | `mode`（缺省 `read-only`，闭集三值）/ `workspaceRoot`（绝对 + 无 NUL，缺省进程当前目录）/ `additionalWritableRoots`（每条绝对 + 无 NUL、去重、空 ⇒ 无）—— 两条错误消息逐字照 §5.3 |
//! | 会话目录端口 [`WorkspaceDirectoryPort`] / [`SANDBOX_WORKSPACE_ROOT`] | D-P1-07-17（例外 E14）：**只定义并读它**，实现归 P1-10（`working-directory`） |
//! | 事件写面 [`session_mode`] | `set_sandbox_mode` / `set_delegated_sandbox_mode` 一次恰写一条 `sandbox/mode`（`surface: None`）+ `sandboxMode` 投影（键 / `stateVersion 1` / init `None`） |
//! | 运行上下文段 [`POLICY_CONTEXT_NAME`]（`sandbox:policy`） | 插件构造后 `ctx.inject(["systemPrompt"], …)` 注册：`order = PromptContextOrder::SandboxPolicy`（110）、`ContextText::Dynamic`；无会话 ⇒ 空串，否则三段文案逐字（§6.7） |
//! | 插件 [`SandboxPolicyPlugin`]（`sandbox-policy`） | `inject = ["sessionProjections"]`；顺序 = 解析配置 → 注册 `sandboxMode` 投影 → `provide` 服务 → `ctx.inject(["systemPrompt"], …)` 注册段 |
//!
//! ## 优先序（方案 §6.7 / §7.7）
//!
//! `resolve({session, mode, parent})`：
//!
//! 1. `request.mode`（显式）；
//! 2. `request.parent` 的执行令牌覆盖（[`SandboxPolicyService::register_execution_mode`] 注册过才有）；
//! 3. 会话最后一条 `sandbox/mode`（[`SandboxPolicyService::override_of`]）；
//! 4. 部署默认（配置 `mode`）。
//!
//! 目录来源：端口 [`SANDBOX_WORKSPACE_ROOT`] → `session.header.cwd` → 配置 `workspaceRoot`（取到后必须绝对且无
//! NUL，否则 [`SandboxInvalidRootError`]，`subject = "sandbox workspace root"`）。**不缓存**（每次 `resolve`
//! 现读投影状态 + 两张覆盖表 + 目录端口）；已解析的策略在调用方手里，注册只影响后续解析。
//!
//! ## 效果归属（两个注册口）
//!
//! 两个注册口各把**调用方**的 `ctx: &Context` 传进来，`ctx.effect(...)` 挂在**调用方**的 fiber 上（与上游
//! JSDoc「The calling context owns the effect; disposal removes only this registration」一致；本仓先例
//! `SessionProjectionRegistry::register(&ctx, def)` / `SystemPrompt::context(&ctx, context)`）：
//! **调用方 fiber 卸载 ⇒ grant / 执行令牌覆盖自动回收**。插件卸载 / 重载后，已登记给调用方的条目不再生效
//! （状态表不跨插件代际保留：重载会新建 `PolicyState`，旧条目随之失效）。
//!
//! ## 边界（方案 §4.2 规则 3 / 4，I4）
//!
//! 本模块**不 `use`** `fs` / `fs_local` / `fs_sandbox` / `fs_patch` / `tools` / `llm*` / `agent*`
//! （`agent_loop` 也算 agent 面）；只依赖 `crate::sandbox`（值类型 + 值层里共用的 `quote`）、
//! `session` / `session_store` / `session_projection` / `system_prompt` / `error`。
//!
//! **会话级 grants 的键 = `SessionId`**（方案 §6.7 的 `&Session` 形状）：上游是 `WeakMap<Session, …>`，对象
//! 身份在 resume / fork 之后换人 ⇒ 旧 grant 自然失效（上游 JSDoc：Grants are runtime-only and must be
//! registered again after resume or fork）。本仓按方案的 `&Session` 拿不到稳定的会话对象身份，所以**同 id 的
//! 新会话（resume / fork）在旧 disposer 未释放时会继承旧 grant** —— 这是方案形状的后果（不是本卡选的），
//! 记给 T7 落 `docs/parity-p1.md` B59 / §10 例外。
//!
//! ## 签名级口径（R3，回执里列清单）
//!
//! 1. 上游的 `Symbol` 令牌 → [`ExecutionModeToken`]（本模块自持的自增 `u64`，与 `tools::execution::ExecutionToken`
//!    同形但**不同型**）：I4 不许本模块碰 `tools` 面，而 `ExecutionToken` 是 P1-05 的私域值；
//! 2. [`SandboxPolicyService::register_writable_root`] 的失败面 → [`RegisterWritableRootError`]（枚举），
//!    而不是 `CordisError`：内核 `ErrorCode` 是闭集，装不下 `SANDBOX_INVALID_ROOT`（B59 的「码」判法要可
//!    观察）；`ctx.effect` 的注册门拒绝仍是原 `CordisError`，包在 `Registration` 变体里；
//! 3. 两个注册口各加一个**调用方的** `ctx: &Context`（方案 §6.7 的签名没有它）：
//!    `register_writable_root(&self, ctx, session, directory)` 与
//!    `register_execution_mode(&self, ctx, token, mode)` —— effect 归调用方（上游 JSDoc 与仓内先例），
//!    语义与上游一致，**不是口径变更**。

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, Inject, LocalBoxFuture, Plugin, ServiceKey};
use serde_json::Value as JsonValue;

use crate::sandbox::values::quote;
use crate::sandbox::{SandboxExecutionPolicy, SandboxInvalidRootError, SandboxMode};
use crate::session::SessionId;
use crate::session_projection::{ProjectionHandle, SESSION_PROJECTIONS};
use crate::session_store::Session;
use crate::system_prompt::context::AssembleContext;
use crate::system_prompt::order::PromptContextOrder;
use crate::system_prompt::service::SYSTEM_PROMPT;
use crate::system_prompt::values::{ContextText, PromptContext};

pub mod session_mode;

pub use session_mode::{
    sandbox_mode_projection, set_delegated_sandbox_mode, set_sandbox_mode, DELEGATION_SOURCE,
    SANDBOX_MODE_EVENT, SANDBOX_MODE_KEY, SANDBOX_MODE_STATE_VERSION,
};

/// 服务键：`sandboxPolicy`（方案 §6.7）。
pub const SANDBOX_POLICY: ServiceKey<SandboxPolicyService> = ServiceKey::new("sandboxPolicy");

/// 会话目录端口的服务键：`sandboxWorkspaceRoot`（D-P1-07-17；实现归 P1-10）。
pub const SANDBOX_WORKSPACE_ROOT: ServiceKey<Rc<dyn WorkspaceDirectoryPort>> =
    ServiceKey::new("sandboxWorkspaceRoot");

/// 插件名（方案 §4.1 / §5.3：`sandbox-policy`）。
pub const PLUGIN_NAME: &str = "sandbox-policy";

/// 运行上下文段的名字（方案 §6.7：`sandbox:policy`）。
pub const POLICY_CONTEXT_NAME: &str = "sandbox:policy";

/// 配置键：`mode`。
const KEY_MODE: &str = "mode";
/// 配置键：`workspaceRoot`。
const KEY_WORKSPACE_ROOT: &str = "workspaceRoot";
/// 配置键：`additionalWritableRoots`。
const KEY_ADDITIONAL_WRITABLE_ROOTS: &str = "additionalWritableRoots";

/// 配置 `workspaceRoot` 非法时的消息（**逐字**，方案 §5.3；前缀 `sandbox-policy: `）。
const WORKSPACE_ROOT_MESSAGE: &str =
    "workspace root must be an absolute execution-world path without NUL bytes";

/// 配置 `additionalWritableRoots` 非法时的消息（**逐字**，方案 §5.3；前缀 `sandbox-policy: `）。
const WRITABLE_DIRECTORIES_MESSAGE: &str =
    "writable directories must be absolute execution-world paths without NUL bytes";

/// 会话目录不合法时 [`SandboxInvalidRootError`] 的 `subject`（方案 §6.7）。
const WORKSPACE_ROOT_SUBJECT: &str = "sandbox workspace root";

/// 会话目录不合法时 [`SandboxInvalidRootError`] 的 `detail`（方案 §6.7，逐字）。
const WORKSPACE_ROOT_DETAIL: &str =
    "the Session working directory must be an absolute execution-world path without NUL bytes";

/// `register_writable_root` 的目录拼写不合法时的 `detail`（`subject` 缺省 `additional writable directory`）。
const GRANT_ROOT_DETAIL: &str =
    "the writable directory must be an absolute execution-world path without NUL bytes";

/// `read-only` 的策略上下文段文案（**逐字**，方案 §6.7 / 上游 `renderPolicyContext`）。
const READ_ONLY_TEXT: &str = "Current DSH file policy: read-only. Any available operation enforced by the DSH file sandbox cannot modify files in the standing mode. Do not refuse a required modification from this policy alone: try an available tool normally and follow any denial and escalation guidance it returns.";

/// `danger-full-access` 的策略上下文段文案（**逐字**，方案 §6.7）。
const DANGER_FULL_ACCESS_TEXT: &str = "Current DSH file policy: danger-full-access. The DSH file sandbox does not restrict file modifications by available operations.";

/// `workspace-write` 有追加根时的那句 Windows 注记（**逐字**，方案 §6.7）。
const WINDOWS_GRANTS_NOTE: &str =
    "On Windows, these additional grants apply to file tools only, not sandboxed processes.";
/// 会话目录端口（D-P1-07-17 / 例外 E14）：上游直接 `ctx.get('workingDirectory')`，Rust 走这个端口。
///
/// 本模块**只定义并读它**（每次 `resolve` 现读）；实现归 P1-10（`working-directory`）。端口缺席 ⇒ 落回
/// 会话头 `cwd` / 配置 root，不报错。
pub trait WorkspaceDirectoryPort {
    /// 该会话当前的执行世界目录；`None` ⇒ 没有目录覆盖（回落会话头 `cwd` / 配置 root）。
    fn get(&self, session: &SessionId) -> Option<String>;
}

/// 执行令牌（上游 `Symbol` 身份的形态替换；方案 §6.7 的 `register_execution_mode(token, …)` /
/// `SandboxPolicyRequest::parent`）。
///
/// 形态与 `tools::execution::ExecutionToken` 同（进程内自增 `u64`、两次铸造不相等），但**不同型**：
/// 方案 §4.2 的 I4 不许 `sandbox_policy` 碰 `tools` 面（低层策略服务不认识工具面）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExecutionModeToken(u64);

thread_local! {
    static NEXT_EXECUTION_MODE_TOKEN: Cell<u64> = const { Cell::new(1) };
}

impl ExecutionModeToken {
    /// 铸一个新令牌（线程内自增，从 1 起）。
    pub fn next() -> Self {
        let value = NEXT_EXECUTION_MODE_TOKEN.with(|next| {
            let value = next.get();
            next.set(value + 1);
            value
        });
        Self(value)
    }

    /// 序号值（诊断用）。
    pub fn value(self) -> u64 {
        self.0
    }
}

/// 配置不合法时的错（`plugin.invalid`，消息带 `sandbox-policy: ` 前缀）。
fn plugin_error(detail: impl fmt::Display) -> CordisError {
    CordisError::new(
        cordis_core::ErrorCode::PluginInvalid,
        format!("{PLUGIN_NAME}: {detail}"),
    )
}

/// 配置形状非法（`sandbox-policy: invalid config: …`，点名配置键）。
fn invalid_config(detail: impl fmt::Display) -> CordisError {
    plugin_error(format!("invalid config: {detail}"))
}

/// 一条「执行世界路径」是否合法：**绝对**且**无 NUL**（绝对拼写用 `Path::is_absolute` 判，与
/// `sandbox::roots` 同口径、可移植）。
fn is_execution_world_path(path: &str) -> bool {
    !path.contains('\0') && Path::new(path).is_absolute()
}

/// `sandbox-policy` 的配置三字段（方案 §5.3 + D-P1-07-16）。
///
/// `mode` 缺省 `read-only`（fail-safe）；`workspaceRoot` 缺省**进程当前目录**（构造时解析成绝对）；
/// `additionalWritableRoots` 缺省空（空 ⇒ 无）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxPolicyConfig {
    /// 部署默认模式（缺省 [`SandboxMode::ReadOnly`]）。
    pub mode: SandboxMode,
    /// 兜底 workspace 根（绝对、无 NUL；缺省 = 进程当前目录）。
    pub workspace_root: String,
    /// 配置的追加可写根（每条绝对、无 NUL、已去重；空 = 没有）。
    pub additional_writable_roots: Vec<String>,
}

impl SandboxPolicyConfig {
    /// 从插件配置 JSON 解析三字段（`null` 当作全默认；缺省字段走默认值）。
    ///
    /// # Errors
    ///
    /// `plugin.invalid`：顶层不是对象 / 有不认识的键 / 字段类型不对 / `mode` 不在闭集三值内（点名
    /// `mode`）/ `workspaceRoot` 或 `additionalWritableRoots` 不是「绝对 + 无 NUL」的拼写（两条消息逐字
    /// 照方案 §5.3）/ 取不到进程当前目录。
    pub fn from_value(value: &JsonValue) -> Result<Self, CordisError> {
        let object = match value {
            JsonValue::Null => {
                return Ok(SandboxPolicyConfig {
                    mode: SandboxMode::ReadOnly,
                    workspace_root: process_current_dir()?,
                    additional_writable_roots: Vec::new(),
                })
            }
            JsonValue::Object(object) => object,
            other => {
                return Err(invalid_config(format!(
                    "the config must be an object with optional \"mode\", \"workspaceRoot\" and \"additionalWritableRoots\", got {other}"
                )))
            }
        };
        for key in object.keys() {
            if !matches!(
                key.as_str(),
                KEY_MODE | KEY_WORKSPACE_ROOT | KEY_ADDITIONAL_WRITABLE_ROOTS
            ) {
                return Err(invalid_config(format!(
                    "unexpected config key \"{key}\" (only \"{KEY_MODE}\", \"{KEY_WORKSPACE_ROOT}\" and \"{KEY_ADDITIONAL_WRITABLE_ROOTS}\" are allowed)"
                )));
            }
        }
        let mode = match object.get(KEY_MODE) {
            None | Some(JsonValue::Null) => SandboxMode::ReadOnly,
            Some(JsonValue::String(text)) => SandboxMode::parse(text).ok_or_else(|| {
                invalid_config(format!(
                    "\"{KEY_MODE}\" must be one of \"read-only\", \"workspace-write\" or \"danger-full-access\", got {text:?}"
                ))
            })?,
            Some(other) => {
                return Err(invalid_config(format!(
                    "\"{KEY_MODE}\" must be a string, got {other}"
                )))
            }
        };
        let workspace_root = match object.get(KEY_WORKSPACE_ROOT) {
            None | Some(JsonValue::Null) => process_current_dir()?,
            Some(JsonValue::String(text)) => text.clone(),
            Some(other) => {
                return Err(invalid_config(format!(
                    "\"{KEY_WORKSPACE_ROOT}\" must be a string, got {other}"
                )))
            }
        };
        if !is_execution_world_path(&workspace_root) {
            return Err(plugin_error(WORKSPACE_ROOT_MESSAGE));
        }
        let mut additional_writable_roots: Vec<String> = Vec::new();
        match object.get(KEY_ADDITIONAL_WRITABLE_ROOTS) {
            None | Some(JsonValue::Null) => {}
            Some(JsonValue::Array(items)) => {
                for item in items {
                    let Some(text) = item.as_str() else {
                        return Err(invalid_config(format!(
                            "\"{KEY_ADDITIONAL_WRITABLE_ROOTS}\" must be an array of strings, got {item}"
                        )));
                    };
                    if !is_execution_world_path(text) {
                        return Err(plugin_error(WRITABLE_DIRECTORIES_MESSAGE));
                    }
                    if !additional_writable_roots
                        .iter()
                        .any(|existing| existing == text)
                    {
                        additional_writable_roots.push(text.to_string());
                    }
                }
            }
            Some(other) => {
                return Err(invalid_config(format!(
                    "\"{KEY_ADDITIONAL_WRITABLE_ROOTS}\" must be an array of strings, got {other}"
                )))
            }
        }
        Ok(SandboxPolicyConfig {
            mode,
            workspace_root,
            additional_writable_roots,
        })
    }
}

/// 进程当前目录（`workspaceRoot` 的缺省值）：取不到就点名 `workspaceRoot` 报配置错，不编兜底路径。
fn process_current_dir() -> Result<String, CordisError> {
    match std::env::current_dir() {
        Ok(directory) => Ok(directory.to_string_lossy().into_owned()),
        Err(err) => Err(invalid_config(format!(
            "cannot resolve the process current directory for the default \"{KEY_WORKSPACE_ROOT}\": {err}"
        ))),
    }
}

/// 一次策略解析的输入（方案 §6.7）。
#[derive(Debug, Clone, Copy, Default)]
pub struct SandboxPolicyRequest<'a> {
    /// 调用会话（`None` = 无会话调用：不读会话投影与 grants、结果不带 `session_id`）。
    pub session: Option<&'a Session>,
    /// 显式模式（最高优先序）。
    pub mode: Option<SandboxMode>,
    /// 父执行令牌（它的覆盖优先于会话最后一条 `sandbox/mode`）。
    pub parent: Option<ExecutionModeToken>,
}

/// `register_writable_root` 的失败面（**R3 签名级口径**：方案 §6.7 写的是 `CordisError`，但内核
/// `ErrorCode` 是闭集、装不下 `SANDBOX_INVALID_ROOT`（B59 的「码」判法要可观察），所以分成两支）。
///
/// **错误链**：`Display` 给消息；`Error::source()` 给内部错（`InvalidRoot` ⇒ [`SandboxInvalidRootError`]，
/// `Registration` ⇒ [`CordisError`]）；两个码各走各的访问器 —— 沙箱码 [`Self::sandbox_code`]（只有
/// `InvalidRoot` 有）、内核码 [`Self::cordis_code`]（只有 `Registration` 有）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterWritableRootError {
    /// 目录拼写不是绝对执行世界路径，或含 NUL（码 `SANDBOX_INVALID_ROOT`，消息
    /// `Invalid additional writable directory "<as spelled>": …`）。
    InvalidRoot(SandboxInvalidRootError),
    /// 调用方的 `ctx.effect` 注册门拒绝（**调用方 fiber** 正在卸载 / 已 dispose，码
    /// `lifecycle.inactive_effect` 等）。
    Registration(CordisError),
}

impl RegisterWritableRootError {
    /// 沙箱侧的错误码：`InvalidRoot` ⇒ `Some(SANDBOX_INVALID_ROOT)`；`Registration` ⇒ `None`（是内核错）。
    pub fn sandbox_code(&self) -> Option<crate::sandbox::SandboxErrorCode> {
        match self {
            RegisterWritableRootError::InvalidRoot(err) => Some(err.code()),
            RegisterWritableRootError::Registration(_) => None,
        }
    }

    /// 内核错误码（`Registration` 分支才有）：`ctx.effect` 的注册门拒绝（`lifecycle.inactive_effect` 等）。
    pub fn cordis_code(&self) -> Option<cordis_core::ErrorCode> {
        match self {
            RegisterWritableRootError::InvalidRoot(_) => None,
            RegisterWritableRootError::Registration(err) => Some(err.code),
        }
    }
}

impl fmt::Display for RegisterWritableRootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegisterWritableRootError::InvalidRoot(err) => write!(f, "{err}"),
            RegisterWritableRootError::Registration(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for RegisterWritableRootError {
    /// 错误链：内部错原样作为 `source()`（`InvalidRoot` ⇒ [`SandboxInvalidRootError`]；`Registration` ⇒
    /// [`CordisError`]）。
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RegisterWritableRootError::InvalidRoot(err) => Some(err),
            RegisterWritableRootError::Registration(err) => Some(err),
        }
    }
}

impl From<SandboxInvalidRootError> for RegisterWritableRootError {
    fn from(err: SandboxInvalidRootError) -> Self {
        RegisterWritableRootError::InvalidRoot(err)
    }
}

impl From<CordisError> for RegisterWritableRootError {
    fn from(err: CordisError) -> Self {
        RegisterWritableRootError::Registration(err)
    }
}

/// 策略服务的共享可变状态（每次 `resolve` 现读的东西都在这里）。
struct PolicyState {
    /// 部署默认模式（配置 `mode`）。
    default_mode: SandboxMode,
    /// 兜底 workspace 根（配置 `workspaceRoot`；构造时已验过绝对 + 无 NUL）。
    workspace_root: String,
    /// 配置的追加根（已去重；空 ⇒ `None`）。
    additional_writable_roots: Option<Vec<String>>,
    /// 会话级追加根：会话 ⇒（grant 令牌 ⇒ 目录）。表空 ⇒ 连表一起删（§7.7）。
    grants: RefCell<BTreeMap<SessionId, BTreeMap<u64, String>>>,
    /// 下一个 grant 令牌（自增；disposer 只删自己那条）。
    next_grant: Cell<u64>,
    /// 执行令牌 ⇒ 模式覆盖（`register_execution_mode`）。
    execution_modes: RefCell<BTreeMap<ExecutionModeToken, SandboxMode>>,
}

/// 策略服务（`ctx.sandboxPolicy`；方案 §6.7 / §7.7）：配置面 + `resolve` + 两个注册口 + `override_of`。
///
/// 每次 `resolve` 现读（投影状态 + 两张覆盖表 + 目录端口），**不缓存**：已解析的策略在调用方手里，注册
/// 只影响后续解析。
pub struct SandboxPolicyService {
    /// 插件 fiber 的上下文（目录端口的现读口 + `sandbox-policy` 日志门面；`Context` 是便宜句柄）。
    ///
    /// **两个注册口的 effect 不挂在这里**：它们挂在调用方传进来的 `ctx` 上（见
    /// [`Self::register_writable_root`] / [`Self::register_execution_mode`]）。
    ctx: Context,
    /// 共享状态。
    state: Rc<PolicyState>,
    /// `sandboxMode` 投影句柄（`override_of` 读它）。
    projection: ProjectionHandle<Option<SandboxMode>>,
}

impl fmt::Debug for SandboxPolicyService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SandboxPolicyService")
            .field("default_mode", &self.state.default_mode)
            .field("workspace_root", &self.state.workspace_root)
            .field(
                "additional_writable_roots",
                &self.state.additional_writable_roots,
            )
            .field("projection", &self.projection)
            .finish_non_exhaustive()
    }
}

impl SandboxPolicyService {
    /// 构造服务（插件用）：把配置冻结成现读面 + 挂上 `sandboxMode` 投影句柄。
    fn new(
        ctx: &Context,
        config: SandboxPolicyConfig,
        projection: ProjectionHandle<Option<SandboxMode>>,
    ) -> Self {
        let additional_writable_roots = if config.additional_writable_roots.is_empty() {
            None
        } else {
            Some(config.additional_writable_roots)
        };
        SandboxPolicyService {
            ctx: ctx.clone(),
            state: Rc::new(PolicyState {
                default_mode: config.mode,
                workspace_root: config.workspace_root,
                additional_writable_roots,
                grants: RefCell::new(BTreeMap::new()),
                next_grant: Cell::new(1),
                execution_modes: RefCell::new(BTreeMap::new()),
            }),
            projection,
        }
    }

    /// 部署默认模式（配置 `mode`；缺省 `read-only`）。
    pub fn default_mode(&self) -> SandboxMode {
        self.state.default_mode
    }

    /// 兜底 workspace 根（配置 `workspaceRoot`；绝对、无 NUL）。
    pub fn workspace_root(&self) -> &str {
        self.state.workspace_root.as_str()
    }

    /// 配置的追加可写根（**冻结、去重、空 ⇒ `None`**；不含会话级 grants）。
    pub fn additional_writable_roots(&self) -> Option<&[String]> {
        self.state.additional_writable_roots.as_deref()
    }

    /// 解析一次策略（方案 §6.7 / §7.7）：四级优先序 + 会话目录来源 + 追加根合并。
    ///
    /// - **模式**：`request.mode` → `request.parent` 的执行令牌覆盖 → 会话最后一条 `sandbox/mode`
    ///   （[`Self::override_of`]）→ 部署默认；
    /// - **根**：端口 [`SANDBOX_WORKSPACE_ROOT`] → `session.header.cwd` → 配置 `workspaceRoot`；取到后必须
    ///   绝对且无 NUL，否则 [`SandboxInvalidRootError`]（`subject = "sandbox workspace root"`）；
    /// - **追加根**：配置 `additionalWritableRoots` + 该会话已注册的 grants 合并去重（空 ⇒ **不带**该字段）；
    /// - **会话身份**：会话调用带 `session_id`（无会话 ⇒ 不带）。
    ///
    /// # Errors
    ///
    /// [`SandboxInvalidRootError`]（码 `SANDBOX_INVALID_ROOT`）：来自端口或会话头的 workspace 根不是绝对
    /// 路径 / 含 NUL（配置 root 在加载期已验过）。
    pub fn resolve(
        &self,
        request: &SandboxPolicyRequest<'_>,
    ) -> Result<SandboxExecutionPolicy, SandboxInvalidRootError> {
        Ok(SandboxExecutionPolicy {
            mode: self.resolve_mode(request),
            workspace_root: self.resolve_workspace_root(request.session)?,
            additional_writable_roots: self.resolve_additional_roots(request.session),
            session_id: request.session.map(|session| session.id().clone()),
        })
    }

    /// 四级优先序里的模式一层。
    fn resolve_mode(&self, request: &SandboxPolicyRequest<'_>) -> SandboxMode {
        if let Some(mode) = request.mode {
            return mode;
        }
        if let Some(parent) = request.parent {
            if let Some(mode) = self.state.execution_modes.borrow().get(&parent).copied() {
                return mode;
            }
        }
        if let Some(session) = request.session {
            if let Some(mode) = self.override_of(session) {
                return mode;
            }
        }
        self.state.default_mode
    }

    /// 目录来源的三级（端口 → 会话头 `cwd` → 配置 root）+ 合法性校验。
    fn resolve_workspace_root(
        &self,
        session: Option<&Session>,
    ) -> Result<String, SandboxInvalidRootError> {
        let mut candidate: Option<String> = None;
        if let Some(session) = session {
            if let Some(port) = self.ctx.get(&SANDBOX_WORKSPACE_ROOT) {
                candidate = port.get(session.id());
            }
            if candidate.is_none() {
                candidate = session.header().cwd.clone();
            }
        }
        let Some(root) = candidate else {
            // 配置 root 在加载期已验过绝对 + 无 NUL（构造时冻结，不会变）。
            return Ok(self.state.workspace_root.clone());
        };
        if is_execution_world_path(&root) {
            Ok(root)
        } else {
            Err(SandboxInvalidRootError::new(
                &root,
                WORKSPACE_ROOT_DETAIL,
                Some(WORKSPACE_ROOT_SUBJECT),
            ))
        }
    }

    /// 追加根：配置 + 该会话的 grants 合并去重（空 ⇒ `None`）。
    fn resolve_additional_roots(&self, session: Option<&Session>) -> Option<Vec<String>> {
        let mut roots = self
            .state
            .additional_writable_roots
            .clone()
            .unwrap_or_default();
        if let Some(session) = session {
            let grants = self.state.grants.borrow();
            if let Some(table) = grants.get(session.id()) {
                for directory in table.values() {
                    if !roots.iter().any(|existing| existing == directory) {
                        roots.push(directory.clone());
                    }
                }
            }
        }
        if roots.is_empty() {
            None
        } else {
            Some(roots)
        }
    }

    /// 会话级的追加可写根注册（方案 §7.7）：先校验绝对 + 无 NUL，再在**调用方的 `ctx`** 上挂一条 effect。
    ///
    /// - **会话级**：只进**该会话**的后续解析（别的会话与无会话调用不受影响）；
    /// - **effect 归调用方**：`ctx.effect(...)` 挂在传进来的 `ctx` 上（与上游 JSDoc「The calling context owns
    ///   the effect; disposal removes only this registration」一致）—— **调用方 fiber 卸载 ⇒ grant 自动回收**；
    /// - **随 effect 释放**：返回的 disposer 只删自己那条；该会话的 grants 表空了就连表一起删；
    /// - **只影响后续解析**：已经拿在手里的 [`SandboxExecutionPolicy`] 不变。
    ///
    /// # Errors
    ///
    /// [`RegisterWritableRootError::InvalidRoot`]：`directory` 不是绝对路径或含 NUL（码
    /// `SANDBOX_INVALID_ROOT`，`subject = "additional writable directory"`）；
    /// [`RegisterWritableRootError::Registration`]：**调用方**的 `ctx.effect` 注册门拒绝（调用方 fiber 正在
    /// 卸载 / 已 dispose）。
    pub fn register_writable_root(
        &self,
        ctx: &Context,
        session: &Session,
        directory: &str,
    ) -> Result<Disposer, RegisterWritableRootError> {
        if !is_execution_world_path(directory) {
            return Err(RegisterWritableRootError::InvalidRoot(
                SandboxInvalidRootError::new(directory, GRANT_ROOT_DETAIL, None),
            ));
        }
        let grant = self.state.next_grant.get();
        self.state.next_grant.set(grant + 1);
        let state = Rc::clone(&self.state);
        let session_id = session.id().clone();
        let directory = directory.to_string();
        // effect 挂在**调用方**的 ctx 上（不是本服务的 ctx）：调用方 fiber 卸载 ⇒ 这条 grant 自动回收。
        let effect = ctx.effect("sandboxPolicy.registerWritableRoot", move |_scope| {
            state
                .grants
                .borrow_mut()
                .entry(session_id.clone())
                .or_default()
                .insert(grant, directory);
            let cleanup_state = Rc::clone(&state);
            let cleanup_session = session_id.clone();
            Ok(Disposer::from_fn(move || {
                let mut grants = cleanup_state.grants.borrow_mut();
                let Some(table) = grants.get_mut(&cleanup_session) else {
                    return;
                };
                table.remove(&grant);
                if table.is_empty() {
                    grants.remove(&cleanup_session);
                }
            }))
        });
        effect.map_err(RegisterWritableRootError::Registration)
    }

    /// 父执行令牌的模式覆盖（方案 §6.7 / 账本 P107-B60）：覆盖进该令牌的解析，disposer 清除。
    ///
    /// `token` 由调用方铸（[`ExecutionModeToken::next`]）后传给 `resolve` 的 `parent`；嵌套调用按自己的
    /// `parent` 继承，两个令牌互不影响。
    ///
    /// **effect 归调用方**：`ctx.effect(...)` 挂在传进来的 `ctx` 上 ⇒ **调用方 fiber 卸载 ⇒ 覆盖自动回收**。
    pub fn register_execution_mode(
        &self,
        ctx: &Context,
        token: ExecutionModeToken,
        mode: SandboxMode,
    ) -> Disposer {
        let state = Rc::clone(&self.state);
        // effect 挂在**调用方**的 ctx 上（不是本服务的 ctx）：调用方 fiber 卸载 ⇒ 这条覆盖自动回收。
        let effect = ctx.effect("sandboxPolicy.registerExecutionMode", move |_scope| {
            state.execution_modes.borrow_mut().insert(token, mode);
            let cleanup_state = Rc::clone(&state);
            Ok(Disposer::from_fn(move || {
                cleanup_state.execution_modes.borrow_mut().remove(&token);
            }))
        });
        // 注册门只在调用方 fiber 正在卸载 / 已 dispose 时拒：**被拒 ⇒ 该 token 的覆盖不生效**（没进表），
        // 且返回的 disposer 是空操作 —— 签名不带 Result（方案 §6.7 的 `-> Disposer`），不 panic、不静默
        // 假装生效（调用方随后 `resolve` 会落回下一级优先序）。
        effect.unwrap_or_else(|_| Disposer::noop())
    }

    /// 会话最后一条 `sandbox/mode` 的模式覆盖（方案 §5.4 + v1.2 修订页 §3）：`state_of` 取回
    /// `Rc<Option<SandboxMode>>`，`Some(mode)` 即该值、`None` 即无覆盖（上游的 `null`）。
    ///
    /// **不套部署默认**（默认在 [`Self::resolve`] 里兜）。读失败保持 **fail-soft**（回 `None`，不 panic），
    /// 但会记一条 `warn` 把「读不了」与「本来就没有覆盖」分开 —— 两种读失败走这条：状态转移失败
    /// （`sandbox/mode` 载荷不合法，见 `session_mode::apply_sandbox_mode_event`）与投影已被摘（`session.projection_removed`
    /// / 注册已释放）。回 `None` ⇒ 落回父令牌 / 部署默认。
    pub fn override_of(&self, session: &Session) -> Option<SandboxMode> {
        let view = session.readonly_view();
        match self.projection.state_of(&*view) {
            Ok(state) => *state,
            Err(err) => {
                self.ctx.logger(PLUGIN_NAME).warn(format!(
                    "sandbox-policy: the \"{SANDBOX_MODE_KEY}\" projection cannot be read for session \"{}\": {err}; treating it as no override",
                    session.id()
                ));
                None
            }
        }
    }

    /// `sandbox:policy` 运行上下文段的文本（方案 §6.7）：`context.session()` 为 `None` ⇒ 空串，否则按
    /// `resolve({session})` 的三段文案之一（**逐字**）。
    ///
    /// 会话目录不合法（[`Self::resolve`] 回 `Err`）时该段不贡献（空串）—— 不 panic、不把坏 root 写进
    /// 模型可见文本；**但记一条 `warn`**（空串是回退，不是「策略这一段不存在」）。
    pub fn policy_context_text(&self, context: &AssembleContext) -> String {
        let Some(session) = context.session() else {
            return String::new();
        };
        let request = SandboxPolicyRequest {
            session: Some(session),
            mode: None,
            parent: None,
        };
        match self.resolve(&request) {
            Ok(policy) => render_policy_context(&policy),
            Err(err) => {
                self.ctx.logger(PLUGIN_NAME).warn(format!(
                    "sandbox-policy: cannot resolve the policy for the \"{POLICY_CONTEXT_NAME}\" context of session \"{}\": {err}; the context stays empty",
                    session.id()
                ));
                String::new()
            }
        }
    }
}

/// 把一份已解析的策略渲染成模型可见的 `sandbox:policy` 文本（**逐字**，方案 §6.7 / 上游
/// `renderPolicyContext`）。
pub fn render_policy_context(policy: &SandboxExecutionPolicy) -> String {
    match policy.mode {
        SandboxMode::ReadOnly => READ_ONLY_TEXT.to_string(),
        SandboxMode::DangerFullAccess => DANGER_FULL_ACCESS_TEXT.to_string(),
        SandboxMode::WorkspaceWrite => {
            let grants = match policy.additional_writable_roots.as_deref() {
                Some(roots) if !roots.is_empty() => format!(
                    " Additional writable directories: {}. {WINDOWS_GRANTS_NOTE}",
                    json_string_array(roots)
                ),
                _ => String::new(),
            };
            format!(
                "Current DSH file policy: workspace-write. Any available operation enforced by the DSH file sandbox may modify files under the session workspace: {}.{grants} Some platform temporary areas may also be writable.",
                quote(&policy.workspace_root)
            )
        }
    }
}

/// `["<a>", "<b>"]`（与上游 `JSON.stringify(roots)` 同形：JSON 字符串数组、紧凑无空格）。
fn json_string_array(roots: &[String]) -> String {
    let items: Vec<JsonValue> = roots
        .iter()
        .map(|root| JsonValue::String(root.clone()))
        .collect();
    JsonValue::Array(items).to_string()
}

/// `sandbox-policy` 插件（方案 §4.1 / §6.7）：`inject = ["sessionProjections"]`。
///
/// 装配序：① 解析配置（非法 ⇒ `plugin.invalid`，两条 §5.3 消息逐字）→ ② 注册 `sandboxMode` 投影
/// （effect 归属本插件 ⇒ 卸载即摘）→ ③ `provide` 服务 → ④ `ctx.inject(["systemPrompt"], …)` 注册
/// `sandbox:policy` 运行上下文段（`systemPrompt` 缺席时不报错、等它就绪）。
#[derive(Debug, Clone, Copy, Default)]
pub struct SandboxPolicyPlugin;

impl Plugin for SandboxPolicyPlugin {
    type Config = JsonValue;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn inject(&self) -> Inject {
        Inject::of(&["sessionProjections"])
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: JsonValue,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let config = SandboxPolicyConfig::from_value(&config)?;
            let projections = ctx.get(&SESSION_PROJECTIONS).ok_or_else(|| {
                plugin_error(
                    "requires the \"sessionProjections\" service: load the session-data and session-projection plugins before the sandbox-policy plugin",
                )
            })?;
            let projection = projections
                .register(&ctx, sandbox_mode_projection())
                .map_err(|err| {
                    plugin_error(format!(
                        "cannot register the \"{SANDBOX_MODE_KEY}\" projection: {err}"
                    ))
                })?;
            let service = Rc::new(SandboxPolicyService::new(&ctx, config, projection));
            ctx.provide(SANDBOX_POLICY, Rc::clone(&service))?;
            // 构造后经 `ctx.inject(["systemPrompt"], …)` 注册 `sandbox:policy` 段（方案 §6.7）。
            let registrar = Rc::clone(&service);
            let context_fiber = ctx.inject(Inject::of(&["systemPrompt"]), move |ctx| {
                let service = Rc::clone(&registrar);
                Box::pin(async move {
                    let prompt = ctx.get(&SYSTEM_PROMPT).ok_or_else(|| {
                        plugin_error(
                            "requires the \"systemPrompt\" service to register the \"sandbox:policy\" runtime context",
                        )
                    })?;
                    let context = PromptContext::new(
                        POLICY_CONTEXT_NAME,
                        PromptContextOrder::SandboxPolicy.order(),
                        ContextText::Dynamic(Rc::new(move |context: &AssembleContext| {
                            service.policy_context_text(context)
                        })),
                    );
                    prompt.context(&ctx, context).map_err(|fault| {
                        plugin_error(format!(
                            "cannot register the \"{POLICY_CONTEXT_NAME}\" runtime context: {fault}"
                        ))
                    })?;
                    Ok(())
                })
            })?;
            // 注入的匿名 fiber 就地收敛一轮：依赖已就绪（`systemPrompt` 在装）时这一轮就把
            // `sandbox:policy` 段注册上（裸 `Context` 没有执行器时，等待点就是唯一的驱动点）；
            // 依赖还没到时它停在 Pending、这一轮立刻收口，不阻塞本插件的激活（依赖到齐后照常
            // 由执行器/等待点重排）。子 fiber 失败不拖垮本插件（服务照给），只记一条 warn。
            if let Err(err) = context_fiber.await_settled().await {
                ctx.logger(PLUGIN_NAME).warn(format!(
                    "sandbox-policy: the injected \"{POLICY_CONTEXT_NAME}\" context registration failed: {err}"
                ));
            }
            Ok(())
        })
    }
}
