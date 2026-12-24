//! 宿主 home 布局（M5 方案 §5.2 / D-M5-02）。
//!
//! 解析顺序：命令行 `--home` > 环境变量 `CORDIS_HOME` > `$HOME/.cordis`（Windows `%USERPROFILE%\.cordis`）；
//! 路径规范化为绝对路径后使用；写命令顺手建缺失目录。
//!
//! 布局（§5.2）：
//!
//! - `<home>/cordis.yaml`：使用者；用户 entry 树，**CLI 只读**（永不被改写）；
//! - `<home>/plugins.yaml`：rscordis；托管 entry 树（CLI 独占写）；
//! - `<home>/cordis.lock`：rscordis；安装记录（CLI 独占写）；
//! - `<home>/plugins/<name>/<version>/`：rscordis；安装目录（`manifest.yaml` + 组件）；
//! - `<home>/vendor/` 与 `<home>/vendor/vendor.lock`：分发者；
//! - `<home>/index-sources.yaml`：rscordis；索引源清单；
//! - `<home>/host.yaml`：使用者；宿主设置（可选）；
//! - `<home>/cache/indexes/<source-id>.json`：rscordis；索引缓存；
//! - `<home>/.lock`：rscordis；写命令的排他锁；
//! - `<home>/.tmp/`：rscordis；暂存（每次命令的临时目录，退出即删）。
//!
//! 不变量（施工与测试都按这四条）：可变状态只在 home 下；宿主 = 一个 home（两个 `--home` 之间不共享
//! 任何文件）；`cordis.yaml` 永不被 CLI 改写（本 crate 只给出它的路径，不提供写它的入口）；写命令
//! 顺手建缺失目录（见 [`Home::ensure_dirs`]）。

use std::path::{Component, Path, PathBuf};

use crate::error::{StoreError, INTERNAL, USAGE};

/// 宿主 home 目录：规范化后的绝对路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    root: PathBuf,
}

impl Home {
    /// 纯函数版解析（不读环境变量，测试与宿主直接调）：
    /// `explicit` = `--home`，`cordis_home` = `CORDIS_HOME`，`user_home` = `$HOME` / `%USERPROFILE%`，
    /// `cwd` 用来把相对路径规范成绝对路径。
    ///
    /// 顺序：`explicit` > `cordis_home` > `user_home/.cordis`；三个都没有 → `plugin.usage`。
    /// 规范成绝对路径是**词法**归一（不要求目录存在）：`.` 去掉、`..` 消掉、相对路径接在 `cwd` 上。
    pub fn resolve(
        explicit: Option<&Path>,
        cordis_home: Option<&Path>,
        user_home: Option<&Path>,
        cwd: &Path,
    ) -> Result<Self, StoreError> {
        let raw = match (explicit, cordis_home) {
            (Some(path), _) => path.to_path_buf(),
            (None, Some(path)) => path.to_path_buf(),
            (None, None) => {
                let user_home = user_home.ok_or_else(|| {
                    StoreError::new(
                        USAGE,
                        "cannot resolve the cordis home: pass --home or set CORDIS_HOME / HOME",
                    )
                })?;
                user_home.join(".cordis")
            }
        };
        Ok(Self {
            root: normalize_absolute(&raw, cwd)?,
        })
    }

