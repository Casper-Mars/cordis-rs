//! 发布侧（T10 / M5 方案 §8.8）：`pack` 与 `publish`。
//!
//! - `pack <dir> -o <file>`：读目录（与目录安装同一份读取规则）→ 载荷摘要 → 静态校验 →
//!   `cordis.manifest` 段**末尾纯追加** → 单个 `.wasm`；输出 `path` / `size` / 载荷摘要 /
//!   `manifest{name,version,digest}`；**两次 pack 逐字节一致**；
//! - `publish <dir|file> --ref <ref>`：目录先 pack 到临时文件 → `wkg oci push`（假 `wkg`，不连网）→
//!   输出 `ref` / 载荷摘要 / 工具报的 manifest digest / 可直接贴进索引的 `index_entry`；
//!   索引登记是发布者的事；`--sign` 没有；工具失败按 §7.3 转译。
//!
//! 真实 `wkg` + GHCR 的端到端在 `tests/e2e_ghcr.rs`（`#[ignore]`，需 `CORDIS_E2E_GHCR=1`）。

mod support;

use std::fs;
use std::path::{Path, PathBuf};

use cordis_plugin_store::package::Package;
use cordis_plugin_store::Home;
use serde_json::{json, Value};

/// 假 `wkg` 的某个变体（`ok` / `push-fail` / `version-mismatch`）。
fn fake(mode: &str) -> PathBuf {
    support::fake_wkg(mode)
}

/// 一个空 home（`--home <临时目录>`，不建任何文件）。
fn fresh_home(label: &str) -> (support::TempDir, Home) {
    let temp = support::TempDir::new(label);
    let home = support::home_at(&temp.join("home"));
    (temp, home)
}

/// 假 `wkg` 的环境变量：工具路径 + `FAKE_WKG_TRACE`（每次调用的 argv 追加进一个文件）。
fn wkg_env(program: &str, trace: &Path) -> Vec<(String, String)> {
    vec![
        ("CORDIS_WKG".to_owned(), program.to_owned()),
        (
            "FAKE_WKG_TRACE".to_owned(),
            trace.to_str().expect("utf8 trace path").to_owned(),
        ),
    ]
}

/// 读 trace 文件（不存在 = 空）；每行一次 `wkg` 调用的 argv。
fn trace_lines(path: &Path) -> Vec<String> {
    match fs::read_to_string(path) {
        Ok(text) => text.lines().map(str::to_owned).collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("cannot read trace {}: {error}", path.display()),
    }
}

/// hello 夹具组件的载荷摘要（目录形态 = `sha256(组件)`）。
fn hello_payload_digest() -> String {
    let component = fs::read(support::hello_plugin_dir().join("hello.wasm")).expect("read hello");
    cordis_plugin_store::sha256_digest(&component)
}

/// 假 `wkg` 的 `oci push` 打的那行 `digest: sha256:…`（**artifact** digest，不是载荷摘要）。
const FAKE_PUSH_DIGEST: &str =
    "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

// ---------------------------------------------------------------------------
// pack
// ---------------------------------------------------------------------------

