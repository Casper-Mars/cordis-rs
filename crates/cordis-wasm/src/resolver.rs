//! 解析器（§7.3 的 `WasmResolver`）：把 entry 的 name 解析成插件工厂（§5.7 / §8.1 第 1 步）。
//!
//! 解析顺序（§5.7 第 1 条）：
//!
//! 1. **先问内层原生解析器**（[`WasmResolver::with_inner`] 挂的 `StaticResolver`）——名字命中就直接
//!    回它的工厂；
//! 2. 内层 `ModuleNotFound` 且 name 是一个**路径**时走 Wasm 路径：读 `<dir>/manifest.yaml`（[`Manifest::parse`]
//!    做字段 / 未知字段 / `entry` 越界校验）→ 读 `entry` 指向的组件字节（`FileStore::read_bytes`，D-M4-08）
//!    → `Component::new` 编译 → [`crate::validate::validate`] 的加载前校验 → 返回 [`WasmPluginFactory`]；
//! 3. 名字不是路径（又不是内层认识的）→ 原样 `ModuleNotFound`（「没有这个名字」与「文件在、但不合法」
//!    要分得开，§5.7）。
//!
//! **解析期出的错是 `ResolveError::Other`，带 `wasm.*` 码**（`"<code>: <message>"`）——不是
//! `ModuleNotFound`（§5.7）。本卡还没有 `Plugin` 适配器：拿到的工厂 `spawn` 会显式失败（见
//! [`crate::WasmPluginFactory`]）。
//!
//! `scope_of` 与 `StaticResolver` 同口径：挂了内层就委派给它；没挂时用空标记表（scope 根 = base 目录
//! 自身，与 `StaticResolver` 在没有项目标记时的口径一致）。

use std::cell::RefCell;
use std::fmt;
use std::path::{Component as PathComponent, Path, PathBuf};
use std::rc::Rc;

use cordis_core::{CordisError, ErrorCode};
use cordis_loader::fs::FileStore;
use cordis_loader::resolve::{
    PluginFactory, PluginResolver, ResolveError, ScopeKey, StaticResolver,
};
use wasmtime::component::Component;

use crate::artifact::artifact_fingerprint;
use crate::contract::Contract;
use crate::factory::WasmPluginFactory;
use crate::host::WasmHost;
use crate::manifest::{Manifest, MANIFEST_FILE};
use crate::validate::validate;

/// Wasm 解析器（§7.3）：内层原生解析器（可选）+ 注入的 `FileStore` + 宿主契约 + `WasmHost`。
///
/// 实现 `cordis_loader::resolve::PluginResolver`（`scope_of` / `resolve`）；用
/// [`WasmHost::resolver`] 构造。
pub struct WasmResolver {
    host: Rc<WasmHost>,
    store: Rc<dyn FileStore>,
    contract: Rc<Contract>,
    inner: RefCell<Option<Rc<dyn PluginResolver>>>,
    default_scope: StaticResolver,
}

impl fmt::Debug for WasmResolver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WasmResolver")
            .field("label", &self.host.config().label)
            .field("has_inner", &self.inner.borrow().is_some())
            .finish()
    }
}

impl WasmResolver {
    /// 构造（[`WasmHost::resolver`] 的落点）：内层解析器先空着，要挂原生名单时再
    /// [`WasmResolver::with_inner`]。
    pub(crate) fn new(
        host: Rc<WasmHost>,
        store: Rc<dyn FileStore>,
        contract: Rc<Contract>,
    ) -> Self {
        Self {
            host,
            store,
            contract,
            inner: RefCell::new(None),
            // 空标记表：与 StaticResolver 在没有项目标记时的口径一致（scope 根 = base 目录自身）。
            default_scope: StaticResolver::new(|_: &Path| false),
        }
    }

    /// 它挂着的宿主。
    pub fn host(&self) -> &Rc<WasmHost> {
        &self.host
    }

    /// 它用的宿主契约。
    pub fn contract(&self) -> &Rc<Contract> {
        &self.contract
    }

    /// 挂内层原生解析器（§5.7 第 1 条）：解析时先问它，`ModuleNotFound` 才走 Wasm 路径。
    ///
    /// 返回同一个 `Rc`（链式写法：`host.resolver(store, contract).with_inner(native)`）。
    pub fn with_inner(self: &Rc<Self>, inner: Rc<dyn PluginResolver>) -> Rc<Self> {
        *self.inner.borrow_mut() = Some(inner);
        Rc::clone(self)
    }

    /// 当前挂着的内层解析器。
    pub fn inner(&self) -> Option<Rc<dyn PluginResolver>> {
        self.inner.borrow().clone()
    }

