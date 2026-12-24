//! 索引与检索（T8 / M5 方案 §6.4、§8.7、§5.7；验收 18）：索引容错、`index add/remove/list` 与缓存、
//! `search` / `info`（人读 + `--json`）、缓存陈旧与 `--offline`、索引 `digest` 只做预检、
//! 坏索引文件的 `plugin.index_invalid` / `plugin.index_unreachable` 报码。
//!
//! **不连外网**：索引源一律用 `file://` / 本地路径，或在测试里起一个 127.0.0.1 的最小 HTTP server
//! （`TinyServer`，测 `http://` + `--insecure-http` 与 `--offline` 的「一次请求都不发」）。

mod support;

use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use cordis_plugin_store::{
    cached_index_path, load_index_sources, sha256_digest, valid_source_id, Entries, Home, Lock,
    MAX_INDEX_BYTES, MAX_INDEX_PLUGINS,
};
use serde_json::json;

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

/// 一个空 home（`--home <临时目录>/home`，不建任何文件）。
fn fresh_home(label: &str) -> (support::TempDir, Home) {
    let temp = support::TempDir::new(label);
    let home_dir = temp.join("home");
    let home = support::home_at(&home_dir);
    (temp, home)
}

/// 本地索引文件的 `file://` URL。
fn file_url(path: &Path) -> String {
    format!("file://{}", path.display())
}

/// 一份 `index-sources.yaml` 正文（一个源；`added_at` 固定）。
fn source_yaml(id: &str, url: &str) -> String {
    format!("sources:\n  - id: {id}\n    url: {url}\n    added_at: 2026-12-23T00:00:00Z\n")
}

/// 直接写 `index-sources.yaml` / 缓存（模拟已有配置；`index add` 自己写的路径另有用例）。
fn write_home_sources(home: &Home, yaml: &str) {
    fs::create_dir_all(home.root()).expect("create home dir");
    fs::write(home.index_sources_yaml(), yaml).expect("write index-sources.yaml");
}

fn write_cache(home: &Home, id: &str, contents: &str) {
    fs::create_dir_all(home.cache_indexes_dir()).expect("create cache dir");
    fs::write(cached_index_path(home, id), contents).expect("write cached index");
}

/// 把缓存文件的 mtime 拨回 `seconds` 秒前（造「超过 7 天」的陈旧缓存）。
fn age_cache(home: &Home, id: &str, seconds: u64) {
    let path = cached_index_path(home, id);
    let file = fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open cache for mtime");
    file.set_modified(SystemTime::now() - Duration::from_secs(seconds))
        .expect("set cache mtime");
}

/// 一份合法索引：`helloworld`（描述里有 `示例插件`，两个版本）+ `other`（描述里带 `HELLOWORLD`）。
fn helloworld_index() -> String {
    r#"{
      "index_version": 1,
      "name": "casper-mars",
      "plugins": [
        {
          "name": "helloworld",
          "description": "示例插件：启动时打一行 helloworld",
          "versions": [
            {
              "version": "0.1.0",
              "source": "ghcr.io/casper-mars/helloworld:0.1.0",
              "digest": "sha256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
              "api": ">=0.1.0 <0.2.0",
              "capabilities": ["log", "effect"],
              "published_at": "2026-12-23T00:00:00Z"
            },
            {
              "version": "0.2.0",
              "source": "ghcr.io/casper-mars/helloworld:0.2.0",
              "api": ">=0.1.0 <0.2.0",
              "capabilities": ["log"]
            }
          ]
        },
        {
          "name": "other",
          "description": "a tool that mentions HELLOWORLD in its description",
          "versions": [
            {"version": "1.0.0", "source": "ghcr.io/casper-mars/other:1.0.0"}
          ]
        }
      ]
    }"#
    .to_owned()
}

/// 127.0.0.1 上的最小 HTTP server（只回一份固定正文；记请求次数）：测 `http://` 与「离线不发请求」。
struct TinyServer {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
}

impl TinyServer {
    fn start(body: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("local addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_thread = Arc::clone(&hits);
        let body = Arc::new(body);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                hits_thread.fetch_add(1, Ordering::SeqCst);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Both);
            }
        });
        Self { addr, hits }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

// ---------------------------------------------------------------------------
// ② index add / list / remove 与缓存
// ---------------------------------------------------------------------------

