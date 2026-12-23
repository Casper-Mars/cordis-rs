use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_plugin_manager::{Error, HostIo};

#[derive(Debug, Default)]
pub struct MemoryIo {
    files: RefCell<BTreeMap<PathBuf, Vec<u8>>>,
    dirs: RefCell<BTreeSet<PathBuf>>,
    fail_write_containing: RefCell<Option<String>>,
    fail_read_containing: RefCell<Option<String>>,
    fail_rename_containing: RefCell<Option<String>>,
    fail_remove_containing: RefCell<Option<String>>,
}

impl MemoryIo {
    #[allow(dead_code)] // 由 tests/store.rs 使用
    pub fn fail_writes_on(&self, needle: &str) {
        *self.fail_write_containing.borrow_mut() = Some(needle.to_owned());
    }

    #[allow(dead_code)] // 由 tests/store.rs 使用；cli 测试二进制不触发
    pub fn fail_reads_on(&self, needle: &str) {
        *self.fail_read_containing.borrow_mut() = Some(needle.to_owned());
    }

    #[allow(dead_code)] // 由 tests/store.rs 使用；cli 测试二进制不触发
    pub fn fail_renames_on(&self, needle: &str) {
        *self.fail_rename_containing.borrow_mut() = Some(needle.to_owned());
    }

    #[allow(dead_code)] // 由 tests/store.rs 使用；cli 测试二进制不触发
    pub fn fail_removes_on(&self, needle: &str) {
        *self.fail_remove_containing.borrow_mut() = Some(needle.to_owned());
    }

    fn should_fail(fail: &RefCell<Option<String>>, path: &Path) -> bool {
        // Windows 下 PathBuf::push 产出混合分隔符，比较前统一成正斜杠。
        let normalized = path.display().to_string().replace('\\', "/");
        fail.borrow()
            .as_ref()
            .map(|needle| normalized.contains(&needle.replace('\\', "/")))
            .unwrap_or(false)
    }

    #[allow(dead_code)] // 由 tests/store.rs 使用
    pub fn snapshot(&self) -> (Vec<(PathBuf, Vec<u8>)>, Vec<PathBuf>) {
        (
            self.files
                .borrow()
                .iter()
                .map(|(p, b)| (p.clone(), b.clone()))
                .collect(),
            self.dirs.borrow().iter().cloned().collect(),
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct SharedIo(pub Rc<MemoryIo>);

impl HostIo for SharedIo {
    fn read(&self, path: &Path) -> Result<Vec<u8>, Error> {
        self.0.read(path)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
        self.0.write(path, bytes)
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), Error> {
        self.0.create_dir_all(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), Error> {
        self.0.rename(from, to)
    }

    fn remove_dir_all(&self, path: &Path) -> Result<(), Error> {
        self.0.remove_dir_all(path)
    }

    fn remove_dir(&self, path: &Path) -> Result<(), Error> {
        self.0.remove_dir(path)
    }

    fn remove_file(&self, path: &Path) -> Result<(), Error> {
        self.0.remove_file(path)
    }

    fn exists(&self, path: &Path) -> bool {
        self.0.exists(path)
    }
}

impl MemoryIo {
    pub fn read(&self, path: &Path) -> Result<Vec<u8>, Error> {
        if Self::should_fail(&self.fail_read_containing, path) {
            return Err(Error::ReadFailed(format!(
                "注入读取失败：{}",
                path.display()
            )));
        }
        self.files
            .borrow()
            .get(path)
            .cloned()
            .ok_or_else(|| Error::ReadFailed(format!("读取 {} 失败：不存在", path.display())))
    }

    pub fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
        if let Some(needle) = self.fail_write_containing.borrow().as_ref() {
            if path.display().to_string().contains(needle) {
                return Err(Error::WriteFailed(format!(
                    "注入写入失败：{}",
                    path.display()
                )));
            }
        }
        if let Some(parent) = path.parent() {
            self.dirs.borrow_mut().insert(parent.to_path_buf());
        }
        self.files
            .borrow_mut()
            .insert(path.to_path_buf(), bytes.to_vec());
        Ok(())
    }

    pub fn create_dir_all(&self, path: &Path) -> Result<(), Error> {
        let mut dirs = self.dirs.borrow_mut();
        let mut cur = PathBuf::new();
        for comp in path.components() {
            cur.push(comp.as_os_str());
            dirs.insert(cur.clone());
        }
        Ok(())
    }

    pub fn rename(&self, from: &Path, to: &Path) -> Result<(), Error> {
        if Self::should_fail(&self.fail_rename_containing, from) {
            return Err(Error::WriteFailed(format!(
                "注入重命名失败：{}",
                from.display()
            )));
        }
        let mut files = self.files.borrow_mut();
        let mut dirs = self.dirs.borrow_mut();
        if let Some(bytes) = files.remove(from) {
            files.insert(to.to_path_buf(), bytes);
            return Ok(());
        }
        let moved_files: Vec<(PathBuf, Vec<u8>)> = files
            .iter()
            .filter(|(p, _)| p.starts_with(from))
            .map(|(p, b)| (p.clone(), b.clone()))
            .collect();
        if moved_files.is_empty() && !dirs.contains(from) {
            return Err(Error::WriteFailed(format!(
                "重命名 {} 失败：不存在",
                from.display()
            )));
        }
        for (old, bytes) in moved_files {
            let rel = old.strip_prefix(from).unwrap();
            files.remove(&old);
            files.insert(to.join(rel), bytes);
        }
        let moved_dirs: Vec<PathBuf> = dirs
            .iter()
            .filter(|p| p.starts_with(from))
            .cloned()
            .collect();
        for old in moved_dirs {
            let rel = old.strip_prefix(from).unwrap();
            dirs.remove(&old);
            dirs.insert(to.join(rel));
        }
        Ok(())
    }

    pub fn remove_dir_all(&self, path: &Path) -> Result<(), Error> {
        if Self::should_fail(&self.fail_remove_containing, path) {
            return Err(Error::WriteFailed(format!(
                "注入删除失败：{}",
                path.display()
            )));
        }
        let mut files = self.files.borrow_mut();
        let stale: Vec<PathBuf> = files
            .keys()
            .filter(|p| p.starts_with(path))
            .cloned()
            .collect();
        for key in stale {
            files.remove(&key);
        }
        let mut dirs = self.dirs.borrow_mut();
        let stale_dirs: Vec<PathBuf> = dirs
            .iter()
            .filter(|p| *p == path || p.starts_with(path))
            .cloned()
            .collect();
        for key in stale_dirs {
            dirs.remove(&key);
        }
        Ok(())
    }

    pub fn remove_dir(&self, path: &Path) -> Result<(), Error> {
        let has_files = self.files.borrow().keys().any(|p| p.starts_with(path));
        if has_files {
            return Err(Error::WriteFailed(format!("目录 {} 非空", path.display())));
        }
        self.dirs.borrow_mut().remove(path);
        Ok(())
    }

    pub fn remove_file(&self, path: &Path) -> Result<(), Error> {
        self.files.borrow_mut().remove(path);
        Ok(())
    }

    pub fn exists(&self, path: &Path) -> bool {
        self.files.borrow().contains_key(path) || self.dirs.borrow().contains(path)
    }
}
