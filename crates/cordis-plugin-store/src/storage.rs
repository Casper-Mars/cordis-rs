//! 原子写：临时文件 + fsync + rename（M5 方案 §7.6 / D-M5-13）。
//!
//! 数据层的每一处落盘（`cordis.lock`、`plugins.yaml`、后续卡写的索引源 / 缓存）都走这一条：
//! 同目录临时文件 → 写内容 → `fsync` → `rename`（不就地改）。临时文件名不进锁文件与条目文件
//! 的语义面，失败时清掉。

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{StoreError, INTERNAL};

/// 临时文件名的进程内计数器（文件名去重；不引进程模块，数据层只用 `std::fs`）。
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 原子写文件：同目录临时文件 → `fsync` → `rename`；父目录缺就顺手建（写命令顺手建缺失目录）。
///
/// 失败统一是 `plugin.internal`（消息带路径与 io 原因），且不留下临时文件。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf);
    if let Some(parent) = &parent {
        fs::create_dir_all(parent).map_err(|error| {
            StoreError::new(
                INTERNAL,
                format!("cannot create directory {}: {error}", parent.display()),
            )
        })?;
    }
    let temp_path = temp_path_for(path, parent.as_deref());
    let result = (|| -> std::io::Result<()> {
        let mut file = File::create(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)?;
        // 目录项的 fsync：尽力而为（部分平台 / 文件系统打不开目录句柄时不当作失败）。
        if let Some(parent) = &parent {
            if let Ok(directory) = File::open(parent) {
                let _ = directory.sync_all();
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temp_path);
        return Err(StoreError::new(
            INTERNAL,
            format!("cannot write {}: {error}", path.display()),
        ));
    }
    Ok(())
}

/// 同目录下的临时文件名（`.<name>.tmp-<nanos>-<counter>`）：唯一且不覆盖同目录里的别的文件。
fn temp_path_for(path: &Path, parent: Option<&Path>) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "cordis".to_owned());
    let nonce = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp_name = format!(".{name}.tmp-{nanos}-{nonce}");
    match parent {
        Some(parent) => parent.join(temp_name),
        None => PathBuf::from(temp_name),
    }
}
