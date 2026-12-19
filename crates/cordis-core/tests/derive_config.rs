//! 派生配置用例（S-SCH-08 的 derive 往返、API-18）：#[derive(Config)] 生成的 impl Schema 与
//! impl Config、字段属性（默认值 / required / loose / volatile / min / max / step / pattern /
//! lazy 递归）、嵌套结构体 / Option / Vec / Map 字段、手写 impl Schema、两条导入路径。
//!
//! 语义来源：docs/tech/m2-config-loader-design-v1.0.md §1.3.1 / §6.1 / §10.1；
//! docs/parity-schema.md S1 / S3 / S11 / S12 / S13 / S16 / S23。

use std::collections::BTreeMap;

use cordis_core::schema::{resolve, SchemaNode, Volatile};
use cordis_core::Config;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

// ---------- 嵌套结构体（自己的 schema 由 derive 生成） ----------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Config)]
struct Endpoint {
    #[config(default = json!("127.0.0.1"))]
    host: String,
    #[config(default = json!(8080), min = 0, max = 65535)]
    port: u32,
}

// ---------- 主配置：默认值 / required / loose / min / max / step / pattern + 常见字段 ----------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Config)]
struct DemoConfig {
    #[config(
        default = json!("hello"),
        description = "标题",
        link = "https://example.com",
        comment = "备注",
        role = "title"
    )]
    title: String,
    #[config(required)]
    token: String,
    #[config(default = json!(2), min = 0, max = 10, step = 2)]
    retries: u32,
    // pattern 只落元数据不执行（S23）：大写也通过
    #[config(default = json!("abc"), pattern = "^[a-z]+$")]
    name: String,
    // loose：解析失败时返回默认值（S3）
    #[config(loose, default = json!("fallback"))]
    fallback: String,
    // Option<String>：缺键 / null 都是 None（回写时不写 null 键）
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[config(default = json!(["a"]))]
    tags: Vec<String>,
    #[config(default = json!({"k": 1}))]
    labels: BTreeMap<String, u32>,
    // 嵌套结构体：缺键取它自己 schema 的默认值
    endpoint: Endpoint,
    // 文档元数据（S16）
    #[config(hidden, deprecated, experimental)]
    #[serde(skip_serializing_if = "Option::is_none")]
    legacy: Option<String>,
}

#[test]
fn derive_schema_carries_metadata_and_field_shapes() {
    let schema = DemoConfig::schema();
    assert_eq!(schema.type_name(), "object");

    let title = schema.field("title").expect("title 字段");
    assert_eq!(title.type_name(), "string");
    assert_eq!(title.meta.default, Some(json!("hello")));
    assert_eq!(title.meta.description.as_deref(), Some("标题"));
    assert_eq!(title.meta.link.as_deref(), Some("https://example.com"));
    assert_eq!(title.meta.comment.as_deref(), Some("备注"));
    assert_eq!(title.meta.role.as_deref(), Some("title"));
    assert!(!title.meta.required);

    let token = schema.field("token").expect("token 字段");
    assert!(token.meta.required);

    let retries = schema.field("retries").expect("retries 字段");
    assert_eq!(retries.type_name(), "number");
    assert_eq!(retries.meta.default, Some(json!(2)));
    assert_eq!(retries.meta.min, Some(0.0));
    assert_eq!(retries.meta.max, Some(10.0));
    assert_eq!(retries.meta.step, Some(2.0));

    let name = schema.field("name").expect("name 字段");
    assert_eq!(name.meta.pattern.as_deref(), Some("^[a-z]+$"));

    let fallback = schema.field("fallback").expect("fallback 字段");
    assert!(fallback.meta.loose);

    assert_eq!(schema.field("note").unwrap().type_name(), "string");
    assert_eq!(schema.field("tags").unwrap().type_name(), "array");
    assert_eq!(schema.field("labels").unwrap().type_name(), "dict");
    assert_eq!(schema.field("endpoint").unwrap().type_name(), "object");
    assert_eq!(
        schema
            .field("endpoint")
            .unwrap()
            .field("port")
            .unwrap()
            .meta
            .max,
        Some(65535.0),
        "嵌套结构体的 schema 来自它自己的 impl Schema"
    );

    let legacy = schema.field("legacy").expect("legacy 字段");
    assert!(legacy.meta.hidden);
    assert!(legacy.meta.deprecated);
    assert!(legacy.meta.experimental);
}

