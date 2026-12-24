//! 索引数据面的用例（M5 §6.4）：`index.json` v1 的容错解析、`index-sources.yaml` 的读取、缓存读取。
//!
//! 这份实现是**唯一一份**（拆解计划 §4 第 2 条）：`rscordis` 只消费它；`plugin.index_invalid` 等码的
//! 选码与上报归 CLI 层（T8），这里断的是「失败时带具体原因」。

mod support;

use std::fs;
use std::time::{Duration, SystemTime};

use cordis_plugin_store::index::{
    cached_index_age_seconds, cached_index_path, load_cached_index, load_index_sources,
    parse_index, parse_index_sources, render_index_sources, valid_source_id, write_cached_index,
    write_index_sources, Index, IndexPlugin, IndexSource, IndexVersion, CACHE_STALE_AFTER_SECONDS,
    INDEX_VERSION, MAX_INDEX_BYTES, MAX_INDEX_PLUGINS,
};
use cordis_plugin_store::Home;

use support::TempDir;

fn home_in(temp: &TempDir) -> Home {
    Home::resolve(Some(temp.path()), None, None, temp.path()).expect("resolve home")
}

const BASIC: &str = r#"{
  "index_version": 1,
  "name": "casper-mars",
  "plugins": [
    {
      "name": "helloworld",
      "description": "示例插件",
      "versions": [
        {
          "version": "0.1.0",
          "source": "ghcr.io/casper-mars/helloworld:0.1.0",
          "digest": "sha256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
          "api": ">=0.1.0 <0.2.0",
          "capabilities": ["log", "effect"],
          "published_at": "2026-12-23T00:00:00Z"
        },
        {"version": "0.2.0", "source": "ghcr.io/casper-mars/helloworld:0.2.0"},
        {"version": "0.3.0-rc.1", "source": "ghcr.io/casper-mars/helloworld:0.3.0-rc.1"}
      ]
    }
  ]
}"#;

#[test]
fn parse_index_reads_the_v1_shape() {
    let parsed = parse_index(BASIC, "index.json").expect("valid index");
    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    assert_eq!(parsed.index.name.as_deref(), Some("casper-mars"));
    let plugin = parsed.index.plugin("helloworld").expect("plugin");
    assert_eq!(plugin.description.as_deref(), Some("示例插件"));
    assert_eq!(plugin.versions.len(), 3);
    let first = plugin.version("0.1.0").expect("exact version");
    assert_eq!(first.source, "ghcr.io/casper-mars/helloworld:0.1.0");
    assert_eq!(
        first.digest.as_deref(),
        Some("sha256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff")
    );
    assert_eq!(first.api.as_deref(), Some(">=0.1.0 <0.2.0"));
    assert_eq!(first.capabilities, vec!["log", "effect"]);
    assert_eq!(first.published_at.as_deref(), Some("2026-12-23T00:00:00Z"));
    let minimal = plugin.version("0.2.0").expect("minimal version");
    assert_eq!(minimal.digest, None);
    assert_eq!(minimal.api, None);
    assert!(minimal.capabilities.is_empty());
    assert_eq!(parsed.index.plugin("missing"), None);
    assert_eq!(plugin.version("9.9.9"), None);
}

#[test]
fn latest_stable_skips_prereleases_and_orders_by_semver() {
    let plugin = IndexPlugin {
        name: "helloworld".to_owned(),
        description: None,
        versions: vec![
            IndexVersion {
                version: "0.9.0".to_owned(),
                source: "ghcr.io/x/helloworld:0.9.0".to_owned(),
                digest: None,
                api: None,
                capabilities: Vec::new(),
                published_at: None,
            },
            IndexVersion {
                version: "0.10.0".to_owned(),
                source: "ghcr.io/x/helloworld:0.10.0".to_owned(),
                digest: None,
                api: None,
                capabilities: Vec::new(),
                published_at: None,
            },
            IndexVersion {
                version: "0.11.0-rc.1".to_owned(),
                source: "ghcr.io/x/helloworld:0.11.0-rc.1".to_owned(),
                digest: None,
                api: None,
                capabilities: Vec::new(),
                published_at: None,
            },
        ],
    };
    assert_eq!(plugin.latest_stable().expect("stable").version, "0.10.0");

    let prerelease_only = IndexPlugin {
        name: "only-pre".to_owned(),
        versions: vec![IndexVersion {
            version: "1.0.0-beta.1".to_owned(),
            source: "ghcr.io/x/only-pre:1.0.0-beta.1".to_owned(),
            digest: None,
            api: None,
            capabilities: Vec::new(),
            published_at: None,
        }],
        description: None,
    };
    assert_eq!(prerelease_only.latest_stable(), None);

    let empty = Index::from_plugins(vec![plugin]);
    assert!(empty.plugin("helloworld").is_some());
    assert!(Index::empty().plugins.is_empty());
    assert_eq!(INDEX_VERSION, 1);
}

