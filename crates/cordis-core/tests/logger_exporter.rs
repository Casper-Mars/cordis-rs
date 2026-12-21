//! Logger exporter 面（API-25）与 K13 行为项（K13-B1–B7）：
//! 三级阈值、effect 注册、1000 条环历史、按行截断与错误 cause 链、panic 兜底。
//!
//! 判据来源：方案 §6.2 / §8.2、§10.1 的 K13 表、D-M3-03 / D-M3-04 / D-M3-16。

mod support;

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use cordis_core::{
    Context, Exporter, ExporterLevels, LogBody, LogLevel, LoggerService, Message,
    DEFAULT_MAX_LENGTH, HISTORY_CAPACITY,
};
use serde_json::Value;
use support::{RecordingSink, TestDriver, TestPlugin};

/// 把收到的消息攒起来的出口。
#[derive(Clone, Default)]
struct Collect(Rc<RefCell<Vec<Message>>>);

impl Collect {
    fn new() -> Self {
        Self::default()
    }

    fn messages(&self) -> Vec<Message> {
        self.0.borrow().clone()
    }

    fn contents(&self) -> Vec<String> {
        self.0
            .borrow()
            .iter()
            .map(|message| message.content.clone())
            .collect()
    }

    fn levels_for(&self, name: &str) -> Vec<LogLevel> {
        self.0
            .borrow()
            .iter()
            .filter(|message| message.name.as_ref() == name)
            .map(|message| message.level)
            .collect()
    }
}

impl Exporter for Collect {
    fn export(&self, message: &Message) {
        self.0.borrow_mut().push(message.clone());
    }
}

/// 带阈值配置的出口（K13-B3）：把阈值表交给内核判。
struct Leveled {
    levels: ExporterLevels,
    collect: Collect,
}

impl Exporter for Leveled {
    fn levels(&self) -> ExporterLevels {
        self.levels.clone()
    }

    fn export(&self, message: &Message) {
        self.collect.export(message);
    }
}

/// 测试用的错误链：一层文本 + 可选的下一层原因。
#[derive(Debug)]
struct Layer {
    msg: &'static str,
    source: Option<Box<dyn std::error::Error>>,
}

impl fmt::Display for Layer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.msg)
    }
}

impl std::error::Error for Layer {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|error| error as &(dyn std::error::Error + 'static))
    }
}

/// 出口 export 里 panic 用（panic 要被内核兜住）。
struct Boom;

impl Exporter for Boom {
    fn export(&self, _message: &Message) {
        panic!("exporter boom");
    }
}

/// K13-B1 · 形态替换：无参形态的名字 = fiber.name 经 hyphenate（小写 + 连字符）。
#[test]
fn k13_b1_logger_auto_uses_fiber_name() {
    let driver = TestDriver::new();
    let root = driver.context();
    let names: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    for plugin_name in ["MyWidget", "HTTPServer"] {
        let names = names.clone();
        let fiber = root
            .plugin(
                TestPlugin::new(plugin_name, move |ctx| {
                    let names = names.clone();
                    Box::pin(async move {
                        names
                            .borrow_mut()
                            .push(ctx.logger_auto().name().to_string());
                        Ok(())
                    })
                }),
                Value::Null,
            )
            .expect("装插件");
        driver.block_on(fiber.await_settled()).expect("驱动");
    }

    assert_eq!(names.borrow().as_slice(), ["my-widget", "http-server"]);
    // 有名字的形态原样保留调用点给的名字；根 fiber 的 name 是 root。
    assert_eq!(root.logger("explicit").name(), "explicit");
    assert_eq!(root.logger_auto().name(), "root");
}

