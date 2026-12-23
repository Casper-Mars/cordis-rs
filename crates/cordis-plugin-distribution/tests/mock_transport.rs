//! Mock Transport 确定性用例：不联网、不起服务，覆盖 pull/push 每一步的校验与错误码。

use std::collections::BTreeMap;

use cordis_plugin_distribution::layout::{build_artifact, BuiltArtifact};
use cordis_plugin_distribution::oci::OciClient;
use cordis_plugin_distribution::reference::OciReference;
use cordis_plugin_distribution::transport::{HttpResponse, Transport};
use cordis_plugin_distribution::DistError;
use cordis_plugin_manager::Digest;

#[derive(Debug, Default)]
struct MockTransport {
    routes: BTreeMap<(String, String), HttpResponse>,
    calls: std::cell::RefCell<Vec<(String, String, usize)>>,
    post_locations: std::cell::RefCell<std::collections::VecDeque<String>>,
}

impl MockTransport {
    fn on_get(&mut self, url: &str, body: Vec<u8>, headers: &[(&str, &str)]) {
        self.routes.insert(
            ("GET".to_owned(), url.to_owned()),
            response(200, body, headers),
        );
    }

    /// 让连续的 POST blob upload 依次返回 `/v2/demo/blobs/uploads/u1..uN`。
    fn push_upload_locations(&mut self, count: usize) {
        let mut q = self.post_locations.borrow_mut();
        for i in 1..=count {
            q.push_back(format!("/v2/demo/blobs/uploads/u{i}"));
        }
    }

    fn on(
        &mut self,
        method: &str,
        url: &str,
        status: u16,
        body: Vec<u8>,
        headers: &[(&str, &str)],
    ) {
        self.routes.insert(
            (method.to_owned(), url.to_owned()),
            response(status, body, headers),
        );
    }
}

fn response(status: u16, body: Vec<u8>, headers: &[(&str, &str)]) -> HttpResponse {
    let mut map = BTreeMap::new();
    for (k, v) in headers {
        map.insert(k.to_ascii_lowercase(), (*v).to_owned());
    }
    HttpResponse {
        status,
        headers: map,
        body,
    }
}

