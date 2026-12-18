//! AC9「hello plugin 示例」的示例测试（M1 卡 5）：`cargo test -p cordis-runtime --test hello`。
//!
//! 示例本体在 `crates/cordis-runtime/examples/hello.rs`（插件 + 一次装载 / 触发 / 卸载 / 关闭），
//! 这里用 `#[path]` 把它当模块收进来 —— 示例与它的测试共用同一份 hello plugin 定义，不各写一遍；
//! 断言只写在测试里，示例只走流程 + 打印观察面。
//!
//! 四件事各自钉在哪条断言上：
//!
//! | 四件事 | 断言 |
//! | --- | --- |
//! | 声明依赖 | `hello_plugin_declares_its_dependency`：依赖没到位 `Pending`、补上依赖 `Active` |
//! | 提供服务 | `hello_plugin_provides_a_service_and_listens_to_events`：`root.get(&GREETER)` 读得到、卸载后读不到 |
//! | 监听事件 | 同上：`emit` 之后 greeter 计数 1、日志里有事件行；卸载后 `event_hook_count_of(uid) == 0` |
//! | 卸载清理 | `hello_plugin_cleans_up_everything_on_unload`：`effects()` 清空 + 清理闭包写了日志 |
//!
//! 为了防「示例只是没崩」，每条断言都落在**可观察的量**上：fiber 状态、事件总线里该 fiber 名下的
//! hook 数、effect 诊断树条数、服务表查询结果、日志 sink 收下的消息与它们的先后顺序。

#[path = "../examples/hello.rs"]
#[allow(dead_code)]
mod hello;

use cordis_core::FiberState;
use hello::run;

/// ① 声明依赖（API-3、API-6）：`inject` 声明了 `hello.formatter` —— 不到位停在 `Pending`，
/// 宿主补上之后自动收敛到 `Active`（不用谁去催）。
#[test]
fn hello_plugin_declares_its_dependency() {
    let observed = run().expect("示例应当跑通");
    assert_eq!(
        observed.state_before_dependency,
        FiberState::Pending,
        "依赖没到位：hello fiber 停在 Pending（声明依赖生效）"
    );
    assert_eq!(
        observed.state_after_dependency,
        FiberState::Active,
        "宿主补上 hello.formatter：hello 自动收敛到 Active"
    );
}

/// ② 提供服务 + ③ 监听事件（API-2、API-5）：`provide` 的服务读得到、`on` 的监听跟着 fiber 走。
#[test]
fn hello_plugin_provides_a_service_and_listens_to_events() {
    let observed = run().expect("示例应当跑通");

    assert_eq!(
        observed.effects_while_active, 3,
        "激活期该 fiber 名下的 effect：hello/transcript + ctx.provide(hello.greeter) + event:hello/ping"
    );
    assert_eq!(
        observed.hooks_while_active, 1,
        "激活期该 fiber 名下只挂着一条事件监听（hello/ping）"
    );
    assert_eq!(
        observed.greeted_after_emit, 1,
        "触发一次事件：监听真的跑到了（greeter 的计数从 0 到 1）"
    );
    assert!(
        observed
            .log
            .iter()
            .any(|message| message == "event hello/ping -> hello world"),
        "监听通过日志门面写下这次问候（API-8 的可观察面）：{:?}",
        observed.log
    );
    assert!(
        observed
            .log
            .iter()
            .any(|message| message == "hello plugin applied"),
        "装载本身也留了一条日志：{:?}",
        observed.log
    );
}

/// ④ 卸载清理（API-4、API-6）：`dispose` 之后该 fiber 的监听为 0、effect 全清、服务退出服务表，
/// 而且**清理函数真的跑过**（不是「树空就算过」）。
#[test]
fn hello_plugin_cleans_up_everything_on_unload() {
    let observed = run().expect("示例应当跑通");

    assert_eq!(
        observed.state_after_dispose,
        FiberState::Disposed,
        "卸载之后 fiber 是 Disposed"
    );
    assert_eq!(
        observed.hooks_after_dispose, 0,
        "卸载之后该 fiber 名下的事件监听为 0（总线里不留它）"
    );
    assert_eq!(
        observed.effects_after_dispose, 0,
        "卸载之后该 fiber 的 effect 诊断树为空"
    );
    assert!(
        !observed.greeter_after_dispose,
        "provide 的服务随卸载退出服务表（root.get(&GREETER) 读不到）"
    );
    assert!(
        observed.formatter_after_dispose,
        "卸载只清 hello 自己的 effect：宿主提供的 hello.formatter 还在"
    );

    let cleanup_at = observed
        .log
        .iter()
        .position(|message| message == "effect hello/transcript cleaned")
        .expect("清理闭包必须留下这条日志（effect 真的清过了）");
    let emit_at = observed
        .log
        .iter()
        .position(|message| message == "event hello/ping -> hello world")
        .expect("事件监听留下了日志");
    assert!(
        emit_at < cleanup_at,
        "清理发生在事件之后（不是装载期就跑了）：{:?}",
        observed.log
    );

    assert!(
        !observed.formatter_after_shutdown,
        "关掉 Runtime 之后宿主自己的 effect 也逆序卸了：hello.formatter 不在服务表里"
    );
}
