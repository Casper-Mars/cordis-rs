//! `StoreResolver`（M5 方案 §5.4 / §7.5）：把托管 entry 的**裸名**按 `cordis.lock` 解析到 store 目录。
//!
//! 解析器链（装到 `LoaderPlugin` 的那一条，自外向内）：
//!
//! ```text
//! ① StoreResolver   裸名（无 / 与 \\、不以 cordis: 开头）且 lock 里有 → 查 active →
//!                    <home>/plugins/<name>/<active>/ → WasmResolver::load
//! ② StaticResolver  原生注册名（rscordis 只注册 timer）
//! ③ WasmResolver    路径形态（M4 行为，手工 entry 不变）
//! ```
//!
//! - **不改 M4 的任何一步**：只实现 `cordis_loader::resolve::PluginResolver`（`resolve` / `scope_of`），
//!   `scope_of` 委派给内层，**不新增 loader trait**。
//! - **每进程读一次锁**（§7.5）：锁在宿主启动时读一次（[crate::host]），这里只按 [`LockState`] 判。
//! - **解析失败的口径**（§5.4）：
//!   - 裸名不在 lock → 原样 `ModuleNotFound`（继续委派内层 → WasmResolver，最终仍是「没有这个名字」）；
//!   - 在 lock 但版本目录 / 清单 / 组件缺（或没有 `active` 指针）→ `ResolveError::Other("plugin.store_missing: …")`；
//!   - lock 解析不了 → `ResolveError::Other("plugin.lock_broken: …")`（原生注册名照旧走内层，不被锁拖累）。
//! - 手工路径 entry（`cordis.yaml` 里写 `name: ./some/dir`）照旧按路径解析（M4 行为不变）：
//!   名字不是裸名 → 委派内层 → `WasmResolver`。
//!
//! ## 与 store 的 D2 / D3 / D4 是同一套判据（T6 已收成一份实现）
//!
//! 「目录 / 清单 / 组件缺 → `plugin.store_missing`」这条判据只有**一份实现**，在
//! `crates/cordis-plugin-store/src/check.rs`：`locate_version`（版本目录 + 清单都在）与
//! `VersionFiles::component`（清单 `entry:` 组件在）；`doctor` 的 D2（`check_structure`）与宿主解析期
//! （[`StoreResolver::load_store_plugin`]）调同一份，只各自渲染自己的消息措辞。
//!
//! D3（`sha256(载荷) == lock.digest`）与 D4（`sha256(manifest.yaml) == lock.manifest_sha256`）只在
//! `check_structure`（`doctor`）里算：**解析期不做 D3 / D4 的摘要校验**（那是安装期 / `doctor` 的事）。

use std::fmt;
use std::path::Path;
use std::rc::Rc;

use cordis_loader::resolve::{PluginFactory, PluginResolver, ResolveError, ScopeKey};
use cordis_plugin_store::{locate_version, Home, Lock, LockedPlugin, VersionDefect};
use cordis_wasm::WasmResolver;

use crate::error::{LOCK_BROKEN, STORE_MISSING};

/// 启动时读一次的 `cordis.lock` 结果（§7.5：解析器每进程读一次锁，不在每次 resolve 时读盘）。
#[derive(Debug, Clone)]
pub enum LockState {
    /// 解析成功（缺文件 / 空文件 = 空表）。
    Ready(Lock),
    /// 解析失败：`plugin.lock_broken` 的正文（**读取**失败在启动前就拒绝了，不走这里）。
    Broken(String),
}

/// 按名解析托管插件（§5.4）：`StoreResolver` → `StaticResolver` → `WasmResolver`。
pub struct StoreResolver {
    home: Home,
    lock: LockState,
    wasm: Rc<WasmResolver>,
    inner: Rc<dyn PluginResolver>,
}

impl fmt::Debug for StoreResolver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoreResolver")
            .field("home", &self.home.root())
            .field("lock", &matches!(self.lock, LockState::Ready(_)))
            .field("wasm", &self.wasm)
            .finish()
    }
}

impl StoreResolver {
    /// 组装解析器链的一环：`inner` 是原生注册名（`StaticResolver`），`wasm` 是路径解析（`WasmResolver`）。
    pub fn new(
        home: Home,
        lock: LockState,
        wasm: Rc<WasmResolver>,
        inner: Rc<dyn PluginResolver>,
    ) -> Self {
        Self {
            home,
            lock,
            wasm,
            inner,
        }
    }

    /// 它用的 home（`<home>/plugins/<name>/<active>/`）。
    pub fn home(&self) -> &Home {
        &self.home
    }

    /// 锁的状态（启动时读的那一份）。
    pub fn lock(&self) -> &LockState {
        &self.lock
    }

    /// 裸名（§5.4）：不含 `/` 与 `\\`、不以 `cordis:` 开头。
    ///
    /// 路径形态（`./x` / 绝对路径 —— loader 已按 base 归一成绝对路径）与 `cordis:` 内置名都不算裸名，
    /// 照旧落到内层 / Wasm 路径解析。
    pub fn is_bare_name(name: &str) -> bool {
        !name.contains('/') && !name.contains('\\') && !name.starts_with("cordis:")
    }