/// K13-B2 · 不适用 + 替换：JS 的 WeakRef 不移植；记录带 fiber_uid（数字身份），
/// exporter 由 effect 持有（fiber 释放即摘）。
#[test]
fn k13_b2_message_carries_fiber_uid() {
    let driver = TestDriver::new();
    let root = driver.context();
    let collect = Collect::new();
    let exporter: Rc<dyn Exporter> = Rc::new(collect.clone());
    root.logger_service()
        .exporter(&root, exporter)
        .expect("注册出口");

    let fiber = root
        .plugin(
            TestPlugin::new("greeter", |ctx| {
                Box::pin(async move {
                    ctx.logger("greeter").info("hello from the plugin");
                    Ok(())
                })
            }),
            Value::Null,
        )
        .expect("装插件");
    driver.block_on(fiber.await_settled()).expect("驱动");

    let messages = collect.messages();
    let message = messages
        .iter()
        .find(|message| message.content == "hello from the plugin")
        .expect("出口收到这条消息");
    assert_eq!(
        message.fiber_uid,
        fiber.uid(),
        "记录带归属 fiber 的数字身份"
    );
    assert_eq!(message.name.as_ref(), "greeter");
    assert_eq!(message.level, LogLevel::Info);
    assert_eq!(message.body, LogBody::Text("hello from the plugin".into()));
    assert!(message.error_code.is_none(), "普通日志不带错误码");
}

/// K13-B3 · 落地：阈值优先级 exporter.levels[name] → levels.default → logger.level → 全局
/// （缺省 INFO）。三种各设一次，断言收到 / 吞掉的条数。
#[test]
fn k13_b3_named_level_beats_exporter_default() {
    // 1) 出口级：按名（named）压过出口默认（default）；全局放到 debug 让所有记录都过门。
    let driver = TestDriver::new();
    let root = driver.context();
    let service: Rc<LoggerService> = root.logger_service();
    service.set_level(LogLevel::Debug);
    let collect = Collect::new();
    let exporter: Rc<dyn Exporter> = Rc::new(Leveled {
        levels: ExporterLevels::new()
            .default_level(LogLevel::Warn)
            .named_level("special", LogLevel::Error)
            .named_level("loud", LogLevel::Debug),
        collect: collect.clone(),
    });
    service.exporter(&root, exporter).expect("注册出口");

    for level in [
        LogLevel::Error,
        LogLevel::Warn,
        LogLevel::Info,
        LogLevel::Debug,
    ] {
        root.logger("special").log(level, "m");
        root.logger("plain").log(level, "m");
        root.logger("loud").log(level, "m");
    }
    assert_eq!(
        collect.levels_for("special"),
        vec![LogLevel::Error],
        "按名更严（error）压过出口默认（warn）"
    );
    assert_eq!(
        collect.levels_for("plain"),
        vec![LogLevel::Error, LogLevel::Warn],
        "没有按名时走出口默认（warn）"
    );
    assert_eq!(
        collect.levels_for("loud"),
        vec![
            LogLevel::Error,
            LogLevel::Warn,
            LogLevel::Info,
            LogLevel::Debug
        ],
        "按名更宽（debug）也能把记录收回来（全局门已是 debug）"
    );

    // 2) logger.level（set_named_level）：出口没设阈值时按门面名覆盖全局；
    // 全局门此时是缺省 info，debug 过不了门。
    let driver = TestDriver::new();
    let root = driver.context();
    let service = root.logger_service();
    let collect = Collect::new();
    let exporter: Rc<dyn Exporter> = Rc::new(collect.clone());
    service.exporter(&root, exporter).expect("注册出口");
    service.set_named_level("quiet", LogLevel::Warn);

    root.logger("quiet").error("e");
    root.logger("quiet").warn("w");
    root.logger("quiet").info("i");
    root.logger("quiet").debug("d");
    root.logger("chatty").info("i");
    root.logger("chatty").debug("d");
    assert_eq!(
        collect.levels_for("quiet"),
        vec![LogLevel::Error, LogLevel::Warn],
        "logger.level（按名）压过全局 info：info 被出口阈值吞掉"
    );
    assert_eq!(
        collect.levels_for("chatty"),
        vec![LogLevel::Info],
        "没设按名级别时走全局阈值 info：debug 被门吞掉"
    );

    // 3) 三级都没设：缺省 INFO 吞 debug。
    let root = Context::root();
    let collect = Collect::new();
    let exporter: Rc<dyn Exporter> = Rc::new(collect.clone());
    root.logger_service()
        .exporter(&root, exporter)
        .expect("注册出口");
    root.logger("defaults").debug("d");
    root.logger("defaults").info("i");
    assert_eq!(
        collect.levels_for("defaults"),
        vec![LogLevel::Info],
        "缺省 INFO：debug 被吞"
    );
    assert_eq!(root.logger_service().named_level("defaults"), None);
    assert_eq!(root.logger_service().level(), LogLevel::Info);
}

