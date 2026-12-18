//! YAML 层的语义断言：S-YML-01（core 标量口径与位置）、S-YML-02（错误与 `!!js`）、S-YML-03（alias），
//! 以及「`.json` 走同一条解析」。逐条对齐上游 `scripts/cordis-entry-yaml.spec.ts`（6 条）与
//! `scripts/cordis-loader-rc9.spec.ts` 的两条 YAML 用例（对应关系写在每条用例的注释里）。

use std::rc::Rc;

use cordis_loader::value::{ConfigObject, ConfigValue};
use cordis_loader::yaml::{parse_entry_yaml, PathSeg, YamlErrorKind};

fn key(name: &str) -> PathSeg {
    PathSeg::Key(Rc::from(name))
}

fn at(index: usize) -> PathSeg {
    PathSeg::Index(index)
}

fn parse(source: &str) -> ConfigValue {
    parse_entry_yaml("rows.yml", source)
        .expect("parse ok")
        .expect("document")
        .into_value()
}

// 上游 cordis-entry-yaml.spec.ts「reads scalars under the YAML 1.2 core schema」：
// 0b101 仍是字符串（1.2 core 没有二进制）、0o17 = 15、0x1F = 31、yes 是字符串、日期是字符串、~ 是 null。
#[test]
fn core_scalars_follow_yaml_1_2_core() {
    let value = parse("- 0b101\n- 0o17\n- 0x1F\n- yes\n- 2001-01-01\n- ~\n");
    let expected = ConfigValue::array(vec![
        ConfigValue::str("0b101"),
        ConfigValue::Int(15),
        ConfigValue::Int(31),
        ConfigValue::str("yes"),
        ConfigValue::str("2001-01-01"),
        ConfigValue::Null,
    ]);
    assert_eq!(value, expected);
}

#[test]
fn yaml_1_1_booleans_and_octal_are_not_applied() {
    // yes / on / no / off 不当布尔（1.2 core）；true / True / TRUE 才是布尔。
    let value =
        parse("- yes\n- on\n- no\n- off\n- true\n- True\n- TRUE\n- false\n- False\n- FALSE\n");
    let mut expected = vec![
        ConfigValue::str("yes"),
        ConfigValue::str("on"),
        ConfigValue::str("no"),
        ConfigValue::str("off"),
        ConfigValue::Bool(true),
        ConfigValue::Bool(true),
        ConfigValue::Bool(true),
        ConfigValue::Bool(false),
        ConfigValue::Bool(false),
        ConfigValue::Bool(false),
    ];
    assert_eq!(value, ConfigValue::array(expected.split_off(0)));
    // 0123 是十进制 123（不是八进制 83）；1_000 / 1:30 / -0x10 都不是 1.2 core 的数字形态。
    let value = parse("- 0123\n- 1_000\n- 1:30\n- -0x10\n");
    assert_eq!(
        value,
        ConfigValue::array(vec![
            ConfigValue::Int(123),
            ConfigValue::str("1_000"),
            ConfigValue::str("1:30"),
            ConfigValue::str("-0x10"),
        ])
    );
}

#[test]
fn floats_and_string_styles_are_distinguished() {
    let value = parse("- 1.5\n- -3e2\n- .inf\n- -.inf\n- .nan\n- \"~\"\n- '12'\n");
    let items = match &value {
        ConfigValue::Array(items) => items,
        other => panic!("expected array, got {other:?}"),
    };
    assert_eq!(items[0], ConfigValue::Float(1.5));
    assert_eq!(items[1], ConfigValue::Float(-300.0));
    assert_eq!(items[2], ConfigValue::Float(f64::INFINITY));
    assert_eq!(items[3], ConfigValue::Float(f64::NEG_INFINITY));
    assert!(matches!(items[4], ConfigValue::Float(number) if number.is_nan()));
    // 引号标量一律是字符串：YAML 1.2 core 的 schema 只看 plain 标量。
    assert_eq!(items[5], ConfigValue::str("~"));
    assert_eq!(items[6], ConfigValue::str("12"));
    // 显式 core tag：!!str 强制字符串，!!int 按 core 的整数字法解。
    assert_eq!(
        parse("- !!str 12\n"),
        ConfigValue::array(vec![ConfigValue::str("12")])
    );
    assert_eq!(
        parse("- !!int \"0x10\"\n"),
        ConfigValue::array(vec![ConfigValue::Int(16)])
    );
}

