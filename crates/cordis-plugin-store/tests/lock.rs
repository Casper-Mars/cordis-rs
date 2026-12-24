//! `cordis.lock`：往返、排序、校验规则、指针悬空、原子写（M5-U05）。

mod support;

use cordis_plugin_store::codes;
use cordis_plugin_store::{
    valid_plugin_name, InstalledVersion, LastFailure, Lock, LockedPlugin, Source,
};
use support::TempDir;

const DIGEST_A: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST_B: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn installed(version: &str, digest: &str) -> InstalledVersion {
    InstalledVersion {
        version: version.to_owned(),
        source: Source::local(format!("/tmp/hello-{version}")),
        digest: digest.to_owned(),
        manifest_sha256: DIGEST_B.to_owned(),
        api: ">=0.1.0 <0.2.0".to_owned(),
        capabilities: vec!["log".to_owned(), "effect".to_owned()],
        installed_at: "2026-12-23T12:00:00Z".to_owned(),
    }
}

fn sample_lock() -> Lock {
    Lock {
        plugins: vec![
            LockedPlugin {
                name: "zeta".to_owned(),
                active: Some("0.2.0".to_owned()),
                previous: Some("0.1.0".to_owned()),
                installed: vec![installed("0.2.0", DIGEST_A), installed("0.1.0", DIGEST_B)],
                last_failure: Some(LastFailure {
                    version: "0.3.0".to_owned(),
                    code: "wasm.trap".to_owned(),
                    message: "probe failed: trap".to_owned(),
                    at: "2026-12-23T12:01:00Z".to_owned(),
                }),
            },
            LockedPlugin {
                name: "alpha".to_owned(),
                active: None,
                previous: None,
                installed: vec![installed("0.10.0", DIGEST_A), installed("0.9.0", DIGEST_B)],
                last_failure: None,
            },
        ],
    }
}

/// 写回 → 读回 → 再写回：字节稳定；`plugins` 按 name 升序、`installed` 按 version 升序（semver 序）。
#[test]
fn lock_round_trips_through_yaml_and_sorts() {
    let lock = sample_lock();
    let text = lock.to_yaml().expect("serialize lock");
    let parsed = Lock::parse(&text, "cordis.lock").expect("parse back");
    assert_eq!(parsed.to_yaml().expect("serialize again"), text);

    let names: Vec<&str> = parsed
        .plugins
        .iter()
        .map(|plugin| plugin.name.as_str())
        .collect();
    assert_eq!(names, vec!["alpha", "zeta"], "plugins 按 name 升序");
    let versions: Vec<&str> = parsed
        .plugins
        .iter()
        .find(|plugin| plugin.name == "alpha")
        .unwrap()
        .installed
        .iter()
        .map(|item| item.version.as_str())
        .collect();
    assert_eq!(
        versions,
        vec!["0.9.0", "0.10.0"],
        "installed 按 semver 升序"
    );

    // 往返后内容一致（把原锁按同样顺序排一下再比）。
    let zeta = parsed.plugin("zeta").expect("zeta");
    assert_eq!(zeta.active.as_deref(), Some("0.2.0"));
    assert_eq!(zeta.previous.as_deref(), Some("0.1.0"));
    assert_eq!(
        zeta.last_failure.as_ref().expect("last_failure").code,
        "wasm.trap"
    );
    assert_eq!(zeta.installed.len(), 2);
    assert_eq!(
        zeta.installed_version("0.2.0").expect("0.2.0").digest,
        DIGEST_A
    );
    assert_eq!(
        zeta.active_version().expect("active version").version,
        "0.2.0"
    );

    // 键序固定（§6.1）：顶层 lock_version → plugins；插件行 name → active → previous → installed → last_failure。
    let position = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("missing {needle} in {text}"))
    };
    assert!(position("lock_version") < position("plugins"));
    assert!(position("'name': 'alpha'") < position("'name': 'zeta'"));
    // 键序在 zeta 那条记录里看：active → previous → installed → last_failure。
    let zeta_start = position("'name': 'zeta'");
    let zeta = &text[zeta_start..];
    let row_position = |needle: &str| {
        zeta.find(needle)
            .unwrap_or_else(|| panic!("missing {needle} in zeta row {zeta}"))
    };
    assert!(row_position("'active': '0.2.0'") < row_position("'previous': '0.1.0'"));
    assert!(row_position("'previous': '0.1.0'") < row_position("'installed'"));
    assert!(row_position("'installed'") < row_position("'last_failure'"));
    // alpha 那条没有 active / previous / last_failure。
    let alpha = &text[position("'name': 'alpha'")..zeta_start];
    assert!(!alpha.contains("'active'"));
    assert!(!alpha.contains("'previous'"));
    assert!(!alpha.contains("'last_failure'"));
    // installed 行的键序：version → source → digest → manifest_sha256 → api → capabilities → installed_at。
    let installed_row = text.find("'version': '0.2.0'").expect("version row");
    let tail = &text[installed_row..];
    let keys = [
        "'version'",
        "'source'",
        "'digest'",
        "'manifest_sha256'",
        "'api'",
        "'capabilities'",
        "'installed_at'",
    ];
    let mut last = 0;
    for key in keys {
        let index = tail
            .find(key)
            .unwrap_or_else(|| panic!("missing {key} in row {tail}"));
        assert!(index >= last, "{key} out of order");
        last = index;
    }
    assert!(text.contains("'kind': 'local'"));
    assert!(text.contains("'lock_version': 1"));
}