/// K13-B4 · 形态替换：按行截断（缺省 10240），超长行的残留进续行。
#[test]
fn k13_b4_content_is_truncated_per_line() {
    assert_eq!(DEFAULT_MAX_LENGTH, 10240);
    let root = Context::root();
    let long = "a".repeat(DEFAULT_MAX_LENGTH + 5);
    let text = format!("{long}\nsecond line");
    root.logger("truncate").info(text.clone());

    let service = root.logger_service();
    let messages = service.history(1);
    let message = &messages[0];
    assert_eq!(
        message.body,
        LogBody::Text(text),
        "body 保留原文（截断只作用于 content 的渲染文本）"
    );
    let lines: Vec<&str> = message.content.split('\n').collect();
    assert_eq!(lines.len(), 3, "超长行折断成两行，续行接在原来的行后面");
    assert_eq!(lines[0].chars().count(), DEFAULT_MAX_LENGTH);
    assert_eq!(lines[1], "aaaaa", "残留进续行");
    assert_eq!(lines[2], "second line", "后面的行各自处理");
    assert!(message
        .content
        .split('\n')
        .all(|line| line.chars().count() <= DEFAULT_MAX_LENGTH));

    // 每行各自按 max_length 折断，不是整段按总长截断。
    root.logger("truncate").info(format!(
        "{}\n{}",
        "b".repeat(5),
        "c".repeat(DEFAULT_MAX_LENGTH + 1)
    ));
    let messages = service.history(1);
    let lines: Vec<&str> = messages[0].content.split('\n').collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "bbbbb");
    assert_eq!(lines[1].chars().count(), DEFAULT_MAX_LENGTH);
    assert_eq!(lines[2], "c");
}

/// K13-B4 · 形态替换：首参错误结构化成 LogBody::Error，正文带 causes。
#[test]
fn k13_b4_error_body_carries_causes() {
    let root = Context::root();
    let error = Layer {
        msg: "boom",
        source: Some(Box::new(Layer {
            msg: "why",
            source: None,
        })),
    };
    root.logger("errors").error_with(&error);

    let service = root.logger_service();
    let message = &service.history(1)[0];
    assert_eq!(message.level, LogLevel::Error);
    assert_eq!(
        message.body,
        LogBody::Error {
            message: "boom".into(),
            causes: vec!["why".into()],
        }
    );
    assert_eq!(message.content, "boom\n  caused by: why");
    assert!(
        message.content.contains("why"),
        "Error 正文带 causes：{}",
        message.content
    );

    // 传 CordisError 时同时带上错误码。
    let kernel_error = cordis_core::CordisError::new(cordis_core::ErrorCode::Internal, "kaput");
    root.logger("errors").error_with(&kernel_error);
    let message = &service.history(1)[0];
    assert_eq!(message.error_code, Some(cordis_core::ErrorCode::Internal));
    match &message.body {
        LogBody::Error { message, causes } => {
            assert_eq!(message, "internal: kaput");
            assert!(causes.is_empty());
        }
        other => panic!("应当是 LogBody::Error，实际是 {other:?}"),
    }
}