// 上游 cordis-entry-yaml.spec.ts「reads scalars under the YAML 1.2 core schema」的后半句：
// parseEntryYaml('') 是 undefined —— Rust 侧是 Ok(None)。
#[test]
fn empty_document_is_not_a_value() {
    assert!(parse_entry_yaml("rows.yml", "").unwrap().is_none());
    assert!(parse_entry_yaml("rows.yml", "# only a comment\n")
        .unwrap()
        .is_none());
    // 裸 --- 也是空文档（对齐 dsh 的 document.contents === null）；但 ~ 是值。
    assert!(parse_entry_yaml("rows.yml", "---\n").unwrap().is_none());
    assert_eq!(parse("~\n"), ConfigValue::Null);
    assert_eq!(parse("''\n"), ConfigValue::str(""));
}

// S-YML-01 的「与位置」：1 基行 / 列，列按 UTF-16 code units 计。
#[test]
fn scalar_positions_are_one_based_with_utf16_columns() {
    let source = "- id: a\n  name: example\n  config:\n    value: 1\n";
    let document = parse_entry_yaml("rows.yml", source).unwrap().unwrap();
    let located = document
        .locate(&[at(0), key("config"), key("value")])
        .unwrap();
    assert_eq!(
        (located.filename.as_str(), located.line, located.column),
        ("rows.yml", 4, 12)
    );
    // 最深的已存在祖先：多出来的那一段落回 value 那个节点上。
    let ancestor = document
        .locate(&[at(0), key("config"), key("value"), key("missing")])
        .unwrap();
    assert_eq!((ancestor.line, ancestor.column), (4, 12));
    assert_eq!(document.locate(&[at(0), key("id")]).unwrap().column, 7);
    assert_eq!(document.filename(), "rows.yml");

    // 列按 UTF-16：表情符 1 个 char、2 个 UTF-16 code unit，它后面的 1 要多算一列。
    let wide = parse_entry_yaml("rows.yml", "- [\u{1f600}, 1]\n")
        .unwrap()
        .unwrap();
    let located_wide = wide.locate(&[at(0), at(1)]).unwrap();
    assert_eq!((located_wide.line, located_wide.column), (1, 8));
    let narrow = parse_entry_yaml("rows.yml", "- [a, 1]\n").unwrap().unwrap();
    let located_narrow = narrow.locate(&[at(0), at(1)]).unwrap();
    assert_eq!((located_narrow.line, located_narrow.column), (1, 7));
}

// 上游 cordis-loader-rc9.spec.ts「parses YAML 1.2 core scalars and locates syntax errors」的对位：
// 配置值 0x10 解成 16；语法错报 { filename, line: 3 }（列是 1 基 UTF-16，上游那条只断言行）；
// 错误码归 loader.config_file（设计 §7.3：解析失败是 ConfigFileError 的 stage = parse）。
#[test]
fn syntax_error_reports_the_first_problem_with_position() {
    let source = "- id: a\n  name: [\n";
    let error = parse_entry_yaml("rows.yml", source).unwrap_err();
    assert_eq!(error.kind(), YamlErrorKind::Syntax);
    assert_eq!(error.code(), "loader.config_file");
    let location = error.location();
    assert_eq!(
        (location.filename.as_str(), location.line, location.column),
        ("rows.yml", 3, 1)
    );
    assert!(
        error.to_string().contains("(at rows.yml:3:1)"),
        "unexpected display: {error}"
    );

    // 配置值 0x10 就是 16（上游那条断言 effectiveConfig 等于 { value: 16 }）。
    let value = parse("- id: typed\n  name: cordis:typed\n  config:\n    value: 0x10\n");
    let items = match &value {
        ConfigValue::Array(items) => items,
        other => panic!("expected array, got {other:?}"),
    };
    assert_eq!(
        items[0]
            .get("config")
            .and_then(|config| config.get("value")),
        Some(&ConfigValue::Int(16))
    );
}

// 上游 cordis-entry-yaml.spec.ts「rejects unknown tags」：!!binary 与 !custom 都被拒（dsh 那边是
// warning，这里当致命错，取第一条）。
#[test]
fn unknown_tag_reports_the_first_problem_with_position() {
    let error = parse_entry_yaml("rows.yml", "- !!binary aGVsbG8=\n- !custom value\n").unwrap_err();
    assert_eq!(error.kind(), YamlErrorKind::UnknownTag);
    assert_eq!(error.code(), "loader.config_file");
    assert!(
        error.message().contains("tag:yaml.org,2002:binary"),
        "unexpected message: {error}"
    );
    let location = error.location();
    assert_eq!((location.line, location.column), (1, 12));

    let local = parse_entry_yaml("rows.yml", "- !custom value\n").unwrap_err();
    assert_eq!(local.kind(), YamlErrorKind::UnknownTag);
    assert!(
        local.message().contains("!custom"),
        "unexpected message: {local}"
    );
}

