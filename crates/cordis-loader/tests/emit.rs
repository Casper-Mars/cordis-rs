//! 两条写回路径的 alias 策略（S-YML-04）与共用的 serializer 骨架（D-M2-19）。
//!
//! 对齐上游 `scripts/cordis-entry-yaml.spec.ts` 的两条（parity L8 的边界 / 设计 §6.7 的表格）：
//! 「重复引用全写」（`stringifyEntryYaml` 不出 alias）与「折行」（`lineWidth` 80、`-1` 关折叠）；
//! `Include.dump` 那一支是 L8 的另一半：保留共享节点、输出 `&anchor` / `*alias`。

use std::rc::Rc;

use cordis_loader::emit::{
    dump_include, stringify, stringify_entries, AliasPolicy, StringifyOptions, DEFAULT_LINE_WIDTH,
};
use cordis_loader::value::{ConfigObject, ConfigValue};
use cordis_loader::yaml::parse_entry_yaml;

fn shared_object() -> ConfigValue {
    ConfigValue::object(ConfigObject::from_iter([(
        Rc::from("value"),
        ConfigValue::Int(1),
    )]))
}

fn parse(source: &str) -> ConfigValue {
    parse_entry_yaml("rows.yml", source)
        .expect("parse ok")
        .expect("document")
        .into_value()
}

fn items(value: &ConfigValue) -> &[ConfigValue] {
    match value {
        ConfigValue::Array(items) => items,
        other => panic!("expected array, got {other:?}"),
    }
}

// S-YML-04 的第一条：stringify_entries 不输出 alias —— 同一 Rc 节点被引用多次时把结构写全
// （上游「重复引用全写」：aliasDuplicateObjects: false）。
#[test]
fn stringify_entries_never_outputs_aliases() {
    let shared = shared_object();
    let rows = ConfigValue::array(vec![shared.clone(), shared]);
    let text = stringify_entries(&rows, &StringifyOptions::default());
    assert_eq!(text, "- 'value': 1\n- 'value': 1\n");
    assert!(!text.contains('&'), "unexpected anchor: {text}");
    assert!(!text.contains('*'), "unexpected alias: {text}");

    // 读回来值相等，但两份不再是同一个节点（alias 被展开成两份）。
    let parsed = parse(&text);
    assert_eq!(parsed, rows);
    let parsed_items = items(&parsed);
    assert_eq!(parsed_items[0], parsed_items[1]);
    assert_ne!(parsed_items[0].identity(), parsed_items[1].identity());
}

// S-YML-04 的第二条：Include::dump 的序列化面保留共享 —— 同一节点第二次出现输出 *alias，
// 读回后仍是同一份共享身份。
#[test]
fn dump_include_keeps_shared_nodes_as_anchor_and_alias() {
    let shared = shared_object();
    let rows = ConfigValue::array(vec![shared.clone(), shared]);
    let text = dump_include(&rows, &StringifyOptions::default());
    assert_eq!(text, "- &ref1\n  'value': 1\n- *ref1\n");

    let parsed = parse(&text);
    assert_eq!(parsed, rows);
    let parsed_items = items(&parsed);
    assert_eq!(parsed_items[0].identity(), parsed_items[1].identity());

    // 字符串节点也算共享（identity 由 Rc<str> 的地址给）：第二个只写 *ref。
    let text_value = ConfigValue::str("x");
    let rows = ConfigValue::array(vec![text_value.clone(), text_value]);
    let text = dump_include(&rows, &StringifyOptions::default());
    assert_eq!(text, "- &ref1 'x'\n- *ref1\n");
    let parsed = parse(&text);
    assert_eq!(parsed, rows);
    assert_eq!(items(&parsed)[0].identity(), items(&parsed)[1].identity());

    // 没有共享时一个 anchor / alias 都不出。
    let plain = ConfigValue::array(vec![shared_object(), shared_object()]);
    let text = dump_include(&plain, &StringifyOptions::default());
    assert!(!text.contains('&'), "unexpected anchor: {text}");
    assert!(!text.contains('*'), "unexpected alias: {text}");
}

// D-M2-19：两条写回路径共用同一个 serializer 骨架，差别只有 alias 策略一个开关。
#[test]
fn both_paths_share_one_serializer_and_differ_only_in_the_alias_switch() {
    let options = StringifyOptions::default();
    // 没有共享节点时，两条路径的输出一字不差 —— 差别只在 alias 策略上。
    let plain = ConfigValue::array(vec![shared_object(), shared_object()]);
    assert_eq!(
        stringify_entries(&plain, &options),
        dump_include(&plain, &options)
    );

    // 有共享节点时才分岔，且两条入口就是同一骨架传不同的 policy。
    let shared = shared_object();
    let rows = ConfigValue::array(vec![shared.clone(), shared]);
    assert_eq!(
        stringify(&rows, &options, AliasPolicy::Expand),
        stringify_entries(&rows, &options)
    );
    assert_eq!(
        stringify(&rows, &options, AliasPolicy::Preserve),
        dump_include(&rows, &options)
    );
    assert_ne!(
        stringify_entries(&rows, &options),
        dump_include(&rows, &options)
    );
    // 两条路径读回来的值相同：alias 策略只影响写回形状，不影响语义。
    assert_eq!(parse(&stringify_entries(&rows, &options)), rows);
    assert_eq!(parse(&dump_include(&rows, &options)), rows);
}

