//! 来源解析顺序的用例（§7.1 的 `<spec>` 表 1–10 行，逐行对账；T2 的 ②）。

mod support;

use std::fs;
use std::path::PathBuf;

use cordis_plugin_store::lock::SourceKind;
use cordis_plugin_store::Home;
use cordis_wasm::WasmLimits;
use rscordis::error::{self, CliError};
use rscordis::index::{IndexLookup, LocalIndex};
use rscordis::resolve::{
    resolve_source, HostSettings, ResolutionRule, ResolveContext, ResolveRequest, ResolvedSource,
    WasmSettings,
};

/// 一个 home（临时目录）+ 当前目录 + 索引快照 + host.yaml 设置。
struct Fixture {
    temp: support::TempDir,
    home: Home,
    cwd: PathBuf,
    index: LocalIndex,
    host: HostSettings,
    ids: Vec<String>,
}

impl Fixture {
    fn new() -> Self {
        let temp = support::TempDir::new("resolve");
        let home_dir = temp.join("home");
        fs::create_dir_all(&home_dir).expect("create home");
        let cwd = temp.join("work");
        fs::create_dir_all(&cwd).expect("create cwd");
        let home = support::home_at(&home_dir);
        Self {
            temp,
            home,
            cwd,
            index: LocalIndex::empty(),
            host: HostSettings::default(),
            ids: Vec::new(),
        }
    }

    fn request<'a>(&self, spec: &'a str) -> ResolveRequest<'a> {
        ResolveRequest {
            spec,
            source: None,
            vendor: false,
            registry: None,
            offline: false,
        }
    }

    fn resolve(&self, request: &ResolveRequest<'_>) -> Result<ResolvedSource, CliError> {
        let context = ResolveContext {
            home: &self.home,
            cwd: &self.cwd,
            index: &self.index,
            host: &self.host,
        };
        resolve_source(request, &context)
    }

    /// 写一份 `index-sources.yaml` + 缓存文件，并重新读成索引快照。
    fn write_cache(&mut self, id: &str, json: &str) {
        self.ids.push(id.to_owned());
        let mut yaml = String::from("sources:\n");
        for id in &self.ids {
            yaml.push_str(&format!(
                "  - id: {id}\n    url: https://example.com/{id}/index.json\n    added_at: 2026-12-23T00:00:00Z\n"
            ));
        }
        fs::write(self.home.index_sources_yaml(), yaml).expect("write index-sources.yaml");
        let cache_dir = self.home.cache_indexes_dir();
        fs::create_dir_all(&cache_dir).expect("create cache dir");
        fs::write(cache_dir.join(format!("{id}.json")), json).expect("write cached index");
        self.index = LocalIndex::load(&self.home).expect("load local index");
    }

    /// 写一份 `host.yaml` 并重新读成设置。
    fn load_host(&mut self, yaml: &str) {
        fs::write(self.home.host_yaml(), yaml).expect("write host.yaml");
        self.host = HostSettings::load(&self.home).expect("load host.yaml");
    }
}

// 第 1 行：本地路径（按当前目录解析后存在；文件 = 单个 .wasm / 目录 = 插件目录）。

#[test]
fn row1_existing_local_path_wins_over_everything_else() {
    let mut fx = Fixture::new();
    let wasm = fx.cwd.join("plugin.wasm");
    fs::write(&wasm, b"x").expect("write local wasm");
    let dir = fx.cwd.join("plugin-dir");
    fs::create_dir_all(&dir).expect("create local dir");
    fx.write_cache(
        "casper-mars",
        r#"{"index_version":1,"plugins":[{"name":"plugin.wasm","versions":[{"version":"0.1.0","source":"ghcr.io/casper-mars/plugin.wasm:0.1.0"}]}]}"#,
    );
    fx.load_host("host_version: 1\nregistry:\n  default: ghcr.io/casper-mars\n");

    let mut req = fx.request("plugin.wasm");
    req.vendor = false;
    req.source = Some("ghcr.io/other/plugin.wasm:0.1.0");
    req.registry = Some("ghcr.io/private");
    let resolved = fx.resolve(&req).expect("local file");
    assert_eq!(resolved.kind, SourceKind::Local);
    assert_eq!(resolved.rule, ResolutionRule::LocalPath);
    assert_eq!(resolved.rule.row(), 1);
    assert_eq!(resolved.path.as_deref(), Some(wasm.as_path()));
    assert!(!resolved.offline);

    let resolved = fx.resolve(&fx.request("plugin-dir")).expect("local dir");
    assert_eq!(resolved.kind, SourceKind::Local);
    assert_eq!(resolved.rule, ResolutionRule::LocalPath);
    assert_eq!(resolved.path.as_deref(), Some(dir.as_path()));
}

