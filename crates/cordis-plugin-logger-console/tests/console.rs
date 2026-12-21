//! logger-console 的行为项（O1-B1–B4）与 AC-07：渲染文本逐字符断言、开关、插件形态注册与
//! panic 兜底。判据来源：方案 §7.1 API-30、§8.2、§9.3、§10.1 的 O1 表。

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{
    Config, Context, Exporter, ExporterLevels, LogBody, LogLevel, Message, ValidationError,
};
use cordis_plugin_logger_console::{
    ConsoleConfig, ConsoleExporter, LabelAlign, LabelConfig, LogWriter, NAME,
};
use serde_json::json;

/// 最小的单线程驱动（同 core 的 doctest 写法）：内核没有执行器时，空转等待方就能推进转移。
fn block_on<F: Future>(fut: F) -> F::Output {
    let waker: &Waker = Waker::noop();
    let mut cx = TaskContext::from_waker(waker);
    let mut fut = Box::pin(fut);
    for _ in 0..10_000 {
        if let Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
            return value;
        }
    }
    panic!("block_on: 未来在 10000 次轮询内没有完成");
}

/// 记下每一行的 writer（宿主注入的输出口）。
#[derive(Clone, Default)]
struct Buffer(Rc<RefCell<Vec<String>>>);

impl Buffer {
    fn new() -> Self {
        Self::default()
    }

    fn lines(&self) -> Vec<String> {
        self.0.borrow().clone()
    }
}

impl LogWriter for Buffer {
    fn write_line(&self, line: &str) {
        self.0.borrow_mut().push(line.to_string());
    }
}

/// 写就 panic 的 writer：写不出去要兜住，不能反杀业务。
struct BoomWriter;

impl LogWriter for BoomWriter {
    fn write_line(&self, _line: &str) {
        panic!("writer boom");
    }
}

/// 收消息的出口（验「一个出口崩了不影响另一个」）。
struct Collect(Rc<RefCell<Vec<String>>>);

impl Exporter for Collect {
    fn export(&self, message: &Message) {
        self.0.borrow_mut().push(message.content.clone());
    }
}

/// 造一条测试消息（时间固定成 01:02:03：3_723_000ms = 1h 2m 3s）。
fn message(level: LogLevel, name: &str, content: &str, ts_millis: u64) -> Message {
    Message {
        seq: 1,
        ts_millis,
        name: Rc::from(name),
        level,
        body: LogBody::Text(content.to_string()),
        content: content.to_string(),
        fiber_uid: None,
        error_code: None,
    }
}

/// 01:02:03 对应的毫秒时间戳。
const TS: u64 = 3_723_000;

/// O1-B1 · 落地：ConsoleExporter 两种用法——直接 exporter() 注册 / 装成插件（注册随 entry 释放）。
#[test]
fn o1_b1_console_exporter_registers_itself() {
    // 1) 装成插件：apply 里自己注册；卸掉它计数减一，再打日志一条也写不出去。
    let root = Context::root();
    let service = root.logger_service();
    let buffer = Buffer::new();
    let fiber = root
        .plugin(
            ConsoleExporter::new(Rc::new(buffer.clone())),
            ConsoleConfig::default(),
        )
        .expect("装插件");
    block_on(fiber.await_settled()).expect("驱动");
    assert_eq!(service.exporters_count(), 1, "装成插件即注册");
    assert_eq!(fiber.name(), NAME, "插件名取规范名 logger-console");

    root.logger("demo").info("hello");
    let lines = buffer.lines();
    assert_eq!(lines.len(), 1, "插件形态写到注入的 writer");
    assert!(
        lines[0].starts_with("[I] ") && lines[0].ends_with(" demo hello"),
        "行形状：{:?}",
        lines
    );

    block_on(fiber.dispose());
    assert_eq!(service.exporters_count(), 0, "entry 卸掉即摘表");
    root.logger("demo").info("after dispose");
    assert_eq!(buffer.lines().len(), 1, "卸载后再打日志它一条也收不到");

    // 2) 直接注册：宿主自己走 logger_service().exporter(..)。
    let root = Context::root();
    let service = root.logger_service();
    let buffer = Buffer::new();
    let exporter: Rc<dyn Exporter> = Rc::new(ConsoleExporter::new(Rc::new(buffer.clone())));
    let disposer = service.exporter(&root, exporter).expect("注册出口");
    assert_eq!(service.exporters_count(), 1);
    root.logger("demo").warn("direct");
    let lines = buffer.lines();
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with("[W] ") && lines[0].ends_with(" demo direct"),
        "行形状：{:?}",
        lines
    );
    block_on(disposer.dispose());
    assert_eq!(service.exporters_count(), 0);
}

