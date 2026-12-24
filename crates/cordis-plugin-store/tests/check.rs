//! 结构检查（D1–D4 / D7 / D8 / D10）：每类 finding 一条用例 + 只读断言。

mod support;

use std::fs;
use std::path::Path;

use cordis_plugin_store::codes;
use cordis_plugin_store::{
    check_structure, locate_version, sha256_digest, Home, InstalledVersion, Lock, LockedPlugin,
    Severity, Source, VersionDefect, COMPONENT_INVALID_PREFIX, DIGEST_MISMATCH_PREFIX,
};
use support::{append_raw_section, hello_component, manifest_text, TempDir};

fn build_lock(home: &Home, digest: &str, manifest_sha256: &str, active: Option<&str>) -> Lock {
    let mut lock = Lock::empty();
    let mut plugin = LockedPlugin::new("hello");
    plugin.active = active.map(str::to_owned);
    plugin.installed.push(InstalledVersion {
        version: "0.1.0".to_owned(),
        source: Source::local("/tmp/hello"),
        digest: digest.to_owned(),
        manifest_sha256: manifest_sha256.to_owned(),
        api: ">=0.1.0 <0.2.0".to_owned(),
        capabilities: vec!["log".to_owned()],
        installed_at: "2026-12-23T12:00:00Z".to_owned(),
    });
    lock.plugins.push(plugin);
    lock.write(&home.lock_file()).expect("write lock");
    lock
}

/// 一份对得上的 home：hello 0.1.0 已装且 active，托管行也在。
fn setup(label: &str) -> (TempDir, Home) {
    let temp = TempDir::new(label);
    let home = Home::resolve(Some(temp.path()), None, None, Path::new("/work")).expect("home");
    home.ensure_dirs().expect("ensure dirs");
    let manifest = manifest_text("hello", "0.1.0", "hello.wasm");
    let component = hello_component();
    let dir = home.version_dir("hello", "0.1.0");
    fs::create_dir_all(&dir).expect("version dir");
    fs::write(dir.join("manifest.yaml"), &manifest).expect("write manifest");
    fs::write(dir.join("hello.wasm"), &component).expect("write component");
    build_lock(
        &home,
        &sha256_digest(&component),
        &sha256_digest(manifest.as_bytes()),
        Some("0.1.0"),
    );
    fs::write(
        home.plugins_yaml(),
        "- id: hello\n  name: hello\n  disabled: false\n",
    )
    .expect("write entries");
    (temp, home)
}

fn codes_of(findings: &[cordis_plugin_store::Finding]) -> Vec<&'static str> {
    findings.iter().map(|finding| finding.code).collect()
}

/// 对得上的 home 没有 finding；空 home（目录都不存在）也没有，且检查不建目录。
#[test]
fn clean_homes_have_no_findings_and_are_not_created() {
    let (_temp, home) = setup("check-clean");
    let findings = check_structure(&home);
    assert!(findings.is_empty(), "clean home findings: {findings:?}");

    let temp = TempDir::new("check-missing");
    let home = Home::resolve(
        Some(&temp.join("absent-home")),
        None,
        None,
        Path::new("/work"),
    )
    .expect("home");
    let findings = check_structure(&home);
    assert!(findings.is_empty(), "absent home findings: {findings:?}");
    assert!(!home.root().exists(), "只读检查不建目录");
}