/// 三个 source kind 与 last_failure 都能往返。
#[test]
fn all_source_kinds_and_last_failure_round_trip() {
    let lock = Lock {
        plugins: vec![LockedPlugin {
            name: "multi".to_owned(),
            active: Some("0.1.0".to_owned()),
            previous: None,
            installed: vec![
                InstalledVersion {
                    source: Source::registry("ghcr.io/casper-mars/hello:0.1.0"),
                    ..installed("0.1.0", DIGEST_A)
                },
                InstalledVersion {
                    source: Source::local("/abs/hello-dir"),
                    ..installed("0.2.0", DIGEST_B)
                },
                InstalledVersion {
                    source: Source::vendor("hello-0.3.0.wasm"),
                    ..installed("0.3.0", DIGEST_A)
                },
            ],
            last_failure: Some(LastFailure {
                version: "0.3.0".to_owned(),
                code: "wasm.api_version".to_owned(),
                message: "api range does not cover the host contract".to_owned(),
                at: "2026-12-23T12:01:00Z".to_owned(),
            }),
        }],
    };
    let text = lock.to_yaml().expect("serialize");
    assert!(text.contains("'ref': 'ghcr.io/casper-mars/hello:0.1.0'"));
    assert!(text.contains("'path': '/abs/hello-dir'"));
    assert!(text.contains("'vendor': 'hello-0.3.0.wasm'"));
    let parsed = Lock::parse(&text, "cordis.lock").expect("parse back");
    let plugin = parsed.plugin("multi").unwrap();
    assert_eq!(
        plugin.installed_version("0.1.0").unwrap().source.locate(),
        Some("ghcr.io/casper-mars/hello:0.1.0")
    );
    assert_eq!(
        plugin.installed_version("0.2.0").unwrap().source.locate(),
        Some("/abs/hello-dir")
    );
    assert_eq!(
        plugin.installed_version("0.3.0").unwrap().source.locate(),
        Some("hello-0.3.0.wasm")
    );
    let failure = plugin.last_failure.as_ref().unwrap();
    assert_eq!(failure.version, "0.3.0");
    assert_eq!(failure.code, "wasm.api_version");
    assert!(failure.message.contains("contract"));
    assert_eq!(failure.at, "2026-12-23T12:01:00Z");
}

