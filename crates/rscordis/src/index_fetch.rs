//! 索引抓取（M5 方案 §6.4 / §5.7 / §7.4 的同口径）：地址分类、`ureq`（rustls）抓 https、读
//! `file://` 与本地路径、以及从 URL 派生索引源 id。
//!
//! - **只做取字节**：解析在 `cordis_plugin_store::index`（唯一一份），缓存与报码在 [crate::index]；
//! - **支持的形态**（§5.7）：`https://`、`file://` 与本地路径；`http://` 默认拒绝（`--insecure-http`
//!   才放行，内网用）——拒绝发生在发请求之前；
//! - **超时 10 s、重试 1 次**（§6.4）：每次尝试一个连接 / 读超时；传输失败重试一次，内容超限 /
//!   非 UTF-8 不重试（那不是网络问题）；
//! - **大小上限 8 MiB**（[`MAX_INDEX_BYTES`]）：读响应时按上限 + 1 截断，不把超大响应读进内存；
//! - **不出网**的判断归调用方（`--offline` 下根本不会调到这里）。

use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cordis_plugin_store::MAX_INDEX_BYTES;

/// 单次抓取的超时（§6.4：10 s）。
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// 抓取失败后的重试次数（§6.4：重试 1 次 → 最多抓两次）。
pub const FETCH_RETRIES: u32 = 1;

/// 一个索引地址（按 §5.7 的三类 + 需显式放行的 `http://`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexTarget {
    /// `https://…`：`ureq`（rustls）。
    Https(String),
    /// `http://…`：只有 `--insecure-http` 才放行（内网用）。
    Http(String),
    /// `file://…` 或本地路径（相对路径已按当前目录接好）。
    File(PathBuf),
}

/// 地址不合法（空地址）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlError {
    message: String,
}

impl UrlError {
    /// 原因（`plugin.usage` / `plugin.index_unreachable` 的消息里用）。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for UrlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for UrlError {}

/// 按 §5.7 的形态分类一个索引地址：`https://` → https、`http://` → http、`file://` 或本地路径 → file。
///
/// 相对路径按 `cwd` 接成绝对路径。空地址（或只有空白）→ `Err(UrlError)`。
pub fn classify(url: &str, cwd: &Path) -> Result<IndexTarget, UrlError> {
    let raw = url.trim();
    if raw.is_empty() {
        return Err(UrlError {
            message: "index url must not be empty".to_owned(),
        });
    }
    if raw.starts_with("https://") {
        return Ok(IndexTarget::Https(raw.to_owned()));
    }
    if raw.starts_with("http://") {
        return Ok(IndexTarget::Http(raw.to_owned()));
    }
    if let Some(rest) = raw.strip_prefix("file://") {
        // `file:///abs/path` → `/abs/path`；`file://localhost/abs` 的 host 不接受（只支持本机绝对路径）。
        let path = if let Some(after) = rest.strip_prefix("localhost/") {
            format!("/{after}")
        } else {
            rest.to_owned()
        };
        return Ok(IndexTarget::File(crate::resolve::resolve_local_path(
            &path, cwd,
        )));
    }
    Ok(IndexTarget::File(crate::resolve::resolve_local_path(
        raw, cwd,
    )))
}

/// 抓取失败的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// `http://` 但没给 `--insecure-http`（没发请求）→ `plugin.index_unreachable`。
    InsecureHttp,
    /// HTTP 4xx / 5xx（**不重试**：同一个 URL 再打一次还是这个状态）→ `plugin.index_unreachable`。
    Status(String),
    /// 传输 / 读盘失败（重试 1 次之后仍是这个原因）→ `plugin.index_unreachable`。
    Transport(String),
    /// 内容超过 8 MiB 上限 → `plugin.index_invalid`（内容问题，不当作「不可达」）。
    TooLarge {
        /// 实际读到多少字节（比上限多 1 是为了不把超大响应整个读进内存）。
        bytes: usize,
    },
    /// 内容不是合法 UTF-8 → `plugin.index_invalid`。
    NotUtf8,
}

impl FetchError {
    /// 具体原因（消息里用；`TooLarge` / `NotUtf8` 带实际值）。
    pub fn reason(&self) -> String {
        match self {
            Self::InsecureHttp => {
                "`http://` is refused by default; pass `--insecure-http` to allow plain HTTP index sources on an internal network"
                    .to_owned()
            }
            Self::Status(reason) => reason.clone(),
            Self::Transport(reason) => reason.clone(),
            Self::TooLarge { bytes } => {
                format!("index is {bytes} bytes, over the {MAX_INDEX_BYTES}-byte limit")
            }
            Self::NotUtf8 => "index content is not valid UTF-8".to_owned(),
        }
    }

    /// 这是「内容不合法」（`plugin.index_invalid`）还是「取不到」（`plugin.index_unreachable`）？
    pub fn is_invalid_content(&self) -> bool {
        matches!(self, Self::TooLarge { .. } | Self::NotUtf8)
    }

