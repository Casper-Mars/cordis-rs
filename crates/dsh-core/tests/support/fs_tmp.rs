//! 本地后端用例的临时根夹具（P1-07 / T2；方案 v1.0 §9.1 的 `fs_tmp.rs` 行 —— **不是测试目标**）。
//!
//! 每个用例一个独立临时目录（标签 + 进程 id + 进程内计数器：并行跑也不撞；上一次失败留下的残渣先清掉），
//! `Drop` 时整棵删掉。只给 `p107_fs_local.rs`（以及后续需要本地盘面的用例）用。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// 进程内计数器（同一进程里并行跑多个用例时的唯一后缀）。
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// 一个用例私有的临时根。
#[derive(Debug)]
pub struct TmpDir {
    /// 根目录（绝对路径）。
    root: PathBuf,
}

impl TmpDir {
    /// 建一个全新的临时根（`tag` 进目录名，便于看失败现场）。
    pub fn new(tag: &str) -> Self {
        let index = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "dsh-core-p107-fl-{tag}-{}-{index}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("a fresh temp root");
        TmpDir { root }
    }

    /// 根目录的 `Path`。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 根下一条路径（`name` 可带子目录段）。
    pub fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// 根下一条路径的字符串拼写（写进 `resolve` / `lstat` 这类吃 `&str` 的入口）。
    pub fn display(&self, name: &str) -> String {
        self.path(name).to_string_lossy().into_owned()
    }

    /// 根下一处文件：缺的父目录补上、内容按字节写（覆写旧的）。
    pub fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("a parent directory for a fixture file");
        }
        fs::write(&path, bytes).expect("write a fixture file");
        path
    }

    /// 根下一处文本文件（按 UTF-8 写）。
    pub fn write_text(&self, name: &str, text: &str) -> PathBuf {
        self.write(name, text.as_bytes())
    }

    /// 根下一处目录。
    pub fn mkdir(&self, name: &str) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(&path).expect("a fixture directory");
        path
    }

    /// 读根下一处文件的原始字节。
    pub fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.path(name)).expect("read a fixture file")
    }

    /// 读根下一处文件的文本（UTF-8 严格）。
    pub fn read_text(&self, name: &str) -> String {
        String::from_utf8(self.read(name)).expect("a UTF-8 fixture file")
    }

    /// 根下一处路径是否在场（符号链本身也算在场）。
    pub fn exists(&self, name: &str) -> bool {
        fs::symlink_metadata(self.path(name)).is_ok()
    }

    /// 列的顶层名字（不含 `.` / `..`，排好序 —— 查 staging 残留用）。
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.root)
            .expect("list the temp root")
            .map(|entry| {
                entry
                    .expect("a directory entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