// S-YML-02：!!js 是认识的 tag → config.expression_unsupported + 源位置，**不求值**（D9）。
#[test]
fn expression_tag_is_recognized_but_never_evaluated() {
    let source = "- id: a\n  name: example\n  disabled: !!js process.env.OFF\n";
    let error = parse_entry_yaml("rows.yml", source).unwrap_err();
    assert_eq!(error.kind(), YamlErrorKind::ExpressionUnsupported);
    assert_eq!(error.code(), "config.expression_unsupported");
    let location = error.location();
    assert_eq!((location.line, location.column), (3, 18));
    // 「不求值」：解析在这里就停了，表达式文本只是错误消息里的一段字符串。
    assert!(
        error.message().contains("not supported"),
        "unexpected message: {error}"
    );
    assert!(
        error.message().contains("process.env.OFF"),
        "unexpected message: {error}"
    );

    // 集合上的 !!js 同样拒（不求值，也不产出表达式节点）。
    let collection = parse_entry_yaml("rows.yml", "- !!js {a: 1}\n").unwrap_err();
    assert_eq!(collection.kind(), YamlErrorKind::ExpressionUnsupported);

    // 显式 core tag 解不出值时报 InvalidTagValue（不是未知 tag）。
    let invalid = parse_entry_yaml("rows.yml", "- !!int foo\n").unwrap_err();
    assert_eq!(invalid.kind(), YamlErrorKind::InvalidTagValue);
}

// S-YML-03：未解析 alias 与「alias 在锚点之前」各报一条带位置（dsh 的两条文案原样照搬）。
#[test]
fn unresolved_alias_reports_position() {
    // 上游 cordis-entry-yaml.spec.ts「locates parse errors」的第二段：{ line: 2, column: 11 }。
    let error = parse_entry_yaml("rows.yml", "- id: a\n  config: *missing\n").unwrap_err();
    assert_eq!(error.kind(), YamlErrorKind::UnresolvedAlias);
    assert_eq!(error.code(), "loader.config_file");
    assert_eq!(error.message(), "Unresolved alias: *missing");
    let location = error.location();
    assert_eq!(
        (location.filename.as_str(), location.line, location.column),
        ("rows.yml", 2, 11)
    );

    // 上游 cordis-loader-rc9.spec.ts「locates an unresolved alias as a parse error」：
    // { line: 3, column: 11 }, stage = parse。
    let rc9 = parse_entry_yaml(
        "rows.yml",
        "- id: typed\n  name: cordis:typed\n  config: *missing\n",
    )
    .unwrap_err();
    assert_eq!(rc9.kind(), YamlErrorKind::UnresolvedAlias);
    assert_eq!((rc9.location().line, rc9.location().column), (3, 11));
}

#[test]
fn alias_before_its_anchor_reports_its_own_message() {
    // 上游 cordis-entry-yaml.spec.ts「locates parse errors」的第三段：
    // toThrow('Alias *later must follow its anchor')，位置与上一条同口径。
    let source = "- id: a\n  config: *later\n- id: b\n  config: &later {}\n";
    let error = parse_entry_yaml("rows.yml", source).unwrap_err();
    assert_eq!(error.kind(), YamlErrorKind::AliasBeforeAnchor);
    assert_eq!(error.message(), "Alias *later must follow its anchor");
    let location = error.location();
    assert_eq!((location.line, location.column), (2, 11));
}

// S21 的共享语义在解析面上的证据：alias 复用锚点的那个 Rc 节点（写回层靠它决定输出 alias）。
#[test]
fn alias_shares_the_anchored_node() {
    let value = parse("- &shared\n  value: 1\n- *shared\n");
    let items = match &value {
        ConfigValue::Array(items) => items,
        other => panic!("expected array, got {other:?}"),
    };
    assert_eq!(items[0], items[1]);
    assert_eq!(items[0].identity(), items[1].identity());
    let document = parse_entry_yaml("rows.yml", "- &shared {value: 1}\n- *shared\n")
        .unwrap()
        .unwrap();
    let alias_location = document.locate(&[at(1)]).unwrap();
    assert_eq!((alias_location.line, alias_location.column), (2, 3));
    // 自引用（锚点还没解析完）不是「未解析 alias」，单独一条。
    let recursive = parse_entry_yaml("rows.yml", "- &loop [*loop]\n").unwrap_err();
    assert_eq!(recursive.kind(), YamlErrorKind::RecursiveAlias);
}