/// 空文件 / 只有注释 / 缺文件 = 合法空表；空表写出去也能读回来。
#[test]
fn empty_or_missing_lock_files_are_empty_tables() {
    for source in ["", "   \n", "# only a comment\n", "---\n"] {
        let lock = Lock::parse(source, "cordis.lock").expect("empty lock");
        assert!(lock.plugins.is_empty(), "source={source:?}");
    }
    let temp = TempDir::new("lock-missing");
    let missing = temp.join("cordis.lock");
    let lock = Lock::load(&missing).expect("missing = empty");
    assert!(lock.plugins.is_empty());
    assert!(!missing.exists(), "load 不创建文件");

    let empty = Lock::empty();
    let text = empty.to_yaml().expect("empty lock serializes");
    let parsed = Lock::parse(&text, "cordis.lock").expect("empty lock parses");
    assert!(parsed.plugins.is_empty());
}

/// 写回是整文件原子重写：父目录缺就建、落盘读得回来、不留临时文件。
#[test]
fn write_and_load_round_trip_without_leaving_temp_files() {
    let temp = TempDir::new("lock-write");
    let path = temp.join("nested/home/cordis.lock");
    let lock = sample_lock();
    lock.write(&path).expect("write lock");
    let loaded = Lock::load(&path).expect("load lock");
    assert_eq!(
        loaded.to_yaml().expect("serialize"),
        lock.to_yaml().expect("serialize")
    );
    let entries: Vec<String> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["cordis.lock".to_owned()], "临时文件要清干净");
}

/// `lock_version` 只能是 1；未知顶层键、坏 YAML、顶层不是映射都归 `plugin.lock_broken`。
#[test]
fn lock_version_and_unknown_top_level_keys_are_broken() {
    let cases: [(&str, &str); 4] = [
        ("lock_version: 2\nplugins: []\n", "unsupported lock version"),
        ("plugins: []\n", "missing required field `lock_version`"),
        ("lock_version: 1\nplugins: []\nfuture: true\n", "future"),
        ("- just an array\n", "must be a mapping"),
    ];
    for (source, needle) in cases {
        let error = Lock::parse(source, "/home/cordis.lock").expect_err("要拒");
        assert_eq!(error.code(), codes::LOCK_BROKEN, "source={source:?}");
        assert!(
            error.message().contains(needle),
            "消息要指出问题（{needle}）：{}",
            error.message()
        );
        assert!(
            error.message().contains("/home/cordis.lock"),
            "消息要带文件：{}",
            error.message()
        );
    }
    let error =
        Lock::parse("lock_version: [unclosed\n", "/home/cordis.lock").expect_err("坏 YAML 要拒");
    assert_eq!(error.code(), codes::LOCK_BROKEN);
    assert!(error.message().contains("invalid yaml"));
}

fn lock_yaml_with_pointers(active: &str, previous: Option<&str>) -> String {
    let previous_line = match previous {
        Some(version) => format!("    previous: \"{version}\"\n"),
        None => String::new(),
    };
    format!(
        "lock_version: 1\nplugins:\n  - name: hello\n    active: \"{active}\"\n{previous_line}    installed:\n      - version: 0.1.0\n        source:\n          kind: local\n          path: /tmp/hello\n        digest: \"{DIGEST_A}\"\n        manifest_sha256: \"{DIGEST_B}\"\n        api: \">=0.1.0 <0.2.0\"\n        capabilities: [log]\n        installed_at: \"2026-12-23T12:00:00Z\"\n"
    )
}

/// D7 指针悬空：`active` / `previous` 必须是 `installed` 里的版本；解析与写回两条路都拦。
#[test]
fn dangling_pointers_are_lock_broken() {
    let error = Lock::parse(&lock_yaml_with_pointers("0.2.0", None), "/home/cordis.lock")
        .expect_err("active 悬空要拒");
    assert_eq!(error.code(), codes::LOCK_BROKEN);
    assert!(error.message().contains("active"));
    assert!(error.message().contains("0.2.0"));

    let error = Lock::parse(
        &lock_yaml_with_pointers("0.1.0", Some("0.0.9")),
        "/home/cordis.lock",
    )
    .expect_err("previous 悬空要拒");
    assert_eq!(error.code(), codes::LOCK_BROKEN);
    assert!(error.message().contains("previous"));
    assert!(error.message().contains("0.0.9"));

    // 指向 installed 内：合法。
    let lock = Lock::parse(
        &lock_yaml_with_pointers("0.1.0", Some("0.1.0")),
        "/home/cordis.lock",
    )
    .expect("指针在 installed 内");
    assert_eq!(
        lock.plugin("hello").unwrap().active.as_deref(),
        Some("0.1.0")
    );

    // 写回路径同样拦（不能把悬空指针写进文件）。
    let mut bad = Lock::empty();
    let mut plugin = LockedPlugin::new("hello");
    plugin.active = Some("9.9.9".to_owned());
    plugin.installed.push(installed("0.1.0", DIGEST_A));
    bad.plugins.push(plugin);
    let error = bad.to_yaml().expect_err("写悬空指针要拒");
    assert_eq!(error.code(), codes::LOCK_BROKEN);
    assert!(error.message().contains("active"));
}

