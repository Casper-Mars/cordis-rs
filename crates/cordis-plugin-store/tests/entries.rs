//! 托管 entry 树：写回只改 `disabled`、其余键原样保留；坏文件不改任何东西（M5-U06）。

mod support;

use std::fs;

use cordis_loader::entry::EntryOptions;
use cordis_loader::value::ConfigValue;
use cordis_plugin_store::codes;
use cordis_plugin_store::Entries;
use support::TempDir;

const MANAGED: &str = "# 由 rscordis 维护。
- id: helloworld
  name: helloworld
  disabled: false
  config:
    message: hello
    retries: 3
    nested:
      a: 1
      b: [true, null, text]
  isolate:
    logger: shared
  inject: [timer]
  intercept:
    timer:
      mode: test
  x-custom: keep-me
- id: other
  name: other
  disabled: false
  config:
    keep: yes-please
";

/// 写回只改 `disabled`：其余键（config / isolate / inject / intercept / 未知键）原样保留，别的行不动。
#[test]
fn write_back_only_changes_disabled_and_preserves_every_other_key() {
    let original = Entries::parse(MANAGED, "/home/plugins.yaml").expect("parse managed entries");
    let mut entries = original.clone();
    assert!(entries.set_disabled("helloworld", true));
    let text = entries.to_yaml();
    let reparsed = Entries::parse(&text, "/home/plugins.yaml").expect("round trip");
    assert_eq!(reparsed.len(), 2);

    // 期望：原第一行只把 disabled 换成 true；ConfigValue 等值比较（键序无关）。
    let mut expected_row = EntryOptions::from_value(original.rows()[0].clone());
    expected_row.set_key("disabled", ConfigValue::Bool(true));
    assert_eq!(reparsed.rows()[0], expected_row.into_value());
    assert_eq!(reparsed.rows()[1], original.rows()[1], "别的行不动");

    // 未改的行仍是原来的内容。
    assert_eq!(reparsed.disabled("helloworld"), Some(true));
    assert_eq!(reparsed.disabled("other"), Some(false));

    // 文本层面：保留的键都还在（写回重排了排版与引号，这是预期的）。
    for needle in [
        "'config'",
        "'message': 'hello'",
        "'retries': 3",
        "'nested'",
        "'isolate'",
        "'inject'",
        "'intercept'",
        "'x-custom': 'keep-me'",
        "'disabled': true",
    ] {
        assert!(text.contains(needle), "写回文本里缺 {needle}：\n{text}");
    }
}

/// 缺文件 = 空表；找不到这一行的 `set_disabled` 不建文件、不写任何东西。
#[test]
fn missing_file_is_empty_and_missing_row_is_not_created() {
    let temp = TempDir::new("entries-missing");
    let path = temp.join("plugins.yaml");
    let mut entries = Entries::load(&path).expect("missing = empty");
    assert!(entries.is_empty());
    assert_eq!(entries.disabled("ghost"), None);
    assert!(!entries.set_disabled("ghost", true));

    let outcome = Entries::set_disabled_in_file(&path, "ghost", true).expect("lookup");
    assert!(!outcome);
    assert!(!path.exists(), "找不到行不应创建文件");

    for source in ["", "  \n", "# only comment\n"] {
        let entries = Entries::parse(source, "/home/plugins.yaml").expect("empty tree");
        assert!(entries.is_empty());
    }
    let empty_text = Entries::empty().to_yaml();
    let reparsed = Entries::parse(&empty_text, "/home/plugins.yaml").expect("empty round trip");
    assert!(reparsed.is_empty());
}

