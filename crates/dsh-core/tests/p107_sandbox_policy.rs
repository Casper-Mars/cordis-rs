//! P1-07 / T6 的策略服务账本用例（方案 §9.1 / 附录 A P107-B54…B62；证据形态 L2）。
//!
//! 九条用例名逐字是账本的用例列（T7 登记账本时按名比对）：
//! `p107_b54_policy_config` / `p107_b55_resolve_precedence` / `p107_b56_workspace_root_source` /
//! `p107_b57_sandbox_mode_event` / `p107_b58_projection_registration` /
//! `p107_b59_register_writable_root` / `p107_b60_register_execution_mode` /
//! `p107_b61_policy_context_text` / `p107_b62_resolved_policy_shape`。
//!
//! 判据口径（方案 §9.5：**除 §6.5 / §6.7 的逐字文案外一律断言「码 + 关键片段」**）：
//! - 方案要求**逐字**的地方：§6.7 的四份策略上下文文本（三段 + 无会话空串）、`workspace-write` 的追加根句
//!   与 Windows 注记；
//! - 本卡**比 §9.5 更严**的逐字钉（收紧只为防回归，不是方案要求）：§5.3 的两条配置错误消息、
//!   `Invalid <subject> "<path>": <detail>` 消息、`sandbox/mode` 的载荷、`sandbox:policy` 的段名与位置；
//! - 其余断言「码 + 关键片段 + 结果值」；
//! - 夹具在 `tests/support/agent_session.rs`（**不是测试目标**）：带头 `cwd` 的会话 + 投影注册表的最小装配。

mod support;

use std::rc::Rc;

use cordis_core::{Context, Fiber, Inject};
use dsh_core::error::ErrorCode as DshErrorCode;
use dsh_core::sandbox::{SandboxErrorCode, SandboxMode};
use dsh_core::sandbox_policy::{
    sandbox_mode_projection, set_delegated_sandbox_mode, set_sandbox_mode, ExecutionModeToken,
    RegisterWritableRootError, SandboxPolicyRequest, SandboxPolicyService, WorkspaceDirectoryPort,
    SANDBOX_WORKSPACE_ROOT,
};
use dsh_core::session::{
    CoreEvent, EventInput, EventPayload, SessionId, SessionSeq, TurnStartEvent,
};
use dsh_core::session_store::Session;
use dsh_core::system_prompt::context::AssembleContext;
use dsh_core::system_prompt::order::PromptContextOrder;
use dsh_core::system_prompt::render::render_context_snapshot;
use dsh_core::system_prompt::service::{SystemPrompt, SYSTEM_PROMPT};
use dsh_core::system_prompt::values::PromptContext;
use serde_json::json;
use support::agent_session::policy_harness;
use support::runtime::block_on;

/// §6.7 的 `read-only` 段文本（**逐字**，用例里写死字面量，不从模块常量取）。
const READ_ONLY_TEXT: &str = "Current DSH file policy: read-only. Any available operation enforced by the DSH file sandbox cannot modify files in the standing mode. Do not refuse a required modification from this policy alone: try an available tool normally and follow any denial and escalation guidance it returns.";

/// §6.7 的 `danger-full-access` 段文本（**逐字**）。
const DANGER_FULL_ACCESS_TEXT: &str = "Current DSH file policy: danger-full-access. The DSH file sandbox does not restrict file modifications by available operations.";

/// §6.7 的 `workspace-write` 段文本（**逐字**）：没有追加根。
fn workspace_write_text(root: &str) -> String {
    format!(
        "Current DSH file policy: workspace-write. Any available operation enforced by the DSH file sandbox may modify files under the session workspace: \"{root}\". Some platform temporary areas may also be writable."
    )
}

/// §6.7 的 `workspace-write` 段文本（**逐字**）：带追加根句 + Windows 注记。
fn workspace_write_text_with_roots(root: &str, roots: &str) -> String {
    format!(
        "Current DSH file policy: workspace-write. Any available operation enforced by the DSH file sandbox may modify files under the session workspace: \"{root}\". Additional writable directories: [{roots}]. On Windows, these additional grants apply to file tools only, not sandboxed processes. Some platform temporary areas may also be writable."
    )
}

/// 一份 `resolve` 的便捷调用（三个可选输入都摆在参数上）。
fn resolve_with(
    service: &Rc<SandboxPolicyService>,
    session: Option<&Session>,
    mode: Option<SandboxMode>,
    parent: Option<ExecutionModeToken>,
) -> dsh_core::sandbox::SandboxExecutionPolicy {
    service
        .resolve(&SandboxPolicyRequest {
            session,
            mode,
            parent,
        })
        .expect("resolve must succeed")
}

/// 起一个「调用方 fiber」（照本仓 `ctx.inject` → `fiber.dispose()` 的写法），回它的 fiber 与 ctx。
///
/// 两个注册口的 `ctx.effect` 挂在**调用方**的 ctx 上（上游 JSDoc「The calling context owns the effect」）：
/// 卸载这个 fiber 就是「调用方 fiber 卸载 ⇒ 注册自动回收」的判据。
fn caller_fiber(root: &Context) -> (Fiber, Context) {
    let fiber = root
        .inject(Inject::none(), |_ctx| Box::pin(async { Ok(()) }))
        .expect("spawn the caller fiber");
    block_on(fiber.await_settled()).expect("caller fiber active");
    let ctx = fiber.ctx();
    (fiber, ctx)
}