// 第 2 行：file:<path>（判据就是前缀；第 3 / 4 行都排在它后面）。

#[test]
fn row2_file_scheme_prefix_is_local_without_existence_check() {
    let fx = Fixture::new();
    let mut req = fx.request("file:somewhere/missing.wasm");
    req.vendor = true;
    req.source = Some("ghcr.io/other/helloworld:0.1.0");
    let resolved = fx.resolve(&req).expect("file: prefix");
    assert_eq!(resolved.kind, SourceKind::Local);
    assert_eq!(resolved.rule, ResolutionRule::FileScheme);
    assert_eq!(resolved.rule.row(), 2);
    assert_eq!(resolved.path, Some(fx.cwd.join("somewhere/missing.wasm")));
    assert!(resolved.name.is_none(), "本地路径的名字要读清单才知道");
}

// 第 3 行：--vendor（<home>/vendor/<name>-<version>.wasm；第 3 行排在 --source 之前）。

#[test]
fn row3_vendor_flag_resolves_to_the_vendor_file() {
    let fx = Fixture::new();
    let mut req = fx.request("helloworld@0.1.0");
    req.vendor = true;
    req.source = Some("ghcr.io/other/helloworld:0.1.0");
    req.registry = Some("ghcr.io/private");
    let resolved = fx.resolve(&req).expect("vendor");
    assert_eq!(resolved.kind, SourceKind::Vendor);
    assert_eq!(resolved.rule, ResolutionRule::Vendor);
    assert_eq!(resolved.rule.row(), 3);
    assert_eq!(resolved.name.as_deref(), Some("helloworld"));
    assert_eq!(resolved.version.as_deref(), Some("0.1.0"));
    assert_eq!(
        resolved.path,
        Some(fx.home.vendor_dir().join("helloworld-0.1.0.wasm"))
    );
    assert!(resolved.reference.is_none());
}

#[test]
fn vendor_without_a_version_is_version_required_exit_2() {
    let fx = Fixture::new();
    let mut req = fx.request("helloworld");
    req.vendor = true;
    let error = fx.resolve(&req).expect_err("no version");
    assert_eq!(error.code(), error::VERSION_REQUIRED);
    assert_eq!(error.exit_code(), 2);
    assert!(
        error.message().contains("helloworld@"),
        "{}",
        error.message()
    );
}

// 第 4 行：--source <ref|path>（ref 形态 → registry，其余当本地路径；排在 ref 形态与索引之前）。

#[test]
fn row4_source_flag_accepts_a_ref_or_a_path() {
    let mut fx = Fixture::new();
    fx.write_cache(
        "casper-mars",
        r#"{"index_version":1,"plugins":[{"name":"helloworld","versions":[{"version":"0.1.0","source":"ghcr.io/casper-mars/helloworld:0.1.0"}]}]}"#,
    );

    let mut req = fx.request("helloworld@0.1.0");
    req.source = Some("ghcr.io/private/helloworld:0.1.0");
    let resolved = fx.resolve(&req).expect("--source ref");
    assert_eq!(resolved.kind, SourceKind::Registry);
    assert_eq!(resolved.rule, ResolutionRule::SourceFlag);
    assert_eq!(resolved.rule.row(), 4);
    assert_eq!(
        resolved.reference.as_deref(),
        Some("ghcr.io/private/helloworld:0.1.0"),
        "--source 优先于索引（第 4 行 < 第 6 行）与 --registry（第 4 行 < 第 7 行）"
    );

    let path = fx.temp.join("local.wasm");
    fs::write(&path, b"x").expect("write local wasm");
    let mut req = fx.request("helloworld@0.1.0");
    req.source = Some(path.to_str().expect("utf8 path"));
    let resolved = fx.resolve(&req).expect("--source path");
    assert_eq!(resolved.kind, SourceKind::Local);
    assert_eq!(resolved.rule, ResolutionRule::SourceFlag);
    assert_eq!(resolved.path, Some(path));
}