#[test]
fn derive_validate_fills_defaults_and_reports_required_and_range_errors() {
    // 必填字段缺键：required 先于默认值报 missing required value（带 $.路径）
    let error = DemoConfig::validate(&json!({})).expect_err("token 必填");
    assert_eq!(error.issues.len(), 1);
    assert_eq!(error.issues[0].message, "missing required value");
    assert_eq!(error.issues[0].path.to_string(), "$.token");

    // min / max 由 schema 校验（带路径）
    let error = DemoConfig::validate(&json!({"token": "t", "retries": 11})).expect_err("max 10");
    assert_eq!(error.issues[0].path.to_string(), "$.retries");
    assert_eq!(error.issues[0].message, "expected number <= 10 but got 11");
    let error = DemoConfig::validate(&json!({"token": "t", "retries": 3}))
        .expect_err("step 2（min 0）要求 2 的倍数");
    assert_eq!(error.issues[0].path.to_string(), "$.retries");
    assert_eq!(
        error.issues[0].message,
        "expected number multiple of 2 but got 3"
    );

    // loose：字段解析失败时返回默认值（S3）
    let config = DemoConfig::validate(&json!({"token": "t", "fallback": 5})).expect("loose 兜底");
    assert_eq!(config.fallback, "fallback");

    // pattern 只落元数据不执行（S23）：大写照样通过
    let config =
        DemoConfig::validate(&json!({"token": "t", "name": "ABC"})).expect("不校验 pattern");
    assert_eq!(config.name, "ABC");

    // 默认值：缺键全部补上；Option 缺键 / null 都是 None；嵌套结构体取自己的默认
    let config = DemoConfig::validate(&json!({"token": "t"})).expect("默认值填充");
    assert_eq!(
        config,
        DemoConfig {
            title: "hello".into(),
            token: "t".into(),
            retries: 2,
            name: "abc".into(),
            fallback: "fallback".into(),
            note: None,
            tags: vec!["a".into()],
            labels: BTreeMap::from([("k".into(), 1)]),
            endpoint: Endpoint {
                host: "127.0.0.1".into(),
                port: 8080,
            },
            legacy: None,
        }
    );

    // 显式值覆盖默认值；Option 给 null 也是 None
    let config = DemoConfig::validate(&json!({
        "token": "t",
        "title": "custom",
        "note": null,
        "tags": ["x", "y"],
        "labels": {"n": 7},
        "endpoint": {"port": 9},
        "legacy": "old",
    }))
    .expect("显式值");
    assert_eq!(config.title, "custom");
    assert_eq!(config.note, None);
    assert_eq!(config.tags, vec!["x".to_string(), "y".to_string()]);
    assert_eq!(config.labels, BTreeMap::from([("n".to_string(), 7)]));
    assert_eq!(config.endpoint.host, "127.0.0.1");
    assert_eq!(config.endpoint.port, 9);
    assert_eq!(config.legacy.as_deref(), Some("old"));
}

