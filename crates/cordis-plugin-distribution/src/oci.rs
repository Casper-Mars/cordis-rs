//! OCI Distribution 最小读写客户端：拉取/推送 `${registry}/v2/${repo}/{manifests,blobs}`，
//! 每一步都按 OCI digest 校验字节。

use cordis_plugin_manager::Digest;

use crate::error::DistError;
use crate::layout::{
    self, Descriptor, ImageManifest, MEDIA_TYPE_MANIFEST_LAYER, MEDIA_TYPE_OCI_MANIFEST,
    MEDIA_TYPE_PACKAGE_LAYER, MEDIA_TYPE_WASM_LAYER,
};
use crate::reference::OciReference;
use crate::transport::Transport;

/// 拉取并逐字节校验后的 OCI artifact。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledArtifact {
    /// 原始 `oci://...` 引用。
    pub reference: String,
    /// 校验过的 manifest.yaml 原始字节。
    pub manifest_yaml: Vec<u8>,
    /// 侧车 cordis-package.yaml 字节。
    pub package_yaml: Vec<u8>,
    /// 校验过的 wasm 产物字节。
    pub wasm: Vec<u8>,
    /// image manifest 的 sha256 digest。
    pub image_manifest_digest: String,
}

/// OCI 客户端（泛型传输，便于测试注入）。
#[derive(Debug)]
pub struct OciClient<T: Transport> {
    transport: T,
}

impl<T: Transport> OciClient<T> {
    /// 用给定传输构造客户端。
    pub fn new(transport: T) -> Self {
        Self { transport }
    }

    /// 取回底层传输引用。
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// 拉取并按 digest / size 校验 image manifest 与全部 blob。
    pub fn pull(&self, reference: &OciReference) -> Result<PulledArtifact, DistError> {
        let pull_ref = reference.pull_reference()?;
        let url = format!(
            "{}/v2/{}/manifests/{}",
            reference.base_url(),
            reference.repository,
            pull_ref
        );
        let resp = self.send(
            "GET",
            &url,
            &[("Accept", MEDIA_TYPE_OCI_MANIFEST)],
            None,
            false,
        )?;
        if resp.status != 200 {
            return Err(DistError::PullFailed(format!(
                "GET manifest 返回 HTTP {}（{url}）",
                resp.status
            )));
        }
        let manifest_digest = Digest::of_bytes(&resp.body);
        if let Some(pinned) = &reference.digest {
            if pinned.as_str() != manifest_digest.as_str() {
                return Err(DistError::OciDigestMismatch(format!(
                    "manifest digest 与引用钉住值不符：期望 {pinned}，实际 {}",
                    manifest_digest.as_str()
                )));
            }
        }
        if let Some(hdr) = resp.header("docker-content-digest") {
            if hdr != manifest_digest.as_str() {
                return Err(DistError::OciDigestMismatch(format!(
                    "Docker-Content-Digest 与 manifest 实际摘不符：声明 {hdr}，实际 {}",
                    manifest_digest.as_str()
                )));
            }
        }
        let image: ImageManifest = serde_json::from_slice(&resp.body).map_err(|e| {
            DistError::ManifestInvalid(format!("image manifest JSON 解析失败：{e}"))
        })?;
        if image.schema_version != 2 || image.media_type != MEDIA_TYPE_OCI_MANIFEST {
            return Err(DistError::ManifestInvalid(
                "schemaVersion 必须为 2 且 mediaType 必须是 OCI image manifest".to_owned(),
            ));
        }
        let manifest_layer = layout::find_layer(&image, MEDIA_TYPE_MANIFEST_LAYER)
            .map_err(DistError::ManifestInvalid)?;
        let package_layer = layout::find_layer(&image, MEDIA_TYPE_PACKAGE_LAYER)
            .map_err(DistError::ManifestInvalid)?;
        let wasm_layer = layout::find_layer(&image, MEDIA_TYPE_WASM_LAYER)
            .map_err(DistError::ManifestInvalid)?;
        // config 也按 digest 校验，保证整份 manifest 的引用都自洽。
        let _config = self.fetch_blob(reference, &image.config)?;
        let manifest_yaml = self.fetch_blob(reference, manifest_layer)?;
        let package_yaml = self.fetch_blob(reference, package_layer)?;
        let wasm = self.fetch_blob(reference, wasm_layer)?;
        Ok(PulledArtifact {
            reference: reference.original.clone(),
            manifest_yaml,
            package_yaml,
            wasm,
            image_manifest_digest: manifest_digest.as_str().to_owned(),
        })
    }

