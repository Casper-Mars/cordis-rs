//! schema 引擎行为用例：S-SCH-01–08（docs/tech/m2-config-loader-design-v1.0.md §10.1）。
//!
//! 语义来源：docs/parity-schema.md §1（S1–S12）与 §2.1（S20–S22）；
//! 设计 §6.1（开关矩阵）/ §6.2（解析判定顺序）/ §10.1。

use std::rc::Rc;

use cordis_core::schema::{
    equal_except_volatile, resolve, resolve_detailed, simplify, ConfigPath, PathSeg,
    ResolveOptions, SchemaNode, TransformCallback, ValidationError, Volatile,
};
use cordis_core::Config;
use serde_json::{json, Value};

fn key(name: &str) -> PathSeg {
    PathSeg::Key(name.to_string())
}

fn path(segments: impl IntoIterator<Item = PathSeg>) -> ConfigPath {
    ConfigPath::from_segments(segments)
}

fn callback<F>(run: F) -> Rc<TransformCallback>
where
    F: Fn(&Value) -> Result<Value, ValidationError> + 'static,
{
    Rc::new(run)
}

// ---------- S-SCH-01 默认值填充 ----------

#[test]
fn s_sch_01_defaults_missing_null_required_and_intersect_first_branch() {
    // 缺键 → 默认值
    let schema = SchemaNode::object([("a", SchemaNode::string().default_value(json!("x")))]);
    let options = ResolveOptions::default();
    assert_eq!(
        resolve(&schema, &json!({}), &options).expect("缺键取默认值"),
        json!({"a": "x"})
    );
    // 显式 null（Rust 的 Value::Null 同时代表 dsh 的 null 与 undefined）→ 默认值
    assert_eq!(
        resolve(&schema, &json!({"a": null}), &options).expect("null 取默认值"),
        json!({"a": "x"})
    );
    // 有值时用输入值
    assert_eq!(
        resolve(&schema, &json!({"a": "given"}), &options).unwrap(),
        json!({"a": "given"})
    );
    // 没有默认值：空输入原样返回 null；object 缺键时不出现这个键
    assert_eq!(
        resolve(&SchemaNode::string(), &Value::Null, &options).unwrap(),
        Value::Null
    );
    let optional = SchemaNode::object([("a", SchemaNode::string())]);
    assert_eq!(resolve(&optional, &json!({}), &options).unwrap(), json!({}));

    // required：空输入时先于默认值抛 missing required value（默认值不救）
    let required = SchemaNode::object([(
        "a",
        SchemaNode::string().required().default_value(json!("x")),
    )]);
    let error = resolve(&required, &json!({}), &options).expect_err("required 拒绝空输入");
    assert_eq!(error.issues.len(), 1);
    assert_eq!(error.issues[0].message, "missing required value");
    assert_eq!(error.issues[0].path, path([key("a")]));
    assert_eq!(error.issues[0].path.to_string(), "$.a");
    let error = resolve(&required, &json!({"a": null}), &options).expect_err("required 拒绝 null");
    assert_eq!(error.issues[0].message, "missing required value");
    assert_eq!(
        resolve(&required, &json!({"a": "given"}), &options).unwrap(),
        json!({"a": "given"})
    );
    let error = resolve(
        &SchemaNode::string().required().default_value(json!("x")),
        &Value::Null,
        &options,
    )
    .expect_err("根节点 required");
    assert_eq!(error.issues[0].message, "missing required value");
    assert!(error.issues[0].path.is_empty());

    // intersect 自身没有默认值 → 沿 list[0] 找默认值
    let first = SchemaNode::object([("a", SchemaNode::string())]).default_value(json!({"a": "d"}));
    let second = SchemaNode::object([("b", SchemaNode::number().default_value(json!(2)))]);
    let intersect = SchemaNode::intersect(vec![first, second]);
    assert_eq!(intersect.meta.default, None, "intersect 构造器不带默认值");
    let resolved = resolve(&intersect, &Value::Null, &options).expect("沿 list[0] 找默认值");
    assert_eq!(resolved, json!({"a": "d", "b": 2}));
    // 各支都没有默认值 → 原样返回 null
    let bare = SchemaNode::intersect(vec![
        SchemaNode::object([("a", SchemaNode::string())]).default_value(Value::Null),
        SchemaNode::number(),
    ]);
    assert_eq!(resolve(&bare, &Value::Null, &options).unwrap(), Value::Null);
}

// ---------- S-SCH-02 解析错误路径与文案 ----------