/// O1-B2 · 落地：前缀 [E|W|I|D] + 时间（show_time）+ 名字标签（width / margin / align）+ 正文；
/// colors 为真时前缀与时间用 ANSI 包裹。
#[test]
fn o1_b2_render_pivots_prefix_time_and_label() {
    let buffer = Rc::new(Buffer::new());
    let exporter = ConsoleExporter::new(buffer);

    // 默认配置：colors=false、show_time=true、label={0,0,Left}。
    assert_eq!(
        exporter.render(&message(LogLevel::Info, "demo", "hello", TS)),
        "[I] 01:02:03 demo hello"
    );
    // 四个级别的前缀字母。
    assert_eq!(
        exporter.render(&message(LogLevel::Error, "demo", "hello", TS)),
        "[E] 01:02:03 demo hello"
    );
    assert_eq!(
        exporter.render(&message(LogLevel::Warn, "demo", "hello", TS)),
        "[W] 01:02:03 demo hello"
    );
    assert_eq!(
        exporter.render(&message(LogLevel::Debug, "demo", "hello", TS)),
        "[D] 01:02:03 demo hello"
    );

    // 名字标签：align=Right 走前导空格到 width，外加 margin 个空格。
    let right = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        label: LabelConfig {
            width: 8,
            margin: 2,
            align: LabelAlign::Right,
        },
        ..ConsoleConfig::default()
    });
    assert_eq!(
        right.render(&message(LogLevel::Info, "demo", "hello", TS)),
        "[I] 01:02:03     demo   hello"
    );

    // align=Left：补尾空格到 width，外加 margin 个空格。
    let left = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        label: LabelConfig {
            width: 8,
            margin: 0,
            align: LabelAlign::Left,
        },
        ..ConsoleConfig::default()
    });
    assert_eq!(
        left.render(&message(LogLevel::Info, "demo", "hello", TS)),
        "[I] 01:02:03 demo     hello"
    );

    // colors=true：前缀（按级别上色）与时间用 ANSI 包裹；名字与正文不上色。
    let colored = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        colors: true,
        ..ConsoleConfig::default()
    });
    assert_eq!(
        colored.render(&message(LogLevel::Info, "demo", "hello", TS)),
        "\u{1b}[32m[I]\u{1b}[39m \u{1b}[90m01:02:03\u{1b}[39m demo hello"
    );
    assert_eq!(
        colored.render(&message(LogLevel::Error, "demo", "boom", TS)),
        "\u{1b}[31m[E]\u{1b}[39m \u{1b}[90m01:02:03\u{1b}[39m demo boom"
    );
}

/// O1-B2 · 落地（AC-07 的续行一半）：续行缩进到正文起始列；超长行折断后的残留行也缩进到
/// 同一列（ANSI 不计宽）。
#[test]
fn o1_b2_continuation_lines_are_indented() {
    let exporter = ConsoleExporter::new(Rc::new(Buffer::new()));

    // 默认配置：正文起始列 = "[I] 01:02:03 demo " = 18 列。
    assert_eq!(
        exporter.render(&message(LogLevel::Info, "demo", "first\nsecond\nthird", TS)),
        "[I] 01:02:03 demo first\n                  second\n                  third"
    );

    // 名字标签撑开后，缩进跟着到新的正文起始列："[I] 01:02:03     demo   " = 24 列。
    let right = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        label: LabelConfig {
            width: 8,
            margin: 2,
            align: LabelAlign::Right,
        },
        ..ConsoleConfig::default()
    });
    assert_eq!(
        right.render(&message(LogLevel::Info, "demo", "first\nsecond", TS)),
        "[I] 01:02:03     demo   first\n                        second"
    );

    // 超长行按 max_length 折断（残留进续行），续行缩进到正文起始列。
    let narrow = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        max_length: 5,
        ..ConsoleConfig::default()
    });
    assert_eq!(
        narrow.render(&message(LogLevel::Info, "demo", "abcdefgh", TS)),
        "[I] 01:02:03 demo abcde\n                  fgh"
    );

    // colors=true 时 ANSI 不占列：缩进仍是 18 列。
    let colored = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        colors: true,
        ..ConsoleConfig::default()
    });
    assert_eq!(
        colored.render(&message(LogLevel::Info, "demo", "first\nsecond", TS)),
        "\u{1b}[32m[I]\u{1b}[39m \u{1b}[90m01:02:03\u{1b}[39m demo first\n                  second"
    );
}

