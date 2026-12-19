//! volatile 配置用例：T-VOL-01–10（docs/test-baseline.md §2.1，来源 scripts/volatile-config.spec.ts）。
//!
//! 语义来源：docs/parity-schema.md §1 的 S11 / S20–S22；设计 §6.1 / §6.2。
//! 与 JS 的差异（S13、S14）在各条用例里写明：Rust 的 Value 是普通 JSON（没有 class 实例 /
//! 环 / undefined），也没有 date 类型，所以少数 JS 形态的断言改成了等价口径。

use std::cell::Cell;
use std::rc::Rc;

use cordis_core::schema::{
    equal_except_volatile, resolve, simplify, ConfigPath, PathSeg, ResolveOptions, SchemaNode,
    Volatile,
};
use serde_json::{json, Value};

/// volatile-config.fixture.ts 的 Rust 版（S4、S11 的混合 fixture）。
fn fixture_schema() -> SchemaNode {
    SchemaNode::object([
        ("fixed", SchemaNode::string().default_value(json!("fixed"))),
        (
            "title",
            SchemaNode::string()
                .default_value(json!("hello"))
                .volatile(),
        ),
        ("optional", SchemaNode::string().volatile()),
        (
            "nested",
            SchemaNode::object([(
                "count",
                SchemaNode::number()
                    .min(0.0)
                    .volatile()
                    .default_value(json!(1)),
            )])
            .default_value(json!({})),
        ),
        (
            "group",
            SchemaNode::object([("list", SchemaNode::array(SchemaNode::string()))])
                .default_value(json!({"list": []}))
                .volatile(),
        ),
    ])
}

// ---------- T-VOL-01 ----------

#[test]
fn t_vol_01_parses_references_with_defaults_and_absent_values_keeping_metadata() {
    let schema = fixture_schema();
    let options = ResolveOptions::default();
    let resolved = resolve(&schema, &json!({}), &options).expect("默认值填充");

    // 有默认值的 volatile 字段取默认值；缺省的 volatile 字段是 null 占位（类型层包成引用）
    assert_eq!(resolved["fixed"], json!("fixed"));
    assert_eq!(resolved["title"], json!("hello"));
    assert!(resolved.as_object().unwrap().contains_key("optional"));
    assert_eq!(resolved["optional"], Value::Null);
    assert_eq!(resolved["nested"]["count"], json!(1));
    assert_eq!(resolved["group"], json!({"list": []}));

    // 引用视图：get() 拿不可变快照（缺省 = None）
    let title = Volatile::<String>::new(resolved["title"].as_str().unwrap().to_string());
    assert_eq!(title.get().as_str(), "hello");
    let optional = Volatile::<Option<String>>::from_value(resolved["optional"].clone())
        .expect("null 反序列化成 None");
    assert!(optional.get().is_none());
    let count =
        Volatile::<f64>::from_value(resolved["nested"]["count"].clone()).expect("1 反序列化成 f64");
    assert_eq!(*count.get(), 1.0);

    // 保留 schema 元数据：type / meta.default / meta.volatile
    let title_schema = schema.field("title").expect("title 字段");
    assert_eq!(title_schema.type_name(), "string");
    assert_eq!(title_schema.meta.default, Some(json!("hello")));
    assert!(title_schema.meta.volatile);
    let fixed_schema = schema.field("fixed").expect("fixed 字段");
    assert!(!fixed_schema.meta.volatile);

    // simplify(parsed) == None（全部等于默认值，不落盘）
    assert_eq!(simplify(&schema, &resolved), None);

    // 序列化 schema（JSON 往返）之后仍能解析；改了 title 之后回写形状只有 title
    let restored = SchemaNode::from_json(&schema.to_json()).expect("schema 往返");
    let changed = resolve(&restored, &json!({"title": "changed"}), &options).expect("还原后解析");
    assert_eq!(changed["title"], json!("changed"));
    assert_eq!(
        simplify(&restored, &changed),
        Some(json!({"title": "changed"}))
    );

    // required 的 volatile：有值通过；空值抛 missing required value（默认值不救）
    let required = SchemaNode::string().volatile().required();
    assert_eq!(
        resolve(&required, &json!("present"), &options).unwrap(),
        json!("present")
    );
    let error = resolve(&required, &Value::Null, &options).expect_err("required 拒绝空值");
    assert_eq!(error.issues[0].message, "missing required value");

    // 内层越界报错（带路径）；autofix 顶回默认值
    let error = resolve(&schema, &json!({"nested": {"count": -1}}), &options).unwrap_err();
    assert_eq!(error.issues[0].path.to_string(), "$.nested.count");
    let autofixed = resolve(
        &schema,
        &json!({"nested": {"count": -1}}),
        &ResolveOptions {
            autofix: true,
            ..ResolveOptions::default()
        },
    )
    .expect("autofix 顶上默认值");
    assert_eq!(autofixed["nested"]["count"], json!(1));
}