#[test]
fn index_add_fills_cache_and_list_and_remove_work_human_and_json() {
    let (temp, home) = fresh_home("index-add-list-remove");
    let index_path = temp.join("index.json");
    fs::write(&index_path, helloworld_index()).expect("write index");
    let url = file_url(&index_path);

    // add（人读）：退出 0，stderr 报加了源与缓存，stdout 空（人读走 stderr）。
    let added = support::run_cli(&home, &["plugin", "index", "add", &url, "--name", "main"]);
    assert_eq!(added.code, 0, "stderr: {}", added.stderr);
    assert!(
        added.stderr.contains("added index source `main`"),
        "{}",
        added.stderr
    );
    assert!(added.stderr.contains("cache:"), "{}", added.stderr);
    assert!(added.stdout.is_empty(), "stdout: {}", added.stdout);

    // 源写进 index-sources.yaml；缓存落在 cache/indexes/main.json（内容 = 抓到的原文）。
    let sources = load_index_sources(&home).expect("sources parse");
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].id, "main");
    assert_eq!(sources[0].url, url);
    let added_at = sources[0].added_at.clone().expect("added_at recorded");
    assert!(
        added_at.ends_with('Z'),
        "added_at 是 RFC 3339 UTC：{added_at}"
    );
    assert_eq!(
        fs::read_to_string(cached_index_path(&home, "main")).expect("cache file"),
        helloworld_index()
    );

    // list（人读）：列源、缓存路径与年龄（不是 no cache）。
    let listed = support::run_cli(&home, &["plugin", "index", "list"]);
    assert_eq!(listed.code, 0, "stderr: {}", listed.stderr);
    let cache_path = cached_index_path(&home, "main").display().to_string();
    for needle in ["main", url.as_str(), cache_path.as_str(), "stale=false"] {
        assert!(
            listed.stderr.contains(needle),
            "list 缺 {needle}: {}",
            listed.stderr
        );
    }
    assert!(!listed.stderr.contains("no cache"), "{}", listed.stderr);
    assert!(listed.stdout.is_empty(), "{}", listed.stdout);

    // list --json：sources[]{id,url,added_at,cache{path,age_seconds,stale}}（§7.2）。
    let json_run = support::run_cli(&home, &["--json", "plugin", "index", "list"]);
    assert_eq!(json_run.code, 0, "stderr: {}", json_run.stderr);
    assert!(
        json_run.stderr.is_empty(),
        "--json 不该写 stderr：{}",
        json_run.stderr
    );
    let value = json_run.json();
    assert_eq!(value["command"], "index list");
    assert_eq!(value["ok"], true);
    let source = &value["data"]["sources"][0];
    assert_eq!(source["id"], "main");
    assert_eq!(source["url"], url);
    assert_eq!(source["added_at"], added_at);
    let cache = &source["cache"];
    assert!(
        cache["path"]
            .as_str()
            .expect("cache path")
            .ends_with("cache/indexes/main.json"),
        "{cache}"
    );
    assert!(
        cache["age_seconds"].as_u64().expect("age seconds") < 60,
        "{cache}"
    );
    assert_eq!(cache["stale"], false);

    // remove --json：删源与缓存；data.sources 变空。
    let removed = support::run_cli(&home, &["--json", "plugin", "index", "remove", "main"]);
    assert_eq!(removed.code, 0, "stderr: {}", removed.stderr);
    let value = removed.json();
    assert_eq!(value["command"], "index remove");
    assert_eq!(value["ok"], true);
    assert!(
        value["data"]["sources"]
            .as_array()
            .expect("sources array")
            .is_empty(),
        "{}",
        value["data"]["sources"]
    );
    assert!(
        load_index_sources(&home).expect("sources").is_empty(),
        "条目应从 index-sources.yaml 删掉"
    );
    assert!(
        !cached_index_path(&home, "main").exists(),
        "缓存文件应被删掉"
    );
    let empty_list = support::run_cli(&home, &["plugin", "index", "list"]);
    assert_eq!(empty_list.code, 0, "stderr: {}", empty_list.stderr);
    assert!(
        empty_list.stderr.contains("no index source"),
        "{}",
        empty_list.stderr
    );
}

#[test]
fn index_add_offline_registers_without_fetching() {
    let (temp, home) = fresh_home("index-add-offline");
    let index_path = temp.join("index.json");
    fs::write(&index_path, helloworld_index()).expect("write index");
    let url = file_url(&index_path);
    let run = support::run_cli(
        &home,
        &[
            "--offline",
            "plugin",
            "index",
            "add",
            &url,
            "--name",
            "main",
        ],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(run.stderr.contains("not fetched"), "{}", run.stderr);
    assert_eq!(
        load_index_sources(&home).expect("sources").len(),
        1,
        "--offline 下也要登记源"
    );
    assert!(
        !cached_index_path(&home, "main").exists(),
        "--offline 下 add 只登记不抓取"
    );

    // list --json：还没缓存 → age_seconds null、stale false。
    let json_run = support::run_cli(&home, &["--json", "plugin", "index", "list"]);
    let value = json_run.json();
    let cache = &value["data"]["sources"][0]["cache"];
    assert!(cache["age_seconds"].is_null(), "{cache}");
    assert_eq!(cache["stale"], false);
}

#[test]
fn index_add_with_unreachable_url_warns_but_succeeds() {
    let (temp, home) = fresh_home("index-add-fail");
    let url = file_url(&temp.join("missing.json"));
    let run = support::run_cli(
        &home,
        &["plugin", "index", "add", &url, "--name", "missing"],
    );
    assert_eq!(run.code, 0, "抓取失败只告警：stderr: {}", run.stderr);
    assert!(run.stderr.contains("added index source"), "{}", run.stderr);
    assert!(run.stderr.contains("warning:"), "{}", run.stderr);
    assert!(run.stderr.contains("fetch failed"), "{}", run.stderr);
    assert_eq!(load_index_sources(&home).expect("sources").len(), 1);
    assert!(
        !cached_index_path(&home, "missing").exists(),
        "没抓到就不写缓存"
    );

    // --json 同样成功退出 0，warning 进 data.warnings（stderr 空）。
    let json_run = support::run_cli(
        &home,
        &[
            "--json", "plugin", "index", "add", &url, "--name", "missing2",
        ],
    );
    assert_eq!(json_run.code, 0, "stderr: {}", json_run.stderr);
    assert!(json_run.stderr.is_empty(), "{}", json_run.stderr);
    let value = json_run.json();
    assert_eq!(value["ok"], true);
    let warnings = value["data"]["warnings"].as_array().expect("warnings");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0]
            .as_str()
            .expect("warning")
            .contains("fetch failed"),
        "{warnings:?}"
    );
}

#[test]
fn plain_http_index_needs_the_insecure_http_flag() {
    let server = TinyServer::start(helloworld_index());
    let (_temp, home) = fresh_home("index-http");
    let url = server.url("/index.json");

    // 默认拒 `http://`：plugin.usage（退出 2），消息带 --insecure-http；不写配置、不发请求。
    let refused = support::run_cli(&home, &["plugin", "index", "add", &url, "--name", "plain"]);
    assert_eq!(refused.code, 2, "stderr: {}", refused.stderr);
    assert!(
        refused.stderr.contains("plugin.usage"),
        "{}",
        refused.stderr
    );
    assert!(
        refused.stderr.contains("--insecure-http"),
        "{}",
        refused.stderr
    );
    assert!(
        !home.index_sources_yaml().exists(),
        "被拒时不该写 index-sources.yaml"
    );
    assert_eq!(server.hits(), 0, "拒绝发生在发请求之前");

    // --insecure-http 放行：抓成功写缓存。
    let allowed = support::run_cli(
        &home,
        &[
            "--insecure-http",
            "plugin",
            "index",
            "add",
            &url,
            "--name",
            "plain",
        ],
    );
    assert_eq!(allowed.code, 0, "stderr: {}", allowed.stderr);
    assert!(server.hits() >= 1, "http 抓取应真的打了请求");
    assert!(
        cached_index_path(&home, "plain").exists(),
        "抓取成功应写缓存"
    );

    // 抓取时同样要这个开关：不带它时 search 不发请求，退回缓存（标 stale）并成功。
    let before = server.hits();
    let stale = support::run_cli(&home, &["plugin", "search", "hello"]);
    assert_eq!(stale.code, 0, "stderr: {}", stale.stderr);
    assert!(stale.stderr.contains("stale"), "{}", stale.stderr);
    // 用户可见消息里不该夹着续行排版残留的长串空格。
    assert!(
        !stale.stderr.contains("  index sources"),
        "消息里夹了排版残留空格：{}",
        stale.stderr
    );
    assert!(stale.stderr.contains("helloworld"), "{}", stale.stderr);
    assert_eq!(
        server.hits(),
        before,
        "没 --insecure-http 时不该发 http 请求"
    );

    // 带上它时真的抓（请求数增加）。
    let search = support::run_cli(&home, &["--insecure-http", "plugin", "search", "hello"]);
    assert_eq!(search.code, 0, "stderr: {}", search.stderr);
    assert!(
        server.hits() > before,
        "带 --insecure-http 时 search 应该抓索引"
    );
}