#[test]
fn s_sch_02_error_paths_and_messages_follow_the_ledger() {
    let options = ResolveOptions::default();

    // $.key 路径
    let nested = SchemaNode::object([("a", SchemaNode::object([("b", SchemaNode::string())]))]);
    let error = resolve(&nested, &json!({"a": {"b": 1}}), &options).unwrap_err();
    assert_eq!(error.issues.len(), 1);
    assert_eq!(error.issues[0].path.segments(), &[key("a"), key("b")]);
    assert_eq!(error.issues[0].path.to_string(), "$.a.b");
    assert_eq!(error.issues[0].message, "expected string but got 1");
    assert_eq!(
        error.to_string(),
        "invalid config:\n  - $.a.b expected string but got 1"
    );

    // [i] 下标路径
    let error = resolve(
        &SchemaNode::array(SchemaNode::number()),
        &json!([1, "x"]),
        &options,
    )
    .unwrap_err();
    assert_eq!(error.issues[0].path.to_string(), "$[1]");
    assert_eq!(error.issues[0].message, "expected number but got \"x\"");
    let error = resolve(
        &SchemaNode::object([("items", SchemaNode::array(SchemaNode::number()))]),
        &json!({"items": [1, "x"]}),
        &options,
    )
    .unwrap_err();
    assert_eq!(error.issues[0].path.to_string(), "$.items[1]");

    // [<key>] 字典键路径
    let dict = SchemaNode::object([(
        "items",
        SchemaNode::dict(SchemaNode::string(), SchemaNode::number()),
    )]);
    let error = resolve(&dict, &json!({"items": {"k": "v"}}), &options).unwrap_err();
    assert_eq!(
        error.issues[0].path.segments(),
        &[key("items"), PathSeg::DictKey]
    );
    assert_eq!(error.issues[0].path.to_string(), "$.items[<key>]");
    assert_eq!(error.issues[0].message, "expected number but got \"k\"");

    // 消息主体（S13 的英文原文；值用 serde_json 打印）
    let error = resolve(
        &SchemaNode::array(SchemaNode::string()),
        &json!({}),
        &options,
    )
    .unwrap_err();
    assert_eq!(error.issues[0].message, "expected array but got {}");
    let error = resolve(
        &SchemaNode::object([("a", SchemaNode::string())]),
        &json!([]),
        &options,
    )
    .unwrap_err();
    assert_eq!(error.issues[0].message, "expected object but got []");
    let error = resolve(&SchemaNode::boolean(), &json!(1), &options).unwrap_err();
    assert_eq!(error.issues[0].message, "expected boolean but got 1");
    let error = resolve(&SchemaNode::number().min(0.0), &json!(-1), &options).unwrap_err();
    assert_eq!(error.issues[0].message, "expected number >= 0 but got -1");
    let error = resolve(&SchemaNode::number().max(1.0), &json!(2), &options).unwrap_err();
    assert_eq!(error.issues[0].message, "expected number <= 1 but got 2");
    let error = resolve(&SchemaNode::string().min(2.0), &json!("a"), &options).unwrap_err();
    assert_eq!(
        error.issues[0].message,
        "expected string length >= 2 but got 1"
    );
    let error = resolve(&SchemaNode::number().step(2.0), &json!(3), &options).unwrap_err();
    assert_eq!(
        error.issues[0].message,
        "expected number multiple of 2 but got 3"
    );
    let error = resolve(
        &SchemaNode::const_value(json!("fixed")),
        &json!("other"),
        &options,
    )
    .unwrap_err();
    assert_eq!(
        error.issues[0].message,
        "expected \"fixed\" but got \"other\""
    );
    let error = resolve(&SchemaNode::never(), &json!(1), &options).unwrap_err();
    assert_eq!(error.issues[0].message, "expected nullable but got 1");

    // 路径起点（ResolveOptions.path）会拼在错误路径前面
    let error = resolve(
        &SchemaNode::number(),
        &json!("x"),
        &ResolveOptions {
            path: path([key("root"), PathSeg::Index(0)]),
            ..ResolveOptions::default()
        },
    )
    .unwrap_err();
    assert_eq!(error.issues[0].path.to_string(), "$.root[0]");

    // 构造函数：ValidationError::new / at / attach_path
    let single = ValidationError::new("boom");
    assert_eq!(single.to_string(), "invalid config:\n  - boom");
    assert_eq!(
        ValidationError::at(&path([key("a")]), "boom").to_string(),
        "invalid config:\n  - $.a boom"
    );
    let attached = ValidationError::new("boom").attach_path(&path([key("a")]));
    assert_eq!(attached.issues[0].path.to_string(), "$.a");
    // 已经有路径的 issue 不再被 attach_path 覆盖
    let kept = ValidationError::at(&path([key("b")]), "boom").attach_path(&path([key("a")]));
    assert_eq!(kept.issues[0].path.to_string(), "$.b");
}

