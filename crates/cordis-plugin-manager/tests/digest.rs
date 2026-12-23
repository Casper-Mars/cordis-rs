use cordis_plugin_manager::{verify_artifact, Digest, Error};

#[test]
fn sha256_known_vectors() {
    assert_eq!(
        Digest::of_bytes(b"").as_str(),
        "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        Digest::of_bytes(b"abc").as_str(),
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        Digest::of_bytes(b"hello world").as_str(),
        "sha256:b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
    );
}

#[test]
fn parse_normalizes_uppercase_hex() {
    let upper = "sha256:BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";
    let lower = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert_eq!(Digest::parse(upper).unwrap().as_str(), lower);
}

#[test]
fn parse_rejects_bad_prefix_length_and_non_hex() {
    for bad in [
        "",
        "sha1:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "SHA256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "sha256:abc",
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015a",
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ada",
        "sha256:zz7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    ] {
        assert!(
            matches!(Digest::parse(bad), Err(Error::Digest(_))),
            "应拒绝非法 digest：{bad}"
        );
    }
}

#[test]
fn verify_artifact_ok_and_mismatch() {
    let expected = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(verify_artifact(expected, b"abc").is_ok());
    let err = verify_artifact(expected, b"abd").expect_err("内容改变后 digest 必须不符");
    assert!(matches!(
        err,
        Error::DigestMismatch { ref expected, ref actual }
            if expected == "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                && actual == Digest::of_bytes(b"abd").as_str()
    ));
    assert_eq!(err.code(), "plugin.digest_mismatch");
    let msg = err.to_string();
    assert!(msg.contains(expected));
    assert!(msg.contains(Digest::of_bytes(b"abd").as_str()));
}