/// D2：目录缺 / 清单缺 / 组件缺都归 `plugin.store_missing`（错误级，带路径与插件版本）。
#[test]
fn missing_version_directory_manifest_and_component_are_store_missing() {
    // 目录缺。
    let (_temp, home) = setup("missing-dir");
    fs::remove_dir_all(home.version_dir("hello", "0.1.0")).expect("remove version dir");
    let findings = check_structure(&home);
    let missing: Vec<_> = findings
        .iter()
        .filter(|f| f.code == codes::STORE_MISSING)
        .collect();
    assert_eq!(missing.len(), 1, "findings: {findings:?}");
    assert_eq!(missing[0].severity, Severity::Error);
    assert_eq!(missing[0].plugin.as_deref(), Some("hello"));
    assert_eq!(missing[0].version.as_deref(), Some("0.1.0"));
    assert!(missing[0]
        .path
        .as_ref()
        .unwrap()
        .ends_with("plugins/hello/0.1.0"));
    assert!(missing[0].message.contains("version directory is missing"));

    // 清单缺。
    let (_temp, home) = setup("missing-manifest");
    fs::remove_file(home.version_dir("hello", "0.1.0").join("manifest.yaml"))
        .expect("remove manifest");
    let findings = check_structure(&home);
    let missing: Vec<_> = findings
        .iter()
        .filter(|f| f.code == codes::STORE_MISSING)
        .collect();
    assert_eq!(missing.len(), 1, "findings: {findings:?}");
    assert!(missing[0].message.contains("manifest.yaml"));
    assert!(missing[0].path.as_ref().unwrap().ends_with("manifest.yaml"));

    // 组件缺。
    let (_temp, home) = setup("missing-component");
    fs::remove_file(home.version_dir("hello", "0.1.0").join("hello.wasm"))
        .expect("remove component");
    let findings = check_structure(&home);
    let missing: Vec<_> = findings
        .iter()
        .filter(|f| f.code == codes::STORE_MISSING)
        .collect();
    assert_eq!(missing.len(), 1, "findings: {findings:?}");
    assert!(missing[0].message.contains("hello.wasm"));
    assert!(missing[0].path.as_ref().unwrap().ends_with("hello.wasm"));
}

/// D3：`sha256(载荷) != lock.digest` → `plugin.digest_mismatch`（消息给期望值与实际值）。
#[test]
fn payload_digest_mismatch_is_reported() {
    let (_temp, home) = setup("digest-mismatch");
    let manifest = manifest_text("hello", "0.1.0", "hello.wasm");
    let wrong = sha256_digest(b"not the payload");
    build_lock(
        &home,
        &wrong,
        &sha256_digest(manifest.as_bytes()),
        Some("0.1.0"),
    );
    let findings = check_structure(&home);
    let digest: Vec<_> = findings
        .iter()
        .filter(|f| f.code == codes::DIGEST_MISMATCH)
        .collect();
    assert_eq!(digest.len(), 1, "findings: {findings:?}");
    assert_eq!(digest[0].severity, Severity::Error);
    assert_eq!(digest[0].plugin.as_deref(), Some("hello"));
    assert_eq!(digest[0].version.as_deref(), Some("0.1.0"));
    assert!(digest[0].path.as_ref().unwrap().ends_with("hello.wasm"));
    assert!(
        digest[0].message.contains(&wrong),
        "消息要带期望值：{}",
        digest[0].message
    );
    assert!(
        digest[0]
            .message
            .contains(&sha256_digest(&hello_component())),
        "消息要带实际值：{}",
        digest[0].message
    );

    // 组件被改过（多了一个别的自定义段）→ 载荷摘要变 → digest_mismatch。
    let (_temp, home) = setup("digest-tampered");
    let tampered = append_raw_section(&hello_component(), "x-extra", b"changed");
    fs::write(
        home.version_dir("hello", "0.1.0").join("hello.wasm"),
        &tampered,
    )
    .expect("tamper component");
    let findings = check_structure(&home);
    assert!(
        findings.iter().any(|f| f.code == codes::DIGEST_MISMATCH),
        "改过的组件要报 digest_mismatch：{findings:?}"
    );
}