/// O1-B3 · 落地：show_diff 在正文前插与上一条的时间差（+12ms）；show_diff=false 不渲染。
/// 渲染是纯函数（上一时间显式传入、不记账）；记账只在 export 里做。
#[test]
fn o1_b3_show_diff_renders_the_gap() {
    let buffer = Buffer::new();
    let exporter = ConsoleExporter::new(Rc::new(buffer.clone())).with_config(ConsoleConfig {
        show_diff: true,
        ..ConsoleConfig::default()
    });
    let first = message(LogLevel::Info, "demo", "first", 1_000_000);
    let second = message(LogLevel::Info, "demo", "second", 1_000_012);
    assert_eq!(
        exporter.render_with_previous(&first, None),
        "[I] 00:16:40 demo first",
        "第一条没有上一条可比，不插间隔"
    );
    assert_eq!(
        exporter.render_with_previous(&second, Some(first.ts_millis)),
        "[I] 00:16:40 demo +12ms second",
        "第二条插与上一条的时间差"
    );

    // render 是纯函数：同一条消息连调两次结果相同；不传上一条时不含间隔（不记账）。
    assert_eq!(
        exporter.render_with_previous(&second, Some(first.ts_millis)),
        exporter.render_with_previous(&second, Some(first.ts_millis)),
        "同样的输入两次渲染结果相同"
    );
    assert_eq!(
        exporter.render(&second),
        "[I] 00:16:40 demo second",
        "render 等价于「没有上一条」：不读也不写 last_ts"
    );
    assert_eq!(exporter.render(&second), exporter.render(&second));

    // 记账在 export 里：同一个出口连收两条，第二条带上与第一条的间隔。
    exporter.export(&first);
    exporter.export(&second);
    assert_eq!(
        buffer.lines(),
        vec![
            "[I] 00:16:40 demo first".to_string(),
            "[I] 00:16:40 demo +12ms second".to_string(),
        ],
        "export 记着上一条时间：一条一条走 writer"
    );

    // show_diff=false（缺省）：同两条消息都不插间隔。
    let plain = ConsoleExporter::new(Rc::new(Buffer::new()));
    assert_eq!(plain.render(&first), "[I] 00:16:40 demo first");
    assert_eq!(plain.render(&second), "[I] 00:16:40 demo second");
}

