//! 最小静态市场索引：解析校验、搜索、元数据、版本列表/解析，以及 CLI search/show/add --index。

#[path = "support/mod.rs"]
mod support;

use std::rc::Rc;

use cordis_plugin_distribution::cli;
use cordis_plugin_distribution::index::MarketIndex;
use cordis_plugin_distribution::oci::OciClient;
use cordis_plugin_distribution::reference::OciReference;
use cordis_plugin_distribution::transport::UreqTransport;
use cordis_plugin_distribution::DistError;
use support::memory_io::{MemoryIo, SharedIo};
use support::pkg;
use support::registry::TestRegistry;

const DIGEST: &str = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn sample_index_json() -> String {
    format!(
        r#"{{
  "schema_version": 1,
  "plugins": [
    {{
      "name": "order-pricing",
      "description": "Order pricing calculator",
      "keywords": ["pricing", "commerce"],
      "versions": [
        {{
          "version": "1.2.0",
          "oci": "oci://127.0.0.1:5000/cordis/order-pricing:1.2.0",
          "digest": "{DIGEST}",
          "api": ">=0.2 <0.3",
          "capabilities": {{"services": ["logger", "timer"], "net": [], "fs": []}}
        }},
        {{
          "version": "1.10.0",
          "oci": "oci://127.0.0.1:5000/cordis/order-pricing:1.10.0",
          "digest": "{DIGEST}",
          "api": ">=0.2 <0.3",
          "capabilities": {{"services": ["logger"]}},
          "signature_key_id": "cordis-release"
        }}
      ]
    }},
    {{
      "name": "audit-log",
      "description": "Append-only audit trail",
      "keywords": ["security"],
      "versions": [
        {{
          "version": "0.1.0",
          "oci": "oci+http://127.0.0.1:5000/cordis/audit-log:0.1.0",
          "digest": "{DIGEST}",
          "api": ">=0.2 <0.3"
        }}
      ]
    }}
  ]
}}"#
    )
}

#[test]
fn parse_validate_search_and_resolve() {
    let index = MarketIndex::parse(&sample_index_json()).unwrap();
    assert_eq!(index.plugins.len(), 2);
    // 搜索：name / description / keyword 大小写不敏感；空查询返回全部并排序。
    assert_eq!(index.search("PRICING").len(), 1);
    assert_eq!(index.search("pricing")[0].name, "order-pricing");
    assert_eq!(index.search("commerce")[0].name, "order-pricing");
    assert_eq!(index.search("AUDIT")[0].name, "audit-log");
    assert_eq!(index.search("").len(), 2);
    assert!(index.search("no-such-thing").is_empty());
    // 元数据与版本列表：保持索引顺序；默认解析取 semver 最大（1.10.0 > 1.2.0）。
    let versions = index.versions("order-pricing").unwrap();
    assert_eq!(
        versions
            .iter()
            .map(|v| v.version.as_str())
            .collect::<Vec<_>>(),
        ["1.2.0", "1.10.0"]
    );
    assert_eq!(
        index.resolve("order-pricing", None).unwrap().version,
        "1.10.0"
    );
    assert_eq!(
        index
            .resolve("order-pricing", Some("1.2.0"))
            .unwrap()
            .version,
        "1.2.0"
    );
    assert!(index.resolve("order-pricing", Some("9.9.9")).is_none());
    assert!(index.resolve("missing", None).is_none());
    let meta = index.get("audit-log").unwrap();
    assert_eq!(meta.description, "Append-only audit trail");
    assert_eq!(meta.keywords, ["security"]);
}