/// 工作目录端口桩（D-P1-07-17）：`get` 恒回同一个目录（`None` ⇒ 不覆盖）。
struct FixedDirectoryPort {
    root: Option<String>,
}

impl WorkspaceDirectoryPort for FixedDirectoryPort {
    fn get(&self, _session: &SessionId) -> Option<String> {
        self.root.clone()
    }
}

/// 往根上下文装一份固定目录端口（回注册句柄，测试期间保活）。
fn provide_root_port(root: &Context, root_value: Option<&str>) -> cordis_core::Disposer {
    let port: Rc<dyn WorkspaceDirectoryPort> = Rc::new(FixedDirectoryPort {
        root: root_value.map(str::to_owned),
    });
    root.provide(SANDBOX_WORKSPACE_ROOT, Rc::new(port))
        .expect("provide the workspace root port")
}

/// 读 `sandboxMode` 投影的状态（经注册表读：证明它能 fold）。
fn projection_state(
    harness: &support::agent_session::PolicyHarness,
    session: &Session,
) -> Option<SandboxMode> {
    let view = session.readonly_view();
    let value = harness
        .projections
        .read::<Option<SandboxMode>>(&*view, "sandboxMode")
        .expect("read sandboxMode")
        .expect("the sandboxMode projection must be registered");
    *value.value
}

/// 一次装配里 `sandbox:policy` 的文本（按会话与否）。
fn policy_context_text(prompt: &Rc<SystemPrompt>, session: Option<&Rc<Session>>) -> String {
    let mut context = AssembleContext::new();
    if let Some(session) = session {
        context = context.with_session(Rc::clone(session));
    }
    let assembly = prompt.assemble(&context).expect("assemble");
    assembly
        .contexts
        .iter()
        .find(|entry| entry.name == "sandbox:policy")
        .map(|entry| entry.text.clone())
        .expect("the sandbox:policy context must be assembled")
}
/// P107-B54：`sandbox-policy` 的 config 三字段（§5.3）：`mode` 缺省 `read-only`（未知值加载失败并点名
/// 键）；`workspaceRoot` 绝对 + 无 NUL（缺省进程当前目录）；`additionalWritableRoots` 绝对 + 无 NUL、
/// 去重、空 ⇒ 无。两条错误消息**逐字**。
#[test]
fn p107_b54_policy_config() {
    // ---- 合法三份 ----
    // ① 空配置：mode 缺省 read-only、workspaceRoot 缺省进程当前目录、追加根缺省空 ⇒ None。
    let harness = policy_harness();
    let service = harness
        .load_policy(json!({}))
        .expect("an empty config loads");
    assert_eq!(service.default_mode(), SandboxMode::ReadOnly);
    let cwd = std::env::current_dir()
        .expect("process cwd")
        .to_string_lossy()
        .into_owned();
    assert_eq!(service.workspace_root(), cwd);
    assert_eq!(service.additional_writable_roots(), None);

    // ② 三字段都给：追加根去重（保住首次出现序）。
    let harness = policy_harness();
    let service = harness
        .load_policy(json!({
            "mode": "workspace-write",
            "workspaceRoot": "/repo",
            "additionalWritableRoots": ["/repo/.git", "/repo/.git", "/scratch"]
        }))
        .expect("an explicit config loads");
    assert_eq!(service.default_mode(), SandboxMode::WorkspaceWrite);
    assert_eq!(service.workspace_root(), "/repo");
    assert_eq!(
        service.additional_writable_roots(),
        Some(["/repo/.git".to_string(), "/scratch".to_string()].as_slice())
    );

    // ③ 空数组 ⇒ 无（与缺省同）。
    let harness = policy_harness();
    let service = harness
        .load_policy(json!({
            "mode": "danger-full-access",
            "workspaceRoot": "/repo",
            "additionalWritableRoots": []
        }))
        .expect("an empty roots list loads");
    assert_eq!(service.default_mode(), SandboxMode::DangerFullAccess);
    assert_eq!(service.additional_writable_roots(), None);

    // ---- 非法：mode 未知值 ⇒ 加载失败并点名键 ----
    let harness = policy_harness();
    let err = harness
        .load_policy(json!({ "mode": "bogus" }))
        .expect_err("an unknown mode fails the load");
    assert_eq!(err.code, cordis_core::ErrorCode::PluginInvalid);
    assert!(
        err.message.contains("sandbox-policy: invalid config") && err.message.contains("\"mode\""),
        "the message must name the config key \"mode\": {}",
        err.message
    );
    assert!(err.message.contains("bogus"), "got: {}", err.message);

    // ---- 非法：workspaceRoot 相对 / 含 NUL ⇒ 同一条逐字消息 ----
    for bad in ["relative/root", "/repo/\u{0}nul"] {
        let harness = policy_harness();
        let err = harness
            .load_policy(json!({ "workspaceRoot": bad }))
            .expect_err("an invalid workspace root fails the load");
        assert_eq!(err.code, cordis_core::ErrorCode::PluginInvalid);
        assert_eq!(
            err.message,
            "sandbox-policy: workspace root must be an absolute execution-world path without NUL bytes"
        );
    }

    // ---- 非法：additionalWritableRoots 每条绝对 + 无 NUL ⇒ 同一条逐字消息 ----
    for bad in ["relative/dir", "/repo/\u{0}nul"] {
        let harness = policy_harness();
        let err = harness
            .load_policy(json!({ "additionalWritableRoots": ["/ok", bad] }))
            .expect_err("an invalid writable directory fails the load");
        assert_eq!(err.code, cordis_core::ErrorCode::PluginInvalid);
        assert_eq!(
            err.message,
            "sandbox-policy: writable directories must be absolute execution-world paths without NUL bytes"
        );
    }
}