/// O1-B4 · 落地：ConsoleConfig 的每个开关各断一次（colors / max_length / levels / show_diff /
/// show_time / label），外加默认值与原始配置往返。
#[test]
fn o1_b4_config_switches_each_asserted() {
    let default = ConsoleConfig::default();
    assert!(!default.colors, "默认 colors=false");
    assert_eq!(default.max_length, 10240, "默认 max_length=10240");
    assert_eq!(default.levels, ExporterLevels::default(), "默认 levels 空");
    assert!(!default.show_diff, "默认 show_diff=false");
    assert!(default.show_time, "默认 show_time=true");
    assert_eq!(
        default.label,
        LabelConfig {
            width: 0,
            margin: 0,
            align: LabelAlign::Left
        },
        "默认 label={{0,0,Left}}"
    );
    assert_eq!(NAME, "logger-console");

    // colors：默认不开，开了有 ANSI。
    let plain = ConsoleExporter::new(Rc::new(Buffer::new()));
    assert!(!plain
        .render(&message(LogLevel::Info, "demo", "hello", TS))
        .contains('\u{1b}'));
    let colored = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        colors: true,
        ..ConsoleConfig::default()
    });
    assert!(colored
        .render(&message(LogLevel::Info, "demo", "hello", TS))
        .contains('\u{1b}'));

    // show_time：关掉后没有时间那一段。
    let no_time = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        show_time: false,
        ..ConsoleConfig::default()
    });
    assert_eq!(
        no_time.render(&message(LogLevel::Info, "demo", "hello", TS)),
        "[I] demo hello"
    );

    // max_length：每行按它折断（残留进续行）。
    let narrow = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        max_length: 4,
        ..ConsoleConfig::default()
    });
    assert_eq!(
        narrow.render(&message(LogLevel::Info, "demo", "abcdef", TS)),
        "[I] 01:02:03 demo abcd\n                  ef"
    );

    // label：margin 与 align 各断一次。
    let labelled_left = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        label: LabelConfig {
            width: 6,
            margin: 1,
            align: LabelAlign::Left,
        },
        ..ConsoleConfig::default()
    });
    assert_eq!(
        labelled_left.render(&message(LogLevel::Info, "demo", "hello", TS)),
        "[I] 01:02:03 demo    hello"
    );
    let labelled_right = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        label: LabelConfig {
            width: 6,
            margin: 1,
            align: LabelAlign::Right,
        },
        ..ConsoleConfig::default()
    });
    assert_eq!(
        labelled_right.render(&message(LogLevel::Info, "demo", "hello", TS)),
        "[I] 01:02:03   demo  hello"
    );

    // levels：config.levels 既交给 Exporter::levels()，也真的在发送路径上过滤。
    let levels = ExporterLevels::new()
        .default_level(LogLevel::Error)
        .named_level("chatty", LogLevel::Debug);
    let exporter = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        levels: levels.clone(),
        ..ConsoleConfig::default()
    });
    assert_eq!(
        Exporter::levels(&exporter),
        levels,
        "Exporter::levels() 返回配置里的阈值表"
    );

    let root = Context::root();
    let service = root.logger_service();
    let buffer = Buffer::new();
    let levels = ExporterLevels::new().default_level(LogLevel::Error);
    let exporter: Rc<dyn Exporter> = Rc::new(
        ConsoleExporter::new(Rc::new(buffer.clone())).with_config(ConsoleConfig {
            show_time: false,
            levels,
            ..ConsoleConfig::default()
        }),
    );
    service.exporter(&root, exporter).expect("注册出口");
    root.logger("demo").info("dropped");
    root.logger("demo").error("kept");
    assert_eq!(buffer.lines(), vec!["[E] demo kept".to_string()]);

    // show_diff：开与关在 O1-B3 里各断一次；这里补一条「与上一条的间隔只由 ts 差决定」。
    let differ = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        show_diff: true,
        ..ConsoleConfig::default()
    });
    assert_eq!(
        differ.render_with_previous(
            &message(LogLevel::Info, "demo", "b", 100_005),
            Some(100_000)
        ),
        "[I] 00:01:40 demo +5ms b"
    );

    // 原始配置往返：validate(to_raw(config)) == config。
    let config = ConsoleConfig {
        colors: true,
        max_length: 4,
        levels: ExporterLevels::new()
            .default_level(LogLevel::Error)
            .named_level("a", LogLevel::Debug),
        show_diff: true,
        show_time: false,
        label: LabelConfig {
            width: 6,
            margin: 1,
            align: LabelAlign::Right,
        },
    };
    let raw = config.to_raw();
    let parsed = ConsoleConfig::validate(&raw).expect("往返解析");
    assert_eq!(parsed, config);
    assert_eq!(
        ConsoleConfig::validate(&json!(null)).expect("null 取缺省"),
        ConsoleConfig::default()
    );
    assert!(ConsoleConfig::validate(&json!("nope")).is_err());
    assert!(ConsoleConfig::validate(&json!({"unknown": 1})).is_err());
    assert!(ConsoleConfig::validate(&json!({"levels": {"default": "loud"}})).is_err());
    assert!(ConsoleConfig::validate(&json!({"label": {"align": "center"}})).is_err());
    let _: fn(&serde_json::Value) -> Result<ConsoleConfig, ValidationError> =
        ConsoleConfig::validate;
}