#[test]
fn parse_index_ignores_unknown_fields_and_skips_bad_entries_with_warnings() {
    let source = r#"{
      "index_version": 1,
      "name": 7,
      "future_field": true,
      "plugins": [
        "not an object",
        {"name": "bad name!", "versions": [{"version": "0.1.0", "source": "ghcr.io/x/y:0.1.0"}]},
        {"name": "no-versions"},
        {"name": "helloworld", "extra": 1, "versions": [
          {"version": "0.1.0", "source": "ghcr.io/x/helloworld:0.1.0", "future": "x"},
          {"version": "not-semver", "source": "ghcr.io/x/helloworld:bad"},
          {"version": "0.2.0"},
          {"version": "0.3.0", "source": ""},
          {"version": "0.1.0", "source": "ghcr.io/x/helloworld:duplicate"},
          {"version": "0.4.0", "source": "ghcr.io/x/helloworld:0.4.0", "capabilities": "log", "digest": 5}
        ]}
      ]
    }"#;
    let parsed = parse_index(source, "index.json").expect("tolerant parse");
    assert_eq!(parsed.index.name, None, "非字符串 name 忽略并记 warning");
    let plugin = parsed.index.plugin("helloworld").expect("good plugin");
    // 0.1.0 保留第一条；0.4.0 的 capabilities / digest 类型不对 → 忽略字段但保留条目。
    let versions: Vec<&str> = plugin
        .versions
        .iter()
        .map(|entry| entry.version.as_str())
        .collect();
    assert_eq!(versions, vec!["0.1.0", "0.4.0"]);
    assert_eq!(
        plugin.version("0.1.0").expect("first wins").source,
        "ghcr.io/x/helloworld:0.1.0"
    );
    let last = plugin
        .version("0.4.0")
        .expect("kept with ignored optional fields");
    assert!(last.capabilities.is_empty());
    assert_eq!(last.digest, None);
    assert_eq!(parsed.index.plugin("bad name!"), None);
    assert_eq!(parsed.index.plugin("no-versions"), None);
    let warnings = parsed.warnings.join("\n");
    for needle in [
        "unknown top-level field `future_field`",
        "`name`: expected a string",
        "plugins[0]: expected an object",
        "invalid plugin name `bad name!`",
        "missing required field `versions`",
        "unknown field `extra`",
        "unknown field `future`",
        "not a semver version `not-semver`",
        "missing required string field `source`",
        "`source` must not be empty",
        "duplicate version `0.1.0` skipped",
        "`capabilities` must be an array",
        "`digest` must be a string",
    ] {
        assert!(
            warnings.contains(needle),
            "warning 缺 `{needle}`：\n{warnings}"
        );
    }
}

#[test]
fn parse_index_rejects_whole_file_problems_with_a_reason() {
    let cases: Vec<(&str, &str)> = vec![
        ("not json at all", "invalid JSON"),
        ("[]", "top-level value must be an object"),
        (
            r#"{"plugins": []}"#,
            "missing required field `index_version`",
        ),
        (
            r#"{"index_version": 2, "plugins": []}"#,
            "index_version 2 is not supported",
        ),
        (
            r#"{"index_version": "1", "plugins": []}"#,
            "index_version must be an integer",
        ),
        (
            r#"{"index_version": 1}"#,
            "missing required field `plugins`",
        ),
        (
            r#"{"index_version": 1, "plugins": {}}"#,
            "`plugins` must be an array",
        ),
    ];
    for (source, needle) in cases {
        let error = parse_index(source, "cache/index.json").expect_err("whole file is invalid");
        assert_eq!(error.path(), "cache/index.json");
        assert!(
            error.reason().contains(needle),
            "{needle} → {}",
            error.reason()
        );
        assert!(
            error.to_string().starts_with("cache/index.json: "),
            "{error}"
        );
    }
}

