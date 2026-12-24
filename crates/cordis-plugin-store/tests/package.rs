//! 包格式：`cordis.manifest` 段往返 + 载荷摘要；缺段 / 多段 / 超大 / 非 UTF-8（M5-U02 / M5-U03）。

mod support;

use std::fs;

use cordis_plugin_store::codes;
use cordis_plugin_store::{
    embed_manifest, sha256_digest, Package, MAX_COMPONENT_BYTES, MAX_MANIFEST_BYTES, SECTION_NAME,
};
use support::{append_raw_section, fixture_dir, hello_component};

const MANIFEST: &[u8] = b"manifest: 1\nname: hello\nversion: 0.1.0\nruntime: wasm-component\napi: \">=0.1.0 <0.2.0\"\nentry: hello.wasm\ncapabilities: [log]\n";

/// 往返一致：pack → 读回 → 摘要一致；纯追加（前面字节一个不动）；两次 pack 字节相同。
#[test]
fn embed_round_trip_keeps_payload_digest_and_is_deterministic() {
    let component = hello_component();
    let first = embed_manifest(&component, MANIFEST, "/pkg/hello.wasm").expect("embed");
    let second = embed_manifest(&component, MANIFEST, "/pkg/hello.wasm").expect("embed again");
    assert_eq!(first, second, "两次 pack 字节相同");
    assert_eq!(
        &first[..component.len()],
        &component[..],
        "前面字节一个不动（纯追加）"
    );
    assert!(first.len() > component.len());

    let package = Package::read(first.clone(), "/pkg/hello.wasm").expect("read package");
    assert_eq!(package.manifest(), Some(MANIFEST));
    assert_eq!(
        package.manifest_text(),
        Some(std::str::from_utf8(MANIFEST).unwrap())
    );
    assert_eq!(package.bytes(), first.as_slice());
    assert_eq!(
        package.digest(),
        sha256_digest(&component),
        "载荷摘要 = 去掉段后其余字节的 sha256"
    );
    assert_eq!(package.digest(), sha256_digest(&first[..component.len()]));

    // 再读一遍拿到的还是同一个摘要（读不重编码）。
    let again = Package::read(first.clone(), "/pkg/hello.wasm").expect("read again");
    assert_eq!(again.digest(), package.digest());
}

/// 目录形态（没有段）：摘要 = `sha256(组件)`；带段时同样按剥段算。
#[test]
fn directory_form_digest_equals_sha256_of_the_component() {
    let component = hello_component();
    let package =
        Package::open(component.clone(), "/dir/hello.wasm").expect("open plain component");
    assert!(package.manifest().is_none());
    assert!(package.manifest_text().is_none());
    assert_eq!(package.digest(), sha256_digest(&component));

    let packed = embed_manifest(&component, MANIFEST, "/pkg/hello.wasm").expect("embed");
    let package = Package::open(packed, "/dir/hello.wasm").expect("open embedded component");
    assert_eq!(package.manifest(), Some(MANIFEST));
    assert_eq!(package.digest(), sha256_digest(&component));
}

/// 单文件包必须恰好一个 `cordis.manifest` 段：缺段与多段都拒，消息带文件与实际找到的段名。
#[test]
fn read_requires_exactly_one_manifest_section() {
    let component = hello_component();
    let error = Package::read(component.clone(), "/pkg/hello.wasm").expect_err("缺段要拒");
    assert_eq!(error.code(), codes::PACKAGE_INVALID);
    assert!(error.message().contains("/pkg/hello.wasm"));
    assert!(error.message().contains("cordis.manifest"));
    assert!(
        error.message().contains("missing"),
        "消息要说明缺段：{}",
        error.message()
    );
    assert!(
        error.message().contains("found sections"),
        "消息要列实际找到的段名：{}",
        error.message()
    );

    // 多段：手工追两次段。
    let twice = append_raw_section(
        &append_raw_section(&component, SECTION_NAME, MANIFEST),
        SECTION_NAME,
        b"manifest: 1\n",
    );
    let error = Package::read(twice, "/pkg/twice.wasm").expect_err("多段要拒");
    assert_eq!(error.code(), codes::PACKAGE_INVALID);
    assert!(
        error.message().contains("more than one"),
        "{}",
        error.message()
    );
    assert!(error.message().contains("found 2"), "{}", error.message());
}

/// 段名按字节比较：`Cordis.Manifest` / `cordis.manifest2` 都不算清单段。
#[test]
fn section_name_is_compared_by_bytes() {
    let component = hello_component();
    for name in ["Cordis.Manifest", "cordis.manifest2", "cordis.manifest "] {
        let with_other = append_raw_section(&component, name, MANIFEST);
        let error = Package::read(with_other, "/pkg/hello.wasm").expect_err("别的段名不算清单段");
        assert_eq!(error.code(), codes::PACKAGE_INVALID);
        assert!(
            error.message().contains(name),
            "消息要列出实际找到的段名（{name}）：{}",
            error.message()
        );
    }
    // 精确的名字才算。
    let exact = append_raw_section(&component, SECTION_NAME, MANIFEST);
    let package = Package::read(exact, "/pkg/hello.wasm").expect("exact section name matches");
    assert_eq!(package.manifest(), Some(MANIFEST));
}