#[test]
fn index_add_rejects_duplicate_ids_and_remove_rejects_unknown_ids() {
    let (temp, home) = fresh_home("index-ids");
    let index_path = temp.join("index.json");
    fs::write(&index_path, helloworld_index()).expect("write index");
    let url = file_url(&index_path);

    let first = support::run_cli(&home, &["plugin", "index", "add", &url, "--name", "main"]);
    assert_eq!(first.code, 0, "stderr: {}", first.stderr);

    // 重名 → plugin.usage（退出 2），消息说明怎么换 id。
    let duplicate = support::run_cli(&home, &["plugin", "index", "add", &url, "--name", "main"]);
    assert_eq!(duplicate.code, 2, "stderr: {}", duplicate.stderr);
    assert!(
        duplicate.stderr.contains("plugin.usage"),
        "{}",
        duplicate.stderr
    );
    assert!(
        duplicate.stderr.contains("already exists"),
        "{}",
        duplicate.stderr
    );
    assert!(duplicate.stderr.contains("--name"), "{}", duplicate.stderr);

    // id 不合法（路径分隔符）→ plugin.usage。
    let bad = support::run_cli(&home, &["plugin", "index", "add", &url, "--name", "a/b"]);
    assert_eq!(bad.code, 2, "stderr: {}", bad.stderr);
    assert!(
        bad.stderr.contains("invalid index source id"),
        "{}",
        bad.stderr
    );

    // remove 不存在的 id → plugin.usage（退出 2）+ 用法一行。
    let missing = support::run_cli(&home, &["plugin", "index", "remove", "nope"]);
    assert_eq!(missing.code, 2, "stderr: {}", missing.stderr);
    assert!(
        missing.stderr.contains("plugin.usage"),
        "{}",
        missing.stderr
    );
    assert!(
        missing.stderr.contains("no index source with id `nope`"),
        "{}",
        missing.stderr
    );
    assert!(
        missing
            .stderr
            .contains("usage: rscordis plugin index remove <id>"),
        "{}",
        missing.stderr
    );

    // 不给 --name：从 URL 派生（host + 路径 slug），派生结果满足缓存文件名的字符口径。
    let derived = support::run_cli(&home, &["plugin", "index", "add", &url]);
    assert_eq!(derived.code, 0, "stderr: {}", derived.stderr);
    let ids: Vec<String> = load_index_sources(&home)
        .expect("sources")
        .into_iter()
        .map(|source| source.id)
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert_eq!(ids[0], "main");
    assert!(valid_source_id(&ids[1]), "派生 id 要合法：{:?}", ids[1]);
    assert!(
        ids[1].ends_with("index"),
        "file 路径派生到末段 stem：{:?}",
        ids[1]
    );
}

// ---------------------------------------------------------------------------
// ③ search / info（人读 + --json）
// ---------------------------------------------------------------------------

#[test]
fn search_matches_name_and_description_human_and_json() {
    let (temp, home) = fresh_home("search");
    let index_path = temp.join("index.json");
    fs::write(&index_path, helloworld_index()).expect("write index");
    write_home_sources(&home, &source_yaml("main", &file_url(&index_path)));

    // 人读：名字命中 + 描述命中两条；每条带版本列表、来源、api。
    let human = support::run_cli(&home, &["plugin", "search", "hello"]);
    assert_eq!(human.code, 0, "stderr: {}", human.stderr);
    assert!(human.stdout.is_empty(), "stdout: {}", human.stdout);
    for needle in [
        "results for `hello` (2):",
        "helloworld",
        "示例插件：启动时打一行 helloworld",
        "other",
        "mentions HELLOWORLD",
        "0.1.0",
        "0.2.0",
        "ghcr.io/casper-mars/helloworld:0.1.0",
        ">=0.1.0 <0.2.0",
        "main",
    ] {
        assert!(
            human.stderr.contains(needle),
            "search 人读缺 {needle}: {}",
            human.stderr
        );
    }
    // 大小写不敏感。
    let upper = support::run_cli(&home, &["plugin", "search", "HELLO"]);
    assert_eq!(upper.code, 0, "stderr: {}", upper.stderr);
    assert!(upper.stderr.contains("helloworld"), "{}", upper.stderr);

    // --json：results[]{name, description, versions[]{version, source, digest, api, capabilities,
    // published_at, index}}（§7.2）。
    let json_run = support::run_cli(&home, &["--json", "plugin", "search", "hello"]);
    assert_eq!(json_run.code, 0, "stderr: {}", json_run.stderr);
    assert!(json_run.stderr.is_empty(), "{}", json_run.stderr);
    let value = json_run.json();
    assert_eq!(value["command"], "search");
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"]["query"], "hello");
    let results = value["data"]["results"].as_array().expect("results");
    assert_eq!(results.len(), 2, "{results:?}");
    assert_eq!(results[0]["name"], "helloworld");
    assert_eq!(
        results[0]["description"],
        "示例插件：启动时打一行 helloworld"
    );
    let versions = results[0]["versions"].as_array().expect("versions");
    assert_eq!(versions.len(), 2);
    let first = &versions[0];
    assert_eq!(first["version"], "0.1.0");
    assert_eq!(first["source"], "ghcr.io/casper-mars/helloworld:0.1.0");
    assert_eq!(
        first["digest"],
        "sha256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff"
    );
    assert_eq!(first["api"], ">=0.1.0 <0.2.0");
    assert_eq!(first["capabilities"], json!(["log", "effect"]));
    assert_eq!(first["published_at"], "2026-12-23T00:00:00Z");
    assert_eq!(first["index"], "main");
    assert_eq!(results[1]["name"], "other");
    assert_eq!(results[1]["versions"][0]["index"], "main");
    // 版本条目里没写的可选字段是 null（字段齐、只填有值的）。
    let second = &results[0]["versions"][1];
    assert_eq!(second["version"], "0.2.0");
    assert!(second["digest"].is_null(), "{second}");
    assert!(second["published_at"].is_null(), "{second}");

    // 没命中：退出 0、results 空、人读说明一句。
    let none = support::run_cli(&home, &["--json", "plugin", "search", "zzz-no-match"]);
    assert_eq!(none.code, 0, "stderr: {}", none.stderr);
    let value = none.json();
    assert_eq!(value["ok"], true);
    assert!(value["data"]["results"]
        .as_array()
        .expect("results")
        .is_empty());
    let human_none = support::run_cli(&home, &["plugin", "search", "zzz-no-match"]);
    assert!(
        human_none.stderr.contains("no plugin matches"),
        "{}",
        human_none.stderr
    );

    // 抓取成功时缓存落盘（下次抓不到也能读）。
    assert!(cached_index_path(&home, "main").exists());
}

