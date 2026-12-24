//! `vendor.lock`（T9 / M5 方案 §6.5 / §5.7 / §8.1 步 3）：解析、越界校验、整文件摘要校验（M5-U15 的数据层）。

mod support;

use std::fs;

use cordis_plugin_store::codes;
use cordis_plugin_store::{
    load_vendor_lock, parse_vendor_lock, sha256_digest, verify_vendor_package, VendorLock,
    VendorPackage, MAX_COMPONENT_BYTES, VENDOR_VERSION,
};
use support::TempDir;

const DIGEST_A: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST_B: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// 一份合法的 `vendor.lock` 文本（一个包记录）。
fn valid_lock() -> String {
    format!(
        "vendor_version: {VENDOR_VERSION}\npackages:\n  - name: hello\n    version: 0.1.0\n    file: hello-0.1.0.wasm\n    digest: {DIGEST_A}\n"
    )
}

/// 把一份文本来回解析：先断言解析失败，再断言码是 `plugin.vendor_mismatch` 且消息含 `needle`。
fn expect_rejected(text: &str, needle: &str) {
    let error = parse_vendor_lock(text, "vendor.lock").expect_err("vendor.lock must be rejected");
    assert_eq!(
        error.code(),
        codes::VENDOR_MISMATCH,
        "message: {}",
        error.message()
    );
    assert!(
        error.message().contains(needle),
        "message should contain {needle:?}: {}",
        error.message()
    );
    assert!(
        error.message().contains("vendor.lock"),
        "{}",
        error.message()
    );
}

/// 合法的 `vendor.lock` 解析出四个字段，按 `name@version` 查得到。
#[test]
fn valid_vendor_lock_parses_into_four_fields() {
    let lock = parse_vendor_lock(&valid_lock(), "vendor.lock").expect("parse vendor.lock");
    assert_eq!(lock.packages.len(), 1);
    let package = lock.package("hello", "0.1.0").expect("hello@0.1.0");
    assert_eq!(
        package,
        &VendorPackage {
            name: "hello".to_owned(),
            version: "0.1.0".to_owned(),
            file: "hello-0.1.0.wasm".to_owned(),
            digest: DIGEST_A.to_owned(),
        }
    );
    assert!(lock.package("hello", "0.2.0").is_none(), "版本不同不命中");
    assert!(lock.package("other", "0.1.0").is_none(), "名字不同不命中");
}

/// 空文件 / 缺 `packages` = 空表（与 `cordis.lock` 同一口径：没有 vendored 包）。
#[test]
fn empty_and_packages_missing_are_an_empty_table() {
    assert_eq!(
        parse_vendor_lock("", "vendor.lock").expect("empty"),
        VendorLock::empty()
    );
    assert_eq!(
        parse_vendor_lock(
            &format!("vendor_version: {VENDOR_VERSION}\n"),
            "vendor.lock"
        )
        .expect("no packages"),
        VendorLock::empty()
    );
    assert!(VendorLock::empty().package("hello", "0.1.0").is_none());
}

/// 整份的形态错：顶层不是映射 / 未知顶层键 / 缺 `vendor_version` / 版本不支持 / `packages` 不是数组。
#[test]
fn malformed_documents_are_vendor_mismatch() {
    expect_rejected("- a\n- b\n", "must be a mapping");
    expect_rejected(
        &format!("vendor_version: {VENDOR_VERSION}\nentries: []\n"),
        "unknown top-level key `entries`",
    );
    expect_rejected("packages: []\n", "missing required field `vendor_version`");
    expect_rejected("vendor_version: 2\n", "unsupported vendor.lock version 2");
    expect_rejected(
        "vendor_version: \"one\"\n",
        "expected integer 1, got string",
    );
    expect_rejected(
        &format!("vendor_version: {VENDOR_VERSION}\npackages: {{}}\n"),
        "expected an array, got mapping",
    );
    expect_rejected(
        "vendor_version: 1\npackages:\n  - hello\n",
        "expected a mapping, got string",
    );
}