/// 清单超过 64 KiB：读与写两边都拒（`plugin.package_invalid`）。
#[test]
fn oversized_manifest_is_rejected() {
    let component = hello_component();
    let big = vec![b'a'; MAX_MANIFEST_BYTES + 1];
    let error = embed_manifest(&component, &big, "/pkg/big.wasm").expect_err("超大清单要拒");
    assert_eq!(error.code(), codes::PACKAGE_INVALID);
    assert!(
        error.message().contains("manifest is too large"),
        "{}",
        error.message()
    );

    let crafted = append_raw_section(&component, SECTION_NAME, &big);
    let error = Package::read(crafted, "/pkg/big.wasm").expect_err("读超大清单要拒");
    assert_eq!(error.code(), codes::PACKAGE_INVALID);
    assert!(error.message().contains("too large"), "{}", error.message());

    // 恰好 64 KiB 可以。
    let exact = vec![b'a'; MAX_MANIFEST_BYTES];
    let packed = embed_manifest(&component, &exact, "/pkg/exact.wasm").expect("64 KiB 可以");
    let package = Package::read(packed, "/pkg/exact.wasm").expect("read exact");
    assert_eq!(
        package.manifest().map(|bytes| bytes.len()),
        Some(MAX_MANIFEST_BYTES)
    );
}

/// 组件超过 128 MiB：读与写两边都拒（先看大小，不去解析）。
#[test]
fn oversized_component_is_rejected() {
    let big = vec![0u8; MAX_COMPONENT_BYTES + 1];
    let error = Package::read(big.clone(), "/pkg/big.wasm").expect_err("超大组件要拒");
    assert_eq!(error.code(), codes::PACKAGE_INVALID);
    assert!(error.message().contains("too large"), "{}", error.message());

    let error = embed_manifest(&big, MANIFEST, "/pkg/big.wasm").expect_err("超大组件 pack 要拒");
    assert_eq!(error.code(), codes::PACKAGE_INVALID);
    assert!(error.message().contains("too large"), "{}", error.message());
}

/// 清单不是合法 UTF-8：读与写两边都拒（`plugin.package_invalid`）。
#[test]
fn non_utf8_manifest_is_rejected() {
    let component = hello_component();
    let bad = [0xff_u8, 0xfe, 0x00, 0x80];
    let error = embed_manifest(&component, &bad, "/pkg/bad.wasm").expect_err("非 UTF-8 清单要拒");
    assert_eq!(error.code(), codes::PACKAGE_INVALID);
    assert!(error.message().contains("UTF-8"), "{}", error.message());

    let crafted = append_raw_section(&component, SECTION_NAME, &bad);
    let error = Package::read(crafted, "/pkg/bad.wasm").expect_err("读非 UTF-8 清单要拒");
    assert_eq!(error.code(), codes::PACKAGE_INVALID);
    assert!(error.message().contains("UTF-8"), "{}", error.message());
}

/// 写：非 component / 已经带清单段的组件都拒；读：不是合法 component 的字节拒。
#[test]
fn embed_rejects_non_components_and_already_embedded_components() {
    let error = embed_manifest(b"not wasm at all", MANIFEST, "/pkg/garbage.wasm")
        .expect_err("不是 component 要拒");
    assert_eq!(error.code(), codes::PACKAGE_INVALID);
    assert!(error.message().contains("component"), "{}", error.message());

    let component = hello_component();
    let packed = embed_manifest(&component, MANIFEST, "/pkg/hello.wasm").expect("embed");
    let error = embed_manifest(&packed, MANIFEST, "/pkg/hello.wasm")
        .expect_err("已带段再 pack 会变两段，要拒");
    assert_eq!(error.code(), codes::PACKAGE_INVALID);
    assert!(
        error.message().contains("already has"),
        "{}",
        error.message()
    );

    let error = Package::read(vec![0x00, 0x61, 0x73, 0x6d], "/pkg/garbage.wasm")
        .expect_err("非法 component 要拒");
    assert_eq!(error.code(), codes::PACKAGE_INVALID);
    assert!(
        error
            .message()
            .contains("not a valid WebAssembly component"),
        "{}",
        error.message()
    );
}

/// 本卡建的「改载荷摘要」坏包夹具：可被 T4 复用；载荷摘要与清单声明的 `digest` 不符，
/// 且夹具逐字节等于 `embed_manifest(component, manifest)` 的产物（证明它按同一条规则生成）。
#[test]
fn bad_digest_fixture_uses_the_same_rule_and_disagrees_with_its_declared_digest() {
    let dir = fixture_dir("bad-digest");
    let component = fs::read(dir.join("component.wasm")).expect("fixture component");
    let manifest = fs::read(dir.join("manifest.yaml")).expect("fixture manifest");
    let packaged = fs::read(dir.join("hello.wasm")).expect("fixture package");
    assert_eq!(component, hello_component(), "夹具的组件就是 hello 夹具");

    let package = Package::read(
        packaged.clone(),
        &dir.join("hello.wasm").display().to_string(),
    )
    .expect("fixture package parses");
    assert_eq!(
        package.manifest(),
        Some(manifest.as_slice()),
        "段里的清单就是 manifest.yaml"
    );
    assert_eq!(
        package.digest(),
        sha256_digest(&component),
        "载荷摘要是原始组件的 sha256（段是纯追加在末尾的）"
    );

    let declared = "sha256:6f2952e26a2038b62ac86eca1b1737b67a9f6627708df96437fdf2157333a292";
    let manifest_text = package.manifest_text().expect("manifest text");
    assert!(
        manifest_text.contains(declared),
        "夹具清单声明了一个摘要：\n{manifest_text}"
    );
    assert_ne!(
        package.digest(),
        declared,
        "坏包夹具的载荷摘要必须与清单声明的 digest 不符（T4 拿它验 plugin.digest_mismatch）"
    );

    let rebuilt = embed_manifest(&component, &manifest, "/pkg/hello.wasm").expect("re-embed");
    assert_eq!(rebuilt, packaged, "夹具与 embed_manifest 的产物逐字节相同");
}
