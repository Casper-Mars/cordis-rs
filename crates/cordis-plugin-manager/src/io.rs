//! 二进制 IO 接缝：留给宿主实现，本 crate 的 store 只通过该 trait 读写字节。
//!
//! `cordis-loader` 的 `FileStore` 是文本面（API-21），不扩成二进制接口；
//! 本地插件产物是二进制，读写落在宿主侧（[`StdHostIo`] 或测试用的内存实现）。

use std::fs;
use std::io::Write as _;
use std::path::Path;

use crate::error::Error;

/// 宿主侧二进制 IO 接口。读失败统一映射为 [`Error::ReadFailed`]，写失败映射为
/// [`Error::WriteFailed`]。
pub trait HostIo: std::fmt::Debug {
    /// 读整份文件字节。
    fn read(&self, path: &Path) -> Result<Vec<u8>, Error>;
    /// 写整份文件字节（覆盖语义由调用方保证：只写临时文件再原子替换）。
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), Error>;
    /// 创建目录（含父目录）。
    fn create_dir_all(&self, path: &Path) -> Result<(), Error>;
    /// 原子重命名（同卷内；目标存在时替换）。
    fn rename(&self, from: &Path, to: &Path) -> Result<(), Error>;
    /// 递归删除目录。
    fn remove_dir_all(&self, path: &Path) -> Result<(), Error>;
    /// 删除单个空目录（非空时报错）。
    fn remove_dir(&self, path: &Path) -> Result<(), Error>;
    /// 删除单个文件。
    fn remove_file(&self, path: &Path) -> Result<(), Error>;
    /// 路径是否存在。
    fn exists(&self, path: &Path) -> bool;
}

/// 基于标准库的宿主 IO 实现；本仓库允许宿主侧 crate 直接碰 `std::fs`（不变式 6 只约束
/// 内核与 loader）。
#[derive(Debug, Default, Clone, Copy)]
pub struct StdHostIo;

impl HostIo for StdHostIo {
    fn read(&self, path: &Path) -> Result<Vec<u8>, Error> {
        fs::read(path).map_err(|e| Error::ReadFailed(format!("读取 {} 失败：{e}", path.display())))
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
        let mut file = fs::File::create(path)
            .map_err(|e| Error::WriteFailed(format!("创建 {} 失败：{e}", path.display())))?;
        file.write_all(bytes)
            .map_err(|e| Error::WriteFailed(format!("写入 {} 失败：{e}", path.display())))?;
        file.flush()
            .map_err(|e| Error::WriteFailed(format!("刷新 {} 失败：{e}", path.display())))
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), Error> {
        fs::create_dir_all(path)
            .map_err(|e| Error::WriteFailed(format!("创建目录 {} 失败：{e}", path.display())))
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), Error> {
        fs::rename(from, to).map_err(|e| {
            Error::WriteFailed(format!(
                "替换 {} -> {} 失败：{e}",
                from.display(),
                to.display()
            ))
        })
    }

    fn remove_dir_all(&self, path: &Path) -> Result<(), Error> {
        fs::remove_dir_all(path)
            .map_err(|e| Error::WriteFailed(format!("删除目录 {} 失败：{e}", path.display())))
    }

    fn remove_dir(&self, path: &Path) -> Result<(), Error> {
        fs::remove_dir(path)
            .map_err(|e| Error::WriteFailed(format!("删除空目录 {} 失败：{e}", path.display())))
    }

    fn remove_file(&self, path: &Path) -> Result<(), Error> {
        fs::remove_file(path)
            .map_err(|e| Error::WriteFailed(format!("删除文件 {} 失败：{e}", path.display())))
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }
}