// 第 5 行：OCI ref 形态（含 / 且含 :，或 @sha256: 形态）。

#[test]
fn row5_oci_ref_shape_resolves_to_registry() {
    let mut fx = Fixture::new();
    fx.write_cache(
        "casper-mars",
        r#"{"index_version":1,"plugins":[{"name":"helloworld","versions":[{"version":"0.1.0","source":"ghcr.io/casper-mars/helloworld:0.1.0"}]}]}"#,
    );

    let resolved = fx
        .resolve(&fx.request("ghcr.io/casper-mars/helloworld:0.1.0"))
        .expect("oci ref");
    assert_eq!(resolved.kind, SourceKind::Registry);
    assert_eq!(resolved.rule, ResolutionRule::OciRef);
    assert_eq!(resolved.rule.row(), 5);
    assert_eq!(resolved.name.as_deref(), Some("helloworld"));
    assert_eq!(resolved.version.as_deref(), Some("0.1.0"));

    let digest_ref = format!("ghcr.io/casper-mars/helloworld@sha256:{}", "a".repeat(64));
    let resolved = fx.resolve(&fx.request(&digest_ref)).expect("digest ref");
    assert_eq!(resolved.rule, ResolutionRule::OciRef);
    assert_eq!(resolved.reference.as_deref(), Some(digest_ref.as_str()));
    assert_eq!(resolved.version, None, "@sha256: 形态没有 tag");
}

// 第 6 行：<name>@<version> + 索引命中（用条目的 source；第 6 行 < 第 7 行）。

#[test]
fn row6_index_hit_uses_the_entry_source() {
    let mut fx = Fixture::new();
    fx.write_cache(
        "casper-mars",
        r#"{"index_version":1,"plugins":[{"name":"helloworld","versions":[{"version":"0.1.0","source":"ghcr.io/casper-mars/helloworld:0.1.0"},{"version":"0.2.0","source":"ghcr.io/casper-mars/helloworld:0.2.0"}]}]}"#,
    );
    fx.load_host("host_version: 1\nregistry:\n  default: ghcr.io/other\n");

    let mut req = fx.request("helloworld@0.1.0");
    req.registry = Some("ghcr.io/private");
    let resolved = fx.resolve(&req).expect("index hit");
    assert_eq!(resolved.kind, SourceKind::Registry);
    assert_eq!(resolved.rule, ResolutionRule::IndexExact);
    assert_eq!(resolved.rule.row(), 6);
    assert_eq!(resolved.name.as_deref(), Some("helloworld"));
    assert_eq!(resolved.version.as_deref(), Some("0.1.0"));
    assert_eq!(
        resolved.reference.as_deref(),
        Some("ghcr.io/casper-mars/helloworld:0.1.0"),
        "用索引条目的 source，不是 --registry / host.yaml 拼出来的"
    );
}

// 第 7 行：<name>@<version> + --registry / host.yaml 的默认 registry 的 ref_template。

#[test]
fn row7_registry_flag_and_host_default_build_the_ref_from_the_template() {
    let mut fx = Fixture::new();
    // 索引里有 helloworld，但没有 0.9.9 这一版 → 第 6 行不命中，落到第 7 行。
    fx.write_cache(
        "casper-mars",
        r#"{"index_version":1,"plugins":[{"name":"helloworld","versions":[{"version":"0.1.0","source":"ghcr.io/casper-mars/helloworld:0.1.0"}]}]}"#,
    );

    // --registry 覆盖 host.yaml（host.yaml 还没写）。
    let mut req = fx.request("helloworld@0.9.9");
    req.registry = Some("ghcr.io/private");
    let resolved = fx.resolve(&req).expect("--registry");
    assert_eq!(resolved.kind, SourceKind::Registry);
    assert_eq!(resolved.rule, ResolutionRule::RegistryDefault);
    assert_eq!(resolved.rule.row(), 7);
    assert_eq!(
        resolved.reference.as_deref(),
        Some("ghcr.io/private/helloworld:0.9.9")
    );

    // host.yaml 的默认 registry。
    fx.load_host(
        "host_version: 1\nregistry:\n  default: ghcr.io/casper-mars\n  ref_template: \"{registry}/{name}:{version}\"\n",
    );
    let resolved = fx
        .resolve(&fx.request("helloworld@0.9.9"))
        .expect("host.yaml default");
    assert_eq!(resolved.rule, ResolutionRule::RegistryDefault);
    assert_eq!(
        resolved.reference.as_deref(),
        Some("ghcr.io/casper-mars/helloworld:0.9.9")
    );

    // --registry 仍然覆盖 host.yaml 的默认 registry。
    let mut req = fx.request("helloworld@0.9.9");
    req.registry = Some("registry.internal:5000/team");
    let resolved = fx.resolve(&req).expect("--registry overrides host.yaml");
    assert_eq!(
        resolved.reference.as_deref(),
        Some("registry.internal:5000/team/helloworld:0.9.9")
    );
}