/// AC-07：装上 logger-console，打开时间显示与名字标签，打一条带级别、名字、正文的日志 →
/// 输出含级别前缀、时间、名字标签与正文，续行与正文对齐。
#[test]
fn ac_07_console_render_has_prefix_time_label_and_aligned_continuation() {
    let root = Context::root();
    let buffer = Buffer::new();
    let config = ConsoleConfig {
        show_time: true,
        label: LabelConfig {
            width: 6,
            margin: 0,
            align: LabelAlign::Left,
        },
        ..ConsoleConfig::default()
    };
    let fiber = root
        .plugin(ConsoleExporter::new(Rc::new(buffer.clone())), config)
        .expect("装插件");
    block_on(fiber.await_settled()).expect("驱动");

    root.logger("demo").info("line1\nline2");
    let lines = buffer.lines();
    assert_eq!(lines.len(), 2, "一条消息的两行正文分两次 write_line");

    // 第一行：[I] 时间 名字标签（width 6 左对齐补成 demo  + 分隔空格）正文。
    assert!(lines[0].starts_with("[I] "), "级别前缀：{:?}", lines[0]);
    let rest = &lines[0][4..];
    let (time, after_time) = rest.split_at(8);
    assert_eq!(time.len(), 8, "时间是 HH:MM:SS");
    assert!(time.chars().all(|ch| ch.is_ascii_digit() || ch == ':'));
    assert_eq!(
        after_time, " demo   line1",
        "名字标签与正文：{:?}",
        after_time
    );

    // 续行缩进到正文起始列（"["[I] " 4" + 时间 8 + 空格 1 + 标签 6 + 空格 1 = 20）。
    let body_column = lines[0].find("line1").expect("第一行有正文");
    assert_eq!(body_column, 20);
    assert_eq!(lines[1], format!("{}line2", " ".repeat(body_column)));
}

/// D-5 渲染边界：空名字 / 空正文 / 空续行（只补这一处边界，不改 O1-B2/B4 的既有断言）。
#[test]
fn render_handles_empty_name_and_empty_body() {
    let exporter = ConsoleExporter::new(Rc::new(Buffer::new()));

    // 空名字：名字标签整段省略（默认 label={0,0,Left}）。
    assert_eq!(
        exporter.render(&message(LogLevel::Info, "", "hello", TS)),
        "[I] 01:02:03 hello"
    );
    // 空正文：头部照出（末尾留一个分隔空格），没有多余换行。
    assert_eq!(
        exporter.render(&message(LogLevel::Info, "demo", "", TS)),
        "[I] 01:02:03 demo "
    );
    // 名字与正文都为空：只剩前缀 + 时间。
    assert_eq!(
        exporter.render(&message(LogLevel::Info, "", "", TS)),
        "[I] 01:02:03 "
    );
    // 空名字但标签有宽度：标签仍占 width 列（Right 补前空格）——正文起始列跟着走。
    let padded = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        label: LabelConfig {
            width: 4,
            margin: 0,
            align: LabelAlign::Right,
        },
        ..ConsoleConfig::default()
    });
    assert_eq!(
        padded.render(&message(LogLevel::Info, "", "hello", TS)),
        format!("[I] 01:02:03{}hello", " ".repeat(6)),
        "1 个时间分隔空格 + 4 列标签 + 1 个分隔空格"
    );
    // 空续行不缩进（非空续行照旧缩进到正文起始列）。
    assert_eq!(
        exporter.render(&message(LogLevel::Info, "demo", "first\n\nthird", TS)),
        "[I] 01:02:03 demo first\n\n                  third"
    );
    // 空名字 + colors：前缀/时间照常上色，不加多余空格。
    let colored = ConsoleExporter::new(Rc::new(Buffer::new())).with_config(ConsoleConfig {
        colors: true,
        ..ConsoleConfig::default()
    });
    assert_eq!(
        colored.render(&message(LogLevel::Warn, "", "", TS)),
        "\u{1b}[33m[W]\u{1b}[39m \u{1b}[90m01:02:03\u{1b}[39m "
    );
}

/// 宿主的 write_line panic 被兜住：不影响其它出口与业务调用。
#[test]
fn writer_panic_is_contained_and_other_exporters_still_receive() {
    let root = Context::root();
    let service = root.logger_service();
    let collected = Rc::new(RefCell::new(Vec::new()));
    let good: Rc<dyn Exporter> = Rc::new(Collect(collected.clone()));
    let bad: Rc<dyn Exporter> = Rc::new(ConsoleExporter::new(Rc::new(BoomWriter)));
    service
        .exporter(&root, bad)
        .expect("注册会 panic 的 writer");
    service.exporter(&root, good).expect("注册正常出口");

    root.logger("demo").error("still delivered");

    assert_eq!(
        collected.borrow().as_slice(),
        ["still delivered".to_string()],
        "writer panic 不影响别的出口，业务调用也不被打断"
    );
    assert_eq!(service.exporters_count(), 2);
}