/// `pack` 的 happy path：产出单个 `.wasm`；`--json` 的 `data` 是 `path` / `size` / 载荷摘要 /
/// `manifest{name,version,digest}`；清单段是**纯追加**（源组件字节是产物前缀）；源目录的
/// `manifest.yaml` 一个字节没改；包内清单带上了 `digest`；按「读包」规则算回来的载荷摘要同值。
#[test]
fn pack_writes_one_wasm_and_reports_path_size_digest_and_manifest() {
    let (temp, home) = fresh_home("pack-basic");
    let hello = support::hello_plugin_dir();
    let source_manifest = fs::read(hello.join("manifest.yaml")).expect("read fixture manifest");
    assert!(
        !String::from_utf8_lossy(&source_manifest).contains("digest:"),
        "夹具清单本来不该有 digest 行"
    );
    let source_component = fs::read(hello.join("hello.wasm")).expect("read fixture component");
    let payload = hello_payload_digest();
    let out = temp.join("hello-0.1.0.wasm");

    let run = support::run_cli(
        &home,
        &[
            "--json",
            "plugin",
            "pack",
            hello.to_str().expect("utf8 fixture dir"),
            "-o",
            out.to_str().expect("utf8 output path"),
        ],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let envelope = run.json();
    assert_eq!(envelope["command"], "pack");
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["errors"], json!([]));
    let data = &envelope["data"];
    assert_eq!(data["path"], out.display().to_string());
    let bytes = fs::read(&out).expect("read output");
    assert_eq!(data["size"], json!(bytes.len()));
    assert_eq!(data["payload_digest"], json!(payload));
    assert_eq!(data["manifest"]["name"], "hello");
    assert_eq!(data["manifest"]["version"], "0.1.0");
    assert_eq!(data["manifest"]["digest"], json!(payload));

    // ⑤ 纯追加：产物以源组件字节打头，多出来的就是那个段。
    assert!(
        bytes.len() > source_component.len(),
        "embedded package must be longer than the source component"
    );
    assert_eq!(
        &bytes[..source_component.len()],
        &source_component[..],
        "embed 必须是末尾纯追加：前面字节一个不动"
    );

    // 源目录的 manifest.yaml 不改（digest 只写进包内清单）。
    assert_eq!(
        fs::read(hello.join("manifest.yaml")).expect("read fixture manifest"),
        source_manifest,
        "pack 不许改源目录的 manifest.yaml"
    );

    // 按「读包」规则读回来：恰好一个清单段、载荷摘要同值、包内清单声明了它。
    let package = Package::read(bytes, "pack-test").expect("packaged component");
    assert_eq!(package.digest(), payload.as_str());
    let embedded = package.manifest_text().expect("embedded manifest");
    assert!(
        embedded.contains(&format!("digest: {payload}")),
        "包内清单应带上载荷摘要：{embedded}"
    );
}

/// 验收 ①：**两次 pack 逐字节一致**（不同输出路径各跑一次；同一路径连跑两次也是同一份字节）。
#[test]
fn packing_twice_produces_identical_bytes() {
    let (temp, home) = fresh_home("pack-twice");
    let hello = support::hello_plugin_dir();
    let dir = hello.to_str().expect("utf8 fixture dir");
    let first = temp.join("first.wasm");
    let second = temp.join("second.wasm");

    for output in [&first, &second] {
        let run = support::run_cli(
            &home,
            &[
                "plugin",
                "pack",
                dir,
                "-o",
                output.to_str().expect("utf8 output path"),
            ],
        );
        assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    }
    let first_bytes = fs::read(&first).expect("read first");
    let second_bytes = fs::read(&second).expect("read second");
    assert_eq!(first_bytes, second_bytes, "两次 pack 必须逐字节一致");

    // 同一输出路径再跑一次：覆盖写的还是同一份字节。
    let again = support::run_cli(
        &home,
        &["plugin", "pack", dir, "-o", first.to_str().unwrap()],
    );
    assert_eq!(again.code, 0, "stderr: {}", again.stderr);
    assert_eq!(
        fs::read(&first).expect("read first again"),
        second_bytes,
        "同一路径再跑一次也要逐字节一致"
    );
}