/// P107-B55：`resolve` 的四级优先序（§6.7）：显式 `mode` > `parent` 执行令牌 > 会话最后一条
/// `sandbox/mode` > 部署默认。
#[test]
fn p107_b55_resolve_precedence() {
    let harness = policy_harness();
    let service = harness
        .load_policy(json!({ "mode": "read-only", "workspaceRoot": "/repo" }))
        .expect("load");
    let session = harness.session("s-precedence", Some("/session-root"));
    // 第三级：会话最后一条 sandbox/mode = workspace-write。
    set_sandbox_mode(&session, SandboxMode::WorkspaceWrite).expect("write the session mode");
    // 第二级：父执行令牌覆盖 = danger-full-access。
    let parent = ExecutionModeToken::next();
    let token =
        service.register_execution_mode(&harness.root, parent, SandboxMode::DangerFullAccess);

    // 四级同时在场：显式 mode 赢。
    assert_eq!(
        resolve_with(
            &service,
            Some(&session),
            Some(SandboxMode::ReadOnly),
            Some(parent)
        )
        .mode,
        SandboxMode::ReadOnly
    );
    // 去掉显式 mode：父执行令牌赢（压过会话 override）。
    assert_eq!(
        resolve_with(&service, Some(&session), None, Some(parent)).mode,
        SandboxMode::DangerFullAccess
    );
    // 去掉父令牌：会话最后一条 sandbox/mode 赢（压过部署默认）。
    assert_eq!(
        resolve_with(&service, Some(&session), None, None).mode,
        SandboxMode::WorkspaceWrite
    );
    // 会话没有 sandbox/mode 记录：部署默认兜底（有会话 / 无会话都一样）。
    let bare = harness.session("s-precedence-bare", Some("/session-root"));
    assert_eq!(
        resolve_with(&service, Some(&bare), None, None).mode,
        SandboxMode::ReadOnly
    );
    assert_eq!(
        service
            .resolve(&SandboxPolicyRequest::default())
            .expect("resolve without a session")
            .mode,
        SandboxMode::ReadOnly
    );
    // 没注册过的令牌不改变优先序（落到会话 override）。
    let unknown = ExecutionModeToken::next();
    assert_eq!(
        resolve_with(&service, Some(&session), None, Some(unknown)).mode,
        SandboxMode::WorkspaceWrite
    );
    // 释放父令牌的覆盖后回落会话 override。
    block_on(token.dispose());
    assert_eq!(
        resolve_with(&service, Some(&session), None, Some(parent)).mode,
        SandboxMode::WorkspaceWrite
    );
}