/// 文件级修改：改 `disabled` 写回；已经是这个值时不重写（幂等）。
#[test]
fn set_disabled_in_file_writes_only_when_the_value_changes() {
    let temp = TempDir::new("entries-file");
    let path = temp.join("home/plugins.yaml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, MANAGED).unwrap();
    let before = fs::read(&path).unwrap();

    // 已经是 false → 不重写（逐字节相同）。
    assert!(Entries::set_disabled_in_file(&path, "helloworld", false).expect("no-op"));
    assert_eq!(fs::read(&path).unwrap(), before, "值没变就不该重写文件");

    // false → true → 写回。
    assert!(Entries::set_disabled_in_file(&path, "helloworld", true).expect("disable"));
    let after = fs::read(&path).unwrap();
    assert_ne!(after, before);
    let entries = Entries::parse(std::str::from_utf8(&after).unwrap(), "/home/plugins.yaml")
        .expect("rewritten file parses");
    assert_eq!(entries.disabled("helloworld"), Some(true));
    assert_eq!(entries.disabled("other"), Some(false));
    let mut expected_row = EntryOptions::from_value(
        Entries::parse(MANAGED, "/home/plugins.yaml")
            .unwrap()
            .rows()[0]
            .clone(),
    );
    expected_row.set_key("disabled", ConfigValue::Bool(true));
    assert_eq!(entries.rows()[0], expected_row.into_value());

    // 再设一次 true → 幂等，不重写。
    assert!(Entries::set_disabled_in_file(&path, "helloworld", true).expect("idempotent"));
    assert_eq!(fs::read(&path).unwrap(), after);
}

/// 解析不了 / 有 loader 拒绝的值：给 `plugin.entries_broken`，文件一个字节都不动。
#[test]
fn broken_entries_never_touch_the_file() {
    let cases: [(&str, &str); 5] = [
        // !!js 是 loader 拒绝的值（配置表达式不做）。
        (
            "- id: x\n  name: x\n  config: !!js process.env.SECRET\n",
            "expression",
        ),
        // 顶层不是数组。
        ("not-an-array: true\n", "top-level array"),
        // loader 的选项校验拒绝 disabled 不是布尔。
        ("- id: x\n  name: x\n  disabled: \"yes\"\n", "disabled"),
        // 坏 YAML。
        ("- id: x\n  name: [unclosed\n", "invalid yaml"),
        // group 行的 config 不是数组（loader 的 deep 校验）。
        (
            "- id: x\n  name: x\n  group: true\n  config: nope\n",
            "config",
        ),
    ];
    for (source, needle) in cases {
        let error = Entries::parse(source, "/home/plugins.yaml").expect_err("要拒");
        assert_eq!(error.code(), codes::ENTRIES_BROKEN, "source={source:?}");
        assert!(
            error.message().contains(needle),
            "消息要指出问题（{needle}）：{}",
            error.message()
        );
        assert!(error.message().contains("/home/plugins.yaml"));

        let temp = TempDir::new("entries-broken");
        let path = temp.join("plugins.yaml");
        fs::write(&path, source).unwrap();
        let before = fs::read(&path).unwrap();
        let error = Entries::set_disabled_in_file(&path, "x", true).expect_err("坏文件要拒");
        assert_eq!(error.code(), codes::ENTRIES_BROKEN);
        assert_eq!(fs::read(&path).unwrap(), before, "坏文件一个字节都不许改");
    }
}

/// 没有 `id` 的行按 `name` 匹配；`disabled` 缺省 = false；只写回 `disabled`、不补 `id`。
#[test]
fn rows_without_id_match_by_name_and_disabled_defaults_to_false() {
    let mut entries = Entries::parse(
        "- name: helloworld\n  config: {a: 1}\n",
        "/home/plugins.yaml",
    )
    .expect("row without id");
    assert_eq!(entries.disabled("helloworld"), Some(false));
    assert!(entries.set_disabled("helloworld", true));
    let reparsed = Entries::parse(&entries.to_yaml(), "/home/plugins.yaml").expect("round trip");
    assert_eq!(reparsed.disabled("helloworld"), Some(true));
    let row = reparsed.row("helloworld").expect("row found by name");
    assert!(row.get("id").is_none(), "写回不补 id");
    assert_eq!(
        row.get("config").and_then(|config| config.get("a")),
        Some(&ConfigValue::Int(1))
    );
}

/// T4：`ensure_row` 增行（键序 `id` / `name` / `disabled`）与已存在时只改 `disabled`；
/// `remove_row` 只删目标行、别的行原样。
#[test]
fn ensure_row_adds_once_and_remove_row_removes_only_the_target() {
    let mut entries = Entries::parse(MANAGED, "/home/plugins.yaml").expect("parse managed entries");
    let before = entries.len();

    // 已存在的行：只改 disabled，不新增、不丢别的键。
    assert!(!entries.ensure_row("helloworld", "helloworld", true));
    assert_eq!(entries.len(), before);
    assert_eq!(entries.disabled("helloworld"), Some(true));
    let row = entries.row("helloworld").expect("row kept");
    assert!(row.get("config").is_some(), "保留键不该丢：{row:?}");
    assert!(row.get("x-custom").is_some(), "未知键也不该丢：{row:?}");

    // 不存在的行：追加一行 { id, name, disabled }，键序固定。
    assert!(entries.ensure_row("fresh", "fresh", true));
    assert_eq!(entries.len(), before + 1);
    let added = entries.row("fresh").expect("new row");
    let keys: Vec<&str> = match added {
        ConfigValue::Object(object) => object.keys().collect(),
        other => panic!("row must be a mapping, got {other:?}"),
    };
    assert_eq!(keys, vec!["id", "name", "disabled"]);
    assert_eq!(entries.disabled("fresh"), Some(true));

    // 写回后再解析：新行仍是一行合法的托管 entry。
    let mut reparsed =
        Entries::parse(&entries.to_yaml(), "/home/plugins.yaml").expect("round trip after add");
    assert_eq!(reparsed.disabled("fresh"), Some(true));
    assert_eq!(reparsed.len(), before + 1);

    // 删行：只删目标，别的行不动；再删一次返回 false。
    assert!(reparsed.remove_row("fresh"));
    assert_eq!(reparsed.len(), before);
    assert!(reparsed.row("fresh").is_none());
    assert!(reparsed.row("helloworld").is_some());
    assert!(!reparsed.remove_row("fresh"));
}

/// group 行的子条目也过 loader 的选项校验；合法子条目原样保留。
#[test]
fn group_children_are_validated_and_preserved() {
    let good = "- id: grp\n  name: grp\n  group: true\n  disabled: false\n  config:\n    - id: child\n      name: child\n      config: {k: v}\n";
    let mut entries = Entries::parse(good, "/home/plugins.yaml").expect("valid group row");
    assert!(entries.set_disabled("grp", true));
    let reparsed = Entries::parse(&entries.to_yaml(), "/home/plugins.yaml").expect("round trip");
    assert_eq!(reparsed.disabled("grp"), Some(true));
    let row = reparsed.row("grp").expect("group row");
    let child = row
        .get("config")
        .and_then(|config| config.index(0))
        .expect("child row preserved");
    assert_eq!(
        child.get("config").and_then(|config| config.get("k")),
        Some(&ConfigValue::str("v"))
    );

    let bad = "- id: grp\n  name: grp\n  group: true\n  config:\n    - id: child\n      name: child\n      disabled: 3\n";
    let error = Entries::parse(bad, "/home/plugins.yaml").expect_err("非法子条目要拒");
    assert_eq!(error.code(), codes::ENTRIES_BROKEN);
    assert!(error.message().contains("disabled"));
}