#[test]
fn search_uses_stale_cache_when_fetch_fails_and_warns_over_seven_days() {
    let (temp, home) = fresh_home("search-stale");
    let missing_url = file_url(&temp.join("gone.json"));
    write_home_sources(&home, &source_yaml("main", &missing_url));
    write_cache(&home, "main", &helloworld_index());
    age_cache(&home, "main", 8 * 86_400);

    // 抓取失败（文件没了）+ 缓存超过 7 天：退出 0、用缓存、标 stale、两条 warning。
    let human = support::run_cli(&home, &["plugin", "search", "hello"]);
    assert_eq!(human.code, 0, "有缓存就成功：stderr: {}", human.stderr);
    assert!(human.stderr.contains("fetch failed"), "{}", human.stderr);
    assert!(
        human.stderr.contains("using the cached copy (stale)"),
        "{}",
        human.stderr
    );
    assert!(human.stderr.contains("day(s) old"), "{}", human.stderr);
    assert!(human.stderr.contains("helloworld"), "{}", human.stderr);

    let json_run = support::run_cli(&home, &["--json", "plugin", "search", "hello"]);
    assert_eq!(json_run.code, 0, "stderr: {}", json_run.stderr);
    let value = json_run.json();
    assert_eq!(value["ok"], true);
    let index_state = &value["data"]["indexes"][0];
    assert_eq!(index_state["id"], "main");
    assert_eq!(index_state["used_cache"], true);
    assert_eq!(index_state["cache"]["stale"], true);
    assert!(
        index_state["fetch_error"]
            .as_str()
            .expect("fetch error")
            .contains("cannot read"),
        "{index_state}"
    );
    assert!(
        index_state["cache"]["age_seconds"].as_u64().expect("age") > 7 * 86_400,
        "{index_state}"
    );
    let warnings = value["data"]["warnings"].as_array().expect("warnings");
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert_eq!(value["data"]["results"][0]["name"], "helloworld");

    // 新缓存（不到 7 天）+ 抓取失败：仍然 stale（退回了缓存），但只有 fetch failed 那一条 warning。
    let (temp2, home2) = fresh_home("search-stale2");
    write_home_sources(
        &home2,
        &source_yaml("main", &file_url(&temp2.join("gone.json"))),
    );
    write_cache(&home2, "main", &helloworld_index());
    let fresh = support::run_cli(&home2, &["--json", "plugin", "search", "hello"]);
    assert_eq!(fresh.code, 0, "stderr: {}", fresh.stderr);
    let value = fresh.json();
    assert_eq!(value["data"]["indexes"][0]["cache"]["stale"], true);
    let warnings = value["data"]["warnings"].as_array().expect("warnings");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0]
            .as_str()
            .expect("warning")
            .contains("fetch failed"),
        "{warnings:?}"
    );
}

#[test]
fn search_without_cache_is_index_unreachable_and_lists_available_sources() {
    let (temp, home) = fresh_home("search-unreachable");
    let good = temp.join("good.json");
    fs::write(&good, helloworld_index()).expect("write good index");
    let bad = file_url(&temp.join("missing.json"));
    write_home_sources(
        &home,
        &format!(
            "sources:\n  - id: good\n    url: {}\n  - id: bad\n    url: {bad}\n",
            file_url(&good)
        ),
    );

    // 有一个源抓不到且没缓存 → 退出 5 plugin.index_unreachable；消息带 url + 原因 + 仍可用的源。
    let human = support::run_cli(&home, &["plugin", "search", "hello"]);
    assert_eq!(human.code, 5, "stderr: {}", human.stderr);
    assert!(
        human.stderr.contains("plugin.index_unreachable"),
        "{}",
        human.stderr
    );
    assert!(human.stderr.contains("bad"), "{}", human.stderr);
    assert!(human.stderr.contains("missing.json"), "{}", human.stderr);
    assert!(
        human.stderr.contains("still available index sources: good"),
        "{}",
        human.stderr
    );

    let json_run = support::run_cli(&home, &["--json", "plugin", "search", "hello"]);
    assert_eq!(json_run.code, 5, "stderr: {}", json_run.stderr);
    let value = json_run.json();
    assert_eq!(value["ok"], false);
    assert_eq!(value["errors"][0]["code"], "plugin.index_unreachable");
    let message = value["errors"][0]["message"].as_str().expect("message");
    assert!(
        message.contains("still available index sources: good"),
        "{message}"
    );
    // 仍可用源的结果也带出来（机器面能看部分结果）；没法用的源单列在 data.unavailable。
    assert_eq!(value["data"]["results"][0]["name"], "helloworld");
    let indexes = value["data"]["indexes"].as_array().expect("indexes");
    assert_eq!(indexes.len(), 1, "{indexes:?}");
    assert_eq!(indexes[0]["id"], "good");
    let unavailable = value["data"]["unavailable"]
        .as_array()
        .expect("unavailable");
    assert_eq!(unavailable.len(), 1, "{unavailable:?}");
    assert_eq!(unavailable[0]["id"], "bad");
    assert!(
        unavailable[0]["reason"]
            .as_str()
            .expect("reason")
            .contains("no cached index"),
        "{unavailable:?}"
    );

    // 依赖索引的 add 在 --offline 下无缓存 → 同样是 plugin.index_unreachable（不是 source_unresolved）。
    let (_temp2, home2) = fresh_home("add-offline-nocache");
    write_home_sources(
        &home2,
        &source_yaml("main", &file_url(&temp.join("gone.json"))),
    );
    let add = support::run_cli(
        &home2,
        &["--offline", "plugin", "add", "hello@0.1.0", "--yes"],
    );
    assert_eq!(add.code, 5, "stderr: {}", add.stderr);
    assert!(
        add.stderr.contains("plugin.index_unreachable"),
        "{}",
        add.stderr
    );
    assert!(
        add.stderr.contains("still available index sources: none"),
        "{}",
        add.stderr
    );
}

