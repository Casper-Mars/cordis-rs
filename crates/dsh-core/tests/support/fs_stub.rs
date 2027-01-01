//! `FileSystem` 桩后端（P1-07 / T1；方案 §9.1 的夹具清单）：给 `p107_fs_seam` 验接缝与 trait 默认实现。
//!
//! **不是测试目标**（在 `tests/support/` 里、没有 `#[test]`）。只实现 **16 个必须方法** —— 5 个默认实现
//! （`process_path_from_host_path` / `write_bytes` / `sandbox_mode` / `read_regular` / `watch`）
//! 一个字都不覆盖，所以用例验的是 trait 的缺省行为，不是这个桩。
//!
//! 桩自己只记两件事：`stat` / `read_text` 的返回值（由用例摆）与调用计数（验「`stream` 不读内容」）。

use std::cell::{Cell, RefCell};

use dsh_core::cancel::CancelToken;
use dsh_core::fs::{
    FileSystem, FsDeleteOutcome, FsDirEntry, FsEditOutcome, FsEditRequest, FsErrorCode, FsFault,
    FsInfo, FsMoveOutcome, FsPathInfo, FsTarget, FsTargetKey, FsVersion, FsWriteIntent,
    FsWriteOutcome, MoveOptions,
};
use dsh_core::fs_patch::PatchHunk;
use dsh_core::sandbox::SandboxExecutionPolicy;

/// `FileSystem` 的桩后端：只实现 16 个必须方法，5 个默认实现走 trait 缺省。
pub struct StubFs {
    target: FsTarget,
    info: RefCell<Option<FsInfo>>,
    content: RefCell<String>,
    resolve_calls: Cell<usize>,
    stat_calls: Cell<usize>,
    read_text_calls: Cell<usize>,
}

impl StubFs {
    /// 造一个桩：`resolve` 恒回 `target_key` / `display_path` 这条目标；`stat` 先摆成缺失。
    pub fn new(target_key: &str, display_path: &str) -> Self {
        StubFs {
            target: FsTarget::new(FsTargetKey::new(target_key), display_path),
            info: RefCell::new(None),
            content: RefCell::new(String::new()),
            resolve_calls: Cell::new(0),
            stat_calls: Cell::new(0),
            read_text_calls: Cell::new(0),
        }
    }

    /// 摆 `stat` 的返回值（`None` = 目标缺失）。
    pub fn set_info(&self, info: Option<FsInfo>) {
        *self.info.borrow_mut() = info;
    }

    /// 摆 `read_text` 的内容。
    pub fn set_content(&self, content: &str) {
        *self.content.borrow_mut() = content.to_string();
    }

    /// `resolve` 被调了几次。
    pub fn resolve_calls(&self) -> usize {
        self.resolve_calls.get()
    }

    /// `stat` 被调了几次。
    pub fn stat_calls(&self) -> usize {
        self.stat_calls.get()
    }

    /// `read_text` 被调了几次（`Stream` 那一态必须是 0）。
    pub fn read_text_calls(&self) -> usize {
        self.read_text_calls.get()
    }
}

fn stub_io_error(operation: &str) -> FsFault {
    FsFault::new(
        FsErrorCode::FsIoError,
        format!("StubFs does not implement {operation}."),
    )
}

impl FileSystem for StubFs {
    fn resolve(
        &self,
        _path: &str,
        _cwd: Option<&str>,
        _cancel: Option<&CancelToken>,
    ) -> Result<FsTarget, FsFault> {
        self.resolve_calls.set(self.resolve_calls.get() + 1);
        Ok(self.target.clone())
    }

    fn process_path(&self, target: &FsTarget) -> String {
        target.target_key.as_str().to_string()
    }

    fn file_url(&self, target: &FsTarget) -> String {
        format!("file://{}", target.display_path)
    }

    fn contains(&self, parent: &FsTarget, child: &FsTarget) -> bool {
        let parent = parent.target_key.as_str();
        let child = child.target_key.as_str();
        child == parent || child.starts_with(&format!("{}/", parent.trim_end_matches('/')))
    }

    fn stat(
        &self,
        _target: &FsTarget,
        _cancel: Option<&CancelToken>,
    ) -> Result<Option<FsInfo>, FsFault> {
        self.stat_calls.set(self.stat_calls.get() + 1);
        Ok(self.info.borrow().clone())
    }

    fn lstat(
        &self,
        _path: &str,
        _cwd: Option<&str>,
        _cancel: Option<&CancelToken>,
    ) -> Result<Option<FsPathInfo>, FsFault> {
        Ok(None)
    }

    fn read_text(
        &self,
        _target: &FsTarget,
        _cancel: Option<&CancelToken>,
    ) -> Result<String, FsFault> {
        self.read_text_calls.set(self.read_text_calls.get() + 1);
        Ok(self.content.borrow().clone())
    }

    fn stream_text(
        &self,
        _target: &FsTarget,
        _cancel: Option<&CancelToken>,
    ) -> Result<Box<dyn Iterator<Item = Result<String, FsFault>> + '_>, FsFault> {
        Ok(Box::new(std::iter::empty()))
    }

    fn read_bytes(
        &self,
        _target: &FsTarget,
        _cancel: Option<&CancelToken>,
        _max_bytes: u64,
    ) -> Result<Vec<u8>, FsFault> {
        Ok(self.content.borrow().as_bytes().to_vec())
    }

    fn read_byte_range(
        &self,
        _target: &FsTarget,
        _offset: u64,
        _length: u64,
        _cancel: Option<&CancelToken>,
    ) -> Result<Vec<u8>, FsFault> {
        Ok(Vec::new())
    }

    fn list_dir(
        &self,
        _target: &FsTarget,
        _cancel: Option<&CancelToken>,
    ) -> Result<Vec<FsDirEntry>, FsFault> {
        Ok(Vec::new())
    }

    fn write_text(
        &self,
        _target: &FsTarget,
        _content: &str,
        _expected: Option<&FsWriteIntent>,
        _cancel: Option<&CancelToken>,
        _sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsWriteOutcome, FsFault> {
        Err(stub_io_error("write_text"))
    }

    fn edit_text(
        &self,
        _target: &FsTarget,
        _edit: &FsEditRequest,
        _expected_version: Option<&FsVersion>,
        _cancel: Option<&CancelToken>,
        _sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsEditOutcome, FsFault> {
        Err(stub_io_error("edit_text"))
    }

    fn patch_text(
        &self,
        _target: &FsTarget,
        _hunks: &[PatchHunk],
        _expected_version: Option<&FsVersion>,
        _cancel: Option<&CancelToken>,
        _sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsEditOutcome, FsFault> {
        Err(stub_io_error("patch_text"))
    }

    fn delete_file(
        &self,
        _target: &FsTarget,
        _expected_version: Option<&FsVersion>,
        _cancel: Option<&CancelToken>,
        _sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsDeleteOutcome, FsFault> {
        Err(stub_io_error("delete_file"))
    }

    fn move_file(
        &self,
        _source: &FsTarget,
        _destination: &FsTarget,
        _options: &MoveOptions,
        _cancel: Option<&CancelToken>,
        _sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsMoveOutcome, FsFault> {
        Err(stub_io_error("move_file"))
    }
}