#[test]
fn derive_round_trip_validate_to_raw_validate_is_stable() {
    let raw = json!({
        "token": "t",
        "title": "custom",
        "retries": 4,
        "note": "keep",
        "tags": ["x"],
        "labels": {"n": 7},
        "endpoint": {"port": 9},
    });
    let config = DemoConfig::validate(&raw).expect("校验通过");
    let exported = config.to_raw();
    let again = DemoConfig::validate(&exported).expect("to_raw 的结果可再校验");
    assert_eq!(
        again, config,
        "validate → to_raw → validate 的类型化结果一致"
    );
    assert_eq!(again.to_raw(), exported, "再导出一致");
    assert_eq!(
        exported,
        resolve(&DemoConfig::schema(), &raw, &Default::default()).expect("解析结果即导出形状")
    );

    // simplify（= schema::simplify(schema, to_raw)）：等于默认的字段不落盘
    let defaults = DemoConfig::validate(&json!({"token": "t"})).expect("默认值");
    assert_eq!(defaults.simplify(), json!({"token": "t"}));
    assert_eq!(
        config.simplify(),
        json!({
            "token": "t",
            "title": "custom",
            "retries": 4,
            "note": "keep",
            "tags": ["x"],
            "labels": {"n": 7},
            "endpoint": {"port": 9},
        })
    );
}