/// 插件名重复、同插件内版本重复、名字 / 版本格式非法都是 `plugin.lock_broken`。
#[test]
fn duplicate_names_and_versions_are_broken() {
    let mut lock = Lock::empty();
    lock.plugins.push(LockedPlugin::new("hello"));
    lock.plugins.push(LockedPlugin::new("hello"));
    let error = lock.to_yaml().expect_err("重复插件名要拒");
    assert_eq!(error.code(), codes::LOCK_BROKEN);
    assert!(error.message().contains("duplicate plugin"));

    let mut lock = Lock::empty();
    let mut plugin = LockedPlugin::new("hello");
    plugin.active = Some("0.1.0".to_owned());
    plugin.installed.push(installed("0.1.0", DIGEST_A));
    plugin.installed.push(installed("0.1.0", DIGEST_B));
    lock.plugins.push(plugin);
    let error = lock.to_yaml().expect_err("重复版本要拒");
    assert_eq!(error.code(), codes::LOCK_BROKEN);
    assert!(error.message().contains("duplicate installed version"));

    let mut lock = Lock::empty();
    let mut plugin = LockedPlugin::new("bad name");
    plugin.installed.push(installed("0.1.0", DIGEST_A));
    lock.plugins.push(plugin);
    let error = lock.to_yaml().expect_err("非法插件名要拒");
    assert_eq!(error.code(), codes::LOCK_BROKEN);
    assert!(error.message().contains("name"));

    let mut lock = Lock::empty();
    let mut plugin = LockedPlugin::new("hello");
    let mut item = installed("not-semver", DIGEST_A);
    item.version = "not-semver".to_owned();
    plugin.installed.push(item);
    lock.plugins.push(plugin);
    let error = lock.to_yaml().expect_err("非法版本要拒");
    assert_eq!(error.code(), codes::LOCK_BROKEN);
    assert!(error.message().contains("semver"));
}

/// 插件名规则（store 导出 `valid_plugin_name`，唯一一份）：`.` / `..` 两个全点名被挡掉
/// （插件名是 `plugins/<name>/` 的路径段，`plugins/../0.1.0` 会逃出 `plugins/`），锁侧也拒。
#[test]
fn dot_names_are_rejected_by_the_plugin_name_rule() {
    for name in [".", ".."] {
        assert!(!valid_plugin_name(name), "`{name}` 不是合法插件名");
        let mut lock = Lock::empty();
        let mut plugin = LockedPlugin::new(name);
        plugin.installed.push(installed("0.1.0", DIGEST_A));
        lock.plugins.push(plugin);
        let error = lock.to_yaml().expect_err("全点名的锁条目要拒");
        assert_eq!(error.code(), codes::LOCK_BROKEN, "name={name}");
        assert!(
            error.message().contains("must not be"),
            "消息要说明全点名被拒：{}",
            error.message()
        );

        // 从 YAML 读进来同样拒。
        let source = format!(
            "lock_version: 1\nplugins:\n  - name: \"{name}\"\n    installed:\n      - version: 0.1.0\n        source:\n          kind: local\n          path: /tmp/hello\n        digest: \"{DIGEST_A}\"\n        manifest_sha256: \"{DIGEST_B}\"\n        api: \">=0.1.0 <0.2.0\"\n        capabilities: [log]\n        installed_at: \"2026-12-23T12:00:00Z\"\n"
        );
        let error = Lock::parse(&source, "/home/cordis.lock").expect_err("全点名解析要拒");
        assert_eq!(error.code(), codes::LOCK_BROKEN, "name={name}");
    }

    // 正常名字与带点的普通名字仍合法；空 / 带空格 / 超长 / 含斜杠仍拒。
    for good in ["hello", "hello.world", "a-b_c", "x"] {
        assert!(valid_plugin_name(good), "`{good}` 应该合法");
    }
    for bad in ["", "bad name", "bad/slash", "../escape", "a\\b"] {
        assert!(!valid_plugin_name(bad), "`{bad}` 应该被拒");
    }
    let long = "a".repeat(65);
    assert!(!valid_plugin_name(&long));
    assert!(valid_plugin_name(&"a".repeat(64)));
}