#[test]
fn parse_index_rejects_oversized_files_and_too_many_plugins() {
    let huge = format!(
        "{}{}",
        r#"{"index_version":1,"plugins":[],"pad":""#,
        "a".repeat(MAX_INDEX_BYTES)
    );
    let error = parse_index(&huge, "index.json").expect_err("over the 8 MiB limit");
    assert!(error.reason().contains("over the"), "{}", error.reason());

    let mut source = String::from(r#"{"index_version":1,"plugins":["#);
    for position in 0..=MAX_INDEX_PLUGINS {
        if position > 0 {
            source.push(',');
        }
        source.push_str(r#"{"name":"p","versions":[]}"#);
    }
    source.push_str("]}");
    let error = parse_index(&source, "index.json").expect_err("over the plugin limit");
    assert!(
        error.reason().contains("plugin limit"),
        "{}",
        error.reason()
    );
}

#[test]
fn parse_index_sources_reads_ids_and_urls() {
    let yaml = "sources:\n  - id: casper-mars\n    url: https://example.com/cordis/index.json\n    added_at: 2026-12-23T00:00:00Z\n  - id: local\n    url: file:///tmp/index.json\n";
    let sources = parse_index_sources(yaml, "index-sources.yaml").expect("valid sources");
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].id, "casper-mars");
    assert_eq!(sources[0].url, "https://example.com/cordis/index.json");
    assert_eq!(sources[0].added_at.as_deref(), Some("2026-12-23T00:00:00Z"));
    assert_eq!(sources[1].id, "local");
    assert_eq!(sources[1].added_at, None);

    // 空文件 / 只有注释 = 空表。
    assert!(parse_index_sources("", "index-sources.yaml")
        .expect("empty")
        .is_empty());
    assert!(parse_index_sources("# nothing yet\n", "index-sources.yaml")
        .expect("comment only")
        .is_empty());
}

#[test]
fn parse_index_sources_rejects_broken_shape_with_position_or_id() {
    let cases: Vec<(&str, &str)> = vec![
        ("sources: [unclosed\n", "invalid yaml"),
        ("id: x\n", "missing required field `sources`"),
        ("sources: 3\n", "`sources` must be an array"),
        (
            "sources:\n  - not-a-mapping\n",
            "sources[0]: expected a mapping",
        ),
        (
            "sources:\n  - url: https://example.com/i.json\n",
            "sources[0]: missing required field `id`",
        ),
        (
            "sources:\n  - id: 3\n    url: https://example.com/i.json\n",
            "sources[0].id: expected a string",
        ),
        (
            "sources:\n  - id: a/b\n    url: https://example.com/i.json\n",
            "is not a valid source id",
        ),
        (
            "sources:\n  - id: ..\n    url: https://example.com/i.json\n",
            "is not a valid source id",
        ),
        (
            "sources:\n  - id: x\n",
            "sources[0]: missing required field `url`",
        ),
        (
            "sources:\n  - id: x\n    url: \"\"\n",
            "sources[0].url: must not be empty",
        ),
        (
            "sources:\n  - id: x\n    url: 7\n",
            "sources[0].url: expected a string",
        ),
        (
            "sources:\n  - id: x\n    url: u\n    added_at: 7\n",
            "sources[0].added_at: expected a string",
        ),
        (
            "sources:\n  - id: x\n    url: a\n  - id: x\n    url: b\n",
            "duplicate source id `x`",
        ),
    ];
    for (yaml, needle) in cases {
        let error = parse_index_sources(yaml, "index-sources.yaml").expect_err("broken sources");
        assert!(
            error.reason().contains(needle),
            "{needle} → {}",
            error.reason()
        );
    }
    assert!(valid_source_id("casper-mars"));
    assert!(valid_source_id("a.b_c-1"));
    assert!(!valid_source_id(""));
    assert!(!valid_source_id("."));
    assert!(!valid_source_id(".."));
    assert!(!valid_source_id("a/b"));
    assert!(!valid_source_id("a:b"));
    assert!(!valid_source_id(&"a".repeat(65)));
}

#[test]
fn loaders_read_from_the_home_and_report_concrete_reasons() {
    let temp = TempDir::new("store-index");
    let home = home_in(&temp);

    // 缺 index-sources.yaml = 空表；缺缓存 = 没有缓存（不算错）。
    assert!(load_index_sources(&home)
        .expect("missing sources file")
        .is_empty());
    assert_eq!(
        load_cached_index(&home, "casper-mars").expect("missing cache"),
        None
    );
    assert_eq!(
        cached_index_path(&home, "casper-mars"),
        home.cache_indexes_dir().join("casper-mars.json")
    );

    // 写一份索引源 + 缓存，两个都读得到。
    fs::write(
        home.index_sources_yaml(),
        "sources:\n  - id: casper-mars\n    url: https://example.com/cordis/index.json\n",
    )
    .expect("write index-sources.yaml");
    let sources = load_index_sources(&home).expect("sources");
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].id, "casper-mars");
    fs::create_dir_all(home.cache_indexes_dir()).expect("create cache dir");
    fs::write(cached_index_path(&home, "casper-mars"), BASIC).expect("write cached index");
    let cached = load_cached_index(&home, "casper-mars")
        .expect("read cached index")
        .expect("cache exists");
    assert_eq!(
        cached
            .index
            .plugin("helloworld")
            .expect("plugin")
            .versions
            .len(),
        3
    );

    // 坏的 index-sources.yaml → Err 带文件与原因（不吞）。
    fs::write(home.index_sources_yaml(), "sources: 3\n").expect("rewrite sources");
    let error = load_index_sources(&home).expect_err("broken sources");
    assert!(
        error.path().ends_with("index-sources.yaml"),
        "{}",
        error.path()
    );
    assert!(
        error.reason().contains("`sources` must be an array"),
        "{}",
        error.reason()
    );

    // 坏的缓存文件 → Err 带文件与原因（比如 index_version 不支持）。
    fs::write(
        cached_index_path(&home, "casper-mars"),
        r#"{"index_version": 9, "plugins": []}"#,
    )
    .expect("rewrite cache");
    let error = load_cached_index(&home, "casper-mars").expect_err("unsupported index_version");
    assert!(
        error.path().ends_with("casper-mars.json"),
        "{}",
        error.path()
    );
    assert!(
        error.reason().contains("index_version 9 is not supported"),
        "{}",
        error.reason()
    );
}

