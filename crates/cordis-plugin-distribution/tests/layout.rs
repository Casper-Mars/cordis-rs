//! OCI layout 独立单测：image manifest 结构、digest/size、层查找与确定性。

use cordis_plugin_distribution::layout::{
    build_artifact, find_layer, ImageManifest, MEDIA_TYPE_CONFIG, MEDIA_TYPE_MANIFEST_LAYER,
    MEDIA_TYPE_OCI_MANIFEST, MEDIA_TYPE_PACKAGE_LAYER, MEDIA_TYPE_WASM_LAYER,
};
use cordis_plugin_manager::Digest;

#[test]
fn build_artifact_layout_digests_and_sizes() {
    let manifest_yaml = b"manifest: 1\nname: demo\nversion: 1.0.0\n";
    let package_yaml = b"name: demo\nversion: 1.0.0\ndigest: sha256:00\n";
    let wasm = b"wasm-bytes-v1";
    let built = build_artifact(manifest_yaml, package_yaml, wasm);
    assert_eq!(built.config_bytes, b"{}");
    assert_eq!(built.manifest_yaml, manifest_yaml);
    assert_eq!(built.package_yaml, package_yaml);
    assert_eq!(built.wasm, wasm);

    let image: ImageManifest = serde_json::from_slice(&built.image_manifest_bytes).unwrap();
    assert_eq!(image.schema_version, 2);
    assert_eq!(image.media_type, MEDIA_TYPE_OCI_MANIFEST);
    assert_eq!(image.config.media_type, MEDIA_TYPE_CONFIG);
    assert_eq!(image.config.digest, Digest::of_bytes(b"{}").as_str());
    assert_eq!(image.config.size, 2);

    assert_eq!(image.layers.len(), 3);
    let manifest_layer = &image.layers[0];
    assert_eq!(manifest_layer.media_type, MEDIA_TYPE_MANIFEST_LAYER);
    assert_eq!(
        manifest_layer.digest,
        Digest::of_bytes(manifest_yaml).as_str()
    );
    assert_eq!(manifest_layer.size, manifest_yaml.len() as u64);
    let package_layer = &image.layers[1];
    assert_eq!(package_layer.media_type, MEDIA_TYPE_PACKAGE_LAYER);
    assert_eq!(
        package_layer.digest,
        Digest::of_bytes(package_yaml).as_str()
    );
    assert_eq!(package_layer.size, package_yaml.len() as u64);
    let wasm_layer = &image.layers[2];
    assert_eq!(wasm_layer.media_type, MEDIA_TYPE_WASM_LAYER);
    assert_eq!(wasm_layer.digest, Digest::of_bytes(wasm).as_str());
    assert_eq!(wasm_layer.size, wasm.len() as u64);

    // 非 JSON 序列化顺序/内容确定：同输入两次构造字节完全一致。
    assert_eq!(
        built.image_manifest_bytes,
        build_artifact(manifest_yaml, package_yaml, wasm).image_manifest_bytes
    );
    // 不同输入产出不同 image manifest digest。
    assert_ne!(
        Digest::of_bytes(&built.image_manifest_bytes),
        Digest::of_bytes(
            &build_artifact(manifest_yaml, package_yaml, b"other").image_manifest_bytes
        )
    );
}

#[test]
fn find_layer_missing_duplicate_and_ok() {
    let built = build_artifact(b"m", b"p", b"w");
    let image: ImageManifest = serde_json::from_slice(&built.image_manifest_bytes).unwrap();
    assert_eq!(
        find_layer(&image, MEDIA_TYPE_WASM_LAYER)
            .unwrap()
            .media_type,
        MEDIA_TYPE_WASM_LAYER
    );

    let mut only_manifest = image.clone();
    only_manifest
        .layers
        .retain(|l| l.media_type == MEDIA_TYPE_MANIFEST_LAYER);
    let err = find_layer(&only_manifest, MEDIA_TYPE_WASM_LAYER).unwrap_err();
    assert!(err.contains("缺少层"), "{err}");

    let mut duplicate = image.clone();
    let wasm = image
        .layers
        .iter()
        .find(|l| l.media_type == MEDIA_TYPE_WASM_LAYER)
        .unwrap()
        .clone();
    duplicate.layers.push(wasm);
    let err = find_layer(&duplicate, MEDIA_TYPE_WASM_LAYER).unwrap_err();
    assert!(err.contains("层重复"), "{err}");
}