/// P107-B56：会话目录来源（§6.7 / §7.7）：端口 > 会话头 `cwd` > 配置 root；相对 / 含 NUL ⇒
/// `SANDBOX_INVALID_ROOT`（`subject = "sandbox workspace root"`）。
#[test]
fn p107_b56_workspace_root_source() {
    // ① 端口给的目录赢过会话头 cwd 与配置 root。
    let harness = policy_harness();
    let service = harness
        .load_policy(json!({ "workspaceRoot": "/config-root" }))
        .expect("load");
    let session = harness.session("s-root-port", Some("/session-root"));
    let _port = provide_root_port(&harness.root, Some("/port-root"));
    let policy = resolve_with(&service, Some(&session), None, None);
    assert_eq!(policy.workspace_root, "/port-root");

    // ② 端口不在 / 不给目录：会话头 cwd 赢过配置 root。
    let harness = policy_harness();
    let service = harness
        .load_policy(json!({ "workspaceRoot": "/config-root" }))
        .expect("load");
    let with_cwd = harness.session("s-root-cwd", Some("/session-root"));
    assert_eq!(
        resolve_with(&service, Some(&with_cwd), None, None).workspace_root,
        "/session-root"
    );
    // 端口回了 None（不覆盖）⇒ 仍走会话头 cwd。
    let _empty_port = provide_root_port(&harness.root, None);
    assert_eq!(
        resolve_with(&service, Some(&with_cwd), None, None).workspace_root,
        "/session-root"
    );

    // ③ 会话头没有 cwd：配置 root；无会话调用：配置 root。
    let no_cwd = harness.session("s-root-nocwd", None);
    assert_eq!(
        resolve_with(&service, Some(&no_cwd), None, None).workspace_root,
        "/config-root"
    );
    assert_eq!(
        service
            .resolve(&SandboxPolicyRequest::default())
            .expect("resolve without a session")
            .workspace_root,
        "/config-root"
    );

    // ④ 非法 root：会话头 cwd 含 NUL（绝对但在 NUL 上非法）⇒ SANDBOX_INVALID_ROOT + 逐字消息。
    let nul_session = harness.session("s-root-nul", Some("/session/root\u{0}bad"));
    let err = service
        .resolve(&SandboxPolicyRequest {
            session: Some(&nul_session),
            ..SandboxPolicyRequest::default()
        })
        .expect_err("a NUL root is refused");
    assert_eq!(err.code(), SandboxErrorCode::SandboxInvalidRoot);
    assert_eq!(
        err.message(),
        "Invalid sandbox workspace root \"/session/root\\u0000bad\": the Session working directory must be an absolute execution-world path without NUL bytes"
    );
    assert_eq!(err.path(), "/session/root\u{0}bad");

    // ⑤ 非法 root：端口回相对拼写（端口优先被取到，也就优先被拒）。
    let harness = policy_harness();
    let service = harness
        .load_policy(json!({ "workspaceRoot": "/config-root" }))
        .expect("load");
    let session = harness.session("s-root-port-bad", Some("/session-root"));
    let _port = provide_root_port(&harness.root, Some("relative/port-root"));
    let err = service
        .resolve(&SandboxPolicyRequest {
            session: Some(&session),
            ..SandboxPolicyRequest::default()
        })
        .expect_err("a relative port root is refused");
    assert_eq!(err.code(), SandboxErrorCode::SandboxInvalidRoot);
    assert_eq!(
        err.message(),
        "Invalid sandbox workspace root \"relative/port-root\": the Session working directory must be an absolute execution-world path without NUL bytes"
    );
}

/// P107-B57：`sandbox/mode` 事件（§5.4 / §6.7）：写入恰一条、非表面、载荷 `{ "mode": … }`；投影取
/// 最后一条；非法载荷读回抛 `session.event_envelope`。
#[test]
fn p107_b57_sandbox_mode_event() {
    let harness = policy_harness();
    let service = harness
        .load_policy(json!({ "workspaceRoot": "/repo" }))
        .expect("load");
    let session = harness.session("s-sandbox-mode", Some("/repo"));
    assert_eq!(service.override_of(&session), None, "no sandbox/mode yet");

    // 第一次：read-only。
    let first = set_sandbox_mode(&session, SandboxMode::ReadOnly).expect("write read-only");
    assert_eq!(first.type_name(), "sandbox/mode");
    assert_eq!(first.surface, None);
    assert_eq!(first.data_json(), json!({ "mode": "read-only" }));
    assert_eq!(
        session.own_events().len(),
        1,
        "one call writes exactly one event"
    );

    // 第二次：workspace-write —— 恰两条、都非表面、投影取后者。
    let second =
        set_sandbox_mode(&session, SandboxMode::WorkspaceWrite).expect("write workspace-write");
    assert_eq!(second.type_name(), "sandbox/mode");
    assert_eq!(second.surface, None);
    assert_eq!(second.data_json(), json!({ "mode": "workspace-write" }));
    let events = session.own_events();
    assert_eq!(events.len(), 2, "two calls write exactly two events");
    assert!(events
        .iter()
        .all(|event| event.type_name() == "sandbox/mode"));
    assert!(events.iter().all(|event| event.surface.is_none()));
    assert_eq!(
        service.override_of(&session),
        Some(SandboxMode::WorkspaceWrite)
    );
    assert_eq!(
        projection_state(&harness, &session),
        Some(SandboxMode::WorkspaceWrite)
    );
    // sandbox/mode 不产生任何表面节点（I9）。
    let surface = session.surface().expect("surface");
    assert!(surface.nodes.is_empty(), "no surface nodes");
    assert!(surface.system_nodes.is_empty(), "no system surface nodes");

    // 委托变体：载荷带 "source": "delegation"。
    let third = set_delegated_sandbox_mode(&session, SandboxMode::DangerFullAccess)
        .expect("write the delegated mode");
    assert_eq!(third.surface, None);
    assert_eq!(
        third.data_json(),
        json!({ "mode": "danger-full-access", "source": "delegation" })
    );
    assert_eq!(session.own_events().len(), 3);
    assert_eq!(
        service.override_of(&session),
        Some(SandboxMode::DangerFullAccess)
    );

    // 非法载荷（不在闭集）：读回时抛 session.event_envelope（§4.4 ⑨）；override_of 视为无覆盖。
    let bad = harness.session("s-sandbox-mode-bad", Some("/repo"));
    let input = EventInput::new(
        EventPayload::Opaque {
            type_name: "sandbox/mode".to_string(),
            data: json!({ "mode": "bogus" }),
        },
        None,
    )
    .expect("a non-surface opaque input");
    bad.append(input)
        .expect("an opaque sandbox/mode event still appends");
    let bad_view = bad.readonly_view();
    let err = harness
        .projections
        .read::<Option<SandboxMode>>(&*bad_view, "sandboxMode")
        .expect_err("an unknown mode payload fails the fold");
    assert_eq!(err.code(), DshErrorCode::EventEnvelope);
    assert!(
        err.message().contains("event \"sandbox/mode\" at index 0"),
        "got: {}",
        err.message()
    );
    assert!(
        err.message().contains("\"mode\" must be one of"),
        "got: {}",
        err.message()
    );
    assert_eq!(
        service.override_of(&bad),
        None,
        "a failed fold is treated as no override"
    );
}

