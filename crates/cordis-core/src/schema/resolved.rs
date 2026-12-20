//! `ResolvedConfig`：一次配置解析的完整产出（API-18、设计 §6.2）。

use std::any::Any;
use std::fmt;
use std::rc::Rc;

use serde_json::Value;

use super::error::ConfigPath;
use super::volatile::VolatileHandle;

/// 一次解析的完整产出（fiber 存它：类型化配置 + 普通值指纹 + volatile 引用 + 有效值原文）。
///
/// - `typed`：类型化配置（`Rc<dyn Any>`，类型擦除存）；
/// - `ordinary`：普通值指纹（volatile 路径换成固定哨兵，判「普通有效值是否变了」）；
/// - `refs`：volatile 引用枚举（`(路径, 句柄)`）；
/// - `effective_raw`：有效值的可序列化形状（volatile 字段是当时快照的内容值）。
pub struct ResolvedConfig {
    typed: Rc<dyn Any>,
    ordinary: Value,
    refs: Vec<(ConfigPath, VolatileHandle)>,
    effective_raw: Value,
}

impl fmt::Debug for ResolvedConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedConfig")
            .field("ordinary", &self.ordinary)
            .field("refs", &self.refs)
            .field("effective_raw", &self.effective_raw)
            .finish_non_exhaustive()
    }
}

impl ResolvedConfig {
    /// 用四件产出构造（`Fiber::resolve_config` 与测试构造用）。
    pub fn new(
        typed: Rc<dyn Any>,
        ordinary: Value,
        refs: Vec<(ConfigPath, VolatileHandle)>,
        effective_raw: Value,
    ) -> ResolvedConfig {
        ResolvedConfig {
            typed,
            ordinary,
            refs,
            effective_raw,
        }
    }

    /// 类型化配置（按类型取回；类型不对返回 `None`）。
    pub fn typed<T: 'static>(&self) -> Option<Rc<T>> {
        self.typed.clone().downcast::<T>().ok()
    }

    /// 类型化配置的类型擦除句柄（fiber 交给 `apply`；loader 交给 `ConfigOps` 的
    /// `export` / `simplify` / `volatile_refs`，不必知道具体配置类型）。
    pub fn typed_any(&self) -> Rc<dyn Any> {
        self.typed.clone()
    }

    /// 普通值指纹（volatile 路径是固定哨兵）。
    pub fn ordinary(&self) -> &Value {
        &self.ordinary
    }

    /// volatile 引用枚举（路径 + 句柄）。
    pub fn refs(&self) -> &[(ConfigPath, VolatileHandle)] {
        &self.refs
    }

    /// 有效值的可序列化形状。
    pub fn effective_raw(&self) -> &Value {
        &self.effective_raw
    }
}
