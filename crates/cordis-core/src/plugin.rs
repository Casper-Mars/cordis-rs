//! 插件身份与 `Plugin` trait（API-3；K7）。
//!
//! 插件身份 = 类型身份（`TypeId`）+ 名字：同一插件多个 fiber 共用一条运行记录（名字与 Config）。
//! 不提供 JS 式的「类 / 对象插件」形态（形态差异见 §7.1 API-3）。

use std::rc::Rc;

use futures_util::future::LocalBoxFuture;
use serde_json::Value;

use crate::config::Config;
use crate::context::Context;
use crate::error::CordisError;
use crate::inject::Inject;

/// 插件 trait（API-3）：带关联 Config 的静态插件。
///
/// `apply` 返回未来：激活是异步的，内核在 fiber 边界处理它的结果与 panic。
pub trait Plugin: Sized + 'static {
    /// 本插件的配置类型（API-7）。
    type Config: Config;

    /// 插件名：进插件身份、运行记录与 fiber 名字。
    fn name(&self) -> &str;

    /// 依赖声明（K3）：缺依赖时 fiber 停在 `Pending`，就绪后自动激活。
    fn inject(&self) -> Inject {
        Inject::none()
    }

    /// 激活：在 fiber 的 `Loading` 期间跑；`Ok` → `Active`，`Err` / panic → `Failed`。
    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: Self::Config,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>>;
}

/// `ctx.inject(deps, apply)` 的匿名插件体。
pub(crate) struct InjectPlugin<F> {
    name: Rc<str>,
    inject: Inject,
    apply: F,
}

impl<F> InjectPlugin<F>
where
    F: Fn(Context) -> LocalBoxFuture<'static, Result<(), CordisError>> + 'static,
{
    pub(crate) fn new(name: Rc<str>, inject: Inject, apply: F) -> Self {
        Self {
            name,
            inject,
            apply,
        }
    }
}

impl<F> Plugin for InjectPlugin<F>
where
    F: Fn(Context) -> LocalBoxFuture<'static, Result<(), CordisError>> + 'static,
{
    type Config = Value;

    fn name(&self) -> &str {
        &self.name
    }

    fn inject(&self) -> Inject {
        self.inject.clone()
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Self::Config,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        // apply 是 Fn：重新激活（restart）能再跑一次。
        (self.apply)(ctx)
    }
}