/// D3 的口径：store 里的组件保留 `cordis.manifest` 段时按载荷（剥段）算摘要，不算 mismatch。
#[test]
fn component_with_an_embedded_section_is_digested_by_payload() {
    let temp = TempDir::new("digest-payload");
    let home = Home::resolve(Some(temp.path()), None, None, Path::new("/work")).expect("home");
    home.ensure_dirs().expect("ensure dirs");
    let manifest = manifest_text("hello", "0.1.0", "hello.wasm");
    let raw_manifest = manifest.as_bytes();
    let component = hello_component();
    let packaged = cordis_plugin_store::embed_manifest(&component, raw_manifest, "/pkg/hello.wasm")
        .expect("embed manifest");
    let dir = home.version_dir("hello", "0.1.0");
    fs::create_dir_all(&dir).expect("version dir");
    fs::write(dir.join("manifest.yaml"), &manifest).expect("write manifest");
    fs::write(dir.join("hello.wasm"), &packaged).expect("write packaged component");
    build_lock(
        &home,
        &sha256_digest(&component),
        &sha256_digest(manifest.as_bytes()),
        Some("0.1.0"),
    );
    fs::write(
        home.plugins_yaml(),
        "- id: hello\n  name: hello\n  disabled: false\n",
    )
    .unwrap();
    let findings = check_structure(&home);
    assert!(findings.is_empty(), "带段的组件按载荷算摘要：{findings:?}");
}

/// D4：`sha256(manifest.yaml) != lock.manifest_sha256` → `plugin.manifest_mismatch`。
#[test]
fn manifest_digest_mismatch_is_reported() {
    let (_temp, home) = setup("manifest-mismatch");
    let manifest = manifest_text("hello", "0.1.0", "hello.wasm");
    let wrong = sha256_digest(b"other manifest");
    build_lock(
        &home,
        &sha256_digest(&hello_component()),
        &wrong,
        Some("0.1.0"),
    );
    let findings = check_structure(&home);
    let mismatch: Vec<_> = findings
        .iter()
        .filter(|f| f.code == codes::MANIFEST_MISMATCH)
        .collect();
    assert_eq!(mismatch.len(), 1, "findings: {findings:?}");
    assert_eq!(mismatch[0].severity, Severity::Error);
    assert_eq!(mismatch[0].plugin.as_deref(), Some("hello"));
    assert_eq!(mismatch[0].version.as_deref(), Some("0.1.0"));
    assert!(mismatch[0]
        .path
        .as_ref()
        .unwrap()
        .ends_with("manifest.yaml"));
    assert!(
        mismatch[0].message.contains(&wrong),
        "消息要带期望值：{}",
        mismatch[0].message
    );
    assert!(
        mismatch[0]
            .message
            .contains(&sha256_digest(manifest.as_bytes())),
        "消息要带实际值：{}",
        mismatch[0].message
    );
}

/// D1 / D7：锁解析不了、`lock_version` 不支持、指针悬空都归 `plugin.lock_broken`；
/// 锁坏时条目引用检查跳过（不误报 entry_broken）。
#[test]
fn lock_broken_covers_parse_version_and_dangling_pointers() {
    let (_temp, home) = setup("lock-broken-version");
    fs::write(home.lock_file(), "lock_version: 2\nplugins: []\n").expect("write bad lock");
    let findings = check_structure(&home);
    assert_eq!(
        codes_of(&findings),
        vec![codes::LOCK_BROKEN],
        "findings: {findings:?}"
    );
    assert_eq!(findings[0].severity, Severity::Error);
    assert_eq!(
        findings[0].path.as_deref(),
        Some(home.lock_file().display().to_string().as_str())
    );
    assert!(
        findings[0].message.contains("lock_version"),
        "{}",
        findings[0].message
    );

    // D7：指针悬空（active 指向 installed 外面）。
    let (_temp, home) = setup("lock-dangling");
    let dangling = format!(
        "lock_version: 1\nplugins:\n  - name: hello\n    active: \"0.9.9\"\n    installed:\n      - version: 0.1.0\n        source:\n          kind: local\n          path: /tmp/hello\n        digest: \"{}\"\n        manifest_sha256: \"{}\"\n        api: \">=0.1.0 <0.2.0\"\n        capabilities: [log]\n        installed_at: \"2026-12-23T12:00:00Z\"\n",
        sha256_digest(&hello_component()),
        sha256_digest(b"anything")
    );
    fs::write(home.lock_file(), dangling).expect("write dangling lock");
    let findings = check_structure(&home);
    let broken: Vec<_> = findings
        .iter()
        .filter(|f| f.code == codes::LOCK_BROKEN)
        .collect();
    assert_eq!(broken.len(), 1, "findings: {findings:?}");
    assert!(
        broken[0].message.contains("active"),
        "{}",
        broken[0].message
    );
    assert!(broken[0].message.contains("0.9.9"), "{}", broken[0].message);
    assert!(
        !findings
            .iter()
            .any(|f| f.code == codes::ENTRY_BROKEN || f.code == codes::DIGEST_MISMATCH),
        "锁坏了就不再做版本 / 引用检查：{findings:?}"
    );
}

