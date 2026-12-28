//! 注册表端口与原生实现（方案 §6.2；账本 P105-B7 / B31）。
//!
//! - [`ToolRegistry`]：四个操作（`register` / `include` / `get` / `get_all`），`Err` 只回
//!   [`CompositionFault`]（8 变体；不泄服务 / 管线的内部失败 —— 那是 [`crate::tools::result::ToolFault`]）；
//! - [`NativeToolRegistry`]：本单元的实现（上游 `native-registry.ts` 35 行），条目 = 注册 + 被包含
//!   的注册表；同处重名 ⇒ `Duplicate`，包含成环 ⇒ `Cycle`，名字歧义 ⇒ `Ambiguous`。
//!
//! 替换契约 5 条（[`ToolRegistry`] 的任何实现都必须满足，方案 §6.2）：
//!
//! 1. **不可见 = `Ok(None)` / `Ok(vec![])`**（不是 `Err`、不是 panic）；组合失败（歧义 / 环 / 重名）
//!    才 `Err(CompositionFault)`；
//! 2. **不 panic**（含 `register` 重名、`include` 成环）；
//! 3. **`get_all` 的顺序 = 注册序**（包含来的条目接在被包含处），同一次查询里同一个定义不重复；
//! 4. **disposer 幂等**（重复 dispose 不报错、不重复摘）；
//! 5. **`include` 读的是源的活视图**（源后来的新增 / 删除在下一次查询里可见），且成环能报出来。

use std::fmt;
use std::rc::Rc;

use cordis_core::Disposer;

use crate::scope::ScopeKey;
use crate::tools::definition::ToolDefinition;
use crate::tools::layers::ToolEntries;
use crate::tools::result::CompositionFault;

/// 可组合工具注册表的端口（方案 §6.2；上游 `registry.ts` 的 `ToolRegistry`）。
///
/// 四个操作都是「读活视图 + 回精确 disposer」：`register` / `include` 返回的 disposer 只摘自己那一条
/// （幂等）；`get` / `get_all` 的 `scope` 是**查看方**（`None` = 无作用域视图），被包含的注册表拿到
/// 同一个查看方作用域去解析。
pub trait ToolRegistry {
    /// 加一个工具定义（同处重名 ⇒ `Duplicate`）。返回只摘这一条的幂等 disposer。
    ///
    /// # Errors
    ///
    /// [`CompositionFault::Duplicate`]（本处已有同名）/ [`CompositionFault::Ambiguous`]（被包含的
    /// 注册表已经给了同名的另一个定义）。
    fn register(&self, tool: Rc<ToolDefinition>) -> Result<Disposer, CompositionFault>;

    /// 包含另一个注册表的条目（每次查询读它的活视图）。返回只摘这一条的幂等 disposer。
    ///
    /// # Errors
    ///
    /// [`CompositionFault::Ambiguous`]（同名不同定义）/ [`CompositionFault::Cycle`]（包含成环）。
    fn include(&self, registry: Rc<dyn ToolRegistry>) -> Result<Disposer, CompositionFault>;

    /// 按名字解析一个条目：不可见 ⇒ `Ok(None)`。
    ///
    /// # Errors
    ///
    /// [`CompositionFault::Ambiguous`]（这个名字在判定的地方有多个不同定义）/
    /// [`CompositionFault::Cycle`]（包含成环）。
    fn get(
        &self,
        name: &str,
        scope: Option<&ScopeKey>,
    ) -> Result<Option<Rc<ToolDefinition>>, CompositionFault>;

    /// 列出一个查看方看得见的条目（注册序；冲突名字的每个定义都列出，让包含它的地方自己判）。
    ///
    /// # Errors
    ///
    /// [`CompositionFault::Cycle`]（包含成环）。
    fn get_all(
        &self,
        scope: Option<&ScopeKey>,
    ) -> Result<Vec<Rc<ToolDefinition>>, CompositionFault>;
}

/// 原生工具注册表（方案 §6.2 / 上游 `native-registry.ts`）：条目 = 自己的注册 + 被包含注册表的
/// 条目。作为根时它给出每个查看方作用域看得见的全部注册（由 `ctx.tools.set_root` 装配）。
#[derive(Clone)]
pub struct NativeToolRegistry {
    entries: ToolEntries,
}

impl NativeToolRegistry {
    /// 造一份空的注册表（`label` 只用于诊断）。
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            entries: ToolEntries::new(label),
        }
    }

    /// 注册表的标签（诊断用）。
    pub fn label(&self) -> &str {
        self.entries.owner()
    }
}

impl Default for NativeToolRegistry {
    fn default() -> Self {
        Self::new("a native tool registry")
    }
}

impl fmt::Debug for NativeToolRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeToolRegistry")
            .field("entries", &self.entries)
            .finish()
    }
}

impl ToolRegistry for NativeToolRegistry {
    fn register(&self, tool: Rc<ToolDefinition>) -> Result<Disposer, CompositionFault> {
        self.entries.register(tool)
    }

    fn include(&self, registry: Rc<dyn ToolRegistry>) -> Result<Disposer, CompositionFault> {
        self.entries.include(registry)
    }

    fn get(
        &self,
        name: &str,
        scope: Option<&ScopeKey>,
    ) -> Result<Option<Rc<ToolDefinition>>, CompositionFault> {
        self.entries.get(name, scope)
    }

    fn get_all(
        &self,
        scope: Option<&ScopeKey>,
    ) -> Result<Vec<Rc<ToolDefinition>>, CompositionFault> {
        self.entries.get_all(scope)
    }
}
