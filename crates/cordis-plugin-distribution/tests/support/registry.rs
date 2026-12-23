//! 本地回环 OCI registry 测试服务：实现 pull/push 需要的最小 Distribution API，
//! 仅监听 127.0.0.1 随机端口，带篡改/强制状态故障注入。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cordis_plugin_manager::Digest;

#[derive(Debug, Default)]
pub struct RegistryState {
    pub blobs: HashMap<String, Vec<u8>>,
    pub manifests: HashMap<String, Vec<u8>>,
    pub tamper_digest: Option<String>,
    pub force_status: Option<u16>,
    next_upload: u64,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct TestRegistry {
    pub addr: String,
    #[allow(dead_code)]
    state: Arc<Mutex<RegistryState>>,
    shutdown: Arc<AtomicBool>,
}

impl TestRegistry {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定回环测试 registry");
        let addr = listener.local_addr().unwrap().to_string();
        let state = Arc::new(Mutex::new(RegistryState::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        listener.set_nonblocking(true).unwrap();
        let st = state.clone();
        let sd = shutdown.clone();
        thread::spawn(move || loop {
            if sd.load(Ordering::Relaxed) {
                break;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    let st2 = st.clone();
                    thread::spawn(move || {
                        let _ = handle(stream, st2);
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(_) => break,
            }
        });
        Self {
            addr,
            state,
            shutdown,
        }
    }

    /// 回环测试 registry 走明文 `oci+http://`（parse 只对本地/隔离 registry 放行）。
    pub fn oci(&self, repo_and_tag: &str) -> String {
        format!("oci+http://{}/{}", self.addr, repo_and_tag)
    }

    #[allow(dead_code)]
    pub fn tamper_blob(&self, digest: &str) {
        self.state.lock().unwrap().tamper_digest = Some(digest.to_owned());
    }

    #[allow(dead_code)]
    pub fn clear_tamper(&self) {
        self.state.lock().unwrap().tamper_digest = None;
    }

    #[allow(dead_code)]
    pub fn force_status(&self, status: u16) {
        self.state.lock().unwrap().force_status = Some(status);
    }

    #[allow(dead_code)]
    pub fn clear_force_status(&self) {
        self.state.lock().unwrap().force_status = None;
    }

    #[allow(dead_code)]
    pub fn blob(&self, digest: &str) -> Option<Vec<u8>> {
        self.state.lock().unwrap().blobs.get(digest).cloned()
    }
}

impl Drop for TestRegistry {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

fn handle(mut stream: TcpStream, state: Arc<Mutex<RegistryState>>) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find(&buf, b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > 1 << 20 {
            return Ok(());
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or("").to_owned();
    let mut req_parts = request_line.split_whitespace();
    let method = req_parts.next().unwrap_or("").to_owned();
    let target = req_parts.next().unwrap_or("").to_owned();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);

    let (status, extra_headers, resp_body) = route(&method, &target, &body, &state);
    let reason = match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    };
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp_body.len()
    );
    for (k, v) in extra_headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    stream.write_all(out.as_bytes())?;
    stream.write_all(&resp_body)?;
    stream.flush()
}

fn route(
    method: &str,
    target: &str,
    body: &[u8],
    state: &Arc<Mutex<RegistryState>>,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut st = state.lock().unwrap();
    if let Some(code) = st.force_status {
        return (code, vec![], vec![]);
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };
    if method == "GET" && path == "/v2/" {
        return (200, vec![], b"{}".to_vec());
    }
    let rest = match path.strip_prefix("/v2/") {
        Some(r) => r,
        None => return (404, vec![], vec![]),
    };
    if method == "POST" {
        if let Some(repo) = rest.strip_suffix("/blobs/uploads/") {
            st.next_upload += 1;
            let id = format!("u{}", st.next_upload);
            let loc = format!("/v2/{repo}/blobs/uploads/{id}");
            return (
                202,
                vec![
                    ("Location".to_owned(), loc),
                    ("Docker-Upload-UUID".to_owned(), id),
                ],
                vec![],
            );
        }
        return (404, vec![], vec![]);
    }
    if method == "PUT" {
        if let Some(idx) = rest.find("/blobs/uploads/") {
            let digest = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("digest="))
                .unwrap_or("")
                .to_owned();
            if digest.is_empty() {
                return (400, vec![], vec![]);
            }
            st.blobs.insert(digest.clone(), body.to_vec());
            let repo = &rest[..idx];
            return (
                201,
                vec![("Location".to_owned(), format!("/v2/{repo}/blobs/{digest}"))],
                vec![],
            );
        }
        if let Some(idx) = rest.find("/manifests/") {
            let repo = &rest[..idx];
            let reference = &rest[idx + "/manifests/".len()..];
            let digest = Digest::of_bytes(body).as_str().to_owned();
            st.manifests
                .insert(format!("{repo}:{reference}"), body.to_vec());
            st.manifests
                .insert(format!("{repo}:{digest}"), body.to_vec());
            return (
                201,
                vec![("Docker-Content-Digest".to_owned(), digest)],
                vec![],
            );
        }
        return (404, vec![], vec![]);
    }
    if method == "GET" {
        if let Some(idx) = rest.find("/blobs/") {
            let digest = &rest[idx + "/blobs/".len()..];
            if let Some(bytes) = st.blobs.get(digest).cloned() {
                if st.tamper_digest.as_deref() == Some(digest) {
                    let mut tampered = bytes;
                    tampered.extend_from_slice(b"TAMPERED");
                    return (200, vec![], tampered);
                }
                return (200, vec![], bytes);
            }
            return (404, vec![], vec![]);
        }
        if let Some(idx) = rest.find("/manifests/") {
            let repo = &rest[..idx];
            let reference = &rest[idx + "/manifests/".len()..];
            let key = format!("{repo}:{reference}");
            if let Some(bytes) = st.manifests.get(&key).cloned() {
                let digest = Digest::of_bytes(&bytes).as_str().to_owned();
                return (
                    200,
                    vec![("Docker-Content-Digest".to_owned(), digest)],
                    bytes,
                );
            }
            return (404, vec![], vec![]);
        }
    }
    (404, vec![], vec![])
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
