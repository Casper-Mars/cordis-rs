//! `oci://` 引用解析：`oci://<registry>[:port]/<repository>[:<tag>][@sha256:<hex>]`。
//!
//! 默认 `oci://` 走 **https**；明文 `oci+http://` 只允许本地/隔离 registry（loopback/私网），
//! 避免把明文或推送误打到公网。

use crate::error::DistError;

/// 解析后的 OCI 引用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciReference {
    /// registry 主机与可选端口（如 `127.0.0.1:5000`）。
    pub registry: String,
    /// 仓库路径（可含 `/`，如 `cordis/demo`）。
    pub repository: String,
    /// 标签（`tag` 与 `digest` 至少一个；解析时缺省补 `latest`）。
    pub tag: Option<String>,
    /// 按 digest 钉住的可选摘要（`sha256:<64 hex>`）。
    pub digest: Option<String>,
    /// 原始 `oci...` 字符串（写入 lockfile 的 source）。
    pub original: String,
    /// 传输 scheme：`https`（`oci://`）或 `http`（`oci+http://`，仅本地/隔离 registry）。
    pub scheme: String,
}

impl OciReference {
    /// 解析引用；必须带 `oci://` 前缀。
    pub fn parse(text: &str) -> Result<Self, DistError> {
        let (scheme, rest) = if let Some(rest) = text.strip_prefix("oci+http://") {
            ("http", rest)
        } else if let Some(rest) = text.strip_prefix("oci://") {
            ("https", rest)
        } else {
            return Err(DistError::InvalidReference(format!(
                "必须以 oci://（https）或 oci+http://（仅本地/隔离）开头：{text}"
            )));
        };
        let (registry, path) = rest
            .split_once('/')
            .ok_or_else(|| DistError::InvalidReference(format!("缺少 repository：{text}")))?;
        if registry.is_empty()
            || registry.contains('@')
            || registry.chars().any(char::is_whitespace)
        {
            return Err(DistError::InvalidReference(format!(
                "registry 非法：{text}"
            )));
        }
        let (repo_part, digest) = match path.split_once('@') {
            Some((p, d)) => {
                let d = d.to_owned();
                if !d.starts_with("sha256:") || d.len() != 7 + 64 {
                    return Err(DistError::InvalidReference(format!(
                        "digest 引用必须形如 sha256:<64 hex>：{text}"
                    )));
                }
                (p, Some(d))
            }
            None => (path, None),
        };
        let (repository, tag) = match repo_part.rsplit_once(':') {
            Some((r, t)) if !t.contains('/') => {
                if t.is_empty() {
                    return Err(DistError::InvalidReference(format!("tag 为空：{text}")));
                }
                (r, Some(t.to_owned()))
            }
            _ => (repo_part, None),
        };
        if repository.is_empty()
            || repository
                .split('/')
                .any(|seg| seg.is_empty() || seg == ".." || seg == ".")
        {
            return Err(DistError::InvalidReference(format!(
                "repository 非法：{text}"
            )));
        }
        if scheme == "http" && !is_local_or_isolated(registry) {
            return Err(DistError::InvalidReference(format!(
                "明文 oci+http:// 仅允许本地/隔离 registry（loopback/私网）：{text}"
            )));
        }
        let tag = match (&tag, &digest) {
            (None, None) => Some("latest".to_owned()),
            (t, _) => t.clone(),
        };
        Ok(Self {
            registry: registry.to_owned(),
            repository: repository.to_owned(),
            tag,
            digest,
            original: text.to_owned(),
            scheme: scheme.to_owned(),
        })
    }

    /// 拉取时使用的 reference（digest 优先，否则 tag）。
    pub fn pull_reference(&self) -> Result<&str, DistError> {
        if let Some(d) = &self.digest {
            return Ok(d);
        }
        self.tag.as_deref().ok_or_else(|| {
            DistError::InvalidReference(format!("缺少 tag/digest：{}", self.original))
        })
    }

    /// 推送时使用的 tag（必须有 tag）。
    pub fn push_tag(&self) -> Result<&str, DistError> {
        self.tag
            .as_deref()
            .ok_or_else(|| DistError::InvalidReference(format!("推送需要 tag：{}", self.original)))
    }

    /// registry API 基地址：`oci://` → `https://`，`oci+http://` → `http://`。
    pub fn base_url(&self) -> String {
        format!("{}://{}", self.scheme, self.registry)
    }
}

/// registry 是否属于本地/隔离范围（loopback 或私网 IPv4；推送与明文 http 只允许它）。
pub fn is_local_or_isolated(registry: &str) -> bool {
    let host = if let Some(rest) = registry.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        registry.split(':').next().unwrap_or("")
    };
    if host.eq_ignore_ascii_case("localhost") || host == "::1" || host == "0:0:0:0:0:0:0:1" {
        return true;
    }
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    let octets: Vec<u8> = parts.iter().filter_map(|p| p.parse().ok()).collect();
    if octets.len() != 4 {
        return false;
    }
    octets[0] == 127
        || octets[0] == 10
        || (octets[0] == 192 && octets[1] == 168)
        || (octets[0] == 172 && (16..=31).contains(&octets[1]))
}