    /// 推送 artifact（config + manifest 层 + wasm 层 + image manifest），返回 image manifest digest。
    pub fn push(
        &self,
        reference: &OciReference,
        manifest_yaml: &[u8],
        package_yaml: &[u8],
        wasm: &[u8],
    ) -> Result<String, DistError> {
        let tag = reference.push_tag()?;
        if !crate::reference::is_local_or_isolated(&reference.registry) {
            return Err(DistError::PushRefused(format!(
                "只允许推送到本地/隔离 registry（loopback/私网）：{}",
                reference.registry
            )));
        }
        let built = layout::build_artifact(manifest_yaml, package_yaml, wasm);
        self.push_blob(reference, &built.config_bytes)?;
        self.push_blob(reference, &built.manifest_yaml)?;
        self.push_blob(reference, &built.package_yaml)?;
        self.push_blob(reference, &built.wasm)?;
        let url = format!(
            "{}/v2/{}/manifests/{}",
            reference.base_url(),
            reference.repository,
            tag
        );
        let resp = self.send(
            "PUT",
            &url,
            &[("Content-Type", MEDIA_TYPE_OCI_MANIFEST)],
            Some(&built.image_manifest_bytes),
            true,
        )?;
        if resp.status != 201 && resp.status != 200 {
            return Err(DistError::PushFailed(format!(
                "PUT manifest 返回 HTTP {}",
                resp.status
            )));
        }
        Ok(resp
            .header("docker-content-digest")
            .map(str::to_owned)
            .unwrap_or_else(|| {
                Digest::of_bytes(&built.image_manifest_bytes)
                    .as_str()
                    .to_owned()
            }))
    }

    fn fetch_blob(
        &self,
        reference: &OciReference,
        descriptor: &Descriptor,
    ) -> Result<Vec<u8>, DistError> {
        let url = format!(
            "{}/v2/{}/blobs/{}",
            reference.base_url(),
            reference.repository,
            descriptor.digest
        );
        let resp = self.send("GET", &url, &[], None, false)?;
        if resp.status != 200 {
            return Err(DistError::PullFailed(format!(
                "GET blob {} 返回 HTTP {}",
                descriptor.digest, resp.status
            )));
        }
        let actual = Digest::of_bytes(&resp.body);
        if actual.as_str() != descriptor.digest {
            return Err(DistError::OciDigestMismatch(format!(
                "blob digest 不符：声明 {}，实际 {}",
                descriptor.digest,
                actual.as_str()
            )));
        }
        if resp.body.len() as u64 != descriptor.size {
            return Err(DistError::OciDigestMismatch(format!(
                "blob 大小不符：声明 {}，实际 {}",
                descriptor.size,
                resp.body.len()
            )));
        }
        Ok(resp.body)
    }

    fn push_blob(&self, reference: &OciReference, bytes: &[u8]) -> Result<(), DistError> {
        let digest = Digest::of_bytes(bytes).as_str().to_owned();
        let base = reference.base_url();
        let start_url = format!("{base}/v2/{}/blobs/uploads/", reference.repository);
        let post = self.send("POST", &start_url, &[], Some(&[]), true)?;
        if post.status != 202 {
            return Err(DistError::PushFailed(format!(
                "POST blob upload 返回 HTTP {}",
                post.status
            )));
        }
        let location = post
            .header("location")
            .ok_or_else(|| DistError::PushFailed("上传响应缺少 Location".to_owned()))?;
        let mut put_url = if location.starts_with("http://") || location.starts_with("https://") {
            location.to_owned()
        } else if location.starts_with('/') {
            format!("{base}{location}")
        } else {
            format!("{start_url}{location}")
        };
        put_url.push(if put_url.contains('?') { '&' } else { '?' });
        put_url.push_str("digest=");
        put_url.push_str(&digest);
        let put = self.send(
            "PUT",
            &put_url,
            &[("Content-Type", "application/octet-stream")],
            Some(bytes),
            true,
        )?;
        if put.status != 201 && put.status != 200 {
            return Err(DistError::PushFailed(format!(
                "PUT blob {} 返回 HTTP {}",
                digest, put.status
            )));
        }
        Ok(())
    }

    fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
        is_push: bool,
    ) -> Result<crate::transport::HttpResponse, DistError> {
        self.transport
            .request(method, url, headers, body)
            .map_err(|e| {
                if is_push {
                    DistError::PushFailed(e)
                } else {
                    DistError::PullFailed(e)
                }
            })
    }
}