/// D8：`plugins.yaml` 坏、同名重复、id 冲突归 `plugin.entries_broken`。
#[test]
fn broken_entries_file_duplicates_and_id_conflicts_are_entries_broken() {
    // 坏 YAML / !!js。
    let (_temp, home) = setup("entries-bad");
    fs::write(
        home.plugins_yaml(),
        "- id: hello\n  name: hello\n  config: !!js x()\n",
    )
    .unwrap();
    let findings = check_structure(&home);
    assert_eq!(
        codes_of(&findings),
        vec![codes::ENTRIES_BROKEN],
        "findings: {findings:?}"
    );
    assert!(findings[0].path.as_ref().unwrap().ends_with("plugins.yaml"));
    assert_eq!(findings[0].severity, Severity::Error);

    // 同名重复。
    let (_temp, home) = setup("entries-duplicate-name");
    fs::write(
        home.plugins_yaml(),
        "- id: a\n  name: hello\n  disabled: false\n- id: b\n  name: hello\n  disabled: false\n",
    )
    .unwrap();
    let findings = check_structure(&home);
    let broken: Vec<_> = findings
        .iter()
        .filter(|f| f.code == codes::ENTRIES_BROKEN)
        .collect();
    assert_eq!(broken.len(), 1, "findings: {findings:?}");
    assert!(
        broken[0].message.contains("duplicate managed entry"),
        "{}",
        broken[0].message
    );
    assert!(broken[0].message.contains("hello"));

    // id 冲突（两行同 id）。
    let (_temp, home) = setup("entries-duplicate-id");
    fs::write(
        home.plugins_yaml(),
        "- id: shared\n  name: hello\n  disabled: false\n- id: shared\n  name: hello\n  disabled: false\n",
    )
    .unwrap();
    let findings = check_structure(&home);
    assert!(
        findings
            .iter()
            .any(|f| f.code == codes::ENTRIES_BROKEN && f.message.contains("duplicate entry id")),
        "id 冲突要报 entries_broken：{findings:?}"
    );
}

/// D8：托管行引用未装插件 / 没有 active 的插件归 `plugin.entry_broken`。
#[test]
fn entries_referencing_uninstalled_or_inactive_plugins_are_entry_broken() {
    // 引用未装插件。
    let (_temp, home) = setup("entry-uninstalled");
    fs::write(
        home.plugins_yaml(),
        "- id: hello\n  name: hello\n  disabled: false\n- id: ghost\n  name: ghost\n  disabled: false\n",
    )
    .unwrap();
    let findings = check_structure(&home);
    let broken: Vec<_> = findings
        .iter()
        .filter(|f| f.code == codes::ENTRY_BROKEN)
        .collect();
    assert_eq!(broken.len(), 1, "findings: {findings:?}");
    assert_eq!(broken[0].severity, Severity::Error);
    assert_eq!(broken[0].plugin.as_deref(), Some("ghost"));
    assert!(
        broken[0].message.contains("not installed"),
        "{}",
        broken[0].message
    );

    // 已装但没有 active。
    let (_temp, home) = setup("entry-no-active");
    let manifest = manifest_text("hello", "0.1.0", "hello.wasm");
    build_lock(
        &home,
        &sha256_digest(&hello_component()),
        &sha256_digest(manifest.as_bytes()),
        None,
    );
    let findings = check_structure(&home);
    let broken: Vec<_> = findings
        .iter()
        .filter(|f| f.code == codes::ENTRY_BROKEN)
        .collect();
    assert_eq!(broken.len(), 1, "findings: {findings:?}");
    assert_eq!(broken[0].plugin.as_deref(), Some("hello"));
    assert!(
        broken[0].message.contains("no active version"),
        "{}",
        broken[0].message
    );
}