/// `source`：kind 是闭集，按 kind 恰好带一个定位键；不对的组合都拒；摘要形状也校验。
#[test]
fn source_kinds_and_digest_shapes_are_validated() {
    let base = lock_yaml_with_pointers("0.1.0", None);
    let bad_sources = [
        // 未知 kind
        (
            base.replace(
                "kind: local\n          path: /tmp/hello",
                "kind: oci\n          path: /tmp/hello",
            ),
            "unknown source kind",
        ),
        // registry 缺 ref
        (
            base.replace("kind: local\n          path: /tmp/hello", "kind: registry"),
            "requires `ref`",
        ),
        // registry 给了 ref 又给 path
        (
            base.replace(
                "kind: local\n          path: /tmp/hello",
                "kind: registry\n          ref: ghcr.io/x/hello:0.1.0\n          path: /tmp/hello",
            ),
            "does not accept `path`",
        ),
        // local 带两个定位键
        (
            base.replace(
                "kind: local\n          path: /tmp/hello",
                "kind: local\n          path: /tmp/hello\n          vendor: x.wasm",
            ),
            "does not accept `vendor`",
        ),
        // vendor 缺 vendor
        (
            base.replace("kind: local\n          path: /tmp/hello", "kind: vendor"),
            "requires `vendor`",
        ),
    ];
    for (source, needle) in bad_sources {
        let error = Lock::parse(&source, "/home/cordis.lock").expect_err("source 非法要拒");
        assert_eq!(error.code(), codes::LOCK_BROKEN, "source={source}");
        assert!(
            error.message().contains(needle),
            "消息要指出问题（{needle}）：{}",
            error.message()
        );
    }

    // 摘要形状：大写 hex / 长度不对 / 没前缀都拒（digest 与 manifest_sha256 各验一次）。
    let upper = format!("sha256:{}", "A".repeat(64));
    let short = format!("sha256:{}", "a".repeat(63));
    for bad in [upper.as_str(), short.as_str(), "md5:abc"] {
        let source = lock_yaml_with_pointers("0.1.0", None).replace(DIGEST_A, bad);
        let error = Lock::parse(&source, "/home/cordis.lock").expect_err("digest 形状非法要拒");
        assert_eq!(error.code(), codes::LOCK_BROKEN);
        assert!(error.message().contains("digest") || error.message().contains("sha256"));
        let source = lock_yaml_with_pointers("0.1.0", None).replace(DIGEST_B, bad);
        let error =
            Lock::parse(&source, "/home/cordis.lock").expect_err("manifest_sha256 形状非法要拒");
        assert_eq!(error.code(), codes::LOCK_BROKEN);
        assert!(error.message().contains("manifest_sha256"));
    }

    // 未知的 source 键拒。
    let source = lock_yaml_with_pointers("0.1.0", None).replace(
        "kind: local\n          path: /tmp/hello",
        "kind: local\n          path: /tmp/hello\n          extra: 1",
    );
    let error = Lock::parse(&source, "/home/cordis.lock").expect_err("未知 source 键要拒");
    assert_eq!(error.code(), codes::LOCK_BROKEN);
    assert!(error.message().contains("extra"));
}
