//! S-YML-05：选项路径到源位置的三支（文件本身 / patch 覆盖 / patch 内嵌）+ 「运行时改过、还没落盘」无位置。
//!
//! Entry 树还没建（下一张卡），这里给的是 `Entry::get_location(path)` 能直接接上的数据层映射：
//! 三支各一个构造器（设计 §8.7 的位置链），`locate` 的形状就是 `Locate`，报错打 `file:line:column`。

use std::rc::Rc;

use cordis_loader::locate::{config_tail, insert_tail, patch_path, Locator};
use cordis_loader::yaml::{format_location, parse_entry_yaml, Document, PathSeg};

fn key(name: &str) -> PathSeg {
    PathSeg::Key(Rc::from(name))
}

fn at(index: usize) -> PathSeg {
    PathSeg::Index(index)
}

/// 一份带 patch 的配置：父 entry（index 0）的 `config.patches` 里，patch 0 覆盖 `child`、
/// patch 1 用 `insert` 插了一行；最后一个 entry（index 2）在文件里直接写。
const SOURCE: &str = "\
- id: parent
  config:
    patches:
      - id: child
        config:
          value: 1
      - insert:
          - id: inserted
            config:
              value: 2
- id: plain
  config:
    value: 3
";

fn document() -> Rc<Document> {
    Rc::new(
        parse_entry_yaml("cordis.yml", SOURCE)
            .expect("parse ok")
            .expect("document"),
    )
}

// 支①：文件本身 —— 在这份文档里 seek（最深的已存在祖先）。
#[test]
fn file_branch_seeks_into_the_document() {
    let document = document();
    let locator = Locator::file(document.clone(), &[at(0)]);
    let id = locator.locate(&[key("id")]).expect("id 的位置");
    assert_eq!(
        (id.filename.as_str(), id.line, id.column),
        ("cordis.yml", 1, 7)
    );
    // 多出来的一段落回最深的已存在祖先（那个 patch 项是序列项里的块映射，取它自己首个键的起点）。
    let ancestor = locator
        .locate(&[key("config"), key("patches"), at(0), key("missing")])
        .expect("祖先的位置");
    assert_eq!((ancestor.line, ancestor.column), (4, 9));

    // 第二个 entry（index 1）的 config.value 直接写在文件里（第 13 行）。
    let plain = Locator::file(document, &[at(1)]);
    let value = plain
        .locate(&[key("config"), key("value")])
        .expect("value 的位置");
    assert_eq!((value.line, value.column), (13, 12));
}

// 支②：patch 覆盖 —— 转到父 entry 的 config.patches[i]。
#[test]
fn patch_override_branch_maps_to_the_parent_patches_entry() {
    let document = document();
    let locator = Locator::patch_override(document.clone(), &[at(0)], 0);
    let value = locator
        .locate(&[key("config"), key("value")])
        .expect("patch 里的 value 位置");
    assert_eq!((value.line, value.column), (6, 18));

    // 路径在 patch 里找不到时，退回 patch 项那个节点（seek 的口径）。
    let fallback = locator.locate(&[key("missing")]).expect("patch 项的位置");
    assert_eq!((fallback.line, fallback.column), (4, 9));

    // 前缀就是 parent_base ++ config.patches[i]。
    assert_eq!(
        patch_path(&[at(0)], 0),
        vec![at(0), key("config"), key("patches"), at(0)]
    );
    // 与文件那一支同口径：patch 路径在文档里的位置就是 file 支 locate 出来的位置。
    assert_eq!(
        Locator::file(document, &[at(0)])
            .locate(&[
                key("config"),
                key("patches"),
                at(0),
                key("config"),
                key("value")
            ])
            .map(|located| (located.line, located.column)),
        Some((value.line, value.column))
    );
}

// 支③：patch 内嵌 —— insert / config 的路径前缀。
#[test]
fn patch_embedded_branch_uses_the_insert_or_config_prefix() {
    let document = document();
    // insert[0] 插进来的那一行：它的 config.value 在第 10 行。
    let inserted = Locator::patch_embedded(document.clone(), &[at(0)], 1, &insert_tail(0));
    let value = inserted
        .locate(&[key("config"), key("value")])
        .expect("insert 里 value 的位置");
    assert_eq!((value.line, value.column), (10, 22));

    // config 前缀与 patch 覆盖支落到同一个位置：两支只是前缀不同，seek 只有一套。
    let embedded = Locator::patch_embedded(document.clone(), &[at(0)], 0, &config_tail());
    let from_config_prefix = embedded
        .locate(&[key("value")])
        .expect("config 前缀里的 value 位置");
    let from_override = Locator::patch_override(document, &[at(0)], 0)
        .locate(&[key("config"), key("value")])
        .expect("patch 覆盖里的 value 位置");
    assert_eq!(
        (from_config_prefix.line, from_config_prefix.column),
        (from_override.line, from_override.column)
    );
    assert_eq!((from_override.line, from_override.column), (6, 18));

    assert_eq!(insert_tail(0), vec![key("insert"), at(0)]);
    assert_eq!(config_tail(), vec![key("config")]);
}