// 往返：stringify → parse → 同一份 ConfigValue。字符串一律单引号（键也是）。
#[test]
fn stringify_round_trips_every_scalar_kind() {
    let mut object = ConfigObject::new();
    object.insert("null", ConfigValue::Null);
    object.insert("true", ConfigValue::Bool(true));
    object.insert("false", ConfigValue::Bool(false));
    object.insert("int", ConfigValue::Int(-3));
    object.insert("float", ConfigValue::Float(1.0));
    object.insert("negative_float", ConfigValue::Float(-300.0));
    object.insert("tiny", ConfigValue::Float(0.00001));
    object.insert("yes", ConfigValue::str("yes"));
    object.insert("number_as_text", ConfigValue::str("123"));
    object.insert("octal_as_text", ConfigValue::str("0123"));
    object.insert("bool_as_text", ConfigValue::str("true"));
    object.insert("null_as_text", ConfigValue::str("~"));
    object.insert("empty", ConfigValue::str(""));
    object.insert("quote", ConfigValue::str("it's"));
    object.insert("hash", ConfigValue::str("# not a comment"));
    object.insert("colon", ConfigValue::str("key: value"));
    object.insert("dash", ConfigValue::str("- not a sequence"));
    object.insert("spaced", ConfigValue::str("  padded  "));
    object.insert("unicode", ConfigValue::str("caf\u{e9} \u{1f600}"));
    object.insert(
        "nested",
        ConfigValue::array(vec![ConfigValue::array(vec![])]),
    );
    object.insert("empty_object", ConfigValue::object(ConfigObject::new()));
    let value = ConfigValue::object(object);

    let text = stringify_entries(&value, &StringifyOptions::default());
    // 单引号字符串：键与值都是。
    assert!(text.contains("'yes': 'yes'"), "unexpected text: {text}");
    assert!(text.contains("'float': 1.0"), "unexpected text: {text}");
    assert!(text.contains("'quote': 'it''s'"), "unexpected text: {text}");
    assert_eq!(parse(&text), value);

    // entry 列表的形状也走同一条：整份文件往返。
    let source = "- id: a\n  name: cordis:typed\n  config:\n    value: 16\n";
    let document = parse(source);
    let text = stringify_entries(&document, &StringifyOptions::default());
    assert!(text.contains("'id': 'a'"), "unexpected text: {text}");
    assert_eq!(parse(&text), document);
}

// 控制字符（换行 / 制表符）：单引号标量表达不了，走双引号加转义，往返不变。
#[test]
fn strings_with_control_characters_use_double_quoted_escapes() {
    let value = ConfigValue::array(vec![
        ConfigValue::str("line1\nline2"),
        ConfigValue::str("tab\there"),
        ConfigValue::str("back\\slash"),
    ]);
    let text = stringify_entries(&value, &StringifyOptions::default());
    assert!(
        text.contains("\"line1\\nline2\""),
        "unexpected text: {text}"
    );
    assert!(text.contains("\"tab\\there\""), "unexpected text: {text}");
    assert_eq!(parse(&text), value);
}

// 上游「折行」：lineWidth 默认 80，超宽在空格处折行（折掉的那个空格由换行表示，读回来仍是同一份值）；
// 覆盖成 -1 关闭折叠。
#[test]
fn line_width_folds_long_strings_and_minus_one_disables_it() {
    assert_eq!(DEFAULT_LINE_WIDTH, 80);
    assert_eq!(StringifyOptions::default().line_width(), 80);
    let long =
        "aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk llll mmmm nnnn oooo pppp qqqq";
    let value = ConfigValue::array(vec![ConfigValue::str(long)]);

    let folded = stringify_entries(&value, &StringifyOptions::default());
    assert!(folded.lines().count() > 1, "expected folding: {folded}");
    for line in folded.lines() {
        assert!(
            line.chars().count() <= 80,
            "line longer than the width: {line:?}"
        );
    }
    assert_eq!(parse(&folded), value);

    // -1 关闭折叠：整串写在一行上。
    let flat = stringify_entries(&value, &StringifyOptions::default().with_line_width(-1));
    assert_eq!(flat.lines().count(), 1, "unexpected folding: {flat}");
    assert_eq!(flat, format!("- '{long}'\n"));
    assert_eq!(parse(&flat), value);

    // 行宽可覆盖：放宽到 200 就不折了。
    let wide = stringify_entries(&value, &StringifyOptions::default().with_line_width(200));
    assert_eq!(wide, flat);
}