// ---------- S-SCH-03 object 未知键、tuple 尾部、dict 键校验 ----------

#[test]
fn s_sch_03_object_unknown_keys_tuple_tail_and_dict_keys() {
    let options = ResolveOptions::default();
    let strict = ResolveOptions {
        strict: true,
        ..ResolveOptions::default()
    };

    // object 非 strict：未声明键并回
    let schema = SchemaNode::object([("a", SchemaNode::string().default_value(json!("x")))]);
    assert_eq!(
        resolve(&schema, &json!({"extra": 1, "a": "v"}), &options).unwrap(),
        json!({"a": "v", "extra": 1})
    );
    assert_eq!(
        resolve(&schema, &json!({"extra": true}), &options).unwrap(),
        json!({"a": "x", "extra": true})
    );
    // strict：未声明键不并回
    assert_eq!(
        resolve(&schema, &json!({"extra": 1, "a": "v"}), &strict).unwrap(),
        json!({"a": "v"})
    );

    // tuple 非 strict：尾部多余元素保留；strict：丢掉
    let tuple = SchemaNode::tuple(vec![SchemaNode::string()]);
    assert_eq!(
        resolve(&tuple, &json!(["a", "tail", 3]), &options).unwrap(),
        json!(["a", "tail", 3])
    );
    assert_eq!(
        resolve(&tuple, &json!(["a", "tail", 3]), &strict).unwrap(),
        json!(["a"])
    );
    // tuple 缺项取默认值；没有默认值时为 null
    let tuple = SchemaNode::tuple(vec![SchemaNode::string().default_value(json!("d"))]);
    assert_eq!(resolve(&tuple, &json!([]), &options).unwrap(), json!(["d"]));
    let tuple = SchemaNode::tuple(vec![SchemaNode::string()]);
    assert_eq!(
        resolve(&tuple, &json!([]), &options).unwrap(),
        json!([null])
    );

    // dict 值解析 + 键校验（string 键通过）
    let dict = SchemaNode::dict(SchemaNode::string(), SchemaNode::string());
    assert_eq!(
        resolve(&dict, &json!({"ok": "v"}), &options).unwrap(),
        json!({"ok": "v"})
    );
    // 非法键：strict 跳过，非 strict 抛（路径段 [<key>]）
    let strict_keys = SchemaNode::dict(SchemaNode::string(), SchemaNode::number());
    assert_eq!(
        resolve(&strict_keys, &json!({"bad": "v"}), &strict).unwrap(),
        json!({})
    );
    let error = resolve(&strict_keys, &json!({"bad": "v"}), &options).unwrap_err();
    assert_eq!(error.issues[0].path.to_string(), "$[<key>]");
    // dict 键 schema 可以把键改名（sKey 的 transform 产出）
    let rename = SchemaNode::dict(
        SchemaNode::number(),
        SchemaNode::transform(
            SchemaNode::string(),
            callback(|value| Ok(json!(value.as_str().unwrap_or_default().to_uppercase()))),
        ),
    );
    assert_eq!(
        resolve(&rename, &json!({"a": 1}), &options).unwrap(),
        json!({"A": 1})
    );
}

// ---------- S-SCH-04 union / intersect / transform ----------