    /// 读环境变量（`CORDIS_HOME` / `HOME` / `USERPROFILE`）与当前目录解析 home。
    ///
    /// 显式给了 `--home` 时不再看环境变量（优先级在 [`Home::resolve`] 里）。
    pub fn discover(explicit: Option<&Path>) -> Result<Self, StoreError> {
        let cwd = std::env::current_dir().map_err(|error| {
            StoreError::new(
                INTERNAL,
                format!("cannot determine the current directory: {error}"),
            )
        })?;
        let cordis_home = std::env::var_os("CORDIS_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let user_home = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
            .map(PathBuf::from);
        Self::resolve(explicit, cordis_home.as_deref(), user_home.as_deref(), &cwd)
    }

    /// home 根（绝对路径）。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 用户 entry 树 `<home>/cordis.yaml`：**CLI 只读**，本 crate 不提供写它的入口（不变量 3）。
    pub fn cordis_yaml(&self) -> PathBuf {
        self.root.join("cordis.yaml")
    }

    /// 托管 entry 树 `<home>/plugins.yaml`（CLI 独占写）。
    pub fn plugins_yaml(&self) -> PathBuf {
        self.root.join("plugins.yaml")
    }

    /// 安装记录 `<home>/cordis.lock`（CLI 独占写）。
    pub fn lock_file(&self) -> PathBuf {
        self.root.join("cordis.lock")
    }

    /// 安装目录根 `<home>/plugins/`。
    pub fn plugins_dir(&self) -> PathBuf {
        self.root.join("plugins")
    }

    /// 某个已装版本的目录 `<home>/plugins/<name>/<version>/`。
    ///
    /// `name` 必须是 [`crate::valid_plugin_name`] 认可的插件名（`.` / `..` 与非法字符被拒），
    /// `version` 是锁里校验过的 semver 字符串：两个都当路径段直接拼，调用方别传没校验过的值。
    pub fn version_dir(&self, name: &str, version: &str) -> PathBuf {
        self.plugins_dir().join(name).join(version)
    }

    /// 分发者随宿主分发的单文件组件目录 `<home>/vendor/`。
    pub fn vendor_dir(&self) -> PathBuf {
        self.root.join("vendor")
    }

    /// 分发者的 `vendor.lock`。
    pub fn vendor_lock(&self) -> PathBuf {
        self.vendor_dir().join("vendor.lock")
    }

    /// 索引源清单 `<home>/index-sources.yaml`（`index add/remove` 写）。
    pub fn index_sources_yaml(&self) -> PathBuf {
        self.root.join("index-sources.yaml")
    }

    /// 使用者可选的宿主设置 `<home>/host.yaml`。
    pub fn host_yaml(&self) -> PathBuf {
        self.root.join("host.yaml")
    }

    /// 索引缓存目录 `<home>/cache/indexes/`。
    pub fn cache_indexes_dir(&self) -> PathBuf {
        self.root.join("cache").join("indexes")
    }

    /// 写命令的排他锁文件 `<home>/.lock`（与 `cordis.lock` 不是一回事）。
    pub fn lock_guard(&self) -> PathBuf {
        self.root.join(".lock")
    }

    /// 暂存目录 `<home>/.tmp/`（每次命令的临时目录，退出即删）。
    pub fn tmp_dir(&self) -> PathBuf {
        self.root.join(".tmp")
    }

    /// 写命令顺手建缺失目录：home 根、`plugins/`、`.tmp/`。
    ///
    /// **不建** `cordis.yaml`（它归使用者；不变量 3），也不碰 home 下已有的任何文件。
    pub fn ensure_dirs(&self) -> Result<(), StoreError> {
        for directory in [self.root.clone(), self.plugins_dir(), self.tmp_dir()] {
            std::fs::create_dir_all(&directory).map_err(|error| {
                StoreError::new(
                    INTERNAL,
                    format!("cannot create directory {}: {error}", directory.display()),
                )
            })?;
        }
        Ok(())
    }
}

/// 把路径规范成绝对路径（词法归一：不要求路径存在、不解析符号链接）。
fn normalize_absolute(path: &Path, cwd: &Path) -> Result<PathBuf, StoreError> {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                // 根之上的 `..` 忽略（词法归一的常规口径）。
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    if !normalized.is_absolute() {
        return Err(StoreError::new(
            INTERNAL,
            format!(
                "path {} could not be normalized to an absolute path",
                path.display()
            ),
        ));
    }
    Ok(normalized)
}