/// D10：`plugins/` 下有锁里没有的版本目录 → `plugin.store_orphan`（警告级）。
#[test]
fn orphan_version_directories_are_warnings() {
    let (_temp, home) = setup("orphan");
    fs::create_dir_all(home.version_dir("hello", "9.9.9")).expect("orphan version dir");
    fs::create_dir_all(home.version_dir("ghost", "0.1.0")).expect("orphan plugin dir");
    let findings = check_structure(&home);
    assert_eq!(
        codes_of(&findings),
        vec![codes::STORE_ORPHAN, codes::STORE_ORPHAN],
        "findings: {findings:?}"
    );
    for finding in &findings {
        assert_eq!(finding.severity, Severity::Warning, "孤儿目录是警告级");
        assert!(finding.path.as_ref().unwrap().contains("plugins/"));
    }
    let hello_orphan = findings
        .iter()
        .find(|f| f.plugin.as_deref() == Some("hello"))
        .unwrap();
    assert_eq!(hello_orphan.version.as_deref(), Some("9.9.9"));
    let ghost_orphan = findings
        .iter()
        .find(|f| f.plugin.as_deref() == Some("ghost"))
        .unwrap();
    assert_eq!(ghost_orphan.version.as_deref(), Some("0.1.0"));
}

/// 清单的 `entry` 跳出版本目录：不出去读文件，报 `plugin.store_missing`（越界）。
#[test]
fn escaping_manifest_entry_is_store_missing() {
    let (_temp, home) = setup("entry-escape");
    let manifest = manifest_text("hello", "0.1.0", "../evil.wasm");
    fs::write(
        home.version_dir("hello", "0.1.0").join("manifest.yaml"),
        &manifest,
    )
    .unwrap();
    build_lock(
        &home,
        &sha256_digest(&hello_component()),
        &sha256_digest(manifest.as_bytes()),
        Some("0.1.0"),
    );
    let findings = check_structure(&home);
    let missing: Vec<_> = findings
        .iter()
        .filter(|f| f.code == codes::STORE_MISSING)
        .collect();
    assert_eq!(missing.len(), 1, "findings: {findings:?}");
    assert!(
        missing[0].message.contains("escapes"),
        "{}",
        missing[0].message
    );
}

/// 只读：检查前后整棵 home 逐字节相同（不修文件、不建目录、不删临时文件）。
#[test]
fn check_structure_never_modifies_any_file() {
    let (_temp, home) = setup("read-only");
    // 造一堆 finding：坏清单摘要 + 孤儿目录 + 悬空条目。
    let manifest = manifest_text("hello", "0.1.0", "hello.wasm");
    build_lock(
        &home,
        &sha256_digest(&hello_component()),
        &sha256_digest(b"wrong manifest"),
        Some("0.1.0"),
    );
    fs::create_dir_all(home.version_dir("hello", "9.9.9")).unwrap();
    fs::write(
        home.plugins_yaml(),
        "- id: hello\n  name: hello\n  disabled: false\n- id: ghost\n  name: ghost\n  disabled: false\n",
    )
    .unwrap();
    let _ = manifest;
    let before = snapshot(home.root());
    let findings = check_structure(&home);
    assert!(!findings.is_empty(), "要真的查出 finding");
    let after = snapshot(home.root());
    assert_eq!(before, after, "check_structure 必须只读");
}

