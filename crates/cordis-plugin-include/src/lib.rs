//! # cordis-plugin-include
//!
//! `include` 插件包（M3，API-31）：**薄壳**，只转发装载层已验收的 `cordis:include` 载体工厂
//! （`cordis_loader::include::include_factory`），不重写任何装配语义（D-M3-02：同一份实现，不漂移）。
//!
//! 公开面只有两项：
//!
//! - [`NAME`]：规范名 `include`（数据契约，写进 `docs/embedding-contract.md` 的五个规范名字表）；
//!   宿主把它注册进自己的 `PluginResolver`，配置里就能按 `include` 挂 include 文件；
//! - [`factory`]：返回与内置名 `cordis:include` **同一个**工厂函数产出的
//!   [`cordis_loader::resolve::PluginFactory`]。`cordis:` 内置名继续可用（`Builtins::preinstalled`），
//!   注册名与内置名不是两套代码。
//!
//! 依赖边界：正常依赖只到 `cordis-loader`（依赖方向 `插件包 → loader → core`；loader 不得反向依赖
//! 本包），`scripts/check-deps.sh` 有 tree 断言。
//!
//! ## 例子
//!
//! ```
//! use cordis_loader::resolve::StaticResolver;
//!
//! let resolver = StaticResolver::new(|_dir: &std::path::Path| false);
//! resolver.register(cordis_plugin_include::NAME, cordis_plugin_include::factory());
//! assert_eq!(cordis_plugin_include::NAME, "include");
//! ```
//!
//! 按注册名 `include` 与按内置名 `cordis:include` 读同一份文件得到同一棵树（树形状 / 配置生效值 /
//! 子项装载次数逐项相等）——回归用例见 `tests/names.rs`。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
#![forbid(unsafe_code)]

use std::rc::Rc;

use cordis_loader::resolve::PluginFactory;

/// 规范名（数据契约，API-31 的名字表）：`include`。
pub const NAME: &str = "include";

/// 造 `include` 载体的工厂：**薄壳转发** [`cordis_loader::include::include_factory`]，与内置名
/// `cordis:include` 是同一个工厂函数（不是另写一份装配逻辑，D-M3-02）。
pub fn factory() -> Rc<dyn PluginFactory> {
    cordis_loader::include::include_factory()
}