#[test]
fn rejects_invalid_indexes() {
    let cases: Vec<(&str, String)> = vec![
        ("not-json", "not json".to_owned()),
        (
            "schema",
            sample_index_json().replace("\"schema_version\": 1", "\"schema_version\": 2"),
        ),
        (
            "duplicate-name",
            format!(
                r#"{{"schema_version":1,"plugins":[
                  {{"name":"demo","versions":[{{"version":"1.0.0","oci":"oci://127.0.0.1:5000/a:1","digest":"{DIGEST}","api":">=0.2 <0.3"}}]}},
                  {{"name":"demo","versions":[{{"version":"1.0.0","oci":"oci://127.0.0.1:5000/b:1","digest":"{DIGEST}","api":">=0.2 <0.3"}}]}}
                ]}}"#
            ),
        ),
        (
            "bad-name",
            format!(
                r#"{{"schema_version":1,"plugins":[{{"name":"../evil","versions":[{{"version":"1.0.0","oci":"oci://127.0.0.1:5000/a:1","digest":"{DIGEST}","api":">=0.2 <0.3"}}]}}]}}"#
            ),
        ),
        (
            "empty-versions",
            r#"{"schema_version":1,"plugins":[{"name":"demo","versions":[]}]}"#.to_owned(),
        ),
        (
            "dup-version",
            format!(
                r#"{{"schema_version":1,"plugins":[{{"name":"demo","versions":[
                  {{"version":"1.0.0","oci":"oci://127.0.0.1:5000/a:1","digest":"{DIGEST}","api":">=0.2 <0.3"}},
                  {{"version":"1.0.0","oci":"oci://127.0.0.1:5000/a:2","digest":"{DIGEST}","api":">=0.2 <0.3"}}
                ]}}]}}"#
            ),
        ),
        (
            "bad-semver",
            format!(
                r#"{{"schema_version":1,"plugins":[{{"name":"demo","versions":[{{"version":"1.0","oci":"oci://127.0.0.1:5000/a:1","digest":"{DIGEST}","api":">=0.2 <0.3"}}]}}]}}"#
            ),
        ),
        (
            "bad-digest",
            r#"{"schema_version":1,"plugins":[{"name":"demo","versions":[{"version":"1.0.0","oci":"oci://127.0.0.1:5000/a:1","digest":"md5:abc","api":">=0.2 <0.3"}]}]}"#.to_owned(),
        ),
        (
            "bad-oci",
            format!(
                r#"{{"schema_version":1,"plugins":[{{"name":"demo","versions":[{{"version":"1.0.0","oci":"http://127.0.0.1:5000/a:1","digest":"{DIGEST}","api":">=0.2 <0.3"}}]}}]}}"#
            ),
        ),
        (
            "public-plain-http",
            format!(
                r#"{{"schema_version":1,"plugins":[{{"name":"demo","versions":[{{"version":"1.0.0","oci":"oci+http://example.com/a:1","digest":"{DIGEST}","api":">=0.2 <0.3"}}]}}]}}"#
            ),
        ),
        (
            "bad-api",
            format!(
                r#"{{"schema_version":1,"plugins":[{{"name":"demo","versions":[{{"version":"1.0.0","oci":"oci://127.0.0.1:5000/a:1","digest":"{DIGEST}","api":"nope"}}]}}]}}"#
            ),
        ),
        (
            "bad-capability",
            format!(
                r#"{{"schema_version":1,"plugins":[{{"name":"demo","versions":[{{"version":"1.0.0","oci":"oci://127.0.0.1:5000/a:1","digest":"{DIGEST}","api":">=0.2 <0.3","capabilities":{{"services":["../evil"]}}}}]}}]}}"#
            ),
        ),
    ];
    for (label, json) in cases {
        let err = MarketIndex::parse(&json).expect_err(&format!("应拒绝：{label}"));
        assert_eq!(err.code(), "plugin.index_invalid", "{label}: {err}");
        assert!(matches!(err, DistError::IndexInvalid(_)), "{label}");
    }
}

