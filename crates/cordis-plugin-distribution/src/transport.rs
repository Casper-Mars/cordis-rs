//! HTTP 传输接缝：默认用 [`UreqTransport`]（ureq 2.x + native-tls：Windows 走 SChannel、Linux 走
//! 系统 OpenSSL；避免 ring 的 C 工具链依赖）。
//!
//! - `oci://` 默认 https；`oci+http://` 只允许本地/隔离 registry；
//! - `with_ca_pem(pem)` 注入私有测试 CA 并 `disable_built_in_roots(true)`：不读系统/原生证书存储；
//! - 未注入 CA 时使用系统根证书（面向普通 https registry）。

use std::collections::BTreeMap;
use std::io::Read as _;

/// 一次 HTTP 响应。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP 状态码。
    pub status: u16,
    /// 响应头（键统一小写）。
    pub headers: BTreeMap<String, String>,
    /// 响应体字节。
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// 按小写键取响应头。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

/// 同步 HTTP 传输接口。
pub trait Transport: std::fmt::Debug {
    /// 发送一次请求；非 2xx 也以 `Ok(HttpResponse)` 返回由上层按状态码处理，
    /// 连接失败等传输错误返回 `Err(DistError::PullFailed)`（调用方按动作改写码）。
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, String>;
}

/// 基于 ureq + native-tls 的默认传输。
#[derive(Debug, Default, Clone)]
pub struct UreqTransport {
    ca_pem: Option<String>,
}

impl UreqTransport {
    /// 默认传输（使用系统根证书校验 https）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 注入私有 CA（PEM）；构建连接器时 `disable_built_in_roots(true)`，不读系统/原生证书存储。
    pub fn with_ca_pem(ca_pem: impl Into<String>) -> Self {
        Self {
            ca_pem: Some(ca_pem.into()),
        }
    }

    fn build_agent(&self) -> Result<ureq::Agent, String> {
        let Some(pem) = &self.ca_pem else {
            return Ok(ureq::AgentBuilder::new().build());
        };
        let mut builder = native_tls::TlsConnector::builder();
        let mut added = 0usize;
        for cert in rustls_pemfile::certs(&mut std::io::BufReader::new(pem.as_bytes())) {
            let der = cert.map_err(|e| format!("解析 registry CA PEM 失败：{e}"))?;
            let cert = native_tls::Certificate::from_der(&der)
                .map_err(|e| format!("加载 registry CA 失败：{e}"))?;
            builder.add_root_certificate(cert);
            added += 1;
        }
        if added == 0 {
            return Err("registry CA PEM 中没有证书".to_owned());
        }
        builder.disable_built_in_roots(true);
        let connector = builder
            .build()
            .map_err(|e| format!("构建 TLS 连接器失败：{e}"))?;
        Ok(ureq::AgentBuilder::new()
            .tls_connector(std::sync::Arc::new(connector))
            .build())
    }
}

impl Transport for UreqTransport {
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, String> {
        let agent = self.build_agent()?;
        let mut req = agent.request(method, url);
        for (k, v) in headers {
            req = req.set(k, v);
        }
        let result = match body {
            Some(bytes) => req.send_bytes(bytes),
            None => req.call(),
        };
        let resp = match result {
            Ok(resp) => resp,
            Err(ureq::Error::Status(_, resp)) => resp,
            Err(ureq::Error::Transport(t)) => return Err(format!("传输失败：{t}")),
        };
        let status = resp.status();
        let mut map = BTreeMap::new();
        for name in resp.headers_names() {
            if let Some(value) = resp.header(&name) {
                map.insert(name.to_ascii_lowercase(), value.to_owned());
            }
        }
        let mut buf = Vec::new();
        resp.into_reader()
            .read_to_end(&mut buf)
            .map_err(|e| format!("读取响应体失败：{e}"))?;
        Ok(HttpResponse {
            status,
            headers: map,
            body: buf,
        })
    }
}