// ---------- 未知字段（#[serde(flatten)]）不被吞掉 ----------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Config)]
struct WithExtra {
    #[config(default = json!("fixed"))]
    fixed: String,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

#[test]
fn derive_keeps_unknown_fields_through_flatten() {
    let raw = json!({"fixed": "given", "unknown": {"nested": [1, 2]}, "other": true});
    let config = WithExtra::validate(&raw).expect("校验通过");
    assert_eq!(config.fixed, "given");
    assert_eq!(config.extra.len(), 2, "未知字段被 flatten 字段收下");
    assert_eq!(config.extra["unknown"], json!({"nested": [1, 2]}));
    // validate → to_raw → validate 一致，未知字段还在
    let exported = config.to_raw();
    assert_eq!(exported, raw);
    let again = WithExtra::validate(&exported).expect("再校验");
    assert_eq!(again, config);
    // flatten 字段不进 schema 的声明字段表
    assert!(WithExtra::schema().field("extra").is_none());
}

// ---------- HashMap 字段：同样映射成 dict ----------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Config)]
struct WithHashMap {
    #[config(default = json!({"a": "b"}))]
    map: std::collections::HashMap<String, String>,
}

#[test]
fn derive_hashmap_field_maps_to_dict() {
    assert_eq!(
        WithHashMap::schema().field("map").unwrap().type_name(),
        "dict"
    );
    let config = WithHashMap::validate(&json!({})).expect("默认值");
    assert_eq!(config.map.get("a").map(String::as_str), Some("b"));
    assert_eq!(config.to_raw(), json!({"map": {"a": "b"}}));
}

// ---------- required 与默认值共存：required 先于默认值 ----------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Config)]
struct RequiredWithDefault {
    #[config(required, default = json!("fallback"))]
    value: String,
}

#[test]
fn derive_required_wins_over_default() {
    let error = RequiredWithDefault::validate(&json!({})).expect_err("required 先于默认值");
    assert_eq!(error.issues[0].message, "missing required value");
    assert_eq!(error.issues[0].path.to_string(), "$.value");
    assert_eq!(
        RequiredWithDefault::schema()
            .field("value")
            .unwrap()
            .meta
            .default,
        Some(json!("fallback")),
        "默认值仍留在元数据里"
    );
    let config = RequiredWithDefault::validate(&json!({"value": "fallback"})).expect("显式给值");
    assert_eq!(config.value, "fallback");
    // 等于默认不落盘（S10）
    assert_eq!(config.simplify(), Value::Null);
}

// ---------- #[config(default)]（取 Default） ----------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Config)]
struct BareDefault {
    #[config(default)]
    name: String,
    #[config(default)]
    list: Vec<String>,
}

#[test]
fn derive_bare_default_uses_the_fields_default() {
    let config = BareDefault::validate(&json!({})).expect("默认值");
    assert_eq!(config.name, "");
    assert_eq!(config.list, Vec::<String>::new());
    assert_eq!(
        BareDefault::schema().field("name").unwrap().meta.default,
        Some(json!(""))
    );
}

// ---------- volatile 字段（Volatile<T>）：引用枚举 + 往返 ----------

#[derive(Clone, Debug, Config)]
struct LiveConfig {
    #[config(default = json!("fixed"))]
    fixed: String,
    // 显式 volatile 属性（类型是 Volatile<String>）
    #[config(volatile, default = json!("hello"))]
    live: Volatile<String>,
    // 不写 volatile 属性：Volatile<T> 字段自动按 volatile 处理
    #[config(default = json!("auto"))]
    other: Volatile<String>,
    #[config(default = json!(1))]
    count: u32,
}

#[test]
fn derive_volatile_fields_give_references_and_round_trip() {
    let schema = LiveConfig::schema();
    let live_schema = schema.field("live").expect("live 字段");
    assert_eq!(live_schema.type_name(), "string");
    assert!(live_schema.meta.volatile);
    assert_eq!(live_schema.meta.default, Some(json!("hello")));
    assert!(schema.field("other").unwrap().meta.volatile);

    let config = LiveConfig::validate(&json!({"count": 2})).expect("默认值 + 引用");
    assert_eq!(config.fixed, "fixed");
    assert_eq!(*config.live.get(), "hello");
    assert_eq!(*config.other.get(), "auto");
    assert_eq!(config.count, 2);
    assert_eq!(
        config.to_raw(),
        json!({"fixed": "fixed", "live": "hello", "other": "auto", "count": 2})
    );

    // volatile_refs：路径 + 类型擦除句柄
    let refs = config.volatile_refs();
    assert_eq!(refs.len(), 2);
    assert_eq!(refs[0].0.to_string(), "$.live");
    assert_eq!(refs[0].1.plain_value(), json!("hello"));
    assert_eq!(refs[1].0.to_string(), "$.other");
    assert_eq!(refs[1].1.plain_value(), json!("auto"));

    // validate → to_raw → validate 结果一致（新引用装同样的快照）
    let exported = config.to_raw();
    let again = LiveConfig::validate(&exported).expect("再校验");
    assert_eq!(again.to_raw(), exported);
    assert_eq!(*again.live.get(), "hello");
    assert_eq!(*again.other.get(), "auto");
    assert_eq!(again.count, 2);

    // simplify：等于默认的字段不落盘；volatile 落成快照值
    let changed = LiveConfig::validate(&json!({"live": "next", "count": 2})).expect("改 live");
    assert_eq!(*changed.live.get(), "next");
    assert_eq!(changed.simplify(), json!({"live": "next", "count": 2}));
    assert!(
        LiveConfig::validate(&json!({"live": 5})).is_err(),
        "volatile 内层照样过 schema 校验"
    );
}

// ---------- lazy 递归结构体 ----------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Config)]
struct Tree {
    name: String,
    #[config(lazy)]
    children: Vec<Tree>,
}

#[test]
fn derive_lazy_supports_recursive_configs() {
    let schema = Tree::schema();
    assert_eq!(
        schema.field("children").expect("children 字段").type_name(),
        "lazy",
        "#[config(lazy)] 包成 Lazy 节点（S12）"
    );
    let raw = json!({
        "name": "root",
        "children": [
            {"name": "a", "children": []},
            {"name": "b", "children": [{"name": "b1", "children": []}]},
        ],
    });
    let tree = Tree::validate(&raw).expect("递归配置校验通过");
    assert_eq!(tree.name, "root");
    assert_eq!(tree.children.len(), 2);
    assert_eq!(tree.children[1].children[0].name, "b1");
    assert_eq!(tree.to_raw(), raw);

    // 缺 children：lazy 内层 array 的默认值 []（S1）
    let leaf = Tree::validate(&json!({"name": "leaf"})).expect("缺 children 取默认");
    assert_eq!(leaf.children, Vec::new());

    // 递归配置里的错误带完整路径
    let error = Tree::validate(&json!({"name": "root", "children": [{"name": 1}]}))
        .expect_err("children[0].name 类型不合法");
    assert_eq!(error.issues[0].path.to_string(), "$.children[0].name");
}

// ---------- 递归 schema 的 to_json 不能无界展开 ----------

#[test]
fn derive_lazy_to_json_terminates_at_the_depth_limit() {
    // 递归 schema（#[config(lazy)] 每次构造都是新节点，Rc 去重不收敛）序列化必须收敛：
    // 到达深度上限的节点写成 {"type":"any"} 占位，不是栈溢出。
    let json = Tree::schema().to_json();
    let mut node: &Value = &json;
    let mut levels = 0usize;
    loop {
        assert_eq!(node["type"].as_str(), Some("object"), "非递归字段照常往返");
        levels += 1;
        let children = &node["dict"]["children"];
        match children["type"].as_str() {
            Some("array") => node = &children["inner"],
            Some("any") => break,
            other => panic!("children 应该是 array 或占位 any，实际是 {other:?}"),
        }
    }
    assert!(levels > 1, "递归结构至少展开一层");
    assert!(levels < 40, "展开层数受深度上限约束，实际 {levels}");
}

// ---------- 手写 impl Schema 作为派生配置的字段 ----------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
struct Port(u16);

impl cordis_core::schema::Schema for Port {
    fn schema() -> SchemaNode {
        SchemaNode::number().min(0.0).max(65535.0)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Config)]
struct Listen {
    port: Port,
    #[config(default = json!({}))]
    endpoint: Endpoint,
}

#[test]
fn handwritten_schema_impl_works_as_a_derived_field() {
    let config = Listen::validate(&json!({"port": 8080})).expect("手写 Schema 通过");
    assert_eq!(config.port, Port(8080));
    assert_eq!(
        config.endpoint,
        Endpoint {
            host: "127.0.0.1".into(),
            port: 8080,
        }
    );
    let error = Listen::validate(&json!({"port": 70000})).expect_err("手写 schema 的 max 生效");
    assert_eq!(error.issues[0].path.to_string(), "$.port");
    assert_eq!(
        error.issues[0].message,
        "expected number <= 65535 but got 70000"
    );
    // 手写实现本身可单独交给 resolve 用
    assert_eq!(
        resolve(
            &<Port as cordis_core::schema::Schema>::schema(),
            &json!(1),
            &Default::default()
        )
        .unwrap(),
        json!(1)
    );
}

// ---------- 两条导入路径：cordis_core::Config 与 cordis_core::schema::Config ----------

mod via_schema_path {
    use cordis_core::schema::Config;
    use serde::{Deserialize, Serialize};
    use serde_json::json;

    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Config)]
    pub struct ViaSchemaPath {
        #[config(default = json!("x"))]
        pub name: String,
    }
}