    /// 走 Wasm 路径装载一个插件目录（`path` 是目录或 `manifest.yaml` 的路径）：读清单 → 读字节 →
    /// 编译 → 加载前校验，返回具体工厂（带产物指纹）。
    ///
    /// 错误面（`wasm.*`）：`wasm.manifest`（读不到 / 解析不了 / 字段非法 / 未知字段 / `entry` 越界）、
    /// `wasm.artifact`（组件字节读不到 / 不是合法 component）、`wasm.api_version`、
    /// `wasm.interface_missing`、`wasm.capability_denied`、`wasm.interface_unsupported`。
    pub fn load(&self, path: &str) -> Result<Rc<WasmPluginFactory>, CordisError> {
        let manifest_path = manifest_path_for(Path::new(path));
        let manifest_display = manifest_path.display().to_string();
        let source = self.store.read(&manifest_path).map_err(|error| {
            CordisError::new(
                ErrorCode::WasmManifest,
                format!("{manifest_display}: cannot read manifest: {error}"),
            )
        })?;
        let manifest = Manifest::parse(&source, &manifest_display)?;

        let directory = manifest_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        // 清单允许 `entry: ./hello.wasm`（曲径段 CurDir）：拼路径前把 CurDir 段剔掉做归一
        // （manifest 校验已拒绝对路径与 `..`），让「清单允许的形态」与「读路径 / 错误消息里的路径」
        // 一致（评审 minor 3；`MemoryFileStore` 的键按字面 PathBuf 存，不能指望它替我们归一）。
        let component_path = directory.join(normalize_entry(&manifest.entry));
        let component_display = component_path.display().to_string();
        let bytes = self.store.read_bytes(&component_path).map_err(|error| {
            CordisError::new(
                ErrorCode::WasmArtifact,
                format!("{component_display}: cannot read component: {error}"),
            )
        })?;
        let artifact = artifact_fingerprint(&bytes);
        let component = Component::new(self.host.engine(), &bytes).map_err(|error| {
            CordisError::new(
                ErrorCode::WasmArtifact,
                // `{error:#}`：把 wasmtime 的 cause 链一起带上（§7.5 要求「wasmtime 的解析错误摘要」）。
                format!("{component_display}: not a valid wasm component: {error:#}"),
            )
        })?;

        validate(
            &manifest,
            &component,
            self.host.engine(),
            &self.contract,
            self.host.config().dynamic_services,
        )?;

        Ok(Rc::new(WasmPluginFactory::new(
            Rc::clone(&self.host),
            manifest,
            component,
            Rc::clone(&self.contract),
            Some(artifact),
        )))
    }
}

impl PluginResolver for WasmResolver {
    fn scope_of(&self, base: &Path) -> ScopeKey {
        match self.inner.borrow().clone() {
            Some(inner) => inner.scope_of(base),
            None => self.default_scope.scope_of(base),
        }
    }

    fn resolve(&self, scope: &ScopeKey, name: &str) -> Result<Rc<dyn PluginFactory>, ResolveError> {
        if let Some(inner) = self.inner.borrow().clone() {
            match inner.resolve(scope, name) {
                Ok(factory) => return Ok(factory),
                Err(ResolveError::ModuleNotFound { .. }) => {}
                Err(other) => return Err(other),
            }
        }
        if !looks_like_path(name) {
            return Err(ResolveError::ModuleNotFound {
                name: name.to_owned(),
            });
        }
        self.load(name)
            .map(|factory| factory as Rc<dyn PluginFactory>)
            .map_err(|error| {
                ResolveError::Other(format!("{}: {}", error.code.as_str(), error.message))
            })
    }
}

/// name 是不是一个路径（绝对路径，或带路径分隔符的相对路径）。
///
/// loader 把 entry 的相对 specifier（`./hello`）先按 base 归一成绝对路径才交给解析器（§8.8），
/// 所以这里认全路径形态；裸注册名（`timer` / `group`）不是路径，照旧回 `ModuleNotFound`。
fn looks_like_path(name: &str) -> bool {
    Path::new(name).is_absolute() || name.contains('/') || name.contains('\\')
}

/// `entry` 的词法归一：只保留 `Normal` 段（去掉 `./` 这类 CurDir 段；`manifest` 校验已拒绝绝对路径
/// 与 `..`，所以这里不会越界）。
///
/// 例：`"./hello.wasm"` → `"hello.wasm"`；`"sub/hello.wasm"` → `"sub/hello.wasm"`。
fn normalize_entry(entry: &str) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in Path::new(entry).components() {
        if let PathComponent::Normal(part) = component {
            normalized.push(part);
        }
    }
    normalized
}

/// 插件名 → 清单路径：name 指向目录时是 `<dir>/manifest.yaml`；name 本身就是 `manifest.yaml` 时原样。
fn manifest_path_for(path: &Path) -> PathBuf {
    if path.file_name().and_then(|name| name.to_str()) == Some(MANIFEST_FILE) {
        path.to_path_buf()
    } else {
        path.join(MANIFEST_FILE)
    }
}