#[test]
fn info_reads_installed_state_first_then_the_index() {
    let (temp, home) = fresh_home("info");
    let index_path = temp.join("index.json");
    fs::write(&index_path, helloworld_index()).expect("write index");
    write_home_sources(&home, &source_yaml("main", &file_url(&index_path)));

    // 没装：从索引读（人读）。
    let human = support::run_cli(&home, &["plugin", "info", "helloworld"]);
    assert_eq!(human.code, 0, "stderr: {}", human.stderr);
    assert!(human.stdout.is_empty(), "stdout: {}", human.stdout);
    for needle in [
        "name:         helloworld",
        "installed:    false",
        "active:       -",
        "entry:        -",
        "source:       ghcr.io/casper-mars/helloworld:0.2.0 (registry)",
        "api:          >=0.1.0 <0.2.0",
        "capabilities: log",
        "description:  示例插件：启动时打一行 helloworld",
        "0.1.0",
        "0.2.0",
        "main",
    ] {
        assert!(
            human.stderr.contains(needle),
            "info 人读缺 {needle}: {}",
            human.stderr
        );
    }

    // 没装：--json（验收 18 的机器面读取入口）。
    let json_run = support::run_cli(&home, &["--json", "plugin", "info", "helloworld"]);
    assert_eq!(json_run.code, 0, "stderr: {}", json_run.stderr);
    assert!(json_run.stderr.is_empty(), "{}", json_run.stderr);
    let value = json_run.json();
    assert_eq!(value["command"], "info");
    assert_eq!(value["ok"], true);
    let data = &value["data"];
    assert_eq!(data["name"], "helloworld");
    assert_eq!(data["installed"], false);
    assert!(data["active"].is_null(), "{data}");
    assert_eq!(data["description"], "示例插件：启动时打一行 helloworld");
    let versions = data["index_versions"].as_array().expect("index_versions");
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["version"], "0.1.0");
    assert_eq!(versions[0]["index"], "main");
    assert_eq!(
        versions[0]["source"],
        "ghcr.io/casper-mars/helloworld:0.1.0"
    );
    assert_eq!(versions[0]["api"], ">=0.1.0 <0.2.0");
    assert_eq!(versions[0]["capabilities"], json!(["log", "effect"]));
    assert_eq!(versions[0]["published_at"], "2026-12-23T00:00:00Z");
    assert_eq!(
        versions[0]["digest"],
        "sha256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff"
    );
    // 没装时 source / api / capabilities 取索引里的最新稳定版（0.2.0）。
    assert_eq!(data["source"]["kind"], "registry");
    assert_eq!(
        data["source"]["ref"],
        "ghcr.io/casper-mars/helloworld:0.2.0"
    );
    assert!(data["source"]["path"].is_null(), "{}", data["source"]);
    assert_eq!(data["api"], ">=0.1.0 <0.2.0");
    assert_eq!(data["capabilities"], json!(["log"]));

    // <name>@<ver> 过滤：只列 0.1.0，source / capabilities 跟它走。
    let pinned = support::run_cli(&home, &["--json", "plugin", "info", "helloworld@0.1.0"]);
    assert_eq!(pinned.code, 0, "stderr: {}", pinned.stderr);
    let value = pinned.json();
    assert_eq!(
        value["data"]["index_versions"]
            .as_array()
            .expect("index_versions")
            .len(),
        1
    );
    assert_eq!(
        value["data"]["source"]["ref"],
        "ghcr.io/casper-mars/helloworld:0.1.0"
    );
    assert_eq!(value["data"]["capabilities"], json!(["log", "effect"]));

    // 装上（写锁 + 托管 entry 行）：**先看已装** —— installed / active / entry / source / api 从锁里来。
    support::write_lock(&home, &[("helloworld", Some("0.1.0"))]);
    let mut entries = Entries::empty();
    entries.ensure_row("helloworld", "helloworld", false);
    entries
        .write(&home.plugins_yaml())
        .expect("write plugins.yaml");

    let installed = support::run_cli(&home, &["--json", "plugin", "info", "helloworld"]);
    assert_eq!(installed.code, 0, "stderr: {}", installed.stderr);
    let value = installed.json();
    let data = &value["data"];
    assert_eq!(data["installed"], true);
    assert_eq!(data["active"], "0.1.0");
    assert_eq!(data["installed_versions"], json!(["0.1.0"]));
    assert_eq!(data["entry"], json!({"id": "helloworld", "enabled": true}));
    assert_eq!(data["source"]["kind"], "local");
    assert_eq!(data["source"]["path"], "/tmp/rscordis-fixture-0.1.0");
    assert_eq!(data["api"], ">=0.1.0 <0.2.0");
    assert_eq!(data["capabilities"], json!(["log", "effect"]));
    // 索引里那两条版本照样列出（已装不挡索引信息）。
    assert_eq!(
        data["index_versions"]
            .as_array()
            .expect("index_versions")
            .len(),
        2
    );
    let human_installed = support::run_cli(&home, &["plugin", "info", "helloworld"]);
    assert_eq!(
        human_installed.code, 0,
        "stderr: {}",
        human_installed.stderr
    );
    assert!(
        human_installed.stderr.contains("installed:    true"),
        "{}",
        human_installed.stderr
    );
    assert!(
        human_installed.stderr.contains("entry:        enabled"),
        "{}",
        human_installed.stderr
    );
}