#[test]
fn derive_works_from_both_import_paths() {
    // 本文件顶部：use cordis_core::Config;（trait + 派生宏）
    let config = DemoConfig::validate(&json!({"token": "t"})).expect("crate 根路径");
    assert_eq!(config.title, "hello");
    // 子模块里：use cordis_core::schema::Config;（同样拿到 trait + 派生宏）
    let via = via_schema_path::ViaSchemaPath::validate(&json!({})).expect("schema 路径");
    assert_eq!(via.name, "x");
}

// ---------- M1 的 impl Config for Value 与手写 impl 不改也能编 ----------

#[derive(Clone, Debug)]
struct ManualConfig {
    enabled: bool,
}

impl Config for ManualConfig {
    fn validate(raw: &Value) -> Result<Self, cordis_core::schema::ValidationError> {
        let enabled = raw.get("enabled").and_then(Value::as_bool).unwrap_or(false);
        Ok(ManualConfig { enabled })
    }

    fn to_raw(&self) -> Value {
        json!({ "enabled": self.enabled })
    }
}

#[test]
fn m1_value_and_manual_impls_still_work_without_derive() {
    let value = Value::validate(&json!({"anything": [1, 2]})).expect("Value 原文照收");
    assert_eq!(value, json!({"anything": [1, 2]}));
    assert_eq!(Value::schema().type_name(), "any");

    let manual = ManualConfig::validate(&json!({"enabled": true})).expect("手写 impl");
    assert!(manual.enabled);
    assert_eq!(manual.to_raw(), json!({"enabled": true}));
    assert!(manual.volatile_refs().is_empty());
}