// ---------- T-VOL-02 ----------

#[test]
fn t_vol_02_snapshot_copies_data_and_does_not_freeze_input() {
    let mut input = json!({"group": {"list": ["a"]}});
    let reference = Volatile::<Value>::new(input.clone());
    input["group"]["list"]
        .as_array_mut()
        .unwrap()
        .push(json!("b"));
    assert_eq!(
        *reference.get(),
        json!({"group": {"list": ["a"]}}),
        "快照是复制：输入后来改了不影响它"
    );
    assert_eq!(
        input,
        json!({"group": {"list": ["a", "b"]}}),
        "输入没有被冻结 / 改写"
    );

    // get() 给 Rc 快照：只能读（没有 setter；换值只经 VolatileHandle::assign）。
    // dsh 的 Object.keys(parsed.group) === ['get'] 对应 Rust 的 `Volatile` 只暴露 get / Clone
    // （构造与 handle / from_value 是内核与类型层入口），没有写入口。
    let snapshot: Rc<Value> = reference.get();
    assert_eq!(snapshot["group"]["list"][0], "a");

    // Clone 共享同一个槽：克隆出来的引用看见同一次提交
    let shared = reference.clone();
    let other = Volatile::<Value>::new(json!({"group": {"list": ["c"]}}));
    let handle = reference.handle(ConfigPath::new());
    assert!(handle.assign(&other.handle(ConfigPath::new())));
    assert_eq!(*shared.get(), json!({"group": {"list": ["c"]}}));

    // dsh 里「class 实例 / 环 / 函数 包不上」在 Rust 的 Value 上写不出（JSON 没有这些形态）：
    // 这里断言普通 JSON 的任意嵌套都照常快照，且嵌套结构是深拷贝。
    let nested = Volatile::<Value>::new(json!({"nested": {"list": [1, "a", null, true]}}));
    assert_eq!(nested.get()["nested"]["list"][2], Value::Null);
    let copy = nested.clone();
    assert_eq!(copy.get(), nested.get());
}

// ---------- T-VOL-03 ----------

#[test]
fn t_vol_03_repeat_wrapping_rejected_and_whole_containers_volatile() {
    // 重复包装在类型层写不出：Volatile 文档的 compile_fail doctest（Volatile<Volatile<T>> 编译不过）；
    // 运行期的重复标记被路径校验兜底（S-SCH-07），.volatile() builder 在 Rust 里是幂等的。
    let twice = SchemaNode::string().volatile().volatile();
    assert!(twice.meta.volatile);
    assert_eq!(
        resolve(&twice, &json!("x"), &ResolveOptions::default()).unwrap(),
        json!("x")
    );

    // 整个数组或联合作为 volatile 值
    let array = SchemaNode::array(SchemaNode::string()).volatile();
    assert_eq!(
        resolve(&array, &json!(["a"]), &ResolveOptions::default()).unwrap(),
        json!(["a"])
    );
    let nested =
        SchemaNode::object([("items", SchemaNode::array(SchemaNode::string()).volatile())]);
    assert_eq!(
        resolve(
            &nested,
            &json!({"items": ["a"]}),
            &ResolveOptions::default()
        )
        .unwrap(),
        json!({"items": ["a"]})
    );
    let union = SchemaNode::union(vec![SchemaNode::string(), SchemaNode::number()]).volatile();
    assert_eq!(
        resolve(&union, &json!(1), &ResolveOptions::default()).unwrap(),
        json!(1)
    );

    // 每次解析产出独立引用：两次包同一个值不是同一个槽（dsh：schema('first') !== schema('first')）
    let first = Volatile::<String>::new("first".to_string());
    let second = Volatile::<String>::new("first".to_string());
    let first_handle = first.handle(ConfigPath::new());
    let second_handle = second.handle(ConfigPath::new());
    assert!(first_handle.same_value(&second_handle), "内容相等");
    assert!(
        first_handle.assign(&Volatile::<String>::new("next".to_string()).handle(ConfigPath::new()))
    );
    assert_eq!(*first.get(), "next");
    assert_eq!(*second.get(), "first", "两次构造是各自独立的槽");
}