/// 条目字段错：未知键 / 缺字段 / 空串 / 名字不合法 / 版本不是 semver / 摘要形状 / 重复条目。
#[test]
fn malformed_packages_are_vendor_mismatch() {
    let head = format!("vendor_version: {VENDOR_VERSION}\npackages:\n");
    expect_rejected(
        &format!("{head}  - name: hello\n    version: 0.1.0\n    file: hello-0.1.0.wasm\n    digest: {DIGEST_A}\n    note: x\n"),
        "unknown key `note`",
    );
    expect_rejected(
        &format!("{head}  - version: 0.1.0\n"),
        "missing required field `name`",
    );
    expect_rejected(
        &format!(
            "{head}  - name: hello\n    version: 0.1.0\n    file: \"\"\n    digest: {DIGEST_A}\n"
        ),
        "must not be empty",
    );
    expect_rejected(
        &format!("{head}  - name: \"a/b\"\n    version: 0.1.0\n    file: x.wasm\n    digest: {DIGEST_A}\n"),
        "invalid plugin name",
    );
    expect_rejected(
        &format!("{head}  - name: hello\n    version: \"0.1\"\n    file: x.wasm\n    digest: {DIGEST_A}\n"),
        "must be semver",
    );
    expect_rejected(
        &format!(
            "{head}  - name: hello\n    version: 0.1.0\n    file: x.wasm\n    digest: sha256:XYZ\n"
        ),
        "must be `sha256:`",
    );
    expect_rejected(
        &format!("{head}  - name: hello\n    version: 0.1.0\n    file: x.wasm\n    digest: {DIGEST_A}\n  - name: hello\n    version: 0.1.0\n    file: y.wasm\n    digest: {DIGEST_B}\n"),
        "duplicate entry for `hello@0.1.0`",
    );
}

/// `file` 越界：指向 `vendor/` 之外（`..` / 绝对路径 / 子目录 / 统一格式的反斜杠）一律拒。
#[test]
fn files_outside_the_vendor_directory_are_rejected() {
    let head = format!("vendor_version: {VENDOR_VERSION}\npackages:\n");
    for (file, why) in [
        ("../evil.wasm", "父目录"),
        ("/etc/passwd", "绝对路径"),
        ("sub/hello.wasm", "子目录"),
        (".", "全点名"),
        ("..", "全点名"),
        ("sub\\hello.wasm", "反斜杠"),
    ] {
        expect_rejected(
            &format!("{head}  - name: hello\n    version: 0.1.0\n    file: {file}\n    digest: {DIGEST_A}\n"),
            "bare file name",
        );
        let _ = why;
    }
}

/// 整文件摘要校验（`verify_vendor_package`）：摘要正确时返回文件路径；错一个字节 / 缺文件都拒。
#[test]
fn verify_vendor_package_checks_the_whole_file_digest() {
    let temp = TempDir::new("vendor-verify");
    let vendor_dir = temp.join("vendor");
    fs::create_dir_all(&vendor_dir).expect("create vendor dir");
    let bytes = b"not really a component, just bytes for the digest".to_vec();
    fs::write(vendor_dir.join("hello-0.1.0.wasm"), &bytes).expect("write component");

    let package = VendorPackage {
        name: "hello".to_owned(),
        version: "0.1.0".to_owned(),
        file: "hello-0.1.0.wasm".to_owned(),
        digest: sha256_digest(&bytes),
    };
    let path = verify_vendor_package(&package, &vendor_dir).expect("digest matches");
    assert_eq!(path, vendor_dir.join("hello-0.1.0.wasm"));

    // 改一个字节：整文件摘要不符 → plugin.vendor_mismatch，消息带名字 + 期望 + 实际 + 路径。
    let mut tampered = bytes.clone();
    tampered[0] ^= 0xff;
    fs::write(vendor_dir.join("hello-0.1.0.wasm"), &tampered).expect("rewrite tampered component");
    let error = verify_vendor_package(&package, &vendor_dir).expect_err("tampered file");
    assert_eq!(error.code(), codes::VENDOR_MISMATCH);
    let message = error.message();
    assert!(message.contains("hello@0.1.0"), "{message}");
    assert!(message.contains("expected sha256:"), "{message}");
    assert!(message.contains("got sha256:"), "{message}");
    assert!(message.contains("hello-0.1.0.wasm"), "{message}");
    assert!(message.contains(&package.digest), "{message}");

    // 缺文件：vendor.lock 列了它但目录里没有 → 同一码，消息点明缺文件。
    fs::remove_file(vendor_dir.join("hello-0.1.0.wasm")).expect("remove component");
    let error = verify_vendor_package(&package, &vendor_dir).expect_err("missing file");
    assert_eq!(error.code(), codes::VENDOR_MISMATCH);
    assert!(
        error.message().contains("is listed in vendor.lock"),
        "{}",
        error.message()
    );
    assert!(error.message().contains("missing"), "{}", error.message());
}

