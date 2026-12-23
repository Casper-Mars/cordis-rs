//! 运行时 manifest（M4 v1.1 闭集九字段）+ 分发侧车 cordis-package.yaml 的解析与校验用例。

use cordis_plugin_manager::{
    parse_manifest, parse_package_sidecar, parse_runtime_manifest, Error, SignatureStatus,
};

const DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

fn runtime(extra: &str) -> String {
    format!(
        "manifest: 1\nname: demo\nversion: 1.0.0\nruntime: wasm-component\napi: \">=0.2 <0.3\"\nentry: plugin.wasm\nsubscribe: []\nemit: []\ncapabilities: [log, effect]\n{extra}"
    )
}

fn sidecar(extra: &str) -> String {
    format!("name: demo\nversion: 1.0.0\ndigest: {DIGEST}\n{extra}")
}

#[test]
fn valid_runtime_manifest_and_sidecar() {
    let parsed = parse_manifest(&runtime(""), &sidecar("")).unwrap();
    assert_eq!(parsed.manifest.name, "demo");
    assert_eq!(parsed.manifest.version, "1.0.0");
    assert_eq!(parsed.manifest.capabilities.services, ["log", "effect"]);
    assert!(parsed.manifest.capabilities.net.is_empty());
    assert!(parsed.manifest.config_schema.is_none());
    assert_eq!(parsed.manifest.signature_status(), SignatureStatus::Absent);
}

#[test]
fn unknown_runtime_field_and_provides_requires_rejected() {
    for extra in [
        "extra: 1\n",
        "provides: [x]\n",
        "requires: [y]\n",
        "digest: sha256:aa\n",
    ] {
        let err = parse_manifest(&runtime(extra), &sidecar("")).unwrap_err();
        assert_eq!(err.code(), "plugin.manifest_invalid", "{err}");
    }
}

#[test]
fn manifest_format_version_must_be_one() {
    let text = runtime("").replace("manifest: 1", "manifest: 2");
    assert!(matches!(
        parse_manifest(&text, &sidecar("")),
        Err(Error::Manifest(_))
    ));
}

#[test]
fn missing_required_runtime_field_rejected() {
    let text = "manifest: 1\nname: demo\nversion: 1.0.0\napi: \">=0.2 <0.3\"\nentry: plugin.wasm\nsubscribe: []\nemit: []\ncapabilities: []\n";
    assert!(matches!(
        parse_manifest(text, &sidecar("")),
        Err(Error::Manifest(_))
    ));
}

#[test]
fn sidecar_name_and_version_must_match_runtime_manifest() {
    let bad_name = sidecar("").replace("name: demo", "name: other");
    assert!(matches!(
        parse_manifest(&runtime(""), &bad_name),
        Err(Error::Manifest(_))
    ));
    let bad_version = sidecar("").replace("version: 1.0.0", "version: 2.0.0");
    assert!(matches!(
        parse_manifest(&runtime(""), &bad_version),
        Err(Error::Manifest(_))
    ));
}

#[test]
fn sidecar_unknown_field_rejected() {
    assert!(matches!(
        parse_manifest(&runtime(""), &sidecar("services: [log]\n")),
        Err(Error::Manifest(_))
    ));
}

#[test]
fn capabilities_closed_set_only() {
    for caps in ["[log, net]", "[fs]", "[log, log]", "[logger]", "[LOG]"] {
        let text = runtime("").replace("[log, effect]", caps);
        assert!(
            matches!(parse_manifest(&text, &sidecar("")), Err(Error::Manifest(_))),
            "caps={caps}"
        );
    }
}

#[test]
fn entry_and_name_path_escape_rejected() {
    for bad in ["../evil.wasm", "sub/x.wasm", "plugin.so"] {
        let bad_entry = runtime("").replace("entry: plugin.wasm", &format!("entry: {bad}"));
        assert!(matches!(
            parse_manifest(&bad_entry, &sidecar("")),
            Err(Error::Manifest(_))
        ));
    }
    for bad in ["../evil", ".hidden", "a/b", "CON"] {
        let bad_rt = runtime("").replace("name: demo", &format!("name: {bad}"));
        let bad_side = sidecar("").replace("name: demo", &format!("name: {bad}"));
        assert!(matches!(
            parse_manifest(&bad_rt, &bad_side),
            Err(Error::Manifest(_))
        ));
    }
}

#[test]
fn digest_and_signature_live_in_sidecar_and_are_validated() {
    let bad = sidecar("").replace(DIGEST, "sha256:xyz");
    assert!(matches!(
        parse_manifest(&runtime(""), &bad),
        Err(Error::Digest(_))
    ));
    let signed = parse_manifest(
        &runtime(""),
        &sidecar("signature: \"ed25519:k:00\"\nconfig_schema:\n  type: object\n"),
    )
    .unwrap();
    assert_eq!(signed.manifest.signature.as_deref(), Some("ed25519:k:00"));
    assert!(signed.manifest.config_schema.is_some());
    assert_eq!(
        signed.manifest.signature_status(),
        SignatureStatus::UnverifiedNoVerifier
    );
}

#[test]
fn runtime_parser_rejects_legacy_manifest() {
    let legacy = "name: demo\nversion: 1.0.0\nruntime: wasm-component\napi: \">=0.2 <0.3\"\nentry: plugin.wasm\ncapabilities:\n  services: [log]\ndigest: sha256:aa\n";
    assert!(matches!(
        parse_runtime_manifest(legacy),
        Err(Error::Manifest(_))
    ));
    assert!(matches!(
        parse_package_sidecar("name: demo\nversion: 1.0.0\n"),
        Err(Error::Manifest(_))
    ));
}

#[test]
fn api_and_version_axes_are_validated() {
    let bad_ver = runtime("").replace("version: 1.0.0", "version: \"1.2\"");
    let bad_side = sidecar("").replace("version: 1.0.0", "version: \"1.2\"");
    assert!(matches!(
        parse_manifest(&bad_ver, &bad_side),
        Err(Error::Version(_))
    ));
    for bad in ["not a range", ""] {
        let bad_api = runtime("").replace("api: \">=0.2 <0.3\"", &format!("api: \"{bad}\""));
        assert!(matches!(
            parse_manifest(&bad_api, &sidecar("")),
            Err(Error::Version(_))
        ));
    }
}

#[test]
fn rejects_empty_or_non_mapping_yaml() {
    assert!(matches!(parse_manifest("", ""), Err(Error::Manifest(_))));
    assert!(matches!(
        parse_manifest("- a\n- b\n", &sidecar("")),
        Err(Error::Manifest(_))
    ));
}