/// K13-B5 · 落地（AC-05）：exporter 注册走 ctx.effect，fiber 卸载即摘表、计数减一、
/// 此后一条也收不到。
#[test]
fn k13_b5_exporter_registration_is_an_effect() {
    let driver = TestDriver::new();
    let root = driver.context();
    let service = root.logger_service();
    let collect = Collect::new();

    let exporter: Rc<dyn Exporter> = Rc::new(collect.clone());
    let exported = exporter.clone();
    let fiber = root
        .plugin(
            TestPlugin::new("reporter", move |ctx| {
                let exported = exported.clone();
                Box::pin(async move {
                    ctx.logger_service().exporter(&ctx, exported)?;
                    ctx.logger("reporter").info("from the plugin");
                    Ok(())
                })
            }),
            Value::Null,
        )
        .expect("装插件");
    driver.block_on(fiber.await_settled()).expect("驱动");
    assert_eq!(service.exporters_count(), 1, "注册即计数加一");
    assert_eq!(collect.contents(), vec!["from the plugin".to_string()]);

    driver.block_on(fiber.dispose());
    assert_eq!(service.exporters_count(), 0, "fiber 卸载即摘表");
    root.logger("reporter").info("after dispose");
    assert_eq!(
        collect.contents(),
        vec!["from the plugin".to_string()],
        "卸载后再打日志，这条出口一条也收不到"
    );

    // 手动摘也走同一个 effect 清理：返回的 Disposer 也能摘。
    let manual = Collect::new();
    let exporter: Rc<dyn Exporter> = Rc::new(manual.clone());
    let disposer = service.exporter(&root, exporter).expect("注册出口");
    assert_eq!(service.exporters_count(), 1);
    root.logger("manual").info("before");
    driver.block_on(disposer.dispose());
    assert_eq!(service.exporters_count(), 0);
    root.logger("manual").info("after");
    assert_eq!(manual.contents(), vec!["before".to_string()]);
}

/// K13-B6 · 落地：1000 条环形 buffer（只按 overflow 裁剪，最旧先丢）。
#[test]
fn k13_b6_history_keeps_the_last_1000_messages() {
    let root = Context::root();
    let service = root.logger_service();
    assert_eq!(HISTORY_CAPACITY, 1000);
    assert_eq!(service.capacity(), 1000);

    for index in 0..1005 {
        root.logger("history").info(format!("message {index}"));
    }

    let all = service.history(usize::MAX);
    assert_eq!(all.len(), 1000, "只留最近 1000 条");
    assert_eq!(all.first().expect("最旧一条").seq, 6, "最旧 5 条被丢");
    assert_eq!(all.last().expect("最新一条").seq, 1005);
    assert!(
        all.windows(2).all(|pair| pair[1].seq == pair[0].seq + 1),
        "seq 连续"
    );
    assert_eq!(all.first().expect("最旧一条").content, "message 5");
    assert_eq!(all.last().expect("最新一条").content, "message 1004");

    let limited = service.history(1000);
    assert_eq!(limited.len(), 1000);
    assert_eq!(limited.first().expect("最旧一条").seq, 6);
    assert_eq!(
        service
            .history(3)
            .iter()
            .map(|message| message.seq)
            .collect::<Vec<_>>(),
        vec![1003, 1004, 1005],
        "history(limit) 取最近 limit 条"
    );
    assert!(service.history(0).is_empty());
}

/// K13-B7 · 形态替换：causes 沿 std::error::Error::source 链逐层（由近到远）。
#[test]
fn k13_b7_error_body_follows_the_source_chain() {
    let root = Context::root();
    let error = Layer {
        msg: "outer",
        source: Some(Box::new(Layer {
            msg: "middle",
            source: Some(Box::new(Layer {
                msg: "inner",
                source: None,
            })),
        })),
    };
    root.logger("chain").error_with(&error);

    let service = root.logger_service();
    let message = &service.history(1)[0];
    match &message.body {
        LogBody::Error { message, causes } => {
            assert_eq!(message, "outer");
            assert_eq!(
                causes,
                &vec!["middle".to_string(), "inner".to_string()],
                "两层 cause，顺序由近到远"
            );
        }
        other => panic!("应当是 LogBody::Error，实际是 {other:?}"),
    }
    assert_eq!(
        message.content,
        "outer\n  caused by: middle\n  caused by: inner"
    );
}

