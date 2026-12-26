//! P1-02 / T7 · P1-01 的 U5 修复：SessionsPlugin 的三个状态句柄各自在同一个 effect init 里收尾 ——
//! 中途有一个 `register_state` 失败时，**前面已经拿到的句柄必须被 dispose**（该代 refs 归零、冻结），
//! 不留「拿在手里、清理挂不上」的泄漏。对外签名不动（只改 effect init 内部）。
//!
//! 判据（失败在第二个 / 第三个注册上各一条，外加成功路径不回归）：
//! 1. `session-store` 插件激活失败，错误里带原码原消息（`state_version_conflict` + 冲突键）；
//! 2. 失败的键之前已注册的键被释放：新数据视图读不到它（`get_state` 为 `None`），且同键换一个
//!    `stateVersion` 能重新注册（活代 refs=1 时这会 `state_version_conflict`）——这就是 refs 归零的硬证据；
//! 3. 失败的那个键之后没跑到的注册不留痕（`get_state` 为 `None`）；
//! 4. 成功路径不回归：三个键都在；卸载 `session-store` 后三个都归零。

mod support;

use cordis_core::Context;
use dsh_core::error::DshError;
use dsh_core::session::{SessionEvent, SessionHeader, SessionId, SessionLogOffset};
use dsh_core::session_data::{SessionDataPlugin, SessionStateDefinition, SESSION_DATA};
use dsh_core::session_store::{
    SessionsPlugin, REQUEST_CONTEXT_STATE_KEY, REQUEST_HEADER_STATE_KEY, SESSIONS,
    TOOL_HISTORY_STATE_KEY,
};
use serde_json::Value;
use support::runtime::{block_on, setup_store};

/// 一个「同键、指定 stateVersion」的测试状态定义（状态类型 `u64`：与插件里同名键的类型不同也没关系，
/// 冲突判定只看键与版本）。
fn probe_definition(key: &str, version: u64) -> SessionStateDefinition<u64> {
    SessionStateDefinition::new(
        key,
        |_header: &SessionHeader, _inherited: SessionLogOffset| 0u64,
        |state: &u64, _event: &SessionEvent| -> Result<u64, DshError> { Ok(*state) },
    )
    .with_state_version(version)
}

/// U5（第二个 `register_state` 失败）：第一个句柄被 dispose、第三代没跑。
#[test]
fn p1_02_u5_state_handles_dispose_on_second_failure() {
    let root = Context::root();
    let data_fiber = root
        .plugin(SessionDataPlugin, Value::Null)
        .expect("mount session-data");
    block_on(data_fiber.await_settled()).expect("session-data active");
    let data = root.get(&SESSION_DATA).expect("sessionData service");

    // 先占住 requestContext 的另一个 stateVersion：`session-store` 的第二个 register_state 会冲突
    let guard = data
        .register_state(probe_definition(REQUEST_CONTEXT_STATE_KEY, 1))
        .expect("pre-register the conflicting requestContext");

    let sessions_fiber = root
        .plugin(SessionsPlugin, Value::Null)
        .expect("mount session-store");
    let err = block_on(sessions_fiber.await_settled())
        .expect_err("the second state registration must fail the plugin");
    assert!(
        err.message.contains("state_version_conflict"),
        "the original error code stays in the message: {}",
        err.message
    );
    assert!(
        err.message.contains("requestContext"),
        "the failing key is named: {}",
        err.message
    );
    assert!(
        root.get(&SESSIONS).is_none(),
        "a failed plugin provides no sessions service"
    );

    // 第一个句柄（requestHeader）被 dispose：该代 refs 归零 → 新数据视图读不到它
    let view =
        block_on(data.create(&SessionId::new("s-u5").expect("id"), None)).expect("create data");
    assert!(
        view.get_state(REQUEST_HEADER_STATE_KEY).is_none(),
        "the first handle was disposed: its generation no longer serves fresh views"
    );
    assert!(
        view.get_state(TOOL_HISTORY_STATE_KEY).is_none(),
        "the third registration never ran"
    );
    assert!(
        view.get_state(REQUEST_CONTEXT_STATE_KEY).is_some(),
        "the conflicting pre-registration is still live"
    );

    // refs 归零的硬证据：同键换一个 stateVersion 现在能注册（活代 refs=1 时会 state_version_conflict）
    let probe = data
        .register_state(probe_definition(REQUEST_HEADER_STATE_KEY, 7))
        .expect("requestHeader was disposed: refs went to 0, so a new generation can open");
    probe.dispose();
    guard.dispose();
    block_on(sessions_fiber.dispose());
    block_on(data_fiber.dispose());
}

