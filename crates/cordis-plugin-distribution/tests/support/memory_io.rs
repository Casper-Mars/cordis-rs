use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_plugin_manager::{Error, HostIo};

#[derive(Debug, Default)]
pub struct MemoryIo {
    pub files: RefCell<BTreeMap<PathBuf, Vec<u8>>>,
    pub dirs: RefCell<BTreeSet<PathBuf>>,
}

impl MemoryIo {
    #[allow(dead_code)]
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

    #[allow(dead_code)]
    pub fn get(&self, path: &str) -> Vec<u8> {
        self.read_impl(Path::new(path)).unwrap()
    }

    #[allow(dead_code)]
    pub fn exists_path(&self, path: &str) -> bool {
        self.exists_impl(Path::new(path))
    }

    fn read_impl(&self, path: &Path) -> Result<Vec<u8>, Error> {
        self.files
            .borrow()
            .get(path)
            .cloned()
            .ok_or_else(|| Error::ReadFailed(format!("读取 {} 失败：不存在", path.display())))
    }

    fn write_impl(&self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
        if let Some(parent) = path.parent() {
            self.dirs.borrow_mut().insert(parent.to_path_buf());
        }
        self.files
            .borrow_mut()
            .insert(path.to_path_buf(), bytes.to_vec());
        Ok(())
    }

    fn create_dir_all_impl(&self, path: &Path) -> Result<(), Error> {
        let mut dirs = self.dirs.borrow_mut();
        let mut cur = PathBuf::new();
        for comp in path.components() {
            cur.push(comp.as_os_str());
            dirs.insert(cur.clone());
        }
        Ok(())
    }

    fn rename_impl(&self, from: &Path, to: &Path) -> Result<(), Error> {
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

    fn remove_dir_all_impl(&self, path: &Path) -> Result<(), Error> {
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

    fn remove_dir_impl(&self, path: &Path) -> Result<(), Error> {
        let has_files = self.files.borrow().keys().any(|p| p.starts_with(path));
        if has_files {
            return Err(Error::WriteFailed(format!("目录 {} 非空", path.display())));
        }
        self.dirs.borrow_mut().remove(path);
        Ok(())
    }

    fn remove_file_impl(&self, path: &Path) -> Result<(), Error> {
        self.files.borrow_mut().remove(path);
        Ok(())
    }

    fn exists_impl(&self, path: &Path) -> bool {
        self.files.borrow().contains_key(path) || self.dirs.borrow().contains(path)
    }
}

#[derive(Debug, Clone, Default)]
pub struct SharedIo(pub Rc<MemoryIo>);

impl HostIo for SharedIo {
    fn read(&self, path: &Path) -> Result<Vec<u8>, Error> {
        self.0.read_impl(path)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
        self.0.write_impl(path, bytes)
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), Error> {
        self.0.create_dir_all_impl(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), Error> {
        self.0.rename_impl(from, to)
    }

    fn remove_dir_all(&self, path: &Path) -> Result<(), Error> {
        self.0.remove_dir_all_impl(path)
    }

    fn remove_dir(&self, path: &Path) -> Result<(), Error> {
        self.0.remove_dir_impl(path)
    }

    fn remove_file(&self, path: &Path) -> Result<(), Error> {
        self.0.remove_file_impl(path)
    }

    fn exists(&self, path: &Path) -> bool {
        self.0.exists_impl(path)
    }
}

impl SharedIo {
    /// 测试辅助：直接写盘上文件（不通过 trait）。
    #[allow(dead_code)]
    pub fn put(&self, path: &str, bytes: &[u8]) {
        self.0.write_impl(Path::new(path), bytes).unwrap();
    }

    #[allow(dead_code)]
    pub fn get(&self, path: &str) -> Vec<u8> {
        self.0.read_impl(Path::new(path)).unwrap()
    }

    #[allow(dead_code)]
    pub fn exists_path(&self, path: &str) -> bool {
        self.0.exists_impl(Path::new(path))
    }

    #[allow(dead_code)]
    pub fn snapshot(&self) -> (Vec<(PathBuf, Vec<u8>)>, Vec<PathBuf>) {
        self.0.snapshot()
    }
}