/// 清单已经声明了正确的 `digest` → 包内清单就是源清单原文（不重复追加一行 `digest`）。
#[test]
fn pack_keeps_a_correct_digest_without_duplicating_it() {
    let (temp, home) = fresh_home("pack-declared-digest");
    let payload = hello_payload_digest();
    let entry = format!("capabilities: [log, effect]\ndigest: {payload}");
    let variant = support::plugin_variant(
        &support::hello_plugin_dir(),
        &temp.join("declared"),
        &[("capabilities: [log, effect]", entry.as_str())],
    );
    let out = temp.join("declared.wasm");

    let run = support::run_cli(
        &home,
        &[
            "plugin",
            "pack",
            variant.to_str().expect("utf8 variant dir"),
            "-o",
            out.to_str().expect("utf8 output path"),
        ],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let package = Package::read(fs::read(&out).expect("read output"), "declared").expect("package");
    let embedded = package.manifest_text().expect("embedded manifest");
    assert_eq!(
        embedded,
        fs::read_to_string(variant.join("manifest.yaml")).expect("read variant manifest"),
        "清单已声明 digest 时包内清单就是原文"
    );
    assert_eq!(
        embedded.matches("digest:").count(),
        1,
        "不许重复写 digest 行：{embedded}"
    );
}

/// 源清单以 YAML 文档结束标记 `...` 收尾时，「追加一行 `digest:`」会落到文档**外面**（解析回来拿不到
/// 那个 `digest`）→ `manifest_with_digest` 走**整份重写**回退（解析成值 → 插 `digest` → 用 loader 的
/// emitter 写回，与 `cordis.lock` / `plugins.yaml` 同一份序列化）。断言：pack 仍成功、包内清单解析得
/// 回来且 `digest` 就是载荷摘要、源目录的 `manifest.yaml` 一个字节没改。
#[test]
fn pack_falls_back_to_a_whole_file_rewrite_for_a_manifest_that_ends_with_a_document_end_marker() {
    let (temp, home) = fresh_home("pack-doc-end-marker");
    let payload = hello_payload_digest();
    let variant = support::plugin_variant(
        &support::hello_plugin_dir(),
        &temp.join("doc-end"),
        &[(
            "capabilities: [log, effect]",
            "capabilities: [log, effect]\n...",
        )],
    );
    let source_manifest = fs::read_to_string(variant.join("manifest.yaml")).expect("read manifest");
    assert!(
        source_manifest.trim_end().ends_with("..."),
        "夹具清单应以文档结束标记收尾：{source_manifest}"
    );
    let out = temp.join("doc-end.wasm");

    let run = support::run_cli(
        &home,
        &[
            "plugin",
            "pack",
            variant.to_str().expect("utf8 variant dir"),
            "-o",
            out.to_str().expect("utf8 output path"),
        ],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);

    let package = Package::read(fs::read(&out).expect("read output"), "doc-end").expect("package");
    assert_eq!(package.digest(), payload.as_str());
    let embedded = package.manifest_text().expect("embedded manifest");
    let parsed = cordis_wasm::Manifest::parse(embedded, "embedded-manifest")
        .unwrap_or_else(|error| panic!("包内清单应解析得回来：{error}；text={embedded}"));
    assert_eq!(parsed.digest.as_deref(), Some(payload.as_str()));
    assert_eq!(parsed.name, "hello");
    assert_eq!(parsed.version.to_string(), "0.1.0");
    assert!(
        !embedded.contains("..."),
        "重写后的清单不该还留着文档结束标记：{embedded}"
    );
    assert_ne!(
        embedded, source_manifest,
        "走的是整份重写（包内清单不是源清单原文）"
    );
    assert_eq!(
        fs::read_to_string(variant.join("manifest.yaml")).expect("read manifest again"),
        source_manifest,
        "源目录的 manifest.yaml 不许改"
    );
}

/// 清单有 `digest` 但与载荷不符 → `plugin.digest_mismatch`（退出 4），且不产出文件。
#[test]
fn pack_rejects_a_manifest_digest_that_does_not_match_the_payload() {
    let (temp, home) = fresh_home("pack-bad-digest");
    let wrong = "sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
    let variant = support::plugin_variant(
        &support::hello_plugin_dir(),
        &temp.join("bad-digest"),
        &[(
            "capabilities: [log, effect]",
            &format!("capabilities: [log, effect]\ndigest: {wrong}"),
        )],
    );
    let out = temp.join("bad.wasm");
    let run = support::run_cli(
        &home,
        &[
            "plugin",
            "pack",
            variant.to_str().expect("utf8 variant dir"),
            "-o",
            out.to_str().expect("utf8 output path"),
        ],
    );
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.digest_mismatch"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains(wrong), "{}", run.stderr);
    assert!(
        run.stderr.contains(&hello_payload_digest()),
        "{}",
        run.stderr
    );
    assert!(!out.exists(), "校验失败不该产出文件");
}

/// 静态校验（`WasmResolver::load`）在打包前就拦住坏包：api 不覆盖宿主 → `wasm.api_version`（退出 4）。
#[test]
fn pack_static_check_rejects_an_api_incompatible_plugin() {
    let (temp, home) = fresh_home("pack-bad-api");
    let variant = support::plugin_variant(
        &support::hello_plugin_dir(),
        &temp.join("bad-api"),
        &[("api: \">=0.1.0 <0.2.0\"", "api: \">=9.0.0 <9.1.0\"")],
    );
    let out = temp.join("bad-api.wasm");
    let run = support::run_cli(
        &home,
        &[
            "plugin",
            "pack",
            variant.to_str().expect("utf8 variant dir"),
            "-o",
            out.to_str().expect("utf8 output path"),
        ],
    );
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert!(run.stderr.contains("wasm.api_version"), "{}", run.stderr);
    assert!(!out.exists(), "静态校验失败不该产出文件");
}

/// `pack` 只收目录：给一个文件 → `plugin.package_invalid`（退出 4）；`-o` 指到已存在的目录 →
/// `plugin.usage`（退出 2，带正确用法一行）。
#[test]
fn pack_rejects_non_directory_input_and_directory_output() {
    let (temp, home) = fresh_home("pack-usage");
    let hello = support::hello_plugin_dir();
    let component = hello.join("hello.wasm");

    let file_input = support::run_cli(
        &home,
        &[
            "plugin",
            "pack",
            component.to_str().expect("utf8 component path"),
            "-o",
            temp.join("out.wasm").to_str().expect("utf8 output path"),
        ],
    );
    assert_eq!(file_input.code, 4, "stderr: {}", file_input.stderr);
    assert!(
        file_input.stderr.contains("plugin.package_invalid"),
        "{}",
        file_input.stderr
    );

    let dir_output = temp.join("outputs");
    fs::create_dir_all(&dir_output).expect("create output dir");
    let output_dir = support::run_cli(
        &home,
        &[
            "plugin",
            "pack",
            hello.to_str().expect("utf8 fixture dir"),
            "-o",
            dir_output.to_str().expect("utf8 output dir"),
        ],
    );
    assert_eq!(output_dir.code, 2, "stderr: {}", output_dir.stderr);
    assert!(
        output_dir.stderr.contains("plugin.usage"),
        "{}",
        output_dir.stderr
    );
    assert!(
        output_dir
            .stderr
            .contains("usage: rscordis plugin pack <dir> -o <file>"),
        "{}",
        output_dir.stderr
    );
}

/// `-o` 落在**源目录**里 → `plugin.usage`（退出 2、带正确用法一行、不产出文件、源组件不被覆盖）：
/// 最典型的形态是 `-o <dir>/<entry>`（会盖掉源组件，之后再 pack 该目录会因「组件已有 `cordis.manifest` 段」
/// 被拒 4）。比较前两边都按当前目录做词法归一，所以 `./x`、`..` 这类写法也拦得住。
#[test]
fn pack_rejects_an_output_inside_the_source_directory() {
    let (temp, home) = fresh_home("pack-output-in-source");
    let source = temp.join("plugin");
    support::plugin_variant(&support::hello_plugin_dir(), &source, &[]);
    let component_before = fs::read(source.join("hello.wasm")).expect("read source component");
    let source_manifest_before = fs::read(source.join("manifest.yaml")).expect("read manifest");

    // 三种写法都是「落在源目录里」：直接写 entry、写别的文件名、以及带 . / .. 的相对写法。
    let candidates = [
        source.join("hello.wasm"),
        source.join("hello-0.1.0.wasm"),
        source.join(".").join("sub").join("..").join("out.wasm"),
    ];
    for output in &candidates {
        let run = support::run_cli(
            &home,
            &[
                "plugin",
                "pack",
                source.to_str().expect("utf8 source dir"),
                "-o",
                output.to_str().expect("utf8 output path"),
            ],
        );
        assert_eq!(run.code, 2, "{} → stderr: {}", output.display(), run.stderr);
        assert!(run.stderr.contains("plugin.usage"), "{}", run.stderr);
        assert!(
            run.stderr
                .contains("usage: rscordis plugin pack <dir> -o <file>"),
            "{}",
            run.stderr
        );
        assert!(
            run.stderr.contains("inside the plugin directory"),
            "{}",
            run.stderr
        );
        assert!(
            !output.exists() || output == &source.join("hello.wasm"),
            "拒绝时不产出文件：{}",
            output.display()
        );
    }

    // 源目录一个字节没动：组件与清单都还是原样，也没有多出来的产物。
    assert_eq!(
        fs::read(source.join("hello.wasm")).expect("read source component"),
        component_before,
        "源组件不许被 pack 覆盖"
    );
    assert_eq!(
        fs::read(source.join("manifest.yaml")).expect("read manifest"),
        source_manifest_before
    );
    let mut names: Vec<String> = fs::read_dir(&source)
        .expect("read source dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec!["hello.wasm".to_owned(), "manifest.yaml".to_owned()]
    );

    // 对照：写到源目录**外面**照常成功（守卫不是把源目录整个封死）。
    let outside = temp.join("outside.wasm");
    let ok = support::run_cli(
        &home,
        &[
            "plugin",
            "pack",
            source.to_str().expect("utf8 source dir"),
            "-o",
            outside.to_str().expect("utf8 output path"),
        ],
    );
    assert_eq!(ok.code, 0, "stderr: {}", ok.stderr);
    assert!(outside.exists(), "源目录外的输出应照常产出");
}

/// 人读输出（不带 `--json`）：走 stderr，含产出路径、大小、载荷摘要与清单三元组。
#[test]
fn pack_human_output_goes_to_stderr_with_digest_and_manifest() {
    let (temp, home) = fresh_home("pack-human");
    let hello = support::hello_plugin_dir();
    let out = temp.join("hello.wasm");
    let run = support::run_cli(
        &home,
        &[
            "plugin",
            "pack",
            hello.to_str().expect("utf8 fixture dir"),
            "-o",
            out.to_str().expect("utf8 output path"),
        ],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        run.stdout.is_empty(),
        "人读模式不该写 stdout：{}",
        run.stdout
    );
    assert!(
        run.stderr.contains("packed hello@0.1.0 ->"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr
            .contains(&format!("payload digest: {}", hello_payload_digest())),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr
            .contains("manifest:       name=hello version=0.1.0 digest="),
        "{}",
        run.stderr
    );
}

// ---------------------------------------------------------------------------
// publish
// ---------------------------------------------------------------------------

/// `publish <dir> --ref <ref>`：目录先 pack 到临时文件 → `wkg oci push <ref> <file>` → 输出 `ref` /
/// 载荷摘要 / 工具报的 manifest digest / `index_entry`；argv 是 §7.4 的形态（先 `--version`）。
#[test]
fn publish_packs_a_directory_then_pushes_and_prints_the_index_entry() {
    let (temp, home) = fresh_home("publish-dir");
    let hello = support::hello_plugin_dir();
    let trace = temp.join("wkg-trace.log");
    let env = wkg_env(fake("ok").to_str().expect("utf8 fake wkg"), &trace);
    let reference = "ghcr.io/casper-mars/hello:0.1.0";

    let run = support::run_cli_env(
        &home,
        &[
            "--json",
            "plugin",
            "publish",
            hello.to_str().expect("utf8 fixture dir"),
            "--ref",
            reference,
        ],
        &env,
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let envelope = run.json();
    assert_eq!(envelope["command"], "publish");
    assert_eq!(envelope["ok"], true);
    let data = &envelope["data"];
    assert_eq!(data["ref"], reference);
    assert_eq!(data["digest"], FAKE_PUSH_DIGEST);
    assert_eq!(data["payload_digest"], json!(hello_payload_digest()));
    // 两个摘要不是一回事：artifact digest ≠ 载荷摘要。
    assert_ne!(data["digest"], data["payload_digest"]);
    let entry = &data["index_entry"];
    assert_eq!(entry["name"], "hello");
    assert_eq!(entry["versions"][0]["version"], "0.1.0");
    assert_eq!(entry["versions"][0]["source"], reference);
    assert_eq!(
        entry["versions"][0]["digest"],
        json!(hello_payload_digest())
    );
    assert_eq!(entry["versions"][0]["api"], ">=0.1.0 <0.2.0");
    assert_eq!(
        entry["versions"][0]["capabilities"],
        json!(["log", "effect"])
    );
    assert!(
        entry["versions"][0]["published_at"]
            .as_str()
            .expect("published_at is a string")
            .ends_with('Z'),
        "{entry}"
    );

    // argv 形态（§7.4）：先 --version，再 oci push <ref> <临时文件>。
    let calls = trace_lines(&trace);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[0], "--version");
    let push = calls[1]
        .strip_prefix(&format!("oci push {reference} "))
        .unwrap_or_else(|| panic!("unexpected push argv: {}", calls[1]));
    assert!(
        push.ends_with("out/package.wasm"),
        "目录来源推的是 pack 出来的临时文件：{push}"
    );
    assert!(
        push.starts_with(&home.tmp_dir().display().to_string()),
        "临时文件应在 <home>/.tmp/publish/ 下：{push}"
    );

    // 发布不改 home 的状态文件（锁 / 条目 / store），暂存目录退出即删。
    assert!(!home.lock_file().exists(), "publish 不该写 cordis.lock");
    assert!(!home.plugins_yaml().exists(), "publish 不该写 plugins.yaml");
    assert!(!home.plugins_dir().exists(), "publish 不该建 plugins/");
    assert!(
        !home.tmp_dir().join("publish").exists(),
        ".tmp/publish 应删干净"
    );
}

/// `publish <file> --ref <ref>`：单文件来源直接推**那一个文件**（推的不是别的副本）。
#[test]
fn publish_accepts_a_packed_file_and_pushes_that_exact_file() {
    let (temp, home) = fresh_home("publish-file");
    let hello = support::hello_plugin_dir();
    let packed = temp.join("hello-0.1.0.wasm");
    let pack = support::run_cli(
        &home,
        &[
            "plugin",
            "pack",
            hello.to_str().expect("utf8 fixture dir"),
            "-o",
            packed.to_str().expect("utf8 packed path"),
        ],
    );
    assert_eq!(pack.code, 0, "stderr: {}", pack.stderr);

    let trace = temp.join("wkg-trace.log");
    let env = wkg_env(fake("ok").to_str().expect("utf8 fake wkg"), &trace);
    let reference = "ghcr.io/casper-mars/hello:0.1.0";
    let run = support::run_cli_env(
        &home,
        &[
            "plugin",
            "publish",
            packed.to_str().expect("utf8 packed path"),
            "--ref",
            reference,
        ],
        &env,
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        run.stdout.is_empty(),
        "人读模式不该写 stdout：{}",
        run.stdout
    );
    assert!(
        run.stderr
            .contains("pushed ghcr.io/casper-mars/hello:0.1.0"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr
            .contains(&format!("payload digest:  {}", hello_payload_digest())),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr
            .contains(&format!("artifact digest: {FAKE_PUSH_DIGEST}")),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("publisher's job"),
        "要写清索引登记是发布者的事：{}",
        run.stderr
    );
    let calls = trace_lines(&trace);
    assert_eq!(
        calls,
        vec![
            "--version".to_owned(),
            format!(
                "oci push {reference} {}",
                packed.to_str().expect("utf8 packed path")
            ),
        ]
    );
}

/// 坏包（组件没有 `cordis.manifest` 段）在**调工具之前**就拒：`plugin.package_invalid`（退出 4），
/// `wkg` 一次都没被调。
#[test]
fn publish_rejects_a_broken_package_before_calling_the_tool() {
    let (temp, home) = fresh_home("publish-broken");
    let bare = support::hello_plugin_dir().join("hello.wasm");
    let trace = temp.join("wkg-trace.log");
    let env = wkg_env(fake("ok").to_str().expect("utf8 fake wkg"), &trace);
    let run = support::run_cli_env(
        &home,
        &[
            "plugin",
            "publish",
            bare.to_str().expect("utf8 component path"),
            "--ref",
            "ghcr.io/casper-mars/hello:0.1.0",
        ],
        &env,
    );
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.package_invalid"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("cordis.manifest"), "{}", run.stderr);
    assert!(
        trace_lines(&trace).is_empty(),
        "坏包不该走到工具：{:?}",
        trace_lines(&trace)
    );
}

/// 工具失败按 §7.3 转译：`oci push` 非 0 → `plugin.tool_failed`（5）；`wkg` 不在 →
/// `plugin.tool_missing`（5）；版本不在线 → `plugin.tool_version`（5）。发不出去时 home 状态不动。
#[test]
fn publish_translates_tool_failures_per_the_code_table() {
    let (temp, home) = fresh_home("publish-tool-errors");
    let hello = support::hello_plugin_dir();
    let dir = hello.to_str().expect("utf8 fixture dir");
    let reference = "ghcr.io/casper-mars/hello:0.1.0";

    // ① push 非 0。
    let trace = temp.join("push-fail-trace.log");
    let env = wkg_env(fake("push-fail").to_str().expect("utf8 fake wkg"), &trace);
    let failed = support::run_cli_env(&home, &["plugin", "publish", dir, "--ref", reference], &env);
    assert_eq!(failed.code, 5, "stderr: {}", failed.stderr);
    assert!(
        failed.stderr.contains("plugin.tool_failed"),
        "{}",
        failed.stderr
    );
    assert!(
        failed.stderr.contains(&format!("wkg oci push {reference}")),
        "{}",
        failed.stderr
    );
    assert!(failed.stderr.contains("exit code 2"), "{}", failed.stderr);
    assert!(
        failed.stderr.contains("push error line 3"),
        "消息带 stderr 前 3 行：{}",
        failed.stderr
    );
    assert!(
        !failed.stderr.contains("push error line 4"),
        "只带前 3 行：{}",
        failed.stderr
    );

    // ② 工具不在（PATH 空、CORDIS_WKG 指空）。
    let missing = support::run_cli_env(
        &home,
        &["plugin", "publish", dir, "--ref", reference],
        &[("PATH", ""), ("CORDIS_WKG", "")],
    );
    assert_eq!(missing.code, 5, "stderr: {}", missing.stderr);
    assert!(
        missing.stderr.contains("plugin.tool_missing"),
        "{}",
        missing.stderr
    );
    assert!(
        missing
            .stderr
            .contains(rscordis::tools::SUPPORTED_VERSION_LINE),
        "{}",
        missing.stderr
    );

    // ③ 版本不在线。
    let trace = temp.join("version-trace.log");
    let env = wkg_env(
        fake("version-mismatch").to_str().expect("utf8 fake wkg"),
        &trace,
    );
    let version =
        support::run_cli_env(&home, &["plugin", "publish", dir, "--ref", reference], &env);
    assert_eq!(version.code, 5, "stderr: {}", version.stderr);
    assert!(
        version.stderr.contains("plugin.tool_version"),
        "{}",
        version.stderr
    );
    assert!(version.stderr.contains("1.2.3"), "{}", version.stderr);
    assert_eq!(
        trace_lines(&trace),
        vec!["--version".to_owned()],
        "版本不符就别再推了"
    );

    // 三次失败都没动 home 的状态文件。
    assert!(!home.lock_file().exists(), "失败不该写 cordis.lock");
    assert!(!home.plugins_yaml().exists(), "失败不该写 plugins.yaml");
    assert!(!home.plugins_dir().exists(), "失败不该建 plugins/");
}

/// `--offline` 下要网络的命令立刻失败（退出 5、`plugin.source_unreachable`），**不调 `wkg`**。
#[test]
fn publish_under_offline_fails_without_calling_the_tool() {
    let (temp, home) = fresh_home("publish-offline");
    let hello = support::hello_plugin_dir();
    let trace = temp.join("wkg-trace.log");
    let env = wkg_env(fake("ok").to_str().expect("utf8 fake wkg"), &trace);
    let reference = "ghcr.io/casper-mars/hello:0.1.0";
    let run = support::run_cli_env(
        &home,
        &[
            "--offline",
            "plugin",
            "publish",
            hello.to_str().expect("utf8 fixture dir"),
            "--ref",
            reference,
        ],
        &env,
    );
    assert_eq!(run.code, 5, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.source_unreachable"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("--offline"), "{}", run.stderr);
    assert!(run.stderr.contains(reference), "{}", run.stderr);
    assert!(
        trace_lines(&trace).is_empty(),
        "--offline 不该调工具：{:?}",
        trace_lines(&trace)
    );
}

/// `--ref` 是空白串 → `plugin.usage`（退出 2，带正确用法一行）。
#[test]
fn publish_rejects_an_empty_reference() {
    let (_temp, home) = fresh_home("publish-empty-ref");
    let hello = support::hello_plugin_dir();
    let run = support::run_cli(
        &home,
        &[
            "plugin",
            "publish",
            hello.to_str().expect("utf8 fixture dir"),
            "--ref",
            "   ",
        ],
    );
    assert_eq!(run.code, 2, "stderr: {}", run.stderr);
    assert!(run.stderr.contains("plugin.usage"), "{}", run.stderr);
    assert!(
        run.stderr
            .contains("usage: rscordis plugin publish <dir|file> --ref <ref>"),
        "{}",
        run.stderr
    );
}

/// 索引条目本身是合法 JSON、键是 §6.4 的那几个（`index_entry` 可以直接贴进索引）。
#[test]
fn index_entry_has_the_index_json_shape() {
    let (temp, home) = fresh_home("publish-index-entry");
    let hello = support::hello_plugin_dir();
    let trace = temp.join("wkg-trace.log");
    let env = wkg_env(fake("ok").to_str().expect("utf8 fake wkg"), &trace);
    let run = support::run_cli_env(
        &home,
        &[
            "--json",
            "plugin",
            "publish",
            hello.to_str().expect("utf8 fixture dir"),
            "--ref",
            "ghcr.io/casper-mars/hello:0.1.0",
        ],
        &env,
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let entry: Value = run.json()["data"]["index_entry"].clone();
    let object = entry.as_object().expect("index_entry is an object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, vec!["name", "versions"], "{entry}");
    let version = entry["versions"][0]
        .as_object()
        .expect("versions[0] is an object");
    let mut version_keys: Vec<&str> = version.keys().map(String::as_str).collect();
    version_keys.sort_unstable();
    assert_eq!(
        version_keys,
        vec![
            "api",
            "capabilities",
            "digest",
            "published_at",
            "source",
            "version"
        ],
        "{entry}"
    );
}

/// `--ref` 的仓库名 / tag 与清单 `name` / `version` 不一致 → 打 **warning**（**不改退出码**、照常推）；
/// 对得上就不打。`--json` 时进 `data.warnings`，人读写 stderr。
#[test]
fn publish_warns_when_the_ref_disagrees_with_the_manifest_but_still_exits_zero() {
    let (temp, home) = fresh_home("publish-ref-warning");
    let hello = support::hello_plugin_dir();
    let dir = hello.to_str().expect("utf8 fixture dir");

    // ① tag 与清单 version 不一致：warning + 仍退 0 + 工具照常被调。
    let trace = temp.join("tag-trace.log");
    let env = wkg_env(fake("ok").to_str().expect("utf8 fake wkg"), &trace);
    let tag = support::run_cli_env(
        &home,
        &[
            "plugin",
            "publish",
            dir,
            "--ref",
            "ghcr.io/casper-mars/hello:9.9.9",
        ],
        &env,
    );
    assert_eq!(tag.code, 0, "warning 不该改退出码：stderr={}", tag.stderr);
    assert!(tag.stderr.contains("warning:"), "{}", tag.stderr);
    assert!(tag.stderr.contains("9.9.9"), "{}", tag.stderr);
    assert!(tag.stderr.contains("0.1.0"), "{}", tag.stderr);
    assert!(
        tag.stderr.contains("does not match the manifest version"),
        "{}",
        tag.stderr
    );
    assert!(
        tag.stderr
            .contains("pushed ghcr.io/casper-mars/hello:9.9.9"),
        "照常推：{}",
        tag.stderr
    );
    assert_eq!(
        trace_lines(&trace).len(),
        2,
        "工具照常被调（--version + oci push）：{:?}",
        trace_lines(&trace)
    );

    // ② 仓库名与清单 name 不一致：warning + 仍退 0。
    let trace = temp.join("name-trace.log");
    let env = wkg_env(fake("ok").to_str().expect("utf8 fake wkg"), &trace);
    let name = support::run_cli_env(
        &home,
        &[
            "plugin",
            "publish",
            dir,
            "--ref",
            "ghcr.io/casper-mars/hello-plugin:0.1.0",
        ],
        &env,
    );
    assert_eq!(name.code, 0, "stderr={}", name.stderr);
    assert!(
        name.stderr.contains("does not match the manifest name"),
        "{}",
        name.stderr
    );
    assert!(name.stderr.contains("hello-plugin"), "{}", name.stderr);

    // ③ 名与版本都对得上：一条 warning 都不打。
    let trace = temp.join("clean-trace.log");
    let env = wkg_env(fake("ok").to_str().expect("utf8 fake wkg"), &trace);
    let clean = support::run_cli_env(
        &home,
        &[
            "plugin",
            "publish",
            dir,
            "--ref",
            "ghcr.io/casper-mars/hello:0.1.0",
        ],
        &env,
    );
    assert_eq!(clean.code, 0, "stderr={}", clean.stderr);
    assert!(
        !clean.stderr.contains("warning:"),
        "对得上就不该打 warning：{}",
        clean.stderr
    );

    // ④ `--json`：warning 进 data.warnings（人读那两行不进 stdout）。
    let trace = temp.join("json-trace.log");
    let env = wkg_env(fake("ok").to_str().expect("utf8 fake wkg"), &trace);
    let json = support::run_cli_env(
        &home,
        &[
            "--json",
            "plugin",
            "publish",
            dir,
            "--ref",
            "ghcr.io/casper-mars/hello:9.9.9",
        ],
        &env,
    );
    assert_eq!(json.code, 0, "stderr={}", json.stderr);
    let envelope = json.json();
    assert_eq!(envelope["ok"], true);
    let warnings = envelope["data"]["warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("data.warnings 应是数组：{envelope}"));
    assert_eq!(warnings.len(), 1, "{envelope}");
    assert!(
        warnings[0]
            .as_str()
            .expect("warning is a string")
            .contains("9.9.9"),
        "{envelope}"
    );

    // ⑤ 按 digest 固定的 ref（没有 tag）：不判 tag 那条，名对得上就一条 warning 都没有。
    let trace = temp.join("digest-trace.log");
    let env = wkg_env(fake("ok").to_str().expect("utf8 fake wkg"), &trace);
    let digest_ref = support::run_cli_env(
        &home,
        &[
            "plugin",
            "publish",
            dir,
            "--ref",
            "ghcr.io/casper-mars/hello@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ],
        &env,
    );
    assert_eq!(digest_ref.code, 0, "stderr={}", digest_ref.stderr);
    assert!(
        !digest_ref.stderr.contains("warning:"),
        "digest 形态的 ref 没有 tag，名对得上就不该提示：{}",
        digest_ref.stderr
    );
}