/// 版本遍历的排序是 semver 序（与锁写回同一条 `version_key`）：`0.9.0` 在 `0.10.0` 前，不是字典序。
#[test]
fn installed_versions_are_checked_in_semver_order() {
    let temp = TempDir::new("semver-order");
    let home = Home::resolve(Some(temp.path()), None, None, Path::new("/work")).expect("home");
    home.ensure_dirs().expect("ensure dirs");
    for version in ["0.10.0", "0.9.0"] {
        let manifest = manifest_text("hello", version, "hello.wasm");
        let dir = home.version_dir("hello", version);
        fs::create_dir_all(&dir).expect("version dir");
        fs::write(dir.join("manifest.yaml"), &manifest).expect("write manifest");
        fs::write(dir.join("hello.wasm"), hello_component()).expect("write component");
    }
    // 锁里两个版本都记一个错的载荷摘要：每个版本各落一条 digest_mismatch，顺序看 semver 序。
    let mut lock = Lock::empty();
    let mut plugin = LockedPlugin::new("hello");
    plugin.active = Some("0.10.0".to_owned());
    for version in ["0.10.0", "0.9.0"] {
        let manifest = manifest_text("hello", version, "hello.wasm");
        plugin.installed.push(InstalledVersion {
            version: version.to_owned(),
            source: Source::local("/tmp/hello"),
            digest: sha256_digest(b"not the payload"),
            manifest_sha256: sha256_digest(manifest.as_bytes()),
            api: ">=0.1.0 <0.2.0".to_owned(),
            capabilities: vec!["log".to_owned()],
            installed_at: "2026-12-23T12:00:00Z".to_owned(),
        });
    }
    lock.plugins.push(plugin);
    lock.write(&home.lock_file()).expect("write lock");

    let findings = check_structure(&home);
    let versions: Vec<&str> = findings
        .iter()
        .filter(|finding| finding.code == codes::DIGEST_MISMATCH)
        .map(|finding| finding.version.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(
        versions,
        vec!["0.9.0", "0.10.0"],
        "版本遍历按 semver 序（0.9.0 < 0.10.0）"
    );
}

/// D3 的两种来源用固定消息前缀区分（同码 `plugin.digest_mismatch`，按码分桶时能分得开）。
#[test]
fn digest_mismatch_messages_carry_the_fixed_source_prefix() {
    // 来源一：组件合法、实算摘要与锁不符。
    let (_temp, home) = setup("prefix-mismatch");
    let manifest = manifest_text("hello", "0.1.0", "hello.wasm");
    let wrong = sha256_digest(b"not the payload");
    build_lock(
        &home,
        &wrong,
        &sha256_digest(manifest.as_bytes()),
        Some("0.1.0"),
    );
    let findings = check_structure(&home);
    let finding = findings
        .iter()
        .find(|finding| finding.code == codes::DIGEST_MISMATCH)
        .expect("digest_mismatch finding");
    assert!(
        finding.message.contains(&format!(
            ": {DIGEST_MISMATCH_PREFIX} expected {wrong}, got "
        )),
        "来源一要用固定前缀：{}",
        finding.message
    );
    assert!(!finding.message.contains(COMPONENT_INVALID_PREFIX));

    // 来源二：组件字节不合法（算不出载荷摘要）。
    let (_temp, home) = setup("prefix-invalid");
    fs::write(
        home.version_dir("hello", "0.1.0").join("hello.wasm"),
        b"not wasm",
    )
    .expect("write garbage component");
    let findings = check_structure(&home);
    let finding = findings
        .iter()
        .find(|finding| finding.code == codes::DIGEST_MISMATCH)
        .expect("digest_mismatch finding for an invalid component");
    assert!(
        finding.message.contains(&format!(
            ": {COMPONENT_INVALID_PREFIX} payload digest cannot be computed:"
        )),
        "来源二要用固定前缀：{}",
        finding.message
    );
    assert!(!finding.message.contains(DIGEST_MISMATCH_PREFIX));
}

/// `Severity` 的排序口径：`Error` 最重（`max()` 拿到的就是最重的级别）。
#[test]
fn severity_orders_error_as_the_heaviest() {
    assert!(Severity::Error > Severity::Warning);
    assert!(Severity::Warning > Severity::Info);
    assert_eq!(Severity::Info.weight(), 0);
    assert_eq!(Severity::Error.weight(), 2);
    let most_severe = [Severity::Info, Severity::Error, Severity::Warning]
        .into_iter()
        .max();
    assert_eq!(
        most_severe,
        Some(Severity::Error),
        "max() 必须拿到最重的 Error"
    );
}

/// D2 的唯一实现 `locate_version` + `VersionFiles::component`（`doctor` 的 D2 与宿主解析期同源）：
/// 三件都在 → 读得出来；缺哪件回哪一类 defect；清单读不出 `entry` → `Ok(None)`（归清单校验那一层）。
#[test]
fn locate_version_and_component_are_the_shared_d2_criterion() {
    let (_temp, home) = setup("locate-version");
    let files = locate_version(&home, "hello", "0.1.0").expect("dir + manifest present");
    assert_eq!(files.dir, home.version_dir("hello", "0.1.0"));
    assert_eq!(
        files.manifest_bytes,
        fs::read(&files.manifest_path).expect("read manifest")
    );
    let component = files
        .component()
        .expect("no defect")
        .expect("manifest has an entry");
    assert_eq!(component.entry, "hello.wasm");
    assert_eq!(component.bytes, hello_component());
    assert_eq!(component.path, files.dir.join("hello.wasm"));

    // 版本目录缺。
    fs::remove_dir_all(home.version_dir("hello", "0.1.0")).expect("remove dir");
    match locate_version(&home, "hello", "0.1.0") {
        Err(VersionDefect::MissingDirectory { dir }) => {
            assert_eq!(dir, home.version_dir("hello", "0.1.0"));
        }
        other => panic!("expected MissingDirectory, got {other:?}"),
    }

    // 清单缺。
    let (_temp, home) = setup("locate-manifest");
    fs::remove_file(home.version_dir("hello", "0.1.0").join("manifest.yaml"))
        .expect("remove manifest");
    match locate_version(&home, "hello", "0.1.0") {
        Err(VersionDefect::MissingManifest { path }) => {
            assert!(path.ends_with("manifest.yaml"), "{}", path.display());
        }
        other => panic!("expected MissingManifest, got {other:?}"),
    }

    // 组件缺（目录与清单都在）。
    let (_temp, home) = setup("locate-component");
    fs::remove_file(home.version_dir("hello", "0.1.0").join("hello.wasm"))
        .expect("remove component");
    let files = locate_version(&home, "hello", "0.1.0").expect("dir + manifest present");
    match files.component() {
        Err(VersionDefect::ComponentUnreadable { entry, path, .. }) => {
            assert_eq!(entry, "hello.wasm");
            assert!(path.ends_with("hello.wasm"), "{}", path.display());
        }
        other => panic!("expected ComponentUnreadable, got {other:?}"),
    }

    // 清单读不出 `entry`：D2 不报缺件（归清单校验那一层）。
    let (_temp, home) = setup("locate-no-entry");
    fs::write(
        home.version_dir("hello", "0.1.0").join("manifest.yaml"),
        "manifest: 1\n",
    )
    .expect("write manifest");
    let files = locate_version(&home, "hello", "0.1.0").expect("dir + manifest present");
    assert!(
        files.component().expect("no defect").is_none(),
        "读不出 entry 时 D2 不报缺件"
    );

    // `entry` 越界。
    let (_temp, home) = setup("locate-escape");
    let manifest = manifest_text("hello", "0.1.0", "../evil.wasm");
    fs::write(
        home.version_dir("hello", "0.1.0").join("manifest.yaml"),
        &manifest,
    )
    .expect("write manifest");
    let files = locate_version(&home, "hello", "0.1.0").expect("dir + manifest present");
    match files.component() {
        Err(VersionDefect::EscapingEntry { entry, .. }) => assert_eq!(entry, "../evil.wasm"),
        other => panic!("expected EscapingEntry, got {other:?}"),
    }
}

/// 目录树快照：相对路径 → 文件内容（目录记 `None`），按路径排序。
fn snapshot(root: &Path) -> Vec<(String, Option<Vec<u8>>)> {
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort_by(|left, right| left.0.cmp(&right.0));
    out
}

fn walk(root: &Path, current: &Path, out: &mut Vec<(String, Option<Vec<u8>>)>) {
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        if path.is_dir() {
            out.push((relative, None));
            walk(root, &path, out);
        } else {
            out.push((relative, Some(fs::read(&path).unwrap_or_default())));
        }
    }
}