#[test]
fn info_of_an_unknown_name_is_not_installed_exit_3() {
    let (_temp, home) = fresh_home("info-unknown");
    let run = support::run_cli(&home, &["plugin", "info", "ghost"]);
    assert_eq!(run.code, 3, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.not_installed"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("ghost"), "{}", run.stderr);
    // 用户可见消息里不该夹着续行排版残留的长串空格。
    assert!(
        !run.stderr.contains(";  "),
        "消息里夹了排版残留空格：{}",
        run.stderr
    );

    // 不合法名字（带非 semver 版本）→ plugin.usage（退出 2），带用法一行。
    let bad = support::run_cli(&home, &["plugin", "info", "ghost@not-semver"]);
    assert_eq!(bad.code, 2, "stderr: {}", bad.stderr);
    assert!(bad.stderr.contains("plugin.usage"), "{}", bad.stderr);
    assert!(
        bad.stderr
            .contains("usage: rscordis plugin info <name>[@<version>]"),
        "{}",
        bad.stderr
    );
}

// ---------------------------------------------------------------------------
// ① 索引容错与坏数据报码
// ---------------------------------------------------------------------------

#[test]
fn index_tolerates_bad_entries_and_unknown_fields_with_warnings() {
    let (temp, home) = fresh_home("index-tolerant");
    let index_path = temp.join("index.json");
    fs::write(
        &index_path,
        r#"{
          "index_version": 1,
          "name": "test",
          "future_field": true,
          "plugins": [
            "not an object",
            {"name": "bad name!", "versions": [{"version": "0.1.0", "source": "ghcr.io/x/y:0.1.0"}]},
            {"name": "helloworld", "description": "demo", "extra": 1, "versions": [
              {"version": "0.1.0", "source": "ghcr.io/x/helloworld:0.1.0", "future": "x"},
              {"version": "not-semver", "source": "ghcr.io/x/helloworld:bad"},
              {"version": "0.2.0"}
            ]}
          ]
        }"#,
    )
    .expect("write tolerant index");
    write_home_sources(&home, &source_yaml("main", &file_url(&index_path)));

    let json_run = support::run_cli(&home, &["--json", "plugin", "search", "helloworld"]);
    assert_eq!(json_run.code, 0, "stderr: {}", json_run.stderr);
    let value = json_run.json();
    // 坏条目跳过、好的留下：只有 0.1.0 一条。
    let versions = value["data"]["results"][0]["versions"]
        .as_array()
        .expect("versions");
    assert_eq!(versions.len(), 1, "{versions:?}");
    assert_eq!(versions[0]["version"], "0.1.0");
    assert_eq!(versions[0]["source"], "ghcr.io/x/helloworld:0.1.0");
    // warning 列出来了：未知字段忽略、坏条目跳过都记。
    let warnings = value["data"]["warnings"].as_array().expect("warnings");
    let text = warnings
        .iter()
        .map(|warning| warning.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    for needle in [
        "unknown top-level field `future_field`",
        "plugins[0]: expected an object",
        "invalid plugin name `bad name!`",
        "unknown field `extra`",
        "unknown field `future`",
        "not a semver version `not-semver`",
        "missing required string field `source`",
    ] {
        assert!(text.contains(needle), "warning 缺 {needle}：\n{text}");
    }
    // 人读也把 warning 打出来（stderr），不影响退出码。
    let human = support::run_cli(&home, &["plugin", "search", "helloworld"]);
    assert_eq!(human.code, 0, "stderr: {}", human.stderr);
    assert!(
        human.stderr.contains("warning: index `main`:"),
        "{}",
        human.stderr
    );
}

#[test]
fn oversized_indexes_are_rejected_as_index_invalid() {
    // > 8 MiB：读的时候就按上限截断 → plugin.index_invalid（不是 unreachable、也不写缓存）。
    let (temp, home) = fresh_home("index-oversize");
    let big_path = temp.join("big.json");
    let mut big = String::from(r#"{"index_version":1,"plugins":[],"pad":""#);
    big.push_str(&"a".repeat(MAX_INDEX_BYTES));
    big.push_str(r#""}"#);
    fs::write(&big_path, big).expect("write big index");
    write_home_sources(&home, &source_yaml("big", &file_url(&big_path)));
    let run = support::run_cli(&home, &["plugin", "search", "x"]);
    assert_eq!(run.code, 5, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.index_invalid"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("over the"), "{}", run.stderr);
    assert!(
        !cached_index_path(&home, "big").exists(),
        "没通过上限检查就不该写缓存"
    );

    // > 10 000 条插件：整份拒（plugin.index_invalid，带条目数原因）。
    let (_temp2, home2) = fresh_home("index-many");
    let many_path = temp.join("many.json");
    let mut many = String::from(r#"{"index_version":1,"plugins":["#);
    for position in 0..=MAX_INDEX_PLUGINS {
        if position > 0 {
            many.push(',');
        }
        many.push_str(r#"{"name":"p","versions":[]}"#);
    }
    many.push_str("]}");
    fs::write(&many_path, many).expect("write many index");
    write_home_sources(&home2, &source_yaml("many", &file_url(&many_path)));
    let run = support::run_cli(&home2, &["plugin", "search", "x"]);
    assert_eq!(run.code, 5, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.index_invalid"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("plugin limit"), "{}", run.stderr);
}

#[test]
fn broken_index_files_report_plugin_index_invalid_instead_of_an_empty_index() {
    let (temp, home) = fresh_home("index-invalid");
    let index_path = temp.join("index.json");
    fs::write(&index_path, helloworld_index()).expect("write index");
    let index_url = file_url(&index_path);

    // 1) 坏 index-sources.yaml：search / index list / index add / 依赖索引的 add 都报
    //    plugin.index_invalid（退出 5，带文件与原因），不再静默当空索引。
    fs::create_dir_all(home.root()).expect("create home dir");
    fs::write(home.index_sources_yaml(), "sources: 3\n").expect("write broken sources");
    let search = support::run_cli(&home, &["plugin", "search", "hello"]);
    assert_eq!(search.code, 5, "stderr: {}", search.stderr);
    assert!(
        search.stderr.contains("plugin.index_invalid"),
        "{}",
        search.stderr
    );
    assert!(
        search.stderr.contains("index-sources.yaml"),
        "{}",
        search.stderr
    );
    let list = support::run_cli(&home, &["plugin", "index", "list"]);
    assert_eq!(list.code, 5, "stderr: {}", list.stderr);
    assert!(
        list.stderr.contains("plugin.index_invalid"),
        "{}",
        list.stderr
    );
    let add_index = support::run_cli(
        &home,
        &["plugin", "index", "add", &index_url, "--name", "main"],
    );
    assert_eq!(
        add_index.code, 5,
        "坏配置不覆盖：stderr: {}",
        add_index.stderr
    );
    assert!(
        add_index.stderr.contains("plugin.index_invalid"),
        "{}",
        add_index.stderr
    );
    let add = support::run_cli(&home, &["plugin", "add", "hello@0.1.0", "--yes"]);
    assert_eq!(add.code, 5, "stderr: {}", add.stderr);
    assert!(
        add.stderr.contains("plugin.index_invalid"),
        "{}",
        add.stderr
    );
    assert!(
        !add.stderr.contains("source_unresolved"),
        "不再降级成 source_unresolved：{}",
        add.stderr
    );

    // 本地来源不读索引：坏索引配置不挡住本地目录安装（走同一份 add，退出 0）。
    let local = support::run_cli(
        &home,
        &[
            "plugin",
            "add",
            support::hello_plugin_dir()
                .to_str()
                .expect("utf8 fixture path"),
            "--yes",
        ],
    );
    assert_eq!(local.code, 0, "本地来源不读索引：stderr: {}", local.stderr);

    // 2) 坏缓存（index_version 不支持）：search / 依赖索引的 add / info 都报 plugin.index_invalid，
    //    带缓存路径与原因。
    let (_temp2, home2) = fresh_home("index-invalid-cache");
    write_home_sources(
        &home2,
        &source_yaml("main", &file_url(&temp.join("missing.json"))),
    );
    write_cache(&home2, "main", r#"{"index_version": 9, "plugins": []}"#);
    for (argv, code) in [
        (vec!["plugin", "search", "hello"], 5),
        (vec!["plugin", "add", "hello@0.1.0", "--yes"], 5),
        (vec!["plugin", "info", "hello"], 5),
    ] {
        let run = support::run_cli(&home2, &argv);
        assert_eq!(run.code, code, "{argv:?} → stderr: {}", run.stderr);
        assert!(
            run.stderr.contains("plugin.index_invalid"),
            "{argv:?} 缺 plugin.index_invalid：{}",
            run.stderr
        );
        assert!(
            run.stderr.contains("index_version 9 is not supported"),
            "{argv:?} 缺原因：{}",
            run.stderr
        );
        assert!(
            run.stderr.contains("main.json"),
            "{argv:?} 缺缓存路径：{}",
            run.stderr
        );
    }

    // 3) 缓存坏的但插件已装：info 照样成功（坏的索引内容不拒已装插件），原因写 warning。
    support::write_lock(&home2, &[("hello", Some("0.1.0"))]);
    let info_installed = support::run_cli(&home2, &["plugin", "info", "hello"]);
    assert_eq!(info_installed.code, 0, "stderr: {}", info_installed.stderr);
    assert!(
        info_installed
            .stderr
            .contains("warning: plugin.index_invalid"),
        "{}",
        info_installed.stderr
    );
    assert!(
        info_installed.stderr.contains("installed:    true"),
        "{}",
        info_installed.stderr
    );
}

// ---------------------------------------------------------------------------
// ④ 索引 digest 只做预检
// ---------------------------------------------------------------------------

/// 假 `wkg` 的某个变体（`ok` / ...）。
fn fake(mode: &str) -> PathBuf {
    support::fake_wkg(mode)
}

/// 一份合法的 hello 组件包（清单嵌进 `cordis.manifest` 段，`digest` 算对）写到临时文件。
fn hello_package(temp: &support::TempDir) -> PathBuf {
    let bytes = support::pack_plugin(&support::hello_plugin_dir(), &[], None);
    let path = temp.join("hello-package.wasm");
    fs::write(&path, bytes).expect("write package");
    path
}

/// 假 `wkg` 的环境变量：工具路径 + `FAKE_WKG_SOURCE` + `FAKE_WKG_TRACE`。
fn wkg_env(program: &str, package: &str, trace: &str) -> Vec<(String, String)> {
    vec![
        ("CORDIS_WKG".to_owned(), program.to_owned()),
        ("FAKE_WKG_SOURCE".to_owned(), package.to_owned()),
        ("FAKE_WKG_TRACE".to_owned(), trace.to_owned()),
    ]
}

/// hello 组件的真实载荷摘要（`pack_plugin` 写进清单的就是它）。
fn hello_payload_digest() -> String {
    let component = fs::read(support::hello_plugin_dir().join("hello.wasm")).expect("read hello");
    sha256_digest(&component)
}

#[test]
fn add_rejects_a_manifest_whose_digest_disagrees_with_the_index() {
    let (temp, home) = fresh_home("add-index-digest");
    let package = hello_package(&temp);
    let actual = hello_payload_digest();
    let wrong = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
    let index_path = temp.join("index.json");
    fs::write(
        &index_path,
        format!(
            r#"{{"index_version":1,"name":"test","plugins":[{{"name":"hello","versions":[{{"version":"0.1.0","source":"index.internal/team/hello:0.1.0","digest":"{wrong}","api":">=0.1.0 <0.2.0","capabilities":["log","effect"]}}]}}]}}"#
        ),
    )
    .expect("write index");
    write_home_sources(&home, &source_yaml("main", &file_url(&index_path)));

    // 索引声明 X、包内清单 Y：直接拒（退出 4、plugin.digest_mismatch），消息写明两者。
    let trace = temp.join("wkg-trace-digest.log");
    let env = wkg_env(
        fake("ok").to_str().expect("utf8 wkg path"),
        package.to_str().expect("utf8 package path"),
        trace.to_str().expect("utf8 trace path"),
    );
    let run = support::run_cli_env(&home, &["plugin", "add", "hello@0.1.0", "--yes"], &env);
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.digest_mismatch"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr
            .contains(&format!("索引声明 {wrong}，包内清单 {actual}")),
        "消息要写明「索引声明 X，包内清单 Y」：{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("index.internal/team/hello:0.1.0"),
        "消息要带来源：{}",
        run.stderr
    );
    // 被拒的包不落盘、不改锁、不留暂存。
    assert!(
        !home.version_dir("hello", "0.1.0").exists(),
        "被拒的包不该落盘"
    );
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    assert!(lock.plugin("hello").is_none(), "锁里不该有被拒的版本");
    assert!(!home.tmp_dir().join("add").exists(), ".tmp/add 不该残留");

    // 索引与包一致时照常走 T4 / T7 的流程：退出 0，锁里 source.ref 是索引条目的 source。
    let (temp2, home2) = fresh_home("add-index-digest-ok");
    let ok_path = temp.join("index-ok.json");
    fs::write(
        &ok_path,
        format!(
            r#"{{"index_version":1,"name":"test","plugins":[{{"name":"hello","versions":[{{"version":"0.1.0","source":"index.internal/team/hello:0.1.0","digest":"{actual}","api":">=0.1.0 <0.2.0","capabilities":["log","effect"]}}]}}]}}"#
        ),
    )
    .expect("write ok index");
    write_home_sources(&home2, &source_yaml("main", &file_url(&ok_path)));
    let trace2 = temp2.join("wkg-trace-ok.log");
    let env2 = wkg_env(
        fake("ok").to_str().expect("utf8 wkg path"),
        package.to_str().expect("utf8 package path"),
        trace2.to_str().expect("utf8 trace path"),
    );
    let ok = support::run_cli_env(&home2, &["plugin", "add", "hello@0.1.0", "--yes"], &env2);
    assert_eq!(ok.code, 0, "stderr: {}", ok.stderr);
    let lock = Lock::load(&home2.lock_file()).expect("lock parses");
    assert_eq!(
        lock.plugin("hello").expect("hello").installed[0]
            .source
            .reference
            .as_deref(),
        Some("index.internal/team/hello:0.1.0"),
        "索引与包一致时用索引条目的 source 定位"
    );
}

// ---------------------------------------------------------------------------
// ⑤ --offline 只读缓存
// ---------------------------------------------------------------------------

#[test]
fn offline_reads_only_the_cache_and_never_fetches_indexes() {
    // 服务端给的是「新版本 0.9.0」；缓存里是 0.1.0 / 0.2.0。--offline 下只能看到缓存里的，且服务端一次都没被打。
    let server = TinyServer::start(
        r#"{"index_version":1,"plugins":[{"name":"helloworld","versions":[{"version":"0.9.0","source":"ghcr.io/x/helloworld:0.9.0"}]}]}"#
            .to_owned(),
    );
    let (_temp, home) = fresh_home("index-offline");
    write_home_sources(&home, &source_yaml("main", &server.url("/index.json")));
    write_cache(&home, "main", &helloworld_index());

    let versions_of = |value: &serde_json::Value| -> Vec<String> {
        value["data"]["results"][0]["versions"]
            .as_array()
            .expect("versions")
            .iter()
            .map(|version| version["version"].as_str().expect("version").to_owned())
            .collect()
    };

    let search = support::run_cli(
        &home,
        &["--offline", "--json", "plugin", "search", "helloworld"],
    );
    assert_eq!(search.code, 0, "stderr: {}", search.stderr);
    assert!(search.stderr.is_empty(), "{}", search.stderr);
    let value = search.json();
    assert_eq!(
        versions_of(&value),
        vec!["0.1.0", "0.2.0"],
        "只读缓存，不抓网络"
    );
    assert_eq!(value["data"]["indexes"][0]["used_cache"], true);
    assert_eq!(value["data"]["indexes"][0]["cache"]["stale"], false);
    assert_eq!(server.hits(), 0, "--offline 下 search 不该发任何请求");

    let info = support::run_cli(
        &home,
        &["--offline", "--json", "plugin", "info", "helloworld"],
    );
    assert_eq!(info.code, 0, "stderr: {}", info.stderr);
    let value = info.json();
    assert_eq!(
        value["data"]["index_versions"]
            .as_array()
            .expect("index_versions")
            .len(),
        2
    );
    assert_eq!(server.hits(), 0, "--offline 下 info 不该发任何请求");

    // 依赖索引的 add（离线）：解析走缓存 → 命中 registry 来源 → plugin.source_unreachable（退出 5），
    // 同样一次请求都没发。
    let add = support::run_cli(
        &home,
        &["--offline", "plugin", "add", "helloworld@0.1.0", "--yes"],
    );
    assert_eq!(add.code, 5, "stderr: {}", add.stderr);
    assert!(
        add.stderr.contains("plugin.source_unreachable"),
        "{}",
        add.stderr
    );
    assert!(add.stderr.contains("已开启 --offline"), "{}", add.stderr);
    assert_eq!(server.hits(), 0, "--offline 下 add 不该发任何请求");

    // 对照：不带 --offline 时同一个 home 会去抓索引（请求数增加，拿到的换成服务端的新版本）。
    let online = support::run_cli(
        &home,
        &[
            "--insecure-http",
            "--json",
            "plugin",
            "search",
            "helloworld",
        ],
    );
    assert_eq!(online.code, 0, "stderr: {}", online.stderr);
    assert!(server.hits() >= 1, "不带 --offline 时应该抓索引");
    let value = online.json();
    assert_eq!(versions_of(&value), vec!["0.9.0"], "在线时用抓到的索引");
    // 抓到之后缓存也被刷新了（下次离线读到的是新版本）。
    assert_eq!(
        fs::read_to_string(cached_index_path(&home, "main")).expect("cache refreshed"),
        r#"{"index_version":1,"plugins":[{"name":"helloworld","versions":[{"version":"0.9.0","source":"ghcr.io/x/helloworld:0.9.0"}]}]}"#
    );
}