// 第 8 行：<name>（无版本）+ 索引 → 最新稳定版本（无预发布）。

#[test]
fn row8_name_without_version_takes_the_latest_stable_from_the_index() {
    let mut fx = Fixture::new();
    fx.write_cache(
        "casper-mars",
        r#"{"index_version":1,"plugins":[{"name":"helloworld","versions":[{"version":"0.1.0","source":"ghcr.io/casper-mars/helloworld:0.1.0"},{"version":"0.3.0-rc.1","source":"ghcr.io/casper-mars/helloworld:0.3.0-rc.1"},{"version":"0.2.0","source":"ghcr.io/casper-mars/helloworld:0.2.0"}]}]}"#,
    );
    let resolved = fx
        .resolve(&fx.request("helloworld"))
        .expect("latest stable");
    assert_eq!(resolved.kind, SourceKind::Registry);
    assert_eq!(resolved.rule, ResolutionRule::IndexLatest);
    assert_eq!(resolved.rule.row(), 8);
    assert_eq!(resolved.version.as_deref(), Some("0.2.0"));
    assert_eq!(
        resolved.reference.as_deref(),
        Some("ghcr.io/casper-mars/helloworld:0.2.0"),
        "预发布 0.3.0-rc.1 不算「最新稳定」"
    );
}

// 第 9 行：<name>（无版本）但没索引 → plugin.version_required（退出 2）。

#[test]
fn row9_name_without_version_and_without_index_is_version_required_exit_2() {
    let fx = Fixture::new();
    let error = fx.resolve(&fx.request("helloworld")).expect_err("no index");
    assert_eq!(error.code(), error::VERSION_REQUIRED);
    assert_eq!(error.exit_code(), 2);
    let message = error.message();
    assert!(message.contains("helloworld@"), "{message}");
    assert!(message.contains("--source"), "{message}");
}

// 第 10 行：<name>@<version> 但没索引也没 --registry / --source → plugin.source_unresolved
// （退出 2，三条来源入口各一行）。

#[test]
fn row10_name_version_without_any_source_is_source_unresolved_exit_2() {
    let fx = Fixture::new();
    let error = fx
        .resolve(&fx.request("helloworld@0.1.0"))
        .expect_err("no source");
    assert_eq!(error.code(), error::SOURCE_UNRESOLVED);
    assert_eq!(error.exit_code(), 2);
    let message = error.message();
    let source_line = message
        .lines()
        .filter(|line| line.trim_start().starts_with("--source"))
        .count();
    let registry_line = message
        .lines()
        .filter(|line| line.trim_start().starts_with("--registry"))
        .count();
    let index_line = message
        .lines()
        .filter(|line| line.trim_start().starts_with("index"))
        .count();
    assert_eq!(source_line, 1, "三条来源入口各一行：{message}");
    assert_eq!(registry_line, 1, "三条来源入口各一行：{message}");
    assert_eq!(index_line, 1, "三条来源入口各一行：{message}");
}

// --offline：本地 / vendored 照旧，需要网络的那几行不尝试网络路径，直接 source_unreachable（退出 5）。