/// P107-B58：`sandboxMode` 投影注册（§5.4 + v1.2 修订页 §2 / §3）：键 `sandboxMode`、`stateVersion 1`、
/// init `null`（= `None`）、只认 `sandbox/mode`；同键二次注册 ⇒ `session.projection_duplicate`（I10）。
#[test]
fn p107_b58_projection_registration() {
    let harness = policy_harness();
    let _service = harness
        .load_policy(json!({ "workspaceRoot": "/repo" }))
        .expect("load");
    // 注册元数据：键 / 版本 / wire 保形 None（没有 schema 槽位）/ summary 缺省 true / 活着。
    let registration = harness
        .sandbox_mode_registration()
        .expect("the sandboxMode projection is registered");
    assert_eq!(registration.key, "sandboxMode");
    assert_eq!(registration.state_version, Some(1));
    assert_eq!(registration.wire, None, "no schema slot (v1.2)");
    assert!(registration.summary, "summary defaults to true");
    assert!(registration.registered);

    // 初始状态 = None（上游的 null）；meta 的 stateVersion = 1、还没折进任何事件。
    let session = harness.session("s-sandbox-projection", Some("/repo"));
    let view = session.readonly_view();
    let value = harness
        .projections
        .read::<Option<SandboxMode>>(&*view, "sandboxMode")
        .expect("read sandboxMode")
        .expect("registered");
    assert_eq!(*value.value, None);
    assert_eq!(value.meta.state_version, Some(1));
    assert_eq!(value.meta.seq, None);

    // 只认 sandbox/mode：别的（核心、非表面）事件不改状态。
    let turn_start = EventInput::new(
        EventPayload::Core(CoreEvent::TurnStart(TurnStartEvent {
            turn: 0,
            extra: Default::default(),
        })),
        None,
    )
    .expect("a non-surface core input");
    session.append(turn_start).expect("append turn/start");
    let value = harness
        .projections
        .read::<Option<SandboxMode>>(&*view, "sandboxMode")
        .expect("read sandboxMode")
        .expect("registered");
    assert_eq!(*value.value, None, "another event leaves the state alone");
    assert_eq!(value.meta.seq, Some(SessionSeq::new(0)));

    // sandbox/mode 才改状态。
    set_sandbox_mode(&session, SandboxMode::WorkspaceWrite).expect("write workspace-write");
    assert_eq!(
        projection_state(&harness, &session),
        Some(SandboxMode::WorkspaceWrite)
    );

    // I10：同键二次注册 ⇒ session.projection_duplicate。
    let err = harness
        .projections
        .register(&harness.root, sandbox_mode_projection())
        .expect_err("a second sandboxMode registration is refused");
    assert_eq!(err.code(), DshErrorCode::ProjectionDuplicate);
    assert!(
        err.message().contains("sandboxMode"),
        "got: {}",
        err.message()
    );
}