#[test]
fn s_sch_04_union_intersect_and_transform() {
    let options = ResolveOptions::default();

    // union：按序试，首个成功即返
    let union = SchemaNode::union(vec![SchemaNode::number(), SchemaNode::string()]);
    assert_eq!(resolve(&union, &json!("5"), &options).unwrap(), json!("5"));
    assert_eq!(resolve(&union, &json!(5), &options).unwrap(), json!(5));
    let error = resolve(&union, &json!(true), &options).unwrap_err();
    assert_eq!(
        error.issues[0].message,
        "expected number | string but got true"
    );
    assert!(error.issues[0].path.is_empty());
    // 顺序敏感：两个分支都成功时返回第一个
    let first_wins = SchemaNode::union(vec![
        SchemaNode::transform(SchemaNode::number(), callback(|_| Ok(json!("first")))),
        SchemaNode::transform(SchemaNode::number(), callback(|_| Ok(json!("second")))),
    ]);
    assert_eq!(
        resolve(&first_wins, &json!(1), &options).unwrap(),
        json!("first")
    );

    // intersect：各支强制 strict（分支的 object 不并回未知键）；顶层非 strict 时并回输入额外键
    let intersect = SchemaNode::intersect(vec![
        SchemaNode::object([("a", SchemaNode::string())]),
        SchemaNode::object([("b", SchemaNode::string())]),
    ]);
    assert_eq!(
        resolve(
            &intersect,
            &json!({"a": "1", "b": "2", "extra": 3}),
            &options
        )
        .unwrap(),
        json!({"a": "1", "b": "2", "extra": 3})
    );
    let strict = ResolveOptions {
        strict: true,
        ..ResolveOptions::default()
    };
    assert_eq!(
        resolve(
            &intersect,
            &json!({"a": "1", "b": "2", "extra": 3}),
            &strict
        )
        .unwrap(),
        json!({"a": "1", "b": "2"})
    );
    // 对象 merge 先到先得（后支不覆盖已有键）
    let merge = SchemaNode::intersect(vec![
        SchemaNode::object([("a", SchemaNode::number().default_value(json!(1)))]),
        SchemaNode::object([("a", SchemaNode::number().default_value(json!(2)))]),
    ]);
    assert_eq!(
        resolve(&merge, &json!({"a": 7}), &options).unwrap(),
        json!({"a": 7})
    );
    // 标量不等报错
    let scalars = SchemaNode::intersect(vec![
        SchemaNode::transform(SchemaNode::number(), callback(|_| Ok(json!(1)))),
        SchemaNode::transform(SchemaNode::number(), callback(|_| Ok(json!(2)))),
    ]);
    let error = resolve(&scalars, &json!(0), &options).unwrap_err();
    assert_eq!(
        error.issues[0].message,
        "expected number & number but got 0"
    );
    // 空 intersect 原样返回
    assert_eq!(
        resolve(&SchemaNode::intersect(vec![]), &json!(5), &options).unwrap(),
        json!(5)
    );

    // transform：先 strict 解析内层，preserve 双输出（resolve_detailed 的 adapted）
    let identity = callback(|value| Ok(value.clone()));
    let inner = SchemaNode::object([("a", SchemaNode::string().default_value(json!("x")))]);
    let preserve = SchemaNode::transform_preserve(inner.clone(), identity.clone(), true);
    let detailed = resolve_detailed(&preserve, &json!({}), &options).unwrap();
    assert_eq!(detailed.value, json!({"a": "x"}));
    assert_eq!(
        detailed.adapted, None,
        "preserve 只回调结果、不产出回写形状"
    );

    let wrapped = callback(|value| Ok(json!({"wrapped": value.clone()})));
    let adapting = SchemaNode::transform(inner.clone(), wrapped.clone());
    let detailed = resolve_detailed(&adapting, &json!({}), &options).unwrap();
    assert_eq!(detailed.value, json!({"wrapped": {"a": "x"}}));
    assert_eq!(
        detailed.adapted,
        Some(json!({"wrapped": {}})),
        "非 preserve：同时回调结果与适配后值（后者是回写形状）"
    );
    // transform 内层强制 strict：内层 object 不并回未知键
    let strict_inner = SchemaNode::transform(inner, identity);
    assert_eq!(
        resolve(&strict_inner, &json!({"a": "1", "extra": 2}), &options).unwrap(),
        json!({"a": "1"})
    );
    // 回调返回错误：按当前路径补前缀
    let failing = SchemaNode::object([(
        "field",
        SchemaNode::transform(
            SchemaNode::string(),
            callback(|_| Err(ValidationError::new("callback rejected"))),
        ),
    )]);
    let error = resolve(&failing, &json!({"field": "x"}), &options).unwrap_err();
    assert_eq!(error.issues[0].path.to_string(), "$.field");
    assert_eq!(error.issues[0].message, "callback rejected");
    // 内层失败的路径就是解析路径
    let inner_fails = SchemaNode::transform(SchemaNode::number(), wrapped);
    let error = resolve(&inner_fails, &json!("x"), &options).unwrap_err();
    assert_eq!(error.issues[0].message, "expected number but got \"x\"");
    assert!(error.issues[0].path.is_empty());
}

// ---------- S-SCH-05 simplify ----------