#[test]
fn offline_keeps_local_and_vendor_but_blocks_registry_paths() {
    let mut fx = Fixture::new();
    fx.write_cache(
        "casper-mars",
        r#"{"index_version":1,"plugins":[{"name":"helloworld","versions":[{"version":"0.1.0","source":"ghcr.io/casper-mars/helloworld:0.1.0"}]}]}"#,
    );

    // 本地路径：offline 标记位为 true，照旧解析。
    let wasm = fx.cwd.join("plugin.wasm");
    fs::write(&wasm, b"x").expect("write local wasm");
    let mut req = fx.request("plugin.wasm");
    req.offline = true;
    let resolved = fx.resolve(&req).expect("local under --offline");
    assert_eq!(resolved.kind, SourceKind::Local);
    assert!(resolved.offline, "结果要带 offline 标记位");

    // --vendor：本地形态，照旧解析。
    let mut req = fx.request("helloworld@0.1.0");
    req.vendor = true;
    req.offline = true;
    let resolved = fx.resolve(&req).expect("vendor under --offline");
    assert_eq!(resolved.kind, SourceKind::Vendor);
    assert!(resolved.offline);

    // 需要网络的：ref 形态 / --source <ref> / 索引命中 / --registry 都直接 5。
    let cases: Vec<(ResolveRequest<'static>, &str)> = vec![
        (
            ResolveRequest {
                spec: "ghcr.io/casper-mars/helloworld:0.1.0",
                source: None,
                vendor: false,
                registry: None,
                offline: true,
            },
            "ghcr.io/casper-mars/helloworld:0.1.0",
        ),
        (
            ResolveRequest {
                spec: "helloworld@0.1.0",
                source: Some("ghcr.io/private/helloworld:0.1.0"),
                vendor: false,
                registry: None,
                offline: true,
            },
            "ghcr.io/private/helloworld:0.1.0",
        ),
        (
            ResolveRequest {
                spec: "helloworld@0.1.0",
                source: None,
                vendor: false,
                registry: None,
                offline: true,
            },
            "ghcr.io/casper-mars/helloworld:0.1.0",
        ),
        (
            ResolveRequest {
                spec: "helloworld@0.9.9",
                source: None,
                vendor: false,
                registry: Some("ghcr.io/private"),
                offline: true,
            },
            "ghcr.io/private/helloworld:0.9.9",
        ),
    ];
    for (request, expected_ref) in cases {
        let error = fx
            .resolve(&request)
            .expect_err("registry path under --offline");
        assert_eq!(error.code(), error::SOURCE_UNREACHABLE, "{expected_ref}");
        assert_eq!(error.exit_code(), 5);
        assert!(
            error.message().contains(expected_ref),
            "{}",
            error.message()
        );
        assert!(error.message().contains("--offline"), "{}", error.message());
    }
}

// 不合法的 <spec> 是 plugin.usage（退出 2，带正确用法一行）。

#[test]
fn invalid_spec_is_usage_exit_2() {
    let fx = Fixture::new();
    for spec in [
        "hello world",
        "@0.1.0",
        "helloworld@",
        "helloworld@not-semver",
    ] {
        let error = fx.resolve(&fx.request(spec)).expect_err("invalid spec");
        assert_eq!(error.code(), error::USAGE, "{spec}");
        assert_eq!(error.exit_code(), 2);
        assert!(
            error
                .message()
                .contains("usage: rscordis plugin add <spec>"),
            "{spec} → {}",
            error.message()
        );
    }
}

// 本地索引数据面：<home>/index-sources.yaml + <home>/cache/indexes/<id>.json，坏内容当没有命中。

#[test]
fn local_index_reads_index_sources_and_cached_json() {
    let mut fx = Fixture::new();
    fx.write_cache(
        "casper-mars",
        r#"{"index_version":1,"name":"casper-mars","unknown_field":true,"plugins":[{"name":"helloworld","description":"demo","versions":[{"version":"0.1.0","source":"ghcr.io/casper-mars/helloworld:0.1.0","digest":"sha256:00"}]},{"bad":true}]}"#,
    );
    let plugin = fx.index.lookup("helloworld").expect("hit");
    assert_eq!(plugin.versions.len(), 1);
    assert_eq!(
        plugin.version("0.1.0").expect("exact").source,
        "ghcr.io/casper-mars/helloworld:0.1.0"
    );
    assert!(fx.index.lookup("unknown").is_none());
    assert!(plugin.version("0.9.9").is_none());
}

