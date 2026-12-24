//! `rscordis` 集成测试的夹具：临时目录、假 `wkg` 的路径、home。
//!
//! 不用 `tempfile`（门禁的禁止 crate 名单里有它）；临时目录名用「系统临时目录 + 时间纳秒 + 进程内计数」。

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use cordis_plugin_store::Home;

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
        let path = std::env::temp_dir().join(format!("rscordis-{label}-{nanos}-{nonce}"));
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

/// 本 crate 目录（`crates/rscordis`）。
pub fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// 假 `wkg` 的目录（`tests/support/bin`）：`PATH` 前置或按变体直接指给 `CORDIS_WKG`。
pub fn fake_wkg_dir() -> PathBuf {
    crate_dir().join("tests").join("support").join("bin")
}

/// 假 `wkg` 的某个变体脚本绝对路径：`ok` → `bin/wkg`，其余 → `bin/wkg-<mode>`
/// （`version-mismatch` / `version-fail` / `pull-fail` / `push-fail` / `timeout` /
/// `zero-files` / `two-files`）。
pub fn fake_wkg(mode: &str) -> PathBuf {
    let bin = fake_wkg_dir();
    if mode == "ok" {
        bin.join("wkg")
    } else {
        bin.join(format!("wkg-{mode}"))
    }
}

/// 以 `--home <dir>` 建一个 home（不建任何文件、不读环境变量）。
pub fn home_at(dir: &Path) -> Home {
    Home::resolve(Some(dir), None, None, dir).expect("resolve home")
}