#[test]
fn s_sch_05_simplify_returns_write_back_shape() {
    let options = ResolveOptions::default();
    let schema = SchemaNode::object([
        ("fixed", SchemaNode::string().default_value(json!("fixed"))),
        (
            "title",
            SchemaNode::string()
                .default_value(json!("hello"))
                .volatile(),
        ),
        (
            "nested",
            SchemaNode::object([("count", SchemaNode::number().default_value(json!(1)))]),
        ),
        ("list", SchemaNode::array(SchemaNode::string())),
        (
            "choice",
            SchemaNode::union(vec![SchemaNode::string(), SchemaNode::number()]),
        ),
    ]);

    let resolved = resolve(
        &schema,
        &json!({"title": "changed", "list": ["a"], "choice": "x"}),
        &options,
    )
    .unwrap();
    assert_eq!(
        simplify(&schema, &resolved),
        Some(json!({"title": "changed", "list": ["a"], "choice": "x"})),
        "等于默认的 fixed / nested.count 不落盘；volatile 取快照值"
    );

    // 全部等于默认 → None（不落盘；不用 null 哨兵）
    let default_resolved = resolve(&schema, &json!({}), &options).unwrap();
    assert_eq!(simplify(&schema, &default_resolved), None);

    // unknown 字段不进回写形状（object 递归丢掉 schema 不认识的键）
    let with_unknown = resolve(&schema, &json!({"extra": 1}), &options).unwrap();
    assert_eq!(with_unknown["extra"], json!(1));
    assert_eq!(simplify(&schema, &with_unknown), None);

    // dict：逐键递归；等于默认的值落成 null（回读仍落到默认值）
    let dict = SchemaNode::dict(
        SchemaNode::number().default_value(json!(1)),
        SchemaNode::string(),
    );
    assert_eq!(
        simplify(&dict, &json!({"a": 1, "b": 2})),
        Some(json!({"a": null, "b": 2}))
    );
    // dict 的默认比较口径：strict（dsh 的 deepEqual(value, default, type === 'dict')：缺键 ≠ null）
    let dict_with_default = SchemaNode::dict(SchemaNode::string(), SchemaNode::string())
        .default_value(json!({"a": "x"}));
    assert_eq!(simplify(&dict_with_default, &json!({"a": "x"})), None);
    assert_eq!(
        simplify(&dict_with_default, &json!({"a": "x", "b": null})),
        Some(json!({"a": "x", "b": null})),
        "dict 用 strict 比较：默认里没有 b、值为 null ≠ 等于默认，所以不落盘判定不成立"
    );
    assert_eq!(
        simplify(&dict_with_default, &json!({"a": "x", "b": "z"})),
        Some(json!({"a": "x", "b": "z"}))
    );

    // object：等于默认值的字段丢掉；nullable 的字段也丢掉
    let object = SchemaNode::object([
        ("a", SchemaNode::string().default_value(json!("d"))),
        ("b", SchemaNode::string()),
    ]);
    assert_eq!(
        simplify(&object, &json!({"a": "d", "b": null})),
        None,
        "a 等于默认、b 为 null → 结果 {{}} 等于 object 的默认 {{}}"
    );
    assert_eq!(
        simplify(&object, &json!({"a": "keep", "b": null})),
        Some(json!({"a": "keep"}))
    );

    // array：逐项，等于默认的元素落成 null
    let array = SchemaNode::array(SchemaNode::string().default_value(json!("d")));
    assert_eq!(
        simplify(&array, &json!(["d", "e"])),
        Some(json!([null, "e"]))
    );
    // tuple：前 N 项按 schema，多余项原样
    let tuple = SchemaNode::tuple(vec![SchemaNode::string().default_value(json!("d"))]);
    assert_eq!(
        simplify(&tuple, &json!(["d", "extra"])),
        Some(json!([null, "extra"]))
    );

    // union：取第一个能解析的分支递归
    let union = SchemaNode::union(vec![
        SchemaNode::number().default_value(json!(0)),
        SchemaNode::string(),
    ]);
    assert_eq!(simplify(&union, &json!(0)), None);
    assert_eq!(simplify(&union, &json!("x")), Some(json!("x")));

    // intersect：各支合并（Object.assign 语义）
    let intersect = SchemaNode::intersect(vec![
        SchemaNode::object([("a", SchemaNode::number().default_value(json!(1)))]),
        SchemaNode::object([("b", SchemaNode::string().default_value(json!("y")))]),
    ]);
    assert_eq!(
        simplify(&intersect, &json!({"a": 1, "b": "z"})),
        Some(json!({"b": "z"}))
    );
}

// ---------- S-SCH-06 开关交互矩阵（§6.1 逐格） ----------

