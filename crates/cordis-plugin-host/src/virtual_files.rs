//! 宿主专用的只读虚拟包目录；每个目录原子替换一份经核验的包快照。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_loader::fs::{FileError, FileStore, WriteOutcome};
use cordis_plugin_manager::{VerifiedPackage, MANIFEST_FILE, PACKAGE_FILE};

#[derive(Debug, Default)]
pub(crate) struct VirtualFiles {
    packages: RefCell<BTreeMap<PathBuf, Rc<VerifiedPackage>>>,
    next_read_failure: RefCell<Option<FileError>>,
}

impl VirtualFiles {
    pub(crate) fn get(&self, dir: &Path) -> Option<Rc<VerifiedPackage>> {
        self.packages.borrow().get(dir).cloned()
    }

    pub(crate) fn replace(
        &self,
        dir: PathBuf,
        package: Option<Rc<VerifiedPackage>>,
    ) -> Option<Rc<VerifiedPackage>> {
        if let Some(package) = package {
            self.packages.borrow_mut().insert(dir, package)
        } else {
            self.packages.borrow_mut().remove(&dir)
        }
    }

    pub(crate) fn fail_next_read(&self, error: FileError) {
        *self.next_read_failure.borrow_mut() = Some(error);
    }
}

impl FileStore for VirtualFiles {
    fn read(&self, path: &Path) -> Result<String, FileError> {
        String::from_utf8(self.read_bytes(path)?)
            .map_err(|_| FileError::Other("file content is not valid UTF-8".to_owned()))
    }

    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, FileError> {
        if let Some(error) = self.next_read_failure.borrow_mut().take() {
            return Err(error);
        }
        let dir = path.parent().ok_or(FileError::NotFound)?;
        let package = self.get(dir).ok_or(FileError::NotFound)?;
        match path.file_name().and_then(|part| part.to_str()) {
            Some(MANIFEST_FILE) => Ok(package.manifest_yaml.clone()),
            Some(PACKAGE_FILE) => Ok(package.package_yaml.clone()),
            Some(name) if name == package.manifest.entry => Ok(package.wasm.clone()),
            _ => Err(FileError::NotFound),
        }
    }

    fn write(
        &self,
        _path: &Path,
        _content: &str,
        _expected: Option<&str>,
    ) -> Result<WriteOutcome, FileError> {
        Err(FileError::PermissionDenied)
    }
}
