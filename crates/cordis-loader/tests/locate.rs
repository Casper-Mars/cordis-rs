//! S-YML-05：选项路径到源位置的三支（文件本身 / patch 覆盖 / patch 内嵌）+ 「运行时改过、还没落盘」无位置。
//!
//! Entry 树那一面的接缝不在这里（归 entry 树的实现），这里给的是 `Entry::get_location(path)` 能直接接上的数据层映射：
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

// 位置口径对齐 dsh 的 seek（规则正本在设计 §8.7 的「位置口径」条；实现见 yaml.rs 的
// `Builder::alias`、`Builder::push_value` 与 `Document::locate`）：
// - 路径**停在**别名上：`node` 还是 Alias 节点，`isScalar(node)` 为假 ⇒ 取 `anchor`
//   （index.ts:235）——映射值取持有它的键（:225），序列项 / 根取别名自己（:230）；
// - 路径**穿过**别名：循环头 `node = node.resolve(document)`（index.ts:220）⇒ 落到锚点定义里的节点；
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
    // 别名指向标量、**路径停在别名上**：位置是持有它的键 label（第 7 行第 5 列），不是定义里的
    // `hello`——dsh 的收尾只看 `isScalar(Alias)`（假），不会替你把别名解掉。
    assert_eq!(locate(&[at(0), key("config"), key("label")]), (7, 5));
    // 路径**穿过**指向标量的别名：循环头解别名后落到定义里的 `hello`（第 6 行第 17 列）。
    assert_eq!(
        locate(&[at(0), key("config"), key("label"), key("deeper")]),
        (6, 17)
    );
    // 跳过去之后下一段取不到：回退到跳转**前**的持有位置（`scoped` 键，第 5 行第 5 列）——
    // dsh 的 `anchor` 只在成功下降时更新（index.ts:223 / :235），不是锚点定义里的 `defaults`。
    assert_eq!(
        locate(&[at(0), key("config"), key("scoped"), key("missing")]),
        (5, 5)
    );
}

// 序列项上的别名：取别名自己（索引路径的那一项，dsh 的 `anchor = item.range`）。
#[test]
fn aliases_in_sequence_items_point_at_the_alias() {
    let source = "- &s hello\n- *s\n- &row {value: 1}\n- *row\n";
    let document = parse_entry_yaml("rows.yml", source).unwrap().unwrap();
    let locate = |path: &[PathSeg]| {
        let located = document.locate(path).expect("位置");
        (located.line, located.column)
    };
    // 标量别名与集合别名都落在 `*s` / `*row` 那一列（第 2 / 4 行第 3 列）。
    assert_eq!(locate(&[at(1)]), (2, 3));
    assert_eq!(locate(&[at(3)]), (4, 3));
    // 穿过别名的路径落到锚点定义里（`- &row {value: 1}` 里 1 在第 3 行第 16 列）。
    assert_eq!(locate(&[at(3), key("value")]), (3, 16));
    // 序列项上的集合别名，下一段取不到：回退到 `*row` 自己（dsh 的 anchor = item.range，第 4 行第 3 列）。
    assert_eq!(locate(&[at(3), key("missing")]), (4, 3));
}

// 跨行锚点：锚点在键上、定义体在下一行；别名指向它时路径停在别名取键、穿过去才到定义。
#[test]
fn cross_line_anchors_resolve_through_the_alias() {
    let source = "a: &A\n  x: 1\nb: *A\n";
    let document = parse_entry_yaml("rows.yml", source).unwrap().unwrap();
    let locate = |path: &[PathSeg]| {
        let located = document.locate(path).expect("位置");
        (located.line, located.column)
    };
    assert_eq!(locate(&[key("b")]), (3, 1)); // 停在别名：持有它的键 b
    assert_eq!(locate(&[key("b"), key("x")]), (2, 6)); // 穿过去：定义里的 x 的值
}

// 链式别名（锚点定义里还嵌着别名）：一路穿过去落到最终的定义节点。
#[test]
fn chained_aliases_resolve_to_the_final_definition() {
    let source = "base: &A\n  x: 1\nmid: &B\n  inner: *A\ntop: *B\n";
    let document = parse_entry_yaml("rows.yml", source).unwrap().unwrap();
    let locate = |path: &[PathSeg]| {
        let located = document.locate(path).expect("位置");
        (located.line, located.column)
    };
    assert_eq!(locate(&[key("top")]), (5, 1)); // 停在别名：键 top
    assert_eq!(locate(&[key("top"), key("inner")]), (4, 3)); // 停在第二层别名：键 inner
    assert_eq!(locate(&[key("top"), key("inner"), key("x")]), (2, 6)); // 穿两层：定义里的 x
}

// 别名炸弹：链式锚点（每层 2 个别名指向上一层，75 层）不放大 `nodes`——定位是惰性的
// （别名路径 → 定义路径边走边跳），解析完成、定位结果正确、内存不爆。
#[test]
fn alias_bombs_do_not_expand_nodes() {
    let depth = 75usize;
    let mut source = String::from("a1: &A1 {x: 1}\n");
    for level in 2..=depth {
        source.push_str(&format!(
            "a{level}: &A{level} {{p: *A{}, q: *A{}}}\n",
            level - 1,
            level - 1
        ));
    }
    let document = parse_entry_yaml("bomb.yml", &source).unwrap().unwrap();
    let top = document.locate(&[key(&format!("a{depth}"))]).unwrap();
    assert_eq!((top.line, top.column), (depth as u32, 1));
    // 沿 74 层 p/q 穿过去，落到 a1.x（`a1: &A1 {x: 1}` 里 x 的值在第 1 行第 13 列）。
    let mut path = vec![key(&format!("a{depth}"))];
    for step in 0..depth - 1 {
        path.push(key(if step % 2 == 0 { "p" } else { "q" }));
    }
    path.push(key("x"));
    let value = document.locate(&path).unwrap();
    assert_eq!((value.line, value.column), (1, 13));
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