// 形状错：重复键 / 非标量键 / 多文档各一条带位置（dsh 侧都是解析期的错）。
#[test]
fn malformed_shapes_are_rejected_with_position() {
    let duplicate = parse_entry_yaml("rows.yml", "a: 1\na: 2\n").unwrap_err();
    assert_eq!(duplicate.kind(), YamlErrorKind::DuplicateKey);
    assert_eq!(duplicate.message(), "Map keys must be unique: a");
    assert_eq!(duplicate.location().line, 2);

    let non_scalar_key = parse_entry_yaml("rows.yml", "? [1, 2]\n: v\n").unwrap_err();
    assert_eq!(non_scalar_key.kind(), YamlErrorKind::NonScalarKey);

    let multiple = parse_entry_yaml("rows.yml", "- a\n---\n- b\n").unwrap_err();
    assert_eq!(multiple.kind(), YamlErrorKind::MultipleDocuments);
    assert_eq!(multiple.location().line, 2);
}

// .json 走同一条解析（JSON 是 YAML 1.2 的子集）：取值、位置、形状口径都一致。
#[test]
fn json_uses_the_same_parse_path() {
    let document = parse_entry_yaml("rows.json", "{\"a\": [1, 2.5, \"c\\u00e9\", true, null]}\n")
        .unwrap()
        .unwrap();
    let expected = ConfigValue::object(ConfigObject::from_iter([(
        Rc::from("a"),
        ConfigValue::array(vec![
            ConfigValue::Int(1),
            ConfigValue::Float(2.5),
            ConfigValue::str("c\u{e9}"),
            ConfigValue::Bool(true),
            ConfigValue::Null,
        ]),
    )]));
    assert_eq!(document.value(), &expected);

    let positioned = parse_entry_yaml("rows.json", "{\"b\": {\"d\": -3e2}}")
        .unwrap()
        .unwrap();
    let located = positioned.locate(&[key("b"), key("d")]).unwrap();
    assert_eq!(
        (located.filename.as_str(), located.line, located.column),
        ("rows.json", 1, 13)
    );
    assert_eq!(
        positioned.value().get("b").and_then(|inner| inner.get("d")),
        Some(&ConfigValue::Float(-300.0))
    );
    // JSON 的语法错也报同一种 Syntax 错误。
    let broken = parse_entry_yaml("rows.json", "{\"b\": [}").unwrap_err();
    assert_eq!(broken.kind(), YamlErrorKind::Syntax);
    assert_eq!(broken.location().line, 1);
}

// 键位与值位走同一份 tag 校验：`!!js` / 未知 tag / 解不出的 core tag 都不能因为「它是个键」就漏过去。
#[test]
fn tagged_keys_are_validated_like_values() {
    let expression = parse_entry_yaml("rows.yml", "!!js process.env.KEY: value\n").unwrap_err();
    assert_eq!(expression.kind(), YamlErrorKind::ExpressionUnsupported);
    assert_eq!(expression.code(), "config.expression_unsupported");
    assert_eq!(
        (expression.location().line, expression.location().column),
        (1, 6)
    );
    // 显式键写法（`? !!js foo`）同样报。
    let explicit = parse_entry_yaml("rows.yml", "? !!js foo\n: bar\n").unwrap_err();
    assert_eq!(explicit.kind(), YamlErrorKind::ExpressionUnsupported);

    // 未知 tag 的键也报（`!custom key: value`）。
    let custom = parse_entry_yaml("rows.yml", "!custom key: value\n").unwrap_err();
    assert_eq!(custom.kind(), YamlErrorKind::UnknownTag);
    assert!(
        custom.message().contains("!custom"),
        "unexpected message: {custom}"
    );
    assert_eq!((custom.location().line, custom.location().column), (1, 9));

    // 认得的 core tag 打在键上：键名仍取原文（`!!int 0x10: v` 的键是 "0x10"）。
    let tagged_key = parse_entry_yaml("rows.yml", "!!int 0x10: v\n")
        .unwrap()
        .unwrap();
    assert_eq!(tagged_key.value().get("0x10"), Some(&ConfigValue::str("v")));
}