#[test]
fn s_sch_06_switch_matrix_loose_autofix_required_and_default() {
    let plain_options = ResolveOptions::default();
    let autofix = ResolveOptions {
        autofix: true,
        ..ResolveOptions::default()
    };

    // 行 1：loose 关 × autofix 关 —— 属性 / 节点失败都抛（带路径）
    let plain = SchemaNode::object([("count", SchemaNode::number().default_value(json!(3)))]);
    let error = resolve(&plain, &json!({"count": "x"}), &plain_options).unwrap_err();
    assert_eq!(error.issues[0].path.to_string(), "$.count");
    assert_eq!(error.issues[0].message, "expected number but got \"x\"");
    let error = resolve(&SchemaNode::number(), &json!("x"), &plain_options).unwrap_err();
    assert_eq!(error.issues[0].message, "expected number but got \"x\"");

    // 行 2：loose 关 × autofix 开 —— 属性：删键 + 默认值；节点：仍抛
    assert_eq!(
        resolve(&plain, &json!({"count": "x"}), &autofix).unwrap(),
        json!({"count": 3})
    );
    let no_default = SchemaNode::object([
        ("count", SchemaNode::number()),
        ("keep", SchemaNode::number()),
    ]);
    assert_eq!(
        resolve(&no_default, &json!({"count": "x", "keep": 1}), &autofix).unwrap(),
        json!({"keep": 1}),
        "没有默认值的属性被删键"
    );
    // volatile 属性失败：顶上默认值，且按 volatile 路径记账（引用是新槽）
    let live = SchemaNode::object([(
        "count",
        SchemaNode::number().default_value(json!(3)).volatile(),
    )]);
    let detailed = resolve_detailed(&live, &json!({"count": "x"}), &autofix).unwrap();
    assert_eq!(detailed.value, json!({"count": 3}));
    assert_eq!(detailed.volatile, vec![path([key("count")])]);
    // 节点级失败不受 autofix 影响
    let error = resolve(&SchemaNode::number(), &json!("x"), &autofix).unwrap_err();
    assert_eq!(error.issues[0].message, "expected number but got \"x\"");
    // 数组元素（属性位置）也按 autofix 顶默认值
    let array = SchemaNode::array(SchemaNode::number().default_value(json!(5)));
    assert_eq!(
        resolve(&array, &json!([1, "x"]), &autofix).unwrap(),
        json!([1, 5])
    );

    // 行 3：loose 开 × autofix 关 —— 节点返回默认值（不抛），父层继续
    let loose = SchemaNode::object([(
        "count",
        SchemaNode::number().loose().default_value(json!(7)),
    )]);
    assert_eq!(
        resolve(&loose, &json!({"count": "x"}), &plain_options).unwrap(),
        json!({"count": 7})
    );
    // 没有默认值时 loose 返回 null（dsh 返回 undefined）；键在输入里所以保留为 null
    let loose_no_default = SchemaNode::object([("count", SchemaNode::number().loose())]);
    assert_eq!(
        resolve(&loose_no_default, &json!({"count": "x"}), &plain_options).unwrap(),
        json!({"count": null})
    );
    // 缺键时 loose 节点不出现（dsh：值 undefined 且键不在输入）
    assert_eq!(
        resolve(&loose_no_default, &json!({}), &plain_options).unwrap(),
        json!({})
    );
    // 父节点 loose 只兜自己（对象整体不是对象 → 返回自己的默认值）
    let loose_parent = SchemaNode::object([("a", SchemaNode::string())])
        .loose()
        .default_value(json!({"a": "d"}));
    assert_eq!(
        resolve(&loose_parent, &json!("nope"), &plain_options).unwrap(),
        json!({"a": "d"})
    );
    // 子节点自己的 loose 管子节点；同一个输入换成不 loose 的子节点就抛错（loose 不继承）
    let child_loose = SchemaNode::object([(
        "a",
        SchemaNode::string().loose().default_value(json!("child")),
    )]);
    assert_eq!(
        resolve(&child_loose, &json!({"a": 1}), &plain_options).unwrap(),
        json!({"a": "child"})
    );
    let strict_child =
        SchemaNode::object([("a", SchemaNode::string().default_value(json!("child")))]);
    let error = resolve(&strict_child, &json!({"a": 1}), &plain_options).unwrap_err();
    assert_eq!(error.issues[0].path.to_string(), "$.a");

    // 行 4：loose 开 × autofix 开 —— 先属性级 autofix，再节点级 loose
    let both = SchemaNode::object([("count", SchemaNode::number().default_value(json!(3)))])
        .loose()
        .default_value(json!({"count": 9}));
    assert_eq!(
        resolve(&both, &json!({"count": "x"}), &autofix).unwrap(),
        json!({"count": 3}),
        "autofix 的属性路径先兜住（没走到节点 loose 的默认值）"
    );
    assert_eq!(
        resolve(&both, &json!([1, 2]), &autofix).unwrap(),
        json!({"count": 9}),
        "autofix 兜不住的错由节点 loose 顶默认值"
    );
    // volatile 内层 loose 兜底后仍包成引用（路径记账在）
    let live_loose = SchemaNode::object([(
        "count",
        SchemaNode::number()
            .loose()
            .default_value(json!(3))
            .volatile(),
    )]);
    let detailed = resolve_detailed(&live_loose, &json!({"count": "x"}), &autofix).unwrap();
    assert_eq!(detailed.value, json!({"count": 3}));
    assert_eq!(detailed.volatile, vec![path([key("count")])]);

    // required 命中空输入先于默认值；属性位置的 autofix 可以把 required 失败删键顶默认
    let required = SchemaNode::object([(
        "a",
        SchemaNode::string().required().default_value(json!("x")),
    )]);
    let error = resolve(&required, &json!({}), &plain_options).unwrap_err();
    assert_eq!(error.issues[0].message, "missing required value");
    assert_eq!(
        resolve(&required, &json!({"a": null}), &autofix).unwrap(),
        json!({"a": "x"}),
        "autofix 的属性路径：删键 + 默认值（required 在属性级失败里一并兜住）"
    );
    let error = resolve(&SchemaNode::string().required(), &Value::Null, &autofix).unwrap_err();
    assert_eq!(
        error.issues[0].message, "missing required value",
        "节点级 required 不受 autofix 影响"
    );

    // ResolveOptions::loose 是调用方显式放行的一层（缺省 false，与 dsh 完全一致）
    let forgiving = ResolveOptions {
        loose: true,
        ..ResolveOptions::default()
    };
    assert_eq!(
        resolve(&plain, &json!({"count": "x"}), &forgiving).unwrap(),
        json!({"count": 3})
    );

    // 默认值与 simplify 的交互：等于默认的字段不落盘（S10）
    assert_eq!(simplify(&plain, &json!({"count": 3})), None);
    assert_eq!(
        simplify(&plain, &json!({"count": 4})),
        Some(json!({"count": 4}))
    );
}