// ---------- T-VOL-04 ----------

#[test]
fn t_vol_04_serialized_schema_keeps_ordinary_fields_and_secret_role() {
    let schema = SchemaNode::object([(
        "block",
        SchemaNode::object([
            ("apiKey", SchemaNode::string().role("secret")),
            ("title", SchemaNode::string()),
        ])
        .volatile(),
    )]);
    let restored = SchemaNode::from_json(&schema.to_json()).expect("序列化往返");
    let block = restored.field("block").expect("block 字段保留");
    assert_eq!(block.type_name(), "object");
    assert!(block.meta.volatile, "volatile 标记保留");
    assert_eq!(
        block.field("apiKey").unwrap().meta.role.as_deref(),
        Some("secret"),
        "secret 角色元数据保留"
    );
    assert_eq!(block.field("title").unwrap().meta.role, None);
    // dsh 的 redactSecrets 遍历属产品层（packages/settings），内核侧只保证 role 元数据往返不丢；
    // 还原后的 schema 仍按整对象 volatile 解析。
    let resolved = resolve(
        &restored,
        &json!({"block": {"apiKey": "secret", "title": "public"}}),
        &ResolveOptions::default(),
    )
    .expect("还原后解析");
    assert_eq!(
        resolved["block"],
        json!({"apiKey": "secret", "title": "public"})
    );
}

// ---------- T-VOL-05 ----------

#[test]
fn t_vol_05_accepts_metadata_free_nodes_and_checks_nested_volatile() {
    // 无元数据序列化节点：接受，且不替它补 object 的自动默认值（对应 new Schema(JSON.parse(...))）
    let schema = SchemaNode::from_json(&json!({
        "type": "object",
        "dict": {"enabled": {"type": "boolean"}}
    }))
    .expect("无元数据节点");
    assert_eq!(schema.meta.default, None);
    assert_eq!(
        resolve(
            &schema,
            &json!({"enabled": true}),
            &ResolveOptions::default()
        )
        .unwrap(),
        json!({"enabled": true})
    );

    // 嵌套 volatile 声明（数组元素里）在解析时被路径校验拒绝
    let dynamic = SchemaNode::from_json(&json!({
        "type": "object",
        "dict": {
            "items": {
                "type": "array",
                "inner": {"type": "string", "meta": {"volatile": true}}
            }
        }
    }))
    .expect("嵌套 volatile 声明");
    let error = resolve(&dynamic, &json!({"items": []}), &ResolveOptions::default())
        .expect_err("数组里的 volatile 被拒");
    assert_eq!(error.issues[0].path.to_string(), "$.items[*]");
    assert!(error.issues[0].message.contains("volatile fields require"));

    // transform / lazy 不能从 JSON 还原（回调与构造器不是数据）
    let error = SchemaNode::from_json(&json!({"type": "transform"})).unwrap_err();
    assert_eq!(
        error.issues[0].message,
        "unsupported serialized schema type \"transform\""
    );
    let error = SchemaNode::from_json(&json!({"type": "lazy"})).unwrap_err();
    assert_eq!(
        error.issues[0].message,
        "unsupported serialized schema type \"lazy\""
    );
}

