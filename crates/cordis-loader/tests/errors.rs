//! loader 族错误码（设计 §7.3；S-LD-09 的错误面）：entry 选项校验失败走 `loader.entry_invalid`
//! （带 issues 与路径 / 位置）、entry 的 `name` 解析不到走 `loader.module_not_found`、
//! YAML 的 `!!js` / 解析失败走 `config.expression_unsupported` / `loader.config_file`。

use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, CordisError, ErrorCode};
use cordis_loader::entry::{EntryOptions, EntryValidationError, Issue};
use cordis_loader::locate::Locate;
use cordis_loader::resolve::StaticResolver;
use cordis_loader::tree::{EntryTree, TreeDeps, TreeError};
use cordis_loader::yaml::{parse_entry_yaml, PathSeg, SourceLocation};
use serde_json::{json, Value};

fn opts(value: Value) -> EntryOptions {
    EntryOptions::from_json(&value)
}

fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = pin!(future);
    for _ in 0..100_000 {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return value;
        }
    }
    panic!("future did not settle within 100000 polls");
}

fn key(name: &str) -> PathSeg {
    PathSeg::Key(Rc::from(name))
}

fn issue(message: &str, path: Vec<PathSeg>) -> Issue {
    Issue {
        message: message.to_owned(),
        path,
    }
}

fn tree() -> EntryTree {
    let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
    EntryTree::new(Context::root(), TreeDeps::new(resolver, "/proj/cordis.yml")).expect("tree")
}

/// 设计 §7.3 / 上游 rc9「rejects invalid options before a tree changes」：选项校验失败对外是
/// `loader.entry_invalid`，`details` 逐条给 issue 消息 + 选项路径；失败时树不变。
#[test]
fn entry_validation_failures_map_to_loader_entry_invalid() {
    let tree = tree();
    let error = block_on(tree.create(
        opts(json!({"name": "example", "disabled": "yes", "isolate": {"svc": 1}})),
        None,
        None,
    ))
    .expect_err("invalid options");
    assert_eq!(error.code(), ErrorCode::LoaderEntryInvalid);
    let TreeError::InvalidOptions(validation) = &error else {
        panic!("选项校验失败应该走 TreeError::InvalidOptions：{error:?}");
    };
    assert_eq!(
        validation.issues,
        vec![
            issue("disabled must be a boolean", vec![key("disabled")]),
            issue(
                "isolate.svc must be true or a string",
                vec![key("isolate"), key("svc")]
            ),
        ]
    );

    let cordis: CordisError = error.into();
    assert_eq!(cordis.code, ErrorCode::LoaderEntryInvalid);
    assert!(cordis.message.starts_with("invalid entry options:"));
    assert!(cordis
        .details
        .iter()
        .any(|detail| detail.contains("disabled must be a boolean (at disabled)")));
    assert!(cordis.details.iter().any(|detail| {
        detail.contains("isolate.svc must be true or a string (at isolate.svc)")
    }));
    assert!(tree.root().data().is_empty(), "校验先于树变更");
    assert!(tree.entries().is_empty());
}

/// `EntryValidationError::to_cordis_error(Some(&locate))` 把源位置一起带进 `details`（报在选项路径上）。
#[test]
fn validation_locations_reach_the_error_details() {
    let validation = EntryValidationError::new(vec![issue("name is required", vec![key("name")])]);
    let locate = |path: &[PathSeg]| -> Option<SourceLocation> {
        (path == [key("name")].as_slice()).then(|| SourceLocation {
            filename: "rows.yml".to_owned(),
            line: 3,
            column: 5,
        })
    };
    let locate_ref: &Locate<'_> = &locate;
    let error = validation.to_cordis_error(Some(locate_ref));
    assert_eq!(error.code, ErrorCode::LoaderEntryInvalid);
    assert!(error.message.contains("(at name, rows.yml:3:5)"));
    assert!(error
        .details
        .iter()
        .any(|detail| detail.contains("name is required (at name, rows.yml:3:5)")));
    // 没有 Locate 时只带路径（`From<EntryValidationError> for CordisError` 的落点）。
    let plain: CordisError = validation.into();
    assert_eq!(plain.code, ErrorCode::LoaderEntryInvalid);
    assert!(plain.message.contains("(at name)"));
}

/// 设计 §7.3 / §8.8 第 4 条：entry 的 `name` 解析不到是 `loader.module_not_found`（报在 `name`
/// 位置：`details` 带 `specifier` 与 `at name`），其余 entry 继续；内置名认识但载体没登记不算
/// 名字找不到（归 `internal`）。
#[test]
fn missing_module_and_missing_carrier_record_the_loader_error_codes() {
    let tree = tree();
    block_on(tree.create(opts(json!({"id": "missing", "name": "nope"})), None, None))
        .expect("create");
    let missing = tree.resolve("missing").expect("entry");
    assert_eq!(missing.error_code(), Some(ErrorCode::LoaderModuleNotFound));
    let last = missing.last_error().expect("error recorded");
    assert_eq!(last.code, ErrorCode::LoaderModuleNotFound);
    assert!(last
        .details
        .iter()
        .any(|detail| detail == "specifier: nope"));
    assert!(last.details.iter().any(|detail| detail == "at name"));
    assert!(missing
        .error()
        .expect("error text")
        .contains("module not found"));
    assert!(missing.fiber().is_none());

    block_on(tree.create(
        opts(json!({"id": "inc", "name": "cordis:include"})),
        None,
        None,
    ))
    .expect("create");
    let include = tree.resolve("inc").expect("entry");
    assert_eq!(
        include.error_code(),
        Some(ErrorCode::Internal),
        "内置名认识、载体没登记：不算名字找不到"
    );
    assert!(include
        .error()
        .expect("error text")
        .contains("no plugin carrier"));
    // 一条失败不影响后面的 entry。
    assert!(tree.resolve("missing").is_ok());
}

/// YAML 的 `!!js` / 解析失败走设计 §7.3 的两个码（字符串面与 `ErrorCode` 是同一份）。
#[test]
fn yaml_failures_use_the_loader_error_codes() {
    let expression = parse_entry_yaml("rows.yml", "- id: a\n  name: x\n  disabled: !!js 1\n")
        .expect_err("!!js 不求值");
    assert_eq!(
        expression.error_code(),
        ErrorCode::ConfigExpressionUnsupported
    );
    assert_eq!(expression.code(), "config.expression_unsupported");

    let syntax = parse_entry_yaml("rows.yml", "- id: [1, 2\n").expect_err("syntax");
    assert_eq!(syntax.error_code(), ErrorCode::LoaderConfigFile);
    assert_eq!(syntax.code(), "loader.config_file");
}

/// 其余树操作错误（找不到 / 不是组 / 已释放等）不属于 §7.3 的 loader 族五码：`code()` 归 `internal`，
/// 转 `CordisError` 后消息与 `Display` 一致。
#[test]
fn other_tree_errors_map_to_internal() {
    let tree = tree();
    let error = tree.resolve("nope").expect_err("not found");
    assert_eq!(error.code(), ErrorCode::Internal);
    let message = error.to_string();
    let cordis: CordisError = error.into();
    assert_eq!(cordis.code, ErrorCode::Internal);
    assert_eq!(cordis.message, message);
    assert_eq!(cordis.message, "cannot resolve entry nope");

    block_on(tree.create(opts(json!({"id": "x", "name": "example"})), None, None)).expect("create");
    let error = tree.resolve_group(Some("x")).expect_err("not a group");
    assert_eq!(error.code(), ErrorCode::Internal);
    assert_eq!(error.to_string(), "entry x is not a group");
}