// ---------- S-SCH-07 volatile 路径约束 ----------

#[test]
fn s_sch_07_volatile_must_sit_on_a_fixed_object_path() {
    let options = ResolveOptions::default();
    let message = "volatile fields require a fixed object path without an enclosing volatile field";

    let cases: Vec<(&str, SchemaNode, &str)> = vec![
        (
            "数组元素",
            SchemaNode::object([("items", SchemaNode::array(SchemaNode::string().volatile()))]),
            "$.items[*]",
        ),
        (
            "字典值",
            SchemaNode::object([(
                "items",
                SchemaNode::dict(SchemaNode::string().volatile(), SchemaNode::string()),
            )]),
            "$.items[*]",
        ),
        (
            "字典键",
            SchemaNode::object([(
                "items",
                SchemaNode::dict(SchemaNode::string(), SchemaNode::string().volatile()),
            )]),
            "$.items[<key>]",
        ),
        (
            "union 成员",
            SchemaNode::union(vec![
                SchemaNode::object([("title", SchemaNode::string().volatile())]),
                SchemaNode::string(),
            ]),
            "$[0].title",
        ),
        (
            "tuple 成员",
            SchemaNode::object([(
                "items",
                SchemaNode::tuple(vec![SchemaNode::string().volatile()]),
            )]),
            "$.items[0]",
        ),
        (
            "intersect 成员",
            SchemaNode::intersect(vec![SchemaNode::object([(
                "title",
                SchemaNode::string().volatile(),
            )])]),
            "$[0].title",
        ),
        (
            "transform 内层",
            SchemaNode::transform(
                SchemaNode::object([("title", SchemaNode::string().volatile())]),
                callback(|value| Ok(value.clone())),
            ),
            "$[*].title",
        ),
        (
            "祖先 volatile",
            SchemaNode::object([(
                "block",
                SchemaNode::object([("title", SchemaNode::string().volatile())]).volatile(),
            )]),
            "$.block.title",
        ),
    ];

    for (name, schema, expected) in cases {
        // 即使输入省略了那个字段，路径校验也要先报（对齐 dsh 的 even when input omits）
        let error = match resolve(&schema, &json!({}), &options) {
            Ok(value) => panic!("{name} 应该被拒，却解析出 {value}"),
            Err(error) => error,
        };
        assert_eq!(error.issues[0].message, message, "{name}");
        assert_eq!(error.issues[0].path.to_string(), expected, "{name}");
    }

    // 固定对象路径上的 volatile 是允许的（输入省略该字段也照常解析，值为 null 占位）
    let allowed = SchemaNode::object([("title", SchemaNode::string().volatile())]);
    assert_eq!(
        resolve(&allowed, &json!({}), &options).unwrap(),
        json!({"title": null})
    );
    // 根节点本身是 volatile 也允许（对应 dsh 的 z.string().volatile()）
    assert_eq!(
        resolve(&SchemaNode::string().volatile(), &json!("x"), &options).unwrap(),
        json!("x")
    );
}

// ---------- S-SCH-08 derive 往返（本段没有宏 crate：手写 impl 走同一套默认方法） ----------