impl Transport for MockTransport {
    fn request(
        &self,
        method: &str,
        url: &str,
        _headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, String> {
        self.calls.borrow_mut().push((
            method.to_owned(),
            url.to_owned(),
            body.map(|b| b.len()).unwrap_or(0),
        ));
        if method == "POST" {
            if let Some(loc) = self.post_locations.borrow_mut().pop_front() {
                return Ok(response(202, Vec::new(), &[("Location", loc.as_str())]));
            }
        }
        match self.routes.get(&(method.to_owned(), url.to_owned())) {
            Some(resp) => Ok(resp.clone()),
            None => Ok(response(404, Vec::new(), &[])),
        }
    }
}

fn fixture() -> (BuiltArtifact, Vec<u8>, Vec<u8>, Vec<u8>) {
    let manifest_yaml = br#"manifest: 1
name: demo
version: 1.0.0
runtime: wasm-component
api: ">=0.1.0 <0.2.0"
entry: plugin.wasm
subscribe: []
emit: []
capabilities: [log]
"#
    .to_vec();
    let package_yaml = b"name: demo\nversion: 1.0.0\ndigest: sha256:0000000000000000000000000000000000000000000000000000000000000000\n".to_vec();
    let wasm = b"wasm-bytes".to_vec();
    let built = build_artifact(&manifest_yaml, &package_yaml, &wasm);
    (built, manifest_yaml, package_yaml, wasm)
}

fn wire_pull_mock(
    built: &BuiltArtifact,
    manifest_yaml: &[u8],
    package_yaml: &[u8],
    wasm: &[u8],
) -> (MockTransport, String) {
    let mut mock = MockTransport::default();
    let digest = Digest::of_bytes(&built.image_manifest_bytes)
        .as_str()
        .to_owned();
    mock.on_get(
        "http://127.0.0.1:5000/v2/demo/manifests/1.0.0",
        built.image_manifest_bytes.clone(),
        &[("Docker-Content-Digest", &digest)],
    );
    let config_digest = Digest::of_bytes(&built.config_bytes).as_str().to_owned();
    let manifest_digest = Digest::of_bytes(manifest_yaml).as_str().to_owned();
    let package_digest = Digest::of_bytes(package_yaml).as_str().to_owned();
    let wasm_digest = Digest::of_bytes(wasm).as_str().to_owned();
    let blobs: [(&str, &[u8]); 4] = [
        (config_digest.as_str(), built.config_bytes.as_slice()),
        (manifest_digest.as_str(), manifest_yaml),
        (package_digest.as_str(), package_yaml),
        (wasm_digest.as_str(), wasm),
    ];
    for (d, bytes) in blobs {
        mock.on_get(
            &format!("http://127.0.0.1:5000/v2/demo/blobs/{d}"),
            bytes.to_vec(),
            &[],
        );
    }
    (mock, digest)
}

#[test]
fn pull_happy_path_deterministic() {
    let (built, manifest_yaml, package_yaml, wasm) = fixture();
    let (mock, digest) = wire_pull_mock(&built, &manifest_yaml, &package_yaml, &wasm);
    let client = OciClient::new(mock);
    let reference = OciReference::parse("oci+http://127.0.0.1:5000/demo:1.0.0").unwrap();
    let pulled = client.pull(&reference).unwrap();
    assert_eq!(pulled.manifest_yaml, manifest_yaml);
    assert_eq!(pulled.wasm, wasm);
    assert_eq!(pulled.image_manifest_digest, digest);

    let calls = client.transport().calls.borrow();
    assert_eq!(
        calls.len(),
        5,
        "manifest + config + manifest 层 + 侧车层 + wasm 层"
    );
    assert_eq!(calls[0].0, "GET");
    assert_eq!(calls[0].1, "http://127.0.0.1:5000/v2/demo/manifests/1.0.0");
    assert!(calls[1..].iter().all(
        |(m, u, _)| m == "GET" && u.starts_with("http://127.0.0.1:5000/v2/demo/blobs/sha256:")
    ));
}

#[test]
fn pull_rejects_docker_content_digest_mismatch() {
    let (built, manifest_yaml, package_yaml, wasm) = fixture();
    let (mut mock, _) = wire_pull_mock(&built, &manifest_yaml, &package_yaml, &wasm);
    mock.on(
        "GET",
        "http://127.0.0.1:5000/v2/demo/manifests/1.0.0",
        200,
        built.image_manifest_bytes.clone(),
        &[("Docker-Content-Digest", "sha256:bad")],
    );
    let client = OciClient::new(mock);
    let err = client
        .pull(&OciReference::parse("oci+http://127.0.0.1:5000/demo:1.0.0").unwrap())
        .unwrap_err();
    assert_eq!(err.code(), "plugin.oci_digest_mismatch");
    assert!(matches!(err, DistError::OciDigestMismatch(_)));
}

#[test]
fn pull_rejects_pinned_digest_mismatch() {
    let (built, manifest_yaml, package_yaml, wasm) = fixture();
    let _ = (&manifest_yaml, &package_yaml, &wasm);
    let wrong = Digest::of_bytes(b"not-the-manifest").as_str().to_owned();
    let reference =
        OciReference::parse(&format!("oci+http://127.0.0.1:5000/demo@{wrong}")).unwrap();
    // 按钉住 digest 请求的 URL 返回真实 manifest 字节（其摘不等于 pin）→ 必然命中 digest 不符。
    let mut mock = MockTransport::default();
    mock.on_get(
        &format!("http://127.0.0.1:5000/v2/demo/manifests/{wrong}"),
        built.image_manifest_bytes.clone(),
        &[],
    );
    let client = OciClient::new(mock);
    let err = client.pull(&reference).unwrap_err();
    assert_eq!(err.code(), "plugin.oci_digest_mismatch");
}

#[test]
fn pull_rejects_invalid_manifest_json_and_missing_layer() {
    let (built, manifest_yaml, package_yaml, wasm) = fixture();
    // 非 JSON image manifest。
    let mut mock = MockTransport::default();
    mock.on_get(
        "http://127.0.0.1:5000/v2/demo/manifests/1.0.0",
        b"not-json".to_vec(),
        &[],
    );
    let client = OciClient::new(mock);
    let err = client
        .pull(&OciReference::parse("oci+http://127.0.0.1:5000/demo:1.0.0").unwrap())
        .unwrap_err();
    assert_eq!(err.code(), "plugin.oci_manifest_invalid");

    // 缺少 wasm 层。
    let (mock2, _) = wire_pull_mock(&built, &manifest_yaml, &package_yaml, &wasm);
    let mut removed = MockTransport::default();
    let image: serde_json::Value = serde_json::from_slice(&built.image_manifest_bytes).unwrap();
    let mut image = image;
    image["layers"].as_array_mut().unwrap().pop();
    let body = serde_json::to_vec(&image).unwrap();
    let digest = Digest::of_bytes(&body).as_str().to_owned();
    removed.on_get(
        "http://127.0.0.1:5000/v2/demo/manifests/1.0.0",
        body,
        &[("Docker-Content-Digest", &digest)],
    );
    // 复用其它 blob 响应（不触发 blob 校验即可在找层阶段失败）。
    let _ = mock2;
    let client = OciClient::new(removed);
    let err = client
        .pull(&OciReference::parse("oci+http://127.0.0.1:5000/demo:1.0.0").unwrap())
        .unwrap_err();
    assert_eq!(err.code(), "plugin.oci_manifest_invalid");
}

#[test]
fn pull_rejects_blob_digest_and_size_mismatch() {
    let (built, manifest_yaml, package_yaml, wasm) = fixture();
    // blob 字节被替换（digest 不符）。
    let (mut mock, _) = wire_pull_mock(&built, &manifest_yaml, &package_yaml, &wasm);
    let wasm_digest = Digest::of_bytes(&wasm).as_str().to_owned();
    mock.on_get(
        &format!("http://127.0.0.1:5000/v2/demo/blobs/{wasm_digest}"),
        b"tampered-wasm".to_vec(),
        &[],
    );
    let client = OciClient::new(mock);
    let err = client
        .pull(&OciReference::parse("oci+http://127.0.0.1:5000/demo:1.0.0").unwrap())
        .unwrap_err();
    assert_eq!(err.code(), "plugin.oci_digest_mismatch");
    assert!(err.to_string().contains("blob digest 不符"), "{err}");

    // 大小声明不符（digest 仍然正确）。
    let bad_size_manifest = {
        let mut image: serde_json::Value =
            serde_json::from_slice(&built.image_manifest_bytes).unwrap();
        for layer in image["layers"].as_array_mut().unwrap() {
            if layer["mediaType"] == "application/vnd.cordis.plugin.wasm.v1+wasm" {
                layer["size"] = serde_json::json!(1);
            }
        }
        serde_json::to_vec(&image).unwrap()
    };
    let mut mock2 = MockTransport::default();
    let digest = Digest::of_bytes(&bad_size_manifest).as_str().to_owned();
    mock2.on_get(
        "http://127.0.0.1:5000/v2/demo/manifests/1.0.0",
        bad_size_manifest,
        &[("Docker-Content-Digest", &digest)],
    );
    for (d, bytes) in [
        (
            Digest::of_bytes(&built.config_bytes).as_str().to_owned(),
            built.config_bytes.clone(),
        ),
        (
            Digest::of_bytes(&manifest_yaml).as_str().to_owned(),
            manifest_yaml.clone(),
        ),
        (
            Digest::of_bytes(&package_yaml).as_str().to_owned(),
            package_yaml.clone(),
        ),
        (wasm_digest, wasm.clone()),
    ] {
        mock2.on_get(
            &format!("http://127.0.0.1:5000/v2/demo/blobs/{d}"),
            bytes,
            &[],
        );
    }
    let client = OciClient::new(mock2);
    let err = client
        .pull(&OciReference::parse("oci+http://127.0.0.1:5000/demo:1.0.0").unwrap())
        .unwrap_err();
    assert_eq!(err.code(), "plugin.oci_digest_mismatch");
    assert!(err.to_string().contains("大小不符"), "{err}");
}

#[test]
fn push_sends_expected_sequence_and_verifies_digests() {
    let (built, manifest_yaml, package_yaml, wasm) = fixture();
    let mut mock = MockTransport::default();
    mock.push_upload_locations(4);
    for (i, bytes) in [
        (&built.config_bytes,),
        (&manifest_yaml,),
        (&package_yaml,),
        (&wasm,),
    ]
    .iter()
    .enumerate()
    {
        let digest = Digest::of_bytes(bytes.0).as_str().to_owned();
        mock.on(
            "PUT",
            &format!(
                "http://127.0.0.1:5000/v2/demo/blobs/uploads/u{}?digest={digest}",
                i + 1
            ),
            201,
            Vec::new(),
            &[],
        );
    }
    let manifest_digest = Digest::of_bytes(&built.image_manifest_bytes)
        .as_str()
        .to_owned();
    mock.on(
        "PUT",
        "http://127.0.0.1:5000/v2/demo/manifests/1.0.0",
        201,
        Vec::new(),
        &[("Docker-Content-Digest", &manifest_digest)],
    );
    let client = OciClient::new(mock);
    let reference = OciReference::parse("oci+http://127.0.0.1:5000/demo:1.0.0").unwrap();
    let digest = client
        .push(&reference, &manifest_yaml, &package_yaml, &wasm)
        .expect("mock push 应成功");
    assert_eq!(digest, manifest_digest);

    let calls = client.transport().calls.borrow();
    assert_eq!(calls.len(), 9, "4×(POST+PUT blob) + PUT manifest");
    assert_eq!(calls[0].0, "POST");
    assert_eq!(calls[1].0, "PUT");
    assert!(calls[1].1.contains("digest=sha256:"));
    assert_eq!(calls[2].0, "POST");
    assert_eq!(calls[4].0, "POST");
    assert_eq!(calls[5].0, "PUT");
    assert_eq!(calls[6].0, "POST");
    assert_eq!(calls[7].0, "PUT");
    assert_eq!(calls[8].0, "PUT");
    assert_eq!(calls[8].1, "http://127.0.0.1:5000/v2/demo/manifests/1.0.0");
}

#[test]
fn push_http_error_maps_to_push_failed_exit_4() {
    let (_, manifest_yaml, package_yaml, wasm) = fixture();
    let mut mock = MockTransport::default();
    mock.on(
        "POST",
        "http://127.0.0.1:5000/v2/demo/blobs/uploads/",
        500,
        Vec::new(),
        &[],
    );
    let client = OciClient::new(mock);
    let err = client
        .push(
            &OciReference::parse("oci+http://127.0.0.1:5000/demo:1.0.0").unwrap(),
            &manifest_yaml,
            &package_yaml,
            &wasm,
        )
        .unwrap_err();
    assert_eq!(err.code(), "plugin.oci_push_failed");
    assert_eq!(err.exit_code(), 4);
}