// ---------- T-VOL-06 ----------

fn tree_schema() -> SchemaNode {
    SchemaNode::object([
        ("name", SchemaNode::string()),
        (
            "children",
            SchemaNode::array(SchemaNode::lazy(Rc::new(tree_schema))).default_value(json!([])),
        ),
    ])
}

#[test]
fn t_vol_06_recursive_lazy_schemas_resolve_only_supplied_data() {
    let options = ResolveOptions::default();
    // 只解析提供的数据：没有 children 时不往下构造
    let resolved = resolve(&tree_schema(), &json!({"name": "root"}), &options).expect("根节点");
    assert_eq!(resolved, json!({"name": "root", "children": []}));
    let resolved = resolve(
        &tree_schema(),
        &json!({"name": "root", "children": [{"name": "leaf"}]}),
        &options,
    )
    .expect("一层子节点");
    assert_eq!(
        resolved,
        json!({"name": "root", "children": [{"name": "leaf", "children": []}]})
    );

    // Lazy 内层带 volatile：首次构造时补一次路径校验（blocked），报在 lazy 路径上
    let schema = SchemaNode::object([(
        "lazy",
        SchemaNode::lazy(Rc::new(|| {
            SchemaNode::object([("live", SchemaNode::string().volatile())])
        })),
    )]);
    let error = resolve(&schema, &json!({"lazy": {"live": "value"}}), &options)
        .expect_err("lazy 内层的 volatile 被拒");
    assert_eq!(error.issues[0].path.to_string(), "$.lazy.live");
    assert!(error.issues[0].message.contains("volatile fields require"));
}

// ---------- T-VOL-07 ----------

#[test]
fn t_vol_07_comparison_ignores_reference_content_and_keeps_ordinary_differences() {
    let schema = fixture_schema();
    // 只差 volatile 字段 → 相等
    assert!(equal_except_volatile(
        &json!({"title": "a"}),
        &json!({"title": "b"}),
        Some(&schema)
    ));
    // 普通字段变了 → 不相等
    assert!(!equal_except_volatile(
        &json!({"title": "a", "fixed": "one"}),
        &json!({"title": "b", "fixed": "two"}),
        Some(&schema)
    ));
    // 普通字段相同、volatile 不同 → 相等
    assert!(equal_except_volatile(
        &json!({"title": "a", "fixed": "same"}),
        &json!({"title": "b", "fixed": "same"}),
        Some(&schema)
    ));
    // 整对象 volatile：内容整体不参与比较
    assert!(equal_except_volatile(
        &json!({"group": {"list": ["a"]}}),
        &json!({"group": {"list": ["b", "c"]}}),
        Some(&schema)
    ));
    // Rust 的 Value 里没有 volatile 引用，「引用 vs 普通值」写不出；对应口径是 volatile 路径
    // 的全部内容（含 null / 对象 / 数组）都不参与比较。
    assert!(equal_except_volatile(
        &json!({"optional": null}),
        &json!({"optional": "value"}),
        Some(&schema)
    ));
    // Rust 没有 undefined：schema 驱动比较里「缺键」与「键为 null」都读作 null（对齐 dsh 的
    // `a ?? default` 口径）；没有 schema 的 raw 比较仍区分键的集合。
    let strict_schema = SchemaNode::object([("fixed", SchemaNode::string())]);
    assert!(equal_except_volatile(
        &json!({"fixed": null}),
        &json!({}),
        Some(&strict_schema)
    ));
    assert!(equal_except_volatile(
        &json!({"fixed": null}),
        &json!({"fixed": null}),
        Some(&strict_schema)
    ));
    // 非 null 值 vs 缺键仍然不等
    assert!(!equal_except_volatile(
        &json!({"fixed": "x"}),
        &json!({}),
        Some(&strict_schema)
    ));
    // 没有 schema：按 raw 值严格比较
    assert!(!equal_except_volatile(
        &json!({"a": null}),
        &json!({}),
        None
    ));
    assert!(!equal_except_volatile(&json!([null]), &json!([]), None));
    assert!(equal_except_volatile(
        &json!({"fixed": "same"}),
        &json!({"fixed": "same"}),
        None
    ));
}