/// P107-B59：`registerWritableRoot`（§7.7）：会话级、随 effect 释放、只进后续解析；其他会话与无会话
/// 调用不受影响；非法目录拼写拒（`SANDBOX_INVALID_ROOT`）。
#[test]
fn p107_b59_register_writable_root() {
    let harness = policy_harness();
    let service = harness
        .load_policy(json!({
            "workspaceRoot": "/repo",
            "additionalWritableRoots": ["/repo/.git"]
        }))
        .expect("load");
    let session = harness.session("s-grant", Some("/repo"));
    let other = harness.session("s-grant-other", Some("/repo"));

    // 已解析的策略是值：注册不改它（只影响后续解析）。
    let before = resolve_with(&service, Some(&session), None, None);
    assert_eq!(
        before.additional_writable_roots,
        Some(vec!["/repo/.git".to_string()])
    );

    // 两条 grant 生效：配置根在前、grants 按注册序在后。
    let first = service
        .register_writable_root(&harness.root, &session, "/scratch")
        .expect("register the first grant");
    let second = service
        .register_writable_root(&harness.root, &session, "/tmp-extra")
        .expect("register the second grant");
    assert_eq!(
        resolve_with(&service, Some(&session), None, None).additional_writable_roots,
        Some(vec![
            "/repo/.git".to_string(),
            "/scratch".to_string(),
            "/tmp-extra".to_string()
        ])
    );
    assert_eq!(
        before.additional_writable_roots,
        Some(vec!["/repo/.git".to_string()]),
        "an already resolved policy is not mutated"
    );

    // 跨会话与无会话调用不受影响。
    assert_eq!(
        resolve_with(&service, Some(&other), None, None).additional_writable_roots,
        Some(vec!["/repo/.git".to_string()])
    );
    assert_eq!(
        service
            .resolve(&SandboxPolicyRequest::default())
            .expect("resolve without a session")
            .additional_writable_roots,
        Some(vec!["/repo/.git".to_string()])
    );

    // 与配置根重复 ⇒ 合并去重（不出现第二条）。
    let duplicate = service
        .register_writable_root(&harness.root, &session, "/repo/.git")
        .expect("register a duplicate grant");
    assert_eq!(
        resolve_with(&service, Some(&session), None, None).additional_writable_roots,
        Some(vec![
            "/repo/.git".to_string(),
            "/scratch".to_string(),
            "/tmp-extra".to_string()
        ])
    );
    block_on(duplicate.dispose());
    assert_eq!(
        resolve_with(&service, Some(&session), None, None).additional_writable_roots,
        Some(vec![
            "/repo/.git".to_string(),
            "/scratch".to_string(),
            "/tmp-extra".to_string()
        ]),
        "the duplicate disposer only removes its own entry"
    );

    // disposer 只删自己那条：放掉第一条，第二条仍在。
    block_on(first.dispose());
    assert_eq!(
        resolve_with(&service, Some(&session), None, None).additional_writable_roots,
        Some(vec!["/repo/.git".to_string(), "/tmp-extra".to_string()])
    );
    block_on(second.dispose());
    assert_eq!(
        resolve_with(&service, Some(&session), None, None).additional_writable_roots,
        Some(vec!["/repo/.git".to_string()]),
        "all session grants released ⇒ only the configured root remains"
    );

    // 非法目录拼写拒：相对 / 含 NUL ⇒ SANDBOX_INVALID_ROOT + 逐字消息。
    let err = service
        .register_writable_root(&harness.root, &session, "relative/dir")
        .expect_err("a relative grant is refused");
    assert_eq!(
        err.sandbox_code(),
        Some(SandboxErrorCode::SandboxInvalidRoot)
    );
    assert_eq!(
        err.to_string(),
        "Invalid additional writable directory \"relative/dir\": the writable directory must be an absolute execution-world path without NUL bytes"
    );
    let err = service
        .register_writable_root(&harness.root, &session, "/repo/\u{0}nul")
        .expect_err("a NUL grant is refused");
    assert_eq!(
        err.sandbox_code(),
        Some(SandboxErrorCode::SandboxInvalidRoot)
    );
    assert_eq!(
        err.to_string(),
        "Invalid additional writable directory \"/repo/\\u0000nul\": the writable directory must be an absolute execution-world path without NUL bytes"
    );
    // 错误链与两个码访问器的映射：`InvalidRoot` ⇒ 沙箱码有、内核码无、`source()` 给内部错。
    assert_eq!(
        err.sandbox_code(),
        Some(SandboxErrorCode::SandboxInvalidRoot)
    );
    assert_eq!(
        err.cordis_code(),
        None,
        "no kernel code on the InvalidRoot branch"
    );
    assert!(
        std::error::Error::source(&err).is_some(),
        "the inner SandboxInvalidRootError is the source"
    );

    // `Registration` 分支：调用方的 ctx 已 dispose ⇒ `ctx.effect` 的注册门拒绝
    // （`lifecycle.inactive_effect`）—— 码访问器与错误链的另一支也钉住，且不留下任何 grant。
    let (dead_caller, dead_ctx) = caller_fiber(&harness.root);
    block_on(dead_caller.dispose());
    let err = service
        .register_writable_root(&dead_ctx, &session, "/dead-caller")
        .expect_err("a disposed caller ctx refuses the effect");
    assert!(
        matches!(err, RegisterWritableRootError::Registration(_)),
        "a refused effect registration is the Registration branch, got: {err:?}"
    );
    assert_eq!(
        err.sandbox_code(),
        None,
        "no sandbox code on the Registration branch"
    );
    assert_eq!(
        err.cordis_code(),
        Some(cordis_core::ErrorCode::LifecycleInactiveEffect),
        "the kernel code is the registration gate refusal"
    );
    assert!(
        std::error::Error::source(&err).is_some(),
        "the inner CordisError is the source"
    );
    assert_eq!(
        resolve_with(&service, Some(&session), None, None).additional_writable_roots,
        Some(vec!["/repo/.git".to_string()]),
        "a refused registration leaves no grant behind"
    );

    // effect 归**调用方**的 ctx（上游 `registerWritableRoot` 的 JSDoc）：调用方 fiber 卸载 ⇒ grant 自动回收
    // （不用有人去 dispose 返回的 disposer）。
    let (caller, caller_ctx) = caller_fiber(&harness.root);
    let _caller_owned = service
        .register_writable_root(&caller_ctx, &session, "/caller-scoped")
        .expect("register a grant owned by the caller fiber");
    assert_eq!(
        resolve_with(&service, Some(&session), None, None).additional_writable_roots,
        Some(vec!["/repo/.git".to_string(), "/caller-scoped".to_string()])
    );
    block_on(caller.dispose());
    assert_eq!(
        resolve_with(&service, Some(&session), None, None).additional_writable_roots,
        Some(vec!["/repo/.git".to_string()]),
        "the grant dies with the caller fiber (the effect belongs to the caller ctx)"
    );
}