    /// 值不值得重试一次（[`FETCH_RETRIES`]）：只有**传输 / 读盘失败**重试；HTTP 4xx / 5xx（同一个
    /// URL 再打一次还是这个状态）与内容问题都不重试。
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Transport(_))
    }
}

/// 抓一个索引：按 [`IndexTarget`] 取字节，校验大小与 UTF-8，返回原文。
///
/// - `http://` 没给 `insecure_http` → [`FetchError::InsecureHttp`]（不发请求）；
/// - 传输 / 读盘失败（[`FetchError::is_retryable`]）最多试 [`FETCH_RETRIES`] + 1 次，每次**整体**超时
///   [`FETCH_TIMEOUT`]（连接 + 读响应都算在这 10 s 里）；
/// - HTTP 4xx / 5xx 不重试；内容超 8 MiB 或非 UTF-8 → 直接返回对应的内容错误（也不重试）。
pub fn fetch_index(target: &IndexTarget, insecure_http: bool) -> Result<String, FetchError> {
    if matches!(target, IndexTarget::Http(_)) && !insecure_http {
        return Err(FetchError::InsecureHttp);
    }
    let mut last = FetchError::Transport("no attempt was made".to_owned());
    for _ in 0..=FETCH_RETRIES {
        match fetch_once(target) {
            Ok(bytes) => {
                if bytes.len() > MAX_INDEX_BYTES {
                    return Err(FetchError::TooLarge { bytes: bytes.len() });
                }
                return String::from_utf8(bytes).map_err(|_| FetchError::NotUtf8);
            }
            Err(error) if error.is_invalid_content() => return Err(error),
            Err(error) if !error.is_retryable() => return Err(error),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// 抓一次（不重试）：https / http 走 `ureq`，file / 本地路径读盘。
fn fetch_once(target: &IndexTarget) -> Result<Vec<u8>, FetchError> {
    match target {
        IndexTarget::Https(url) | IndexTarget::Http(url) => fetch_remote(url),
        IndexTarget::File(path) => std::fs::read(path).map_err(|error| {
            FetchError::Transport(format!("cannot read {}: {error}", path.display()))
        }),
    }
}

/// `ureq`（rustls）抓一个 URL：**一次尝试整体**超时 [`FETCH_TIMEOUT`]（`.timeout()` 盖住连接 + 读响应，
/// 不是三个 10 s 相加），响应按 8 MiB + 1 截断读。
fn fetch_remote(url: &str) -> Result<Vec<u8>, FetchError> {
    let agent = ureq::AgentBuilder::new().timeout(FETCH_TIMEOUT).build();
    let response = agent
        .get(url)
        .call()
        .map_err(|error| map_ureq_error(&error))?;
    let mut reader = response
        .into_reader()
        .take((MAX_INDEX_BYTES as u64).saturating_add(1));
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).map_err(|error| {
        FetchError::Transport(format!("cannot read the response body: {error}"))
    })?;
    Ok(bytes)
}

/// `ureq` 的错误 → [`FetchError`]：HTTP 状态码（4xx / 5xx）归 [`FetchError::Status`]（不重试），其余
/// 传输失败归 [`FetchError::Transport`]（重试 1 次）；消息是一行原因（`--verbose` 之外的机器面用）。
fn map_ureq_error(error: &ureq::Error) -> FetchError {
    match error {
        ureq::Error::Status(code, response) => {
            FetchError::Status(format!("HTTP {code} {}", response.status_text()))
        }
        ureq::Error::Transport(transport) => FetchError::Transport(transport.to_string()),
    }
}

/// 从索引地址派生一个索引源 id（§6.4：`--name` 没给时用 host + 路径 slug）。
///
/// 只由 `[A-Za-z0-9._-]` 组成（可作缓存文件名，满足 `valid_source_id`）、小写、最长 64；
/// 去掉了查询串 / 片段与末段的扩展名（`index.json` → `index`）。派生不出来（空地址）时给
/// `index`。撞名由 `index add` 判（提示用 `--name` 指定）。
///
/// 例：`https://example.com/cordis/index.json` → `example.com-cordis-index`；
/// `file:///tmp/x/index.json` → `tmp-x-index`。
pub fn derive_source_id(url: &str) -> String {
    let raw = url.trim();
    let without_scheme = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .map(|rest| (true, rest))
        .or_else(|| raw.strip_prefix("file://").map(|rest| (false, rest)))
        .unwrap_or((false, raw));
    let (has_host, rest) = without_scheme;
    // 去查询串 / 片段。
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (host, path) = if has_host {
        match rest.split_once('/') {
            Some((host, path)) => (host, path),
            None => (rest, ""),
        }
    } else {
        ("", rest)
    };
    let mut segments: Vec<String> = Vec::new();
    if !host.is_empty() {
        push_segment(&mut segments, host);
    }
    let path_segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    for (position, segment) in path_segments.iter().enumerate() {
        let last = position + 1 == path_segments.len();
        let segment = if last {
            // 末段去掉扩展名（`index.json` → `index`）。
            strip_last_extension(segment)
        } else {
            segment
        };
        push_segment(&mut segments, segment);
    }
    if segments.is_empty() {
        return "index".to_owned();
    }
    let joined = segments.join("-");
    let truncated: String = joined.chars().take(64).collect();
    let trimmed = truncated.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "index".to_owned()
    } else {
        trimmed
    }
}

/// 把一个片段规整成 id 的一段：小写、非法字符换成 `-`、去掉首尾 `-`；空片段丢掉。
fn push_segment(segments: &mut Vec<String>, segment: &str) {
    let sanitized: String = segment
        .chars()
        .map(|c| {
            let lower = c.to_ascii_lowercase();
            if lower.is_ascii_alphanumeric() || matches!(lower, '.' | '_' | '-') {
                lower
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('-');
    if !trimmed.is_empty() {
        segments.push(trimmed.to_owned());
    }
}

/// 末段的扩展名（`.json` / `.yaml` 等）去掉，留 stem；没有扩展名原样给。
fn strip_last_extension(segment: &str) -> &str {
    match segment.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() && !extension.is_empty() => stem,
        _ => segment,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_source_id_uses_host_and_path_slug() {
        assert_eq!(
            derive_source_id("https://example.com/cordis/index.json"),
            "example.com-cordis-index"
        );
        assert_eq!(
            derive_source_id("https://example.com/index.json?token=1#top"),
            "example.com-index"
        );
        assert_eq!(derive_source_id("https://example.com"), "example.com");
        assert_eq!(derive_source_id("file:///tmp/x/index.json"), "tmp-x-index");
        assert_eq!(derive_source_id("/tmp/x/index.json"), "tmp-x-index");
        assert_eq!(
            derive_source_id("http://127.0.0.1:8080/i.json"),
            "127.0.0.1-8080-i"
        );
        assert_eq!(derive_source_id("   "), "index");
        // 派生出来的 id 一定满足缓存文件名的字符口径。
        let deep = format!("https://example.com/{}index.json", "deep/".repeat(40));
        for url in [
            "https://example.com/cordis/index.json".to_owned(),
            "file:///tmp/a b/index.json".to_owned(),
            deep,
        ] {
            let id = derive_source_id(&url);
            assert!(
                cordis_plugin_store::valid_source_id(&id),
                "{url} → {id} 不是合法 source id"
            );
        }
    }

    #[test]
    fn classify_separates_https_http_and_files() {
        let cwd = Path::new("/work");
        assert_eq!(
            classify("https://example.com/i.json", cwd).expect("https"),
            IndexTarget::Https("https://example.com/i.json".to_owned())
        );
        assert_eq!(
            classify("http://127.0.0.1:8080/i.json", cwd).expect("http"),
            IndexTarget::Http("http://127.0.0.1:8080/i.json".to_owned())
        );
        assert_eq!(
            classify("file:///tmp/i.json", cwd).expect("file"),
            IndexTarget::File(PathBuf::from("/tmp/i.json"))
        );
        assert_eq!(
            classify("file://localhost/tmp/i.json", cwd).expect("file localhost"),
            IndexTarget::File(PathBuf::from("/tmp/i.json"))
        );
        assert_eq!(
            classify("tmp/i.json", cwd).expect("relative path"),
            IndexTarget::File(PathBuf::from("/work/tmp/i.json"))
        );
        assert_eq!(
            classify("/abs/i.json", cwd).expect("absolute path"),
            IndexTarget::File(PathBuf::from("/abs/i.json"))
        );
        assert!(classify("   ", cwd).is_err());
    }

    #[test]
    fn http_status_errors_are_not_retried() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_thread = Arc::clone(&hits);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buffer = [0u8; 2048];
                let _ = stream.read(&mut buffer);
                hits_thread.fetch_add(1, Ordering::SeqCst);
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let _ = stream.flush();
            }
        });
        let target = IndexTarget::Http(format!("http://{addr}/missing.json"));
        let error = fetch_index(&target, true).expect_err("404 is an error");
        assert_eq!(error, FetchError::Status("HTTP 404 Not Found".to_owned()));
        assert!(!error.is_retryable(), "HTTP 4xx / 5xx 不重试");
        assert!(
            !error.is_invalid_content(),
            "404 不是内容不合法（按 unreachable 归口）"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "404 只该打一次请求（不重试）"
        );
    }

    #[test]
    fn fetch_refuses_plain_http_without_the_flag() {
        let target = IndexTarget::Http("http://127.0.0.1:1/i.json".to_owned());
        let error = fetch_index(&target, false).expect_err("http refused");
        assert_eq!(error, FetchError::InsecureHttp);
        assert!(!error.is_invalid_content());
        assert!(
            error.reason().contains("--insecure-http"),
            "{}",
            error.reason()
        );
    }
}