/// U5（第三个 `register_state` 失败）：前两个句柄都被 dispose。
#[test]
fn p1_02_u5_state_handles_dispose_on_third_failure() {
    let root = Context::root();
    let data_fiber = root
        .plugin(SessionDataPlugin, Value::Null)
        .expect("mount session-data");
    block_on(data_fiber.await_settled()).expect("session-data active");
    let data = root.get(&SESSION_DATA).expect("sessionData service");

    let guard = data
        .register_state(probe_definition(TOOL_HISTORY_STATE_KEY, 1))
        .expect("pre-register the conflicting toolHistory");

    let sessions_fiber = root
        .plugin(SessionsPlugin, Value::Null)
        .expect("mount session-store");
    let err = block_on(sessions_fiber.await_settled())
        .expect_err("the third state registration must fail the plugin");
    assert!(
        err.message.contains("toolHistory"),
        "the failing key is named: {}",
        err.message
    );
    assert!(
        err.message.contains("state_version_conflict"),
        "{}",
        err.message
    );

    let view = block_on(data.create(&SessionId::new("s-u5-third").expect("id"), None))
        .expect("create data");
    assert!(
        view.get_state(REQUEST_HEADER_STATE_KEY).is_none(),
        "the first handle was disposed"
    );
    assert!(
        view.get_state(REQUEST_CONTEXT_STATE_KEY).is_none(),
        "the second handle was disposed too"
    );
    assert!(
        view.get_state(TOOL_HISTORY_STATE_KEY).is_some(),
        "the conflicting pre-registration is still live"
    );
    let probe_header = data
        .register_state(probe_definition(REQUEST_HEADER_STATE_KEY, 7))
        .expect("requestHeader refs went to 0");
    let probe_context = data
        .register_state(probe_definition(REQUEST_CONTEXT_STATE_KEY, 7))
        .expect("requestContext refs went to 0");
    probe_header.dispose();
    probe_context.dispose();
    guard.dispose();
    block_on(sessions_fiber.dispose());
    block_on(data_fiber.dispose());
}

/// 成功路径不回归：三个键都在；卸载 `session-store` 后三个都释放（能换版本重新注册）。
#[test]
fn p1_02_u5_state_handles_dispose_on_unload() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-u5-ok");
    let view = session.readonly_view();
    assert!(view.get_state(REQUEST_HEADER_STATE_KEY).is_some());
    assert!(view.get_state(REQUEST_CONTEXT_STATE_KEY).is_some());
    assert!(view.get_state(TOOL_HISTORY_STATE_KEY).is_some());

    block_on(harness.sessions_fiber.dispose());
    let fresh = harness.create_data("s-u5-ok-2");
    assert!(
        fresh.get_state(REQUEST_HEADER_STATE_KEY).is_none(),
        "unloading session-store disposes requestHeader"
    );
    assert!(
        fresh.get_state(REQUEST_CONTEXT_STATE_KEY).is_none(),
        "unloading session-store disposes requestContext"
    );
    assert!(
        fresh.get_state(TOOL_HISTORY_STATE_KEY).is_none(),
        "unloading session-store disposes toolHistory"
    );
    let probe = harness
        .data_service
        .register_state(probe_definition(REQUEST_HEADER_STATE_KEY, 7))
        .expect("all three generations are frozen (refs 0) after the unload");
    probe.dispose();
    block_on(harness.data_fiber.dispose());
}