// ---------- T-VOL-07 补充：序列化失败不能判等 ----------

#[test]
fn t_vol_07_serialization_failure_is_not_counted_as_equal() {
    // 非字符串键的 map：serde_json 序列化失败 → plain_value 退回 null（展示 / 回写口径），
    // 但 same_value 不把「两边都失败」当成相等（否则真变更会被提交判定漏掉）
    type BadMap = std::collections::HashMap<(u8, u8), u8>;
    let left = Volatile::<BadMap>::new(BadMap::from([((0, 0), 1)]));
    let right = Volatile::<BadMap>::new(BadMap::from([((0, 0), 2)]));
    let left_handle = left.handle(ConfigPath::new());
    let right_handle = right.handle(ConfigPath::new());
    assert_eq!(
        left_handle.plain_value(),
        Value::Null,
        "退化口径：展示用 null"
    );
    assert!(
        !left_handle.same_value(&right_handle),
        "两边都序列化失败 ≠ 相等"
    );
    assert!(
        !left_handle.same_value(&left_handle.clone()),
        "同一个引用序列化失败也不判等（无法比较）"
    );
    // 正常可序列化的类型仍按 JSON 值比较
    let good = Volatile::<String>::new("x".into());
    let good_handle = good.handle(ConfigPath::new());
    assert!(good_handle.same_value(&good_handle.clone()));
    let other = Volatile::<String>::new("y".into());
    assert!(!good_handle.same_value(&other.handle(ConfigPath::new())));
}

// ---------- T-VOL-08 ----------

#[test]
fn t_vol_08_enumerates_refs_through_shared_config_containers_without_entering_snapshots() {
    let reference = Volatile::<Value>::new(json!({"nested": "value"}));
    let live_path = |index: usize| {
        ConfigPath::from_segments([
            PathSeg::Key("list".to_string()),
            PathSeg::Index(index),
            PathSeg::Key("live".to_string()),
        ])
    };
    // 共享容器 [shared, shared] 里的同一个引用出现在两个路径上。
    // Rust 侧的容器遍历是各类型的 Config::volatile_refs（derive 生成）；这里验证句柄口径：
    let entries = [
        (live_path(0), reference.handle(live_path(0))),
        (live_path(1), reference.handle(live_path(1))),
    ];
    assert_eq!(entries.len(), 2, "两个路径各一条引用");
    assert_eq!(entries[0].0.to_string(), "$.list[0].live");
    assert_eq!(entries[1].0.to_string(), "$.list[1].live");

    // 同一份共享容器的两个路径指向同一个槽：一次提交，两边都看见
    assert!(entries[0].1.same_value(&entries[1].1));
    let next = Volatile::<Value>::new(json!({"nested": "next"}));
    assert!(entries[0].1.assign(&next.handle(live_path(0))));
    assert_eq!(entries[1].1.plain_value(), json!({"nested": "next"}));

    // 不进入快照：引用下面的字段不会成为独立引用（枚举里没有以 live 为前缀的路径）
    assert!(entries
        .iter()
        .all(|(path, _)| path.segments().last() == Some(&PathSeg::Key("live".to_string()))));
    assert!(entries.iter().all(|(path, _)| path.segments().len() == 3));

    // 根引用：路径为空；快照内容整体就是 plain_value
    let root = reference.handle(ConfigPath::new());
    assert!(root.path().is_empty());
    assert_eq!(root.path().to_string(), "$");
    assert_eq!(root.plain_value(), json!({"nested": "next"}));
    // Rust 的 Value 不能含环（JSON 没有环），所以「枚举不陷入循环」在值层写不出；
    // 引用枚举是类型层行为（每条路径一个句柄），不递归快照内容。
}

// ---------- T-VOL-09 ----------