// 「运行时改过但还没落盘」的值没有位置（journal 里记的改动一律无位置）。
#[test]
fn runtime_edits_have_no_location() {
    let runtime = Locator::runtime();
    assert_eq!(runtime.locate(&[key("config"), key("value")]), None);
    assert_eq!(runtime.locate(&[]), None);
    // 同样的路径在文件那一支是有位置的——差别只在来源上，不是路径写错了。
    let document = document();
    assert!(Locator::file(document, &[at(1)])
        .locate(&[key("config"), key("value")])
        .is_some());
}

// 报错形状：file:line:column（设计 §6.7 的 format_location，L1 的 formatIssue 形状）。
#[test]
fn format_location_is_file_line_column() {
    let document = document();
    let located = Locator::patch_override(document, &[at(0)], 0)
        .locate(&[key("config"), key("value")])
        .expect("patch 里的 value 位置");
    assert_eq!(format_location(&located), "cordis.yml:6:18");
    assert_eq!(located.to_string(), "cordis.yml:6:18");
}

// 位置口径对齐 dsh 的 seek（「A collection is represented by the key that holds it」，见 `locate.rs`
// 模块文档与设计 §8.7 的实现口径段）：
// - 被键持有的集合取「**持有它的键**」的起点（`config:` 那一列，不是集合体首行）；
// - 序列项里的块映射取它自己首个键的起点、块序列取首个 `-`、flow 集合取 `[` / `{`；
// - 标量取值本身的起点；带 tag 的标量取「值」的起点（不是 tag 的起点）。
#[test]
fn collection_positions_follow_the_dsh_seek_rule() {
    let source = "- id: a\n  config:\n    value: 1\n- [1, 2]\n- k: v\n- !!int 16\n";
    let document = parse_entry_yaml("rows.yml", source).unwrap().unwrap();
    let locate = |path: &[PathSeg]| {
        let located = document.locate(path).expect("位置");
        (located.line, located.column)
    };
    assert_eq!(locate(&[]), (1, 1)); // 根块序列：首个 -
    assert_eq!(locate(&[at(0)]), (1, 3)); // 序列项里的块映射：它自己首个键 id
    assert_eq!(locate(&[at(0), key("id")]), (1, 7)); // 标量：值的起点
    assert_eq!(locate(&[at(0), key("config")]), (2, 3)); // 键持有的集合：持有它的键 config（dsh 同口径）
    assert_eq!(locate(&[at(0), key("config"), key("value")]), (3, 12)); // 标量：值的起点
    assert_eq!(locate(&[at(1)]), (4, 3)); // flow 集合：[
    assert_eq!(locate(&[at(2)]), (5, 3)); // 序列项里的块映射：首个键 k
    assert_eq!(locate(&[at(3)]), (6, 9)); // 带 tag 的标量：值 16 的起点，不是 !!int 的起点
}

// 位置口径对齐 dsh 的 seek 的三条（规则正本在设计 §8.7 的「位置口径」条；实现见 yaml.rs 的
// `Builder::alias` 与 `Builder::push_value`）：
// - 别名当映射值：dsh 收尾 `isScalar(node) ? node.range : anchor`（index.ts:235），别名指向集合时
//   不是 scalar ⇒ 取「持有它的键」；指向标量时取锚点定义里那个标量；
// - 路径穿过别名：dsh 循环头 `node = node.resolve(document)`（index.ts:220）⇒ 落到锚点定义里的节点；
// - 根块映射：dsh 根节点的 range 起于首个键。
#[test]
fn aliases_follow_the_dsh_seek_rules() {
    let source = "\
- id: rows
  config:
    defaults: &shared
      value: 1
    scoped: *shared
    text: &text hello
    label: *text
";
    let document = parse_entry_yaml("rows.yml", source).unwrap().unwrap();
    let locate = |path: &[PathSeg]| {
        let located = document.locate(path).expect("位置");
        (located.line, located.column)
    };
    // 锚点定义里的集合：被键 defaults 持有 ⇒ 键的位置。
    assert_eq!(locate(&[at(0), key("config"), key("defaults")]), (3, 5));
    // 别名当映射值（指向集合）：持有它的键 scoped（不是 *shared 那一列）。
    assert_eq!(locate(&[at(0), key("config"), key("scoped")]), (5, 5));
    // 路径穿过别名：定位到锚点定义里的 value 标量（第 4 行第 14 列）。
    assert_eq!(
        locate(&[at(0), key("config"), key("scoped"), key("value")]),
        (4, 14)
    );
    // 别名指向标量：位置是定义里那个标量（第 6 行第 17 列），不是 *text 也不是 label 键。
    assert_eq!(locate(&[at(0), key("config"), key("label")]), (6, 17));
}

// 根块映射的根节点位置起于首个键（dsh 的根 range 同口径）。
#[test]
fn root_block_mapping_starts_at_its_first_key() {
    let document = parse_entry_yaml("rows.yml", "a: 1\nb: 2\n")
        .unwrap()
        .unwrap();
    let root = document.locate(&[]).expect("根的位置");
    assert_eq!((root.line, root.column), (1, 1));
    let value = document.locate(&[key("b")]).expect("b 的位置");
    assert_eq!((value.line, value.column), (2, 4));
}
