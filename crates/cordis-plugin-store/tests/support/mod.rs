//! 测试夹具工具：临时目录、workspace 夹具路径、手工追加自定义段。
//!
//! 不用 `tempfile`（门禁的禁止 crate 名单里有它）；临时目录名用「系统临时目录 + 时间纳秒 + 进程内计数」，
//! 不碰进程模块（数据层只放行 `std::fs` 的 grep 白名单）。

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// 测试用临时目录：Drop 时整棵删掉。
#[derive(Debug)]
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// 在系统临时目录下建一个唯一目录。
    pub fn new(label: &str) -> Self {
        let nonce = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("cordis-store-{label}-{nanos}-{nonce}"));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    /// 目录路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 目录下的相对路径。
    pub fn join(&self, relative: &str) -> PathBuf {
        self.path.join(relative)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// `crates/cordis-plugin-store` 目录。
pub fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// 仓库根（workspace root）。
pub fn workspace_root() -> PathBuf {
    crate_dir()
        .parent()
        .and_then(Path::parent)
        .expect("crate lives under crates/")
        .to_path_buf()
}

/// 已有的 hello 组件夹具（`crates/cordis-wasm/tests/fixtures/hello/hello.wasm`）：一个合法组件（无清单段）。
///
/// **对 `cordis-wasm` 夹具的显式依赖**（跨 crate 读它那一份 `tests/fixtures/`）：本 crate 不再拷一份
/// 同内容的组件二进制 —— `tests/fixtures/bad-digest/` 只留 `manifest.yaml` + `hello.wasm`（包），
/// 里面的组件就用这里这一份；`cordis-wasm` 换了 hello 夹具时，`bad_digest_fixture_…` 与
/// `package.rs` 的逐字节断言会立刻红（提醒重造坏包夹具，见夹具 README）。
pub fn hello_component() -> Vec<u8> {
    fs::read(workspace_root().join("crates/cordis-wasm/tests/fixtures/hello/hello.wasm"))
        .expect("read hello fixture")
}

/// 本 crate 的夹具目录 `tests/fixtures/<name>`。
pub fn fixture_dir(name: &str) -> PathBuf {
    crate_dir().join("tests").join("fixtures").join(name)
}

/// 手工在组件末尾追加一个自定义段（编码与 `wasm-encoder` 的 `CustomSection` 同形）：
/// `id=0` + LEB 长度 + LEB 名字长度 + 名字 + 数据。只给「构造异常包」的测试用。
pub fn append_raw_section(component: &[u8], name: &str, data: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    leb_u32(name.len() as u32, &mut body);
    body.extend_from_slice(name.as_bytes());
    body.extend_from_slice(data);
    let mut out = component.to_vec();
    out.push(0);
    leb_u32(body.len() as u32, &mut out);
    out.extend_from_slice(&body);
    out
}

/// 无符号 LEB128 编码。
fn leb_u32(mut value: u32, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// 写一份最小的合法清单（`entry` 可指定）；检查用例只需要 `entry` 字段。
pub fn manifest_text(name: &str, version: &str, entry: &str) -> String {
    format!(
        "manifest: 1\nname: {name}\nversion: {version}\nruntime: wasm-component\napi: \">=0.1.0 <0.2.0\"\nentry: {entry}\nsubscribe: []\nemit: []\ncapabilities: [log]\n"
    )
}