#[test]
fn local_index_skips_missing_cache_and_reports_broken_cache() {
    let mut fx = Fixture::new();
    // 没有 index-sources.yaml：空索引。
    assert!(fx.index.lookup("helloworld").is_none());
    assert!(LocalIndex::load(&fx.home)
        .expect("no sources file is not an error")
        .lookup("helloworld")
        .is_none());

    // 配了一个源但还没缓存：跳过、不算错。
    fs::write(
        fx.home.index_sources_yaml(),
        "sources:\n  - id: casper-mars\n    url: https://example.com/casper-mars/index.json\n",
    )
    .expect("write index-sources.yaml");
    let index = LocalIndex::load(&fx.home).expect("missing cache is not an error");
    assert!(index.lookup("helloworld").is_none());

    // 缓存文件在但 index_version 不支持：Err 带路径与具体原因（不吞成「无命中」；定码归 T8）。
    fs::create_dir_all(fx.home.cache_indexes_dir()).expect("create cache dir");
    let cache = fx.home.cache_indexes_dir().join("casper-mars.json");
    fs::write(
        &cache,
        r#"{"index_version":2,"plugins":[{"name":"helloworld","versions":[{"version":"0.1.0","source":"ghcr.io/x/helloworld:0.1.0"}]}]}"#,
    )
    .expect("write cache");
    let error = LocalIndex::load(&fx.home).expect_err("unsupported index_version");
    assert!(
        error.path().ends_with("casper-mars.json"),
        "{}",
        error.path()
    );
    assert!(
        error.reason().contains("index_version 2 is not supported"),
        "{}",
        error.reason()
    );

    // 坏 JSON：Err 带原因。
    fs::write(&cache, "not json at all").expect("rewrite cache");
    let error = LocalIndex::load(&fx.home).expect_err("bad json");
    assert!(
        error.reason().contains("invalid JSON"),
        "{}",
        error.reason()
    );

    // 坏的 index-sources.yaml：Err 带文件与原因。
    fs::write(fx.home.index_sources_yaml(), "sources: 3\n").expect("rewrite sources");
    let error = LocalIndex::load(&fx.home).expect_err("bad sources yaml");
    assert!(
        error.path().ends_with("index-sources.yaml"),
        "{}",
        error.path()
    );

    // 修好之后，同一个名字在第二个索引源里也命中：按 index-sources 的顺序，先配的源赢。
    fx.write_cache(
        "casper-mars",
        r#"{"index_version":1,"plugins":[{"name":"helloworld","versions":[{"version":"0.1.0","source":"ghcr.io/casper-mars/helloworld:0.1.0"}]}]}"#,
    );
    fx.write_cache(
        "other",
        r#"{"index_version":1,"plugins":[{"name":"helloworld","versions":[{"version":"0.1.0","source":"ghcr.io/other/helloworld:0.1.0"}]}]}"#,
    );
    let resolved = fx
        .resolve(&fx.request("helloworld@0.1.0"))
        .expect("index hit");
    assert_eq!(resolved.rule, ResolutionRule::IndexExact);
    assert_eq!(
        resolved.reference.as_deref(),
        Some("ghcr.io/casper-mars/helloworld:0.1.0"),
        "先配的索引源赢"
    );
}

#[test]
fn host_yaml_problems_are_plugin_usage_exit_2() {
    let fx = Fixture::new();
    let cases: Vec<(&str, &str)> = vec![
        ("registry: [unclosed\n", "invalid yaml"),
        ("registry: 3\n", "registry: expected a mapping"),
        (
            "registry:\n  default: 5\n",
            "registry.default: expected a string",
        ),
        (
            "registry:\n  ref_template: 7\n",
            "registry.ref_template: expected a string",
        ),
        (
            "registry:\n  ref_template: \"\"\n",
            "registry.ref_template: must not be empty",
        ),
    ];
    for (yaml, needle) in cases {
        fs::write(fx.home.host_yaml(), yaml).expect("write host.yaml");
        let error = HostSettings::load(&fx.home).expect_err("broken host.yaml");
        assert_eq!(error.code(), error::USAGE, "{needle}");
        assert_eq!(error.exit_code(), 2, "{needle}");
        let message = error.message();
        assert!(message.contains("host.yaml"), "{needle} → {message}");
        assert!(message.contains(needle), "{needle} → {message}");
        assert!(message.contains("usage: rscordis"), "{needle} → {message}");
    }

    // 缺 host.yaml = 默认设置（不是错）。
    fs::remove_file(fx.home.host_yaml()).expect("remove host.yaml");
    let settings = HostSettings::load(&fx.home).expect("missing host.yaml is default");
    assert_eq!(settings, HostSettings::default());
}