fn run_cli(io: &SharedIo, cmd: &[&str]) -> (i32, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let argv: Vec<String> = cmd.iter().map(|s| (*s).to_owned()).collect();
    let code = cli::run_with(argv, Box::new(io.clone()), &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn cli_search_show_and_add_via_index() {
    let registry = TestRegistry::start();
    let io = SharedIo(Rc::new(MemoryIo::default()));
    io.put("/trust.json", pkg::trust_root_json().as_bytes());

    let wasm = pkg::component(b"wasm-index-demo");
    let manifest = pkg::signed_manifest("demo", "2.0.0", &wasm);
    let oci_ref = registry.oci("cordis/demo:2.0.0");
    let reference = OciReference::parse(&oci_ref).unwrap();
    OciClient::new(UreqTransport::new())
        .push(&reference, &manifest.runtime, &manifest.package, &wasm)
        .unwrap();

    let index_json = format!(
        r#"{{"schema_version":1,"plugins":[
          {{"name":"demo","description":"Demo plugin","keywords":["sample"],
            "versions":[
              {{"version":"1.0.0","oci":"{old}","digest":"{d}","api":">=0.2 <0.3"}},
              {{"version":"2.0.0","oci":"{oci_ref}","digest":"{d}","api":">=0.2 <0.3","signature_key_id":"cordis-test-key"}}
            ]}}
        ]}}"#,
        old = registry.oci("cordis/demo:1.0.0"),
        d = cordis_plugin_manager::Digest::of_bytes(&wasm).as_str()
    );
    io.put("/index.json", index_json.as_bytes());

    // search：按关键词命中并列出全部版本。
    let (code, out, err) = run_cli(&io, &["plugin", "search", "demo", "--index", "/index.json"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("demo versions=[1.0.0, 2.0.0]"));
    assert!(out.contains("description=Demo plugin"));
    let (code, out, _) = run_cli(
        &io,
        &["plugin", "search", "nomatch", "--index", "/index.json"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("(no matching plugins)"));

    // show：元数据 + 版本列表。
    let (code, out, err) = run_cli(&io, &["plugin", "show", "demo", "--index", "/index.json"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("keywords: [sample]"));
    assert!(out.contains("versions: [1.0.0, 2.0.0]"));
    assert!(out.contains(&format!("version 2.0.0: oci={oci_ref}")));

    // 坏索引 → plugin.index_invalid 退出 3。
    io.put("/bad-index.json", b"{not json");
    let (code, _, err) = run_cli(
        &io,
        &["plugin", "search", "x", "--index", "/bad-index.json"],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.index_invalid"));
    // show 不存在的插件 → plugin.index_invalid。
    let (code, _, err) = run_cli(&io, &["plugin", "show", "ghost", "--index", "/index.json"]);
    assert_eq!(code, 3);
    assert!(err.contains("plugin.index_invalid"));
    // 缺 --index → 用法错误 2（路由到 manager 的未知命令或这里 usage；两者都为 2）。
    let (code, _, _) = run_cli(&io, &["plugin", "show", "demo"]);
    assert_eq!(code, 2);

    // add demo@2.0.0 --index：解析到 oci 引用 → 拉取→验签→安装。
    let (code, out, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "--index",
            "/index.json",
            "plugin",
            "add",
            "demo@2.0.0",
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("version: 2.0.0"));
    assert!(out.contains("signature verified: key=cordis-test-key"));
    assert!(out.contains("enabled: false"));

    // add 索引里不存在的版本 → plugin.index_invalid 退出 3，store 不变。
    let (code, _, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "--index",
            "/index.json",
            "plugin",
            "add",
            "demo@9.9.9",
        ],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.index_invalid"));
}

#[test]
fn cli_push_policy_precedes_local_package_validation() {
    // 本地包故意是非法 component：推送到非本地 registry 时应先报 oci_push_refused（不是 component_invalid）。
    let io = SharedIo(Rc::new(MemoryIo::default()));
    let bad_wasm = b"not-a-component".to_vec();
    let manifest = pkg::signed_manifest("demo", "1.0.0", &bad_wasm);
    io.put("/src/demo/manifest.yaml", &manifest.runtime);
    io.put("/src/demo/cordis-package.yaml", &manifest.package);
    io.put("/src/demo/plugin.wasm", &bad_wasm);
    let (code, _, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "plugin",
            "push",
            "/src/demo",
            "oci://ghcr.io/cordis/demo:1.0.0",
        ],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.oci_push_refused"), "err={err}");
    assert!(!err.contains("component_invalid"), "err={err}");
}

#[test]
fn indexed_add_and_upgrade_validate_catalog_and_preserve_store_on_mismatch() {
    let registry = TestRegistry::start();
    let io = SharedIo(Rc::new(MemoryIo::default()));
    io.put("/trust.json", pkg::trust_root_json().as_bytes());
    let client = OciClient::new(UreqTransport::new());
    let wasm_v1 = pkg::component(b"indexed-v1");
    let wasm_v2 = pkg::component(b"indexed-v2");
    let digest_v1 = cordis_plugin_manager::Digest::of_bytes(&wasm_v1);
    let digest_v2 = cordis_plugin_manager::Digest::of_bytes(&wasm_v2);
    let v1 = pkg::signed_manifest("demo", "1.0.0", &wasm_v1);
    let v2 = pkg::signed_manifest("demo", "2.0.0", &wasm_v2);
    let mut alternate_package = v1.package.clone();
    alternate_package.extend_from_slice(b"# alternate packaging\n");
    let other = pkg::signed_manifest("other", "1.0.0", &wasm_v1);
    let ref_v1 = registry.oci("cordis/demo:1.0.0");
    let ref_v2 = registry.oci("cordis/demo:2.0.0");
    let ref_alternate = registry.oci("cordis/demo:1.0.0-alt");
    let ref_other = registry.oci("cordis/other:1.0.0");
    for (reference, runtime, package, wasm) in [
        (&ref_v1, &v1.runtime, &v1.package, &wasm_v1),
        (&ref_v2, &v2.runtime, &v2.package, &wasm_v2),
        (&ref_alternate, &v1.runtime, &alternate_package, &wasm_v1),
        (&ref_other, &other.runtime, &other.package, &wasm_v1),
    ] {
        client
            .push(
                &OciReference::parse(reference).unwrap(),
                runtime,
                package,
                wasm,
            )
            .unwrap();
    }
    let index_command = |cmd: &str, selected: &str, version: &str, source: &str, digest: &str| {
        let index = serde_json::json!({
            "schema_version": 1,
            "plugins": [{"name": "demo", "versions": [{
                "version": version, "oci": source, "digest": digest, "api": ">=0.1.0 <0.2.0"
            }]}]
        });
        io.put("/index.json", index.to_string().as_bytes());
        let before = io.0.snapshot();
        let result = run_cli(
            &io,
            &[
                "--store",
                "/store",
                "--trust-root",
                "/trust.json",
                "plugin",
                cmd,
                "--index",
                "/index.json",
                selected,
            ],
        );
        (result, before)
    };
    for (version, reference, digest, expected) in [
        (
            "1.0.0",
            &ref_other,
            digest_v1.as_str(),
            "plugin.index_identity_mismatch",
        ),
        (
            "1.0.0",
            &ref_v2,
            digest_v2.as_str(),
            "plugin.index_identity_mismatch",
        ),
        (
            "1.0.0",
            &ref_v1,
            digest_v2.as_str(),
            "plugin.index_digest_mismatch",
        ),
    ] {
        let ((code, _, err), before) = index_command("add", "demo", version, reference, digest);
        assert_eq!(code, 3, "{err}");
        assert!(err.contains(expected), "{err}");
        assert_eq!(io.0.snapshot(), before);
    }
    let ((code, _, err), _) =
        index_command("add", "demo@1.0.0", "1.0.0", &ref_v1, digest_v1.as_str());
    assert_eq!(code, 0, "{err}");
    let ((code, out, err), before) =
        index_command("add", "demo@1.0.0", "1.0.0", &ref_v1, digest_v1.as_str());
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("already installed: demo@1.0.0"));
    assert_eq!(io.0.snapshot(), before);

    let ((code, _, err), before) =
        index_command("add", "demo", "1.0.0", &ref_alternate, digest_v1.as_str());
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("plugin.index_digest_mismatch"), "{err}");
    assert_eq!(io.0.snapshot(), before);

    let ((code, _, err), before) =
        index_command("upgrade", "demo", "2.0.0", &ref_v2, digest_v1.as_str());
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("plugin.index_digest_mismatch"), "{err}");
    assert_eq!(io.0.snapshot(), before);

    let (code, _, err) = run_cli(
        &io,
        &["--store", "/store", "plugin", "grant", "demo", "log"],
    );
    assert_eq!(code, 0, "{err}");
    let ((code, out, err), _) = index_command(
        "upgrade",
        "demo@2.0.0",
        "2.0.0",
        &ref_v2,
        digest_v2.as_str(),
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("version: 2.0.0"), "{out}");
    let store = cordis_plugin_manager::Store::new(
        "/store".into(),
        Box::new(io),
        cordis_plugin_manager::HostApiVersion::parse("0.1.0").unwrap(),
    )
    .unwrap();
    let installed = store.inspect("demo").unwrap();
    assert_eq!(installed.current.version, "2.0.0");
    assert_eq!(installed.previous.unwrap().version, "1.0.0");
}