    /// 裸名 + lock 里有 → 查 `active` → 目录 → `WasmResolver::load`（§5.4）；
    /// 在 lock 里但 store 不完整 → `plugin.store_missing`。
    ///
    /// **判据与 `doctor` 的 D2 同源**：调 store 的 `locate_version` + `VersionFiles::component`（与
    /// `check_structure` 同一份实现），只在这里渲染解析期的消息措辞。解析期不做 D3 / D4 的摘要校验。
    fn load_store_plugin(
        &self,
        name: &str,
        plugin: &LockedPlugin,
    ) -> Result<Rc<dyn PluginFactory>, ResolveError> {
        let Some(active) = plugin.active.as_deref() else {
            return Err(store_missing(format!(
                "{name}: no active version in cordis.lock"
            )));
        };
        let dir = self.home.version_dir(name, active);
        let files = match locate_version(&self.home, name, active) {
            Ok(files) => files,
            Err(VersionDefect::MissingDirectory { dir }) => {
                return Err(store_missing(format!(
                    "{}: plugin directory is missing",
                    dir.display()
                )));
            }
            Err(VersionDefect::MissingManifest { path }) => {
                return Err(store_missing(format!(
                    "{}: manifest is missing",
                    path.display()
                )));
            }
            // 其它读失败（权限 / 不是文件…）：交给 `WasmResolver::load` 按 `wasm.manifest` 的口径报。
            Err(_) => return self.load_with_wasm(&dir),
        };
        match files.component() {
            // 组件在 → 交给 `WasmResolver::load`（清单字段 / api / 接口 / 能力的错误都归它的错误面）。
            Ok(Some(_)) => self.load_with_wasm(&dir),
            // 清单里读不出 `entry`（YAML 解析不了 / 没有字符串 `entry`）或 `entry` 越界 → `wasm.manifest`。
            Ok(None) | Err(VersionDefect::EscapingEntry { .. }) => self.load_with_wasm(&dir),
            // 组件缺 / 读不了 → `plugin.store_missing`（§5.4：目录缺 / 组件缺）。**缺件优先于清单字段校验**：
            // 只要清单里读得出 `entry`、组件又不在，就报缺件；清单其余字段合不合法留给 `WasmResolver::load`
            // 在组件判完之后的错误面（所以「清单字段非法 + 组件缺」报的是 `plugin.store_missing`，不是 `wasm.manifest`）。
            Err(VersionDefect::ComponentUnreadable { path, .. }) => Err(store_missing(format!(
                "{}: component is missing",
                path.display()
            ))),
            Err(_) => self.load_with_wasm(&dir),
        }
    }

    /// 走 `WasmResolver::load` 读目录：错误统一成 `ResolveError::Other("<code>: <message>")`
    /// （`wasm.*` 原样带上，见 §5.4 的「解析期出的错」口径）。
    fn load_with_wasm(&self, dir: &Path) -> Result<Rc<dyn PluginFactory>, ResolveError> {
        let Some(dir_text) = dir.to_str() else {
            return Err(store_missing(format!(
                "{}: plugin directory is not valid UTF-8",
                dir.display()
            )));
        };
        self.wasm
            .load(dir_text)
            .map(|factory| factory as Rc<dyn PluginFactory>)
            .map_err(|error| {
                ResolveError::Other(format!("{}: {}", error.code.as_str(), error.message))
            })
    }
}

impl PluginResolver for StoreResolver {
    /// 委派内层（§5.4 / §7.5 的 `scope_of` 口径）。
    fn scope_of(&self, base: &Path) -> ScopeKey {
        self.inner.scope_of(base)
    }

    fn resolve(&self, scope: &ScopeKey, name: &str) -> Result<Rc<dyn PluginFactory>, ResolveError> {
        if Self::is_bare_name(name) {
            match &self.lock {
                LockState::Broken(message) => {
                    // 锁解析不了：锁里有没有这个名字无从得知 → 托管 entry 逐条报 `plugin.lock_broken`；
                    // 原生注册名（StaticResolver）照旧可用，不被锁拖累。
                    return match self.inner.resolve(scope, name) {
                        Ok(factory) => Ok(factory),
                        Err(ResolveError::ModuleNotFound { .. }) => {
                            Err(ResolveError::Other(format!("{LOCK_BROKEN}: {message}")))
                        }
                        Err(other) => Err(other),
                    };
                }
                LockState::Ready(lock) => {
                    if let Some(plugin) = lock.plugin(name) {
                        return self.load_store_plugin(name, plugin);
                    }
                }
            }
        }
        // 不是托管名（路径形态、原生注册名，或裸名但 lock 里没有）：委派内层 → Wasm 路径。
        match self.inner.resolve(scope, name) {
            Ok(factory) => Ok(factory),
            Err(ResolveError::ModuleNotFound { .. }) => self.wasm.resolve(scope, name),
            Err(other) => Err(other),
        }
    }
}

/// `plugin.store_missing` 的解析期错误（消息以码开头，§5.4 / §7.3）。
fn store_missing(detail: impl fmt::Display) -> ResolveError {
    ResolveError::Other(format!("{STORE_MISSING}: {detail}"))
}