/// `host.yaml` 的 `wasm` 段（§6.5，T3 的宿主接线消费）：缺省值、写了按写的来、写坏 `plugin.usage`（退出 2）。
#[test]
fn host_yaml_wasm_section_defaults_and_problems() {
    let fx = Fixture::new();
    // 只有 registry 段：wasm 段整块缺省（限额默认 + auto_tick_ms = 5）。
    fs::write(
        fx.home.host_yaml(),
        "registry:\n  default: ghcr.io/casper-mars\n",
    )
    .expect("write host.yaml");
    let settings = HostSettings::load(&fx.home).expect("host.yaml without wasm");
    assert_eq!(settings.wasm, WasmSettings::default());
    assert_eq!(settings.wasm.auto_tick_ms, 5);
    assert_eq!(settings.wasm.limits, WasmLimits::default());

    // 写了字段：按写的来；没写的字段用默认。
    fs::write(
        fx.home.host_yaml(),
        "wasm:\n  limits:\n    fuel: 1000\n    max_instances: 3\n  auto_tick_ms: 7\n",
    )
    .expect("write host.yaml");
    let settings = HostSettings::load(&fx.home).expect("host.yaml with wasm");
    assert_eq!(settings.wasm.limits.fuel, 1000);
    assert_eq!(settings.wasm.limits.max_instances, 3);
    assert_eq!(settings.wasm.limits.time_ms, WasmLimits::default().time_ms);
    assert_eq!(settings.wasm.auto_tick_ms, 7);

    // 写坏：类型不对 / 未知键 / 值是 0 → plugin.usage（退出 2）。
    let cases: Vec<(&str, &str)> = vec![
        ("wasm: 3\n", "wasm: expected a mapping"),
        ("wasm:\n  unknown: 1\n", "wasm: unknown key"),
        ("wasm:\n  limits: 3\n", "wasm.limits: expected a mapping"),
        (
            "wasm:\n  limits:\n    fuel: lots\n",
            "wasm.limits.fuel: expected an integer",
        ),
        (
            "wasm:\n  limits:\n    fuel: -1\n",
            "wasm.limits.fuel: must not be negative",
        ),
        (
            "wasm:\n  limits:\n    nope: 1\n",
            "wasm.limits: unknown key",
        ),
        (
            "wasm:\n  auto_tick_ms: 0\n",
            "wasm.auto_tick_ms: must be greater than 0",
        ),
        (
            "wasm:\n  auto_tick_ms: soon\n",
            "wasm.auto_tick_ms: expected an integer",
        ),
    ];
    for (yaml, needle) in cases {
        fs::write(fx.home.host_yaml(), yaml).expect("write host.yaml");
        let error = HostSettings::load(&fx.home).expect_err("broken host.yaml");
        assert_eq!(error.code(), error::USAGE, "{needle}");
        assert_eq!(error.exit_code(), 2, "{needle}");
        assert!(
            error.message().contains(needle),
            "{needle} → {}",
            error.message()
        );
    }
}

#[test]
fn resolved_source_converts_to_the_lock_source_shape() {
    let mut fx = Fixture::new();
    fx.load_host("host_version: 1\nregistry:\n  default: ghcr.io/casper-mars\n");

    let registry = fx
        .resolve(&fx.request("ghcr.io/casper-mars/helloworld:0.1.0"))
        .expect("ref");
    let source = registry.to_store_source().expect("registry source");
    assert_eq!(source.kind, SourceKind::Registry);
    assert_eq!(
        source.reference.as_deref(),
        Some("ghcr.io/casper-mars/helloworld:0.1.0")
    );

    let mut req = fx.request("helloworld@0.1.0");
    req.vendor = true;
    let vendor = fx.resolve(&req).expect("vendor");
    let source = vendor.to_store_source().expect("vendor source");
    assert_eq!(source.kind, SourceKind::Vendor);
    assert_eq!(source.vendor.as_deref(), Some("helloworld-0.1.0.wasm"));

    let wasm = fx.cwd.join("plugin.wasm");
    fs::write(&wasm, b"x").expect("write local wasm");
    let local = fx.resolve(&fx.request("plugin.wasm")).expect("local");
    let source = local.to_store_source().expect("local source");
    assert_eq!(source.kind, SourceKind::Local);
    assert_eq!(source.path, Some(wasm.display().to_string()));
}
