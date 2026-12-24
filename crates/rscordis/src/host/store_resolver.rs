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
//! ## 与 store 的 D2 / D3 / D4 是同一套判据（两处口径同步，T6 抽共用判据）
//!
//! 「目录 / 清单 / 组件缺 → `plugin.store_missing`」这条判据现在有**两份正文**，改一条时另一条一起改：
//!
//! - **store 侧**：`crates/cordis-plugin-store/src/check.rs` 的 **D2**（每个 `installed` 版本都要有
//!   `plugins/<name>/<version>/` 目录、`manifest.yaml` 与清单 `entry:` 组件都在 → `plugin.store_missing`）；
//!   D3（`sha256(载荷) == lock.digest`）与 D4（`sha256(manifest.yaml) == lock.manifest_sha256`）也在那里；
//! - **本模块（解析期）**：[`StoreResolver::load_store_plugin`] 在宿主启动按 entry 解析时按 D2 的同一口径
//!   判一遍（**不做 D3 / D4 的摘要校验**：解析期不核摘要，那是安装期 / `doctor` 的事）。
//!
//! 两份正文是为了「宿主启动时按 entry 逐条报」与「`doctor` 只报不改」各自能给出对得上的码与措辞；
//! **T6 抽共用判据**（把「目录 / 清单 / 组件在不在」收到 store 的一个函数里，这里与 `doctor` 同源调用）。
//! 本卡按约束**不动 store**，先在本模块注释里指过去（`check.rs` 那一侧不动；T6 抽共用判据时两边一起收）。

use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use cordis_loader::resolve::{PluginFactory, PluginResolver, ResolveError, ScopeKey};
use cordis_plugin_store::{Home, Lock, LockedPlugin};
use cordis_wasm::{Manifest, WasmResolver, MANIFEST_FILE};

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
    /// **判据与 store 的 D2 同源**（`crates/cordis-plugin-store/src/check.rs` 的 D2：版本目录、`manifest.yaml`
    /// 与清单 `entry:` 组件都要在 → `plugin.store_missing`）：两处**口径同步**，改一条时另一条一起改；
    /// **T6 抽共用判据**（本卡不动 store，只在两处注释里互相指）。解析期不做 D3 / D4 的摘要校验。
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
        if !dir.is_dir() {
            return Err(store_missing(format!(
                "{}: plugin directory is missing",
                dir.display()
            )));
        }
        let manifest_path = dir.join(MANIFEST_FILE);
        let manifest_label = manifest_path.display().to_string();
        let source = match std::fs::read_to_string(&manifest_path) {
            Ok(source) => source,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(store_missing(format!(
                    "{manifest_label}: manifest is missing"
                )));
            }
            // 其它读失败（权限 / 不是文件…）：交给 `WasmResolver::load` 按 `wasm.manifest` 的口径报。
            Err(_) => return self.load_with_wasm(&dir),
        };
        // 「组件缺」也算 store 缺件（§5.4：目录缺 / 组件缺 → `plugin.store_missing`）。清单本身不合法
        // （解析不了 / 字段非法 / `entry` 越界）交给 `WasmResolver::load` 按 `wasm.manifest` 报，不另抄一份校验。
        if let Ok(manifest) = Manifest::parse(&source, &manifest_label) {
            let component = dir.join(normalize_entry(&manifest.entry));
            if !component.is_file() {
                return Err(store_missing(format!(
                    "{}: component is missing",
                    component.display()
                )));
            }
        }
        self.load_with_wasm(&dir)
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

/// 清单 `entry` 的词法归一（去掉 `./` 这类 CurDir 段；`Manifest::parse` 已拒绝绝对路径与 `..`）。
fn normalize_entry(entry: &str) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in Path::new(entry).components() {
        if let Component::Normal(part) = component {
            normalized.push(part);
        }
    }
    normalized
}