/// 手搭的 `VendorPackage` 也不能越界（`file` 在校验函子里再查一次）。
#[test]
fn verify_vendor_package_rejects_a_file_outside_vendor_dir() {
    let temp = TempDir::new("vendor-escape");
    let vendor_dir = temp.join("vendor");
    fs::create_dir_all(&vendor_dir).expect("create vendor dir");
    fs::write(temp.join("outside.wasm"), b"outside").expect("write outside file");
    let package = VendorPackage {
        name: "hello".to_owned(),
        version: "0.1.0".to_owned(),
        file: "../outside.wasm".to_owned(),
        digest: sha256_digest(b"outside"),
    };
    let error = verify_vendor_package(&package, &vendor_dir).expect_err("escape rejected");
    assert_eq!(error.code(), codes::VENDOR_MISMATCH);
    assert!(
        error.message().contains("bare file name"),
        "{}",
        error.message()
    );
}

/// 从文件读：正常读回；缺文件 → `plugin.vendor_mismatch`（消息说清要 `<home>/vendor/vendor.lock`）。
#[test]
fn load_vendor_lock_reads_the_file_and_reports_a_missing_one() {
    let temp = TempDir::new("vendor-load");
    let vendor_dir = temp.join("vendor");
    fs::create_dir_all(&vendor_dir).expect("create vendor dir");
    let path = vendor_dir.join("vendor.lock");

    let error = load_vendor_lock(&path).expect_err("missing vendor.lock");
    assert_eq!(error.code(), codes::VENDOR_MISMATCH);
    assert!(
        error.message().contains("vendor.lock not found"),
        "{}",
        error.message()
    );
    assert!(
        error.message().contains("<home>/vendor/vendor.lock"),
        "{}",
        error.message()
    );

    fs::write(&path, valid_lock()).expect("write vendor.lock");
    let lock = VendorLock::load(&path).expect("load vendor.lock");
    assert_eq!(lock.packages.len(), 1);
}

/// 超大组件先按 `metadata().len()` 挡掉（评审 4）：不把整份文件读进内存，码是
/// `plugin.package_invalid`（退出 4，与 `add` 后面那道「组件太大」同一码）。
/// 用 `set_len` 造稀疏文件，所以这条用例不真的写 128 MiB。
#[test]
fn verify_vendor_package_rejects_an_oversized_component_before_reading_it() {
    let temp = TempDir::new("vendor-oversize");
    let vendor_dir = temp.join("vendor");
    fs::create_dir_all(&vendor_dir).expect("create vendor dir");
    let path = vendor_dir.join("hello-0.1.0.wasm");
    let file = fs::File::create(&path).expect("create component");
    file.set_len(MAX_COMPONENT_BYTES as u64 + 1)
        .expect("sparse oversized component");
    drop(file);

    // 摘要故意写一个「就算读进来也对不上」的值：报错必须是大小那一条，不是摘要那一条。
    let package = VendorPackage {
        name: "hello".to_owned(),
        version: "0.1.0".to_owned(),
        file: "hello-0.1.0.wasm".to_owned(),
        digest: DIGEST_A.to_owned(),
    };
    let error = verify_vendor_package(&package, &vendor_dir).expect_err("oversized component");
    assert_eq!(error.code(), codes::PACKAGE_INVALID, "{}", error.message());
    let message = error.message();
    assert!(message.contains("hello@0.1.0"), "{message}");
    assert!(
        message.contains(&format!(
            "over the {MAX_COMPONENT_BYTES}-byte component limit"
        )),
        "{message}"
    );
    assert!(
        message.contains(&(MAX_COMPONENT_BYTES as u64 + 1).to_string()),
        "消息要带实际字节数：{message}"
    );
    assert!(
        !message.contains("digest mismatch"),
        "不该走到摘要比对：{message}"
    );
}