// 键上的锚点要登记（`&a key: 1` 之后 `other: *a` 的值就是那个键字符串）；别名也能当键。
#[test]
fn anchors_and_aliases_work_on_keys() {
    let document = parse_entry_yaml("rows.yml", "&a key: 1\nother: *a\n")
        .unwrap()
        .unwrap();
    assert_eq!(document.value().get("key"), Some(&ConfigValue::Int(1)));
    assert_eq!(
        document.value().get("other"),
        Some(&ConfigValue::str("key"))
    );

    // 键上的锚点登记的是 **core 解出来的值**（不是键的文本）：`&a 1: v` 之后 `other: *a` 是数字 1，
    // 与 dsh 一致（值位不丢类型）；键名仍是原文 "1"。
    let typed = parse_entry_yaml("rows.yml", "&a 1: v\nother: *a\n")
        .unwrap()
        .unwrap();
    assert_eq!(typed.value().get("1"), Some(&ConfigValue::str("v")));
    assert_eq!(typed.value().get("other"), Some(&ConfigValue::Int(1)));

    // 别名作键：显式键写法（`? *a` + `: v`）可用，指向标量的别名拿它的文本当键名。
    // （隐式写法 `*a: v` 被 yaml-rust2 的 scanner 当语法错先拦下，走不到这里——见设计 §8.7 注记。）
    let alias_key = parse_entry_yaml("rows.yml", "first: &a str\n? *a\n: v\n")
        .unwrap()
        .unwrap();
    assert_eq!(
        alias_key.value().get("first"),
        Some(&ConfigValue::str("str"))
    );
    assert_eq!(alias_key.value().get("str"), Some(&ConfigValue::str("v")));

    // 别名指向集合时当键：不做复杂键，报 NonScalarKey（文案与事实相符）。
    let collection_key = parse_entry_yaml("rows.yml", "first: &a [1]\n? *a\n: v\n").unwrap_err();
    assert_eq!(collection_key.kind(), YamlErrorKind::NonScalarKey);
    assert_eq!(collection_key.message(), "Map keys must be scalars");
}

// 集合上的 core tag 打错了（`!!seq {…}` / `!!str [...]`）是「认识的 tag 解不出值」，
// 不是未知 tag（`InvalidTagValue`，文案说清是集合）。
#[test]
fn core_tags_on_mismatched_collections_are_value_errors() {
    let seq_tag = parse_entry_yaml("rows.yml", "- !!seq {a: 1}\n").unwrap_err();
    assert_eq!(seq_tag.kind(), YamlErrorKind::InvalidTagValue);
    assert!(
        seq_tag.message().contains("tag:yaml.org,2002:seq"),
        "unexpected message: {seq_tag}"
    );
    let str_tag = parse_entry_yaml("rows.yml", "- !!str [1]\n").unwrap_err();
    assert_eq!(str_tag.kind(), YamlErrorKind::InvalidTagValue);
}

// 别名指向的标量当键名时按 JS 的 `String()` 口径取文本（1.0 → "1"、NaN → "NaN"）。
#[test]
fn alias_key_text_follows_js_string_rules() {
    let float = parse_entry_yaml("rows.yml", "first: &n 1.0\n? *n\n: v\n")
        .unwrap()
        .unwrap();
    assert_eq!(float.value().get("first"), Some(&ConfigValue::Float(1.0)));
    assert_eq!(float.value().get("1"), Some(&ConfigValue::str("v")));
}

// 隐式别名键 `*a: v`：yaml-rust2 的 scanner 不认这种写法（上游 YAML 库接受）——钉住真实的 kind 与文案，
// 免得方言差异只写在注记里、实现一变就没人发现（设计 §8.7 的实现口径段有这条）。
#[test]
fn implicit_alias_keys_are_a_parser_limitation() {
    let unresolved = parse_entry_yaml("rows.yml", "*a: v\n").unwrap_err();
    assert_eq!(unresolved.kind(), YamlErrorKind::UnresolvedAlias);
    assert_eq!(unresolved.message(), "Unresolved alias: *a:");
    assert_eq!(
        (unresolved.location().line, unresolved.location().column),
        (1, 1)
    );

    // 前面定义过锚点时，scanner 直接把 `*a:` 当简单键读：报语法错（simple key expect ':'）。
    let syntax = parse_entry_yaml("rows.yml", "first: &a str\n*a: v\n").unwrap_err();
    assert_eq!(syntax.kind(), YamlErrorKind::Syntax);
    assert!(
        syntax.message().contains("simple key expect ':'"),
        "unexpected message: {syntax}"
    );
}