#[test]
fn render_index_sources_round_trips_through_parse() {
    let sources = vec![
        IndexSource {
            id: "casper-mars".to_owned(),
            url: "https://example.com/cordis/index.json".to_owned(),
            added_at: Some("2026-12-23T00:00:00Z".to_owned()),
        },
        IndexSource {
            id: "local".to_owned(),
            url: "file:///tmp/index.json".to_owned(),
            added_at: None,
        },
        IndexSource {
            id: "weird-url".to_owned(),
            url: "https://example.com/a b#c: d.json".to_owned(),
            added_at: None,
        },
    ];
    let text = render_index_sources(&sources);
    let parsed = parse_index_sources(&text, "index-sources.yaml").expect("round trip");
    assert_eq!(parsed, sources, "text: {text}");

    // 空表写 `sources: []` 且能读回空表（删最后一个源后的形态，§6.4）。
    let empty = render_index_sources(&[]);
    // emitter 的键也带单引号（`'sources': []`）：断形状而不是断字面量写法。
    assert!(empty.contains("sources") && empty.contains("[]"), "{empty}");
    assert!(parse_index_sources(&empty, "index-sources.yaml")
        .expect("empty round trip")
        .is_empty());
}

#[test]
fn write_index_sources_and_write_cached_index_land_in_the_home() {
    let temp = TempDir::new("store-index-write");
    let home = home_in(&temp);
    let sources = vec![IndexSource {
        id: "casper-mars".to_owned(),
        url: "https://example.com/cordis/index.json".to_owned(),
        added_at: Some("2026-12-23T00:00:00Z".to_owned()),
    }];
    write_index_sources(&home, &sources).expect("write index-sources.yaml");
    assert_eq!(
        load_index_sources(&home).expect("reload"),
        sources,
        "写出去的东西要能原样读回来"
    );

    // 缓存写入：`cache_indexes_dir` 不存在时顺手建目录。
    write_cached_index(&home, "casper-mars", BASIC).expect("write cache");
    let cached = load_cached_index(&home, "casper-mars")
        .expect("read cache")
        .expect("cache exists");
    assert_eq!(
        cached
            .index
            .plugin("helloworld")
            .expect("plugin")
            .versions
            .len(),
        3
    );
    assert_eq!(
        fs::read_to_string(cached_index_path(&home, "casper-mars")).expect("cache file"),
        BASIC
    );

    // 不合法的 id 不写文件（缓存文件名的一个路径段）。
    let error = write_cached_index(&home, "../escape", BASIC).expect_err("invalid id");
    assert_eq!(error.code(), "plugin.internal");
    assert!(
        !home.root().join("cache").join("escape.json").exists(),
        "不合法 id 不该写出文件"
    );
}

#[test]
fn cached_index_age_seconds_reports_missing_fresh_and_stale_caches() {
    let temp = TempDir::new("store-index-age");
    let home = home_in(&temp);

    // 还没缓存：None（不是错）。
    assert_eq!(
        cached_index_age_seconds(&home, "casper-mars").expect("missing cache"),
        None
    );

    write_cached_index(&home, "casper-mars", BASIC).expect("write cache");
    let fresh = cached_index_age_seconds(&home, "casper-mars")
        .expect("fresh cache")
        .expect("cache exists");
    assert!(
        fresh < CACHE_STALE_AFTER_SECONDS,
        "刚写的缓存不该算陈旧：{fresh}"
    );

    // 把 mtime 拨回 8 天前：年龄超过 7 天（CACHE_STALE_AFTER_SECONDS）。
    let path = cached_index_path(&home, "casper-mars");
    let file = fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open cache for mtime");
    file.set_modified(SystemTime::now() - Duration::from_secs(CACHE_STALE_AFTER_SECONDS + 86_400))
        .expect("set mtime");
    drop(file);
    let stale = cached_index_age_seconds(&home, "casper-mars")
        .expect("stale cache")
        .expect("cache exists");
    assert!(
        stale > CACHE_STALE_AFTER_SECONDS,
        "拨回 8 天前的缓存应该超过 7 天阈值：{stale}"
    );
}