/// AC-06：两个出口（一个只收 error、一个默认），全局级别是 info；各打 debug / info / error
/// 一条 → 只收 error 的那个只拿到 error，debug 被全局吞掉、两个出口都拿不到。
#[test]
fn ac_06_debug_is_dropped_by_the_global_level_for_every_exporter() {
    let root = Context::root();
    let service = root.logger_service();
    assert_eq!(service.level(), LogLevel::Info, "全局级别是 info");

    let error_only = Collect::new();
    let defaults = Collect::new();
    let error_exporter: Rc<dyn Exporter> = Rc::new(Leveled {
        levels: ExporterLevels::new().default_level(LogLevel::Error),
        collect: error_only.clone(),
    });
    let default_exporter: Rc<dyn Exporter> = Rc::new(defaults.clone());
    service
        .exporter(&root, error_exporter)
        .expect("注册只收 error 的出口");
    service
        .exporter(&root, default_exporter)
        .expect("注册默认出口");

    root.logger("ac06").debug("d");
    root.logger("ac06").info("i");
    root.logger("ac06").error("e");

    assert_eq!(
        error_only.contents(),
        vec!["e".to_string()],
        "只收 error 的出口只拿到 error"
    );
    assert_eq!(
        defaults.contents(),
        vec!["i".to_string(), "e".to_string()],
        "默认出口拿到 info 与 error；debug 被全局阈值吞掉"
    );
    assert!(
        error_only.contents().iter().all(|line| line != "d")
            && defaults.contents().iter().all(|line| line != "d"),
        "两个出口都拿不到 debug"
    );

    // 装 sink 的条数保持 M1 口径（阈值是 Runtime 的 threshold_sink 在判）。
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));
    root.logger("ac06").debug("d2");
    assert_eq!(
        sink.count(LogLevel::Debug),
        1,
        "直接装 sink 时 M1 口径不变：sink 仍收 debug（阈值由宿主自己的包装判）"
    );
}

/// 方案 §8.2 失败路径表「卸载期注册 exporter → lifecycle.inactive_effect 上抛」：
/// 在已 dispose 的 fiber 上注册，断言错误码与表不变（exporters_count 不变、也收不到日志）。
#[test]
fn exporter_registration_is_rejected_after_dispose() {
    let driver = TestDriver::new();
    let root = driver.context();
    let service = root.logger_service();
    let fiber = root
        .plugin(
            TestPlugin::new("gone", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .expect("装插件");
    driver.block_on(fiber.await_settled()).expect("驱动");
    let ctx = fiber.ctx();
    driver.block_on(fiber.dispose());

    let collect = Collect::new();
    let exporter: Rc<dyn Exporter> = Rc::new(collect.clone());
    let error = service
        .exporter(&ctx, exporter)
        .expect_err("已 dispose 的 fiber 上注册被拒");
    assert_eq!(
        error.code,
        cordis_core::ErrorCode::LifecycleInactiveEffect,
        "错误码是 lifecycle.inactive_effect"
    );
    assert_eq!(service.exporters_count(), 0, "被拒的注册不进表");
    root.logger("rejected").info("after dispose");
    assert!(collect.messages().is_empty(), "被拒的出口一条也收不到");
}

/// 出口的 export panic 被兜住：不影响其它出口与业务调用，兜底告警只写宿主 sink。
#[test]
fn exporter_panic_is_contained_and_other_exporters_still_receive() {
    let root = Context::root();
    let service = root.logger_service();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));

    let boom: Rc<dyn Exporter> = Rc::new(Boom);
    let collect = Collect::new();
    let good: Rc<dyn Exporter> = Rc::new(collect.clone());
    service.exporter(&root, boom).expect("注册会 panic 的出口");
    service.exporter(&root, good).expect("注册正常出口");

    root.logger("panic").error("still delivered");

    assert_eq!(
        collect.contents(),
        vec!["still delivered".to_string()],
        "一个出口崩了不影响其它出口"
    );
    assert_eq!(service.exporters_count(), 2, "panic 不摘出口");
    let records = sink.records();
    assert!(
        records
            .iter()
            .any(|record| record.level == LogLevel::Warn && record.name == "logger"),
        "兜底告警只写宿主 sink：{:?}",
        records
    );
    assert_eq!(
        service.history(1).len(),
        1,
        "环 buffer 照样收这条（panic 不打断扇出）"
    );
}