/// P107-B60：`registerExecutionMode`（§6.7）：token ⇒ 模式覆盖，disposer 清除；嵌套调用按自己的
/// `parent` 继承，两个令牌互不影响。
#[test]
fn p107_b60_register_execution_mode() {
    let harness = policy_harness();
    let service = harness
        .load_policy(json!({ "mode": "read-only", "workspaceRoot": "/repo" }))
        .expect("load");
    let session = harness.session("s-exec-token", Some("/repo"));
    set_sandbox_mode(&session, SandboxMode::WorkspaceWrite).expect("write the session mode");

    let parent = ExecutionModeToken::next();
    let parent_token =
        service.register_execution_mode(&harness.root, parent, SandboxMode::DangerFullAccess);
    // 覆盖生效：压过会话 override（第三级），但低于显式 mode（第一级）。
    assert_eq!(
        resolve_with(&service, Some(&session), None, Some(parent)).mode,
        SandboxMode::DangerFullAccess
    );
    assert_eq!(
        resolve_with(
            &service,
            Some(&session),
            Some(SandboxMode::ReadOnly),
            Some(parent)
        )
        .mode,
        SandboxMode::ReadOnly
    );

    // 嵌套调用：子令牌有自己的覆盖，父令牌不受影响。
    let nested = ExecutionModeToken::next();
    let nested_token =
        service.register_execution_mode(&harness.root, nested, SandboxMode::ReadOnly);
    assert_eq!(
        resolve_with(&service, Some(&session), None, Some(nested)).mode,
        SandboxMode::ReadOnly
    );
    assert_eq!(
        resolve_with(&service, Some(&session), None, Some(parent)).mode,
        SandboxMode::DangerFullAccess
    );

    // disposer 清除：父令牌的覆盖消失后回落会话 override。
    block_on(parent_token.dispose());
    assert_eq!(
        resolve_with(&service, Some(&session), None, Some(parent)).mode,
        SandboxMode::WorkspaceWrite
    );
    // 子令牌的覆盖还在，直到它自己的 disposer 被调用。
    assert_eq!(
        resolve_with(&service, Some(&session), None, Some(nested)).mode,
        SandboxMode::ReadOnly
    );
    block_on(nested_token.dispose());
    assert_eq!(
        resolve_with(&service, Some(&session), None, Some(nested)).mode,
        SandboxMode::WorkspaceWrite
    );

    // effect 归**调用方**的 ctx：调用方 fiber 卸载 ⇒ 这条覆盖自动回收（没人调 disposer 也回收）。
    let (caller, caller_ctx) = caller_fiber(&harness.root);
    let scoped = ExecutionModeToken::next();
    let _scoped_token = service.register_execution_mode(&caller_ctx, scoped, SandboxMode::ReadOnly);
    assert_eq!(
        resolve_with(&service, Some(&session), None, Some(scoped)).mode,
        SandboxMode::ReadOnly
    );
    block_on(caller.dispose());
    assert_eq!(
        resolve_with(&service, Some(&session), None, Some(scoped)).mode,
        SandboxMode::WorkspaceWrite,
        "the execution-mode override dies with the caller fiber"
    );
}