#[derive(Clone)]
struct DemoConfig(Value);

impl Config for DemoConfig {
    fn schema() -> SchemaNode {
        SchemaNode::object([
            ("fixed", SchemaNode::string().default_value(json!("fixed"))),
            (
                "live",
                SchemaNode::string()
                    .default_value(json!("hello"))
                    .volatile(),
            ),
            ("count", SchemaNode::number().default_value(json!(1))),
        ])
    }

    fn validate(raw: &Value) -> Result<Self, ValidationError> {
        resolve(&Self::schema(), raw, &ResolveOptions::default()).map(DemoConfig)
    }

    fn to_raw(&self) -> Value {
        self.0.clone()
    }
}

#[derive(Clone, Debug)]
struct BareConfig;

impl Config for BareConfig {}

#[derive(Clone)]
struct MinimalConfig(Value);

impl Config for MinimalConfig {
    fn validate(raw: &Value) -> Result<Self, ValidationError> {
        Ok(MinimalConfig(raw.clone()))
    }

    fn to_raw(&self) -> Value {
        self.0.clone()
    }
}

#[test]
fn s_sch_08_validate_to_raw_round_trip_keeps_unknown_fields() {
    let schema = DemoConfig::schema();
    let raw = json!({"count": 2, "extra": "kept"});
    let config = DemoConfig::validate(&raw).expect("校验通过");

    // validate(raw) → to_raw() 等于按 schema 解析的结果
    let parsed = resolve(&schema, &raw, &ResolveOptions::default()).unwrap();
    assert_eq!(config.to_raw(), parsed);
    assert_eq!(
        config.to_raw(),
        json!({"count": 2, "fixed": "fixed", "live": "hello", "extra": "kept"}),
        "未知字段不被吞掉"
    );
    // 往返稳定：validate → to_raw → validate → to_raw 一致
    let again = DemoConfig::validate(&config.to_raw()).expect("往返后再校验");
    assert_eq!(again.to_raw(), config.to_raw());

    // simplify() 的默认实现 = schema::simplify(schema, to_raw())（None 在 trait 边界是 Value::Null）
    assert_eq!(
        simplify(&schema, &config.to_raw()),
        Some(json!({"count": 2}))
    );
    assert_eq!(config.simplify(), json!({"count": 2}));
    // 全部等于默认值 → 回写形状是「不落盘」：schema 层是 None，trait 边界是 Value::Null
    let default_config = DemoConfig::validate(&json!({})).expect("默认值");
    assert_eq!(simplify(&schema, &default_config.to_raw()), None);
    assert_eq!(default_config.simplify(), Value::Null);
    // 默认的 volatile_refs()：没有手写枚举就是空
    assert!(default_config.volatile_refs().is_empty());

    // 什么方法都不写的类型：schema() 默认 Any，validate() 默认报「未实现」（不静默通过）
    assert_eq!(BareConfig::schema().type_name(), "any");
    let error = BareConfig::validate(&json!({"a": 1})).expect_err("默认 validate 必须报错");
    assert_eq!(
        error.issues[0].message,
        "Config::validate is not implemented for this type"
    );
    assert!(BareConfig::to_raw(&BareConfig).is_null());
    assert!(BareConfig::simplify(&BareConfig).is_null());
    assert!(BareConfig::volatile_refs(&BareConfig).is_empty());

    // 只写 validate / to_raw 的类型：schema() 默认 Any、simplify() 默认按 Any 脱一层
    let minimal = MinimalConfig::validate(&json!({"a": 1})).expect("原文照收");
    assert_eq!(MinimalConfig::schema().type_name(), "any");
    assert_eq!(minimal.to_raw(), json!({"a": 1}));
    assert_eq!(minimal.simplify(), json!({"a": 1}));
    assert!(minimal.volatile_refs().is_empty());

    // volatile 引用枚举在类型层：DemoConfig 这类配置自己给出路径 + 句柄
    let live = Volatile::<String>::new("hello".to_string());
    let handle_path = ConfigPath::from_segments([key("live")]);
    let handle = live.handle(handle_path.clone());
    assert_eq!(handle.path(), &handle_path);
    assert_eq!(handle.plain_value(), json!("hello"));
    let other = Volatile::<String>::new("next".to_string());
    assert!(!handle.same_value(&other.handle(handle_path.clone())));
    assert!(handle.assign(&other.handle(handle_path)));
    assert_eq!(*live.get(), "next");

    // default schema（Any）下比较器只差 volatile 不成立：按 raw 严格比较
    assert!(!equal_except_volatile(
        &json!({"live": "a"}),
        &json!({"live": "b"}),
        Some(&MinimalConfig::schema()),
    ));
}