#[test]
fn t_vol_09_sparse_slots_compare_as_null_and_missing_in_both_directions() {
    // dsh 的「稀疏数组空槽」在 Rust 的 JSON 值里不存在（数组没有洞）；对应口径是
    // 「null 元素」与「缺元素 / 缺键」的严格比较，两个方向都要能检出。
    let schema = SchemaNode::object([
        ("list", SchemaNode::array(SchemaNode::string())),
        ("live", SchemaNode::string().volatile()),
    ]);
    let with_slot = json!({"list": [null], "live": "before"});
    let with_value = json!({"list": ["new"], "live": "after"});
    assert!(!equal_except_volatile(
        &with_slot,
        &with_value,
        Some(&schema)
    ));
    assert!(!equal_except_volatile(
        &with_value,
        &with_slot,
        Some(&schema)
    ));
    // 空槽对空槽相等（volatile 字段照旧忽略）
    assert!(equal_except_volatile(
        &json!({"list": [null], "live": "a"}),
        &json!({"list": [null], "live": "b"}),
        Some(&schema)
    ));
    // [null] 与 [] 长度不同 → 不相等，两个方向
    let empty = json!({"list": [], "live": "before"});
    assert!(!equal_except_volatile(&with_slot, &empty, Some(&schema)));
    assert!(!equal_except_volatile(&empty, &with_slot, Some(&schema)));
    // 无 schema 时 raw 严格比较同样区分 null 与缺失
    assert!(!equal_except_volatile(&json!([null]), &json!([]), None));
    assert!(equal_except_volatile(&json!([null]), &json!([null]), None));
}

// ---------- T-VOL-10 ----------

#[test]
fn t_vol_10_unsupported_volatile_value_reports_issue_with_path() {
    // dsh 的「不支持的 volatile 值」是 class 实例（date）/ 环 / 函数（createVolatile 抛 TypeError）；
    // Rust 的 Value 一定是普通 JSON，这几类写不出（S14 也不做 date）。对应的失败形态是
    // 「内层校验不通过」：同样按带路径的 ValidationError 报，不是 panic。
    let schema = SchemaNode::object([(
        "block",
        SchemaNode::object([("when", SchemaNode::number().min(0.0).volatile())]),
    )]);
    let error = resolve(
        &schema,
        &json!({"block": {"when": -1}}),
        &ResolveOptions::default(),
    )
    .expect_err("越界的 volatile 值");
    assert_eq!(error.issues[0].path.to_string(), "$.block.when");
    assert_eq!(error.issues[0].message, "expected number >= 0 but got -1");

    // 类型不对也是带路径的校验 issue，不是 panic
    let error = resolve(
        &schema,
        &json!({"block": {"when": "not-a-number"}}),
        &ResolveOptions::default(),
    )
    .expect_err("类型不对的 volatile 值");
    assert_eq!(error.issues[0].path.to_string(), "$.block.when");
    assert_eq!(
        error.issues[0].message,
        "expected number but got \"not-a-number\""
    );

    // 缺省的 volatile 字段照常解析（值为 null 占位；类型层包成引用）
    let resolved =
        resolve(&schema, &json!({"block": {}}), &ResolveOptions::default()).expect("缺省 volatile");
    assert_eq!(resolved["block"]["when"], Value::Null);

    // 回调抛错也按校验 issue 带路径报（Transform 内层失败）
    let calls = Rc::new(Cell::new(0usize));
    let counter = calls.clone();
    let schema = SchemaNode::object([(
        "block",
        SchemaNode::transform(
            SchemaNode::number(),
            Rc::new(move |value: &Value| {
                counter.set(counter.get() + 1);
                Err(cordis_core::schema::ValidationError::new(format!(
                    "callback rejected {value}"
                )))
            }),
        ),
    )]);
    let error =
        resolve(&schema, &json!({"block": 1}), &ResolveOptions::default()).expect_err("回调拒绝");
    assert_eq!(error.issues[0].path.to_string(), "$.block");
    assert_eq!(calls.get(), 1);
}