/// P107-B61：`sandbox:policy` 运行上下文段（§6.7）：名、位置 110、三段文案逐字（含追加根句与 Windows
/// 注记）；无会话 ⇒ 空串。
#[test]
fn p107_b61_policy_context_text() {
    let harness = policy_harness();
    harness
        .load_system_prompt()
        .expect("system-prompt plugin active");
    let _service = harness
        .load_policy(json!({
            "mode": "read-only",
            "workspaceRoot": "/repo",
            "additionalWritableRoots": ["/repo/.git"]
        }))
        .expect("load");
    let prompt = harness
        .root
        .get(&SYSTEM_PROMPT)
        .expect("systemPrompt service");

    // ① 无会话 ⇒ 空串，且整份快照就是空（空文本不贡献）。
    assert_eq!(policy_context_text(&prompt, None), "");
    let assembly = prompt
        .assemble(&AssembleContext::new())
        .expect("assemble without a session");
    assert_eq!(
        render_context_snapshot(&assembly).expect("render the snapshot"),
        ""
    );

    // ② read-only（部署默认，会话里没有 sandbox/mode）：逐字。
    let ro = harness.session("s-policy-ro", Some("/repo"));
    assert_eq!(policy_context_text(&prompt, Some(&ro)), READ_ONLY_TEXT);

    // ③ workspace-write（有追加根）：逐字，带追加根句 + Windows 注记。
    let ww = harness.session("s-policy-ww", Some("/repo"));
    set_sandbox_mode(&ww, SandboxMode::WorkspaceWrite).expect("write workspace-write");
    assert_eq!(
        policy_context_text(&prompt, Some(&ww)),
        workspace_write_text_with_roots("/repo", "\"/repo/.git\"")
    );

    // ④ danger-full-access：逐字。
    let danger = harness.session("s-policy-danger", Some("/repo"));
    set_sandbox_mode(&danger, SandboxMode::DangerFullAccess).expect("write danger-full-access");
    assert_eq!(
        policy_context_text(&prompt, Some(&danger)),
        DANGER_FULL_ACCESS_TEXT
    );

    // ⑤ 位置 110：装配按 order 升序，`sandbox:policy` 夹在 109.5 与 110.5 之间。
    prompt
        .context(
            &harness.root,
            PromptContext::new("before-110", 109.5, "before the policy"),
        )
        .expect("register the lower boundary context");
    prompt
        .context(
            &harness.root,
            PromptContext::new("after-110", 110.5, "after the policy"),
        )
        .expect("register the upper boundary context");
    assert_eq!(
        PromptContextOrder::SandboxPolicy.order(),
        110.0,
        "the sandbox policy context order is 110"
    );
    let assembly = prompt
        .assemble(&AssembleContext::new().with_session(Rc::clone(&ro)))
        .expect("assemble with a session");
    let names: Vec<&str> = assembly
        .contexts
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["before-110", "sandbox:policy", "after-110"],
        "sandbox:policy sits at order 110"
    );

    // ⑥ 没有追加根时没有追加根句（也没有 Windows 注记）。
    let bare = policy_harness();
    bare.load_system_prompt()
        .expect("system-prompt plugin active");
    let _bare_service = bare
        .load_policy(json!({ "workspaceRoot": "/repo" }))
        .expect("load");
    let prompt = bare.root.get(&SYSTEM_PROMPT).expect("systemPrompt service");
    let ww = bare.session("s-policy-ww-bare", Some("/repo"));
    set_sandbox_mode(&ww, SandboxMode::WorkspaceWrite).expect("write workspace-write");
    assert_eq!(
        policy_context_text(&prompt, Some(&ww)),
        workspace_write_text("/repo")
    );
}

/// P107-B62：`resolve` 结果形状（§6.7）：会话调用带 `session_id`；有追加根才带
/// `additional_writable_roots`。
#[test]
fn p107_b62_resolved_policy_shape() {
    // 有配置追加根 + 有会话：`session_id` 带上、追加根带上。
    let harness = policy_harness();
    let service = harness
        .load_policy(json!({
            "mode": "workspace-write",
            "workspaceRoot": "/config-root",
            "additionalWritableRoots": ["/cfg-extra"]
        }))
        .expect("load");
    let session = harness.session("s-shape", Some("/session-root"));
    let policy = resolve_with(&service, Some(&session), None, None);
    assert_eq!(policy.mode, SandboxMode::WorkspaceWrite);
    assert_eq!(policy.workspace_root, "/session-root");
    assert_eq!(
        policy.additional_writable_roots,
        Some(vec!["/cfg-extra".to_string()])
    );
    assert_eq!(
        policy.session_id,
        Some(SessionId::new("s-shape").expect("session id"))
    );

    // 会话再注册一条 grant：形状不变，追加根多一条。
    let grant = service
        .register_writable_root(&harness.root, &session, "/scratch")
        .expect("register the grant");
    let policy = resolve_with(&service, Some(&session), None, None);
    assert_eq!(
        policy.additional_writable_roots,
        Some(vec!["/cfg-extra".to_string(), "/scratch".to_string()])
    );
    assert_eq!(
        policy.session_id,
        Some(SessionId::new("s-shape").expect("session id"))
    );
    block_on(grant.dispose());

    // 无会话调用：不带 `session_id`；root 回配置 root；固定追加根照带。
    let policy = service
        .resolve(&SandboxPolicyRequest::default())
        .expect("resolve without a session");
    assert_eq!(policy.session_id, None);
    assert_eq!(policy.workspace_root, "/config-root");
    assert_eq!(policy.mode, SandboxMode::WorkspaceWrite);
    assert_eq!(
        policy.additional_writable_roots,
        Some(vec!["/cfg-extra".to_string()])
    );

    // 没有追加根：不带 `additional_writable_roots` 字段；部署默认兜底。
    let bare = policy_harness();
    let bare_service = bare
        .load_policy(json!({ "workspaceRoot": "/repo" }))
        .expect("load");
    let bare_session = bare.session("s-shape-bare", Some("/repo"));
    let policy = resolve_with(&bare_service, Some(&bare_session), None, None);
    assert_eq!(policy.mode, SandboxMode::ReadOnly);
    assert_eq!(policy.workspace_root, "/repo");
    assert_eq!(policy.additional_writable_roots, None);
    assert_eq!(
        policy.session_id,
        Some(SessionId::new("s-shape-bare").expect("session id"))
    );
}
