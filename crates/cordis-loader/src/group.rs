//! `cordis:group` 载体（L5、S-LD-07；设计 §8.4 / D-M2-26）。
//!
//! `group: true` 的 entry 的 `config` 是它的**子 entry 列表**（[`group_children`] 把它读成
//! [`EntryOptions`] 列表）。[`GroupCarrier`] 是挂在这条 entry 上的插件：
//!
//! 1. `apply` 里先挂一条 `stop()` 的 disposer（fiber 卸载时按 LIFO 跑：把子树逐个反注册 +
//!    dispose，对齐 `EntryGroup::remove` 的「先反注册再 dispose」），再
//!    [`EntryGroup::update`](crate::tree::EntryGroup::update) 按 id 增 / 改 / 删子项；
//! 2. 组自己的 fiber **不重启**：options 变了以后由 [`crate::entry::Entry::update`] 用新的子项配置
//!    重排 children（dsh 那边是 `internal/update` 上的钩子；M1 的 hook 链同步，改由 `Entry::update`
//!    直接调 `EntryGroup::update`）。这一步也是「父组停用时子项一起停」的落点：父组 entry 的
//!    `disabled` 变了 → 重排时每个子项重新判 [`crate::entry::Entry::disabled`] → 子项 fiber 被
//!    dispose；重新启用时子项再各自 `init`。
//!    **与 dsh 的差异（保留现状，账本 `docs/parity-schema.md` S32）**：dsh 的 `_patchContext` 在
//!    `diff.includes('config') || options.group` 时也 `await fiber.update(config, true)`，Rust 的
//!    `Entry::update` 第 6 步用 `!next.group()` 把 group entry 排除在外 ⇒ **group entry 的 fiber
//!    不跑 `fiber.update(config, no_save)`**。M2 没有消费者读 group fiber 的配置有效值（`apply`
//!    只在首次挂载时按配置排一次 children，后续重排由 `Entry::update` 直调 `EntryGroup::update`），
//!    所以这条差异在本仓库不可观察；将来有插件要在 group fiber 的配置更新上做事时再补这一步；
//! 3. group 自身**恒 enabled**（[`crate::entry::Entry::disabled`] 对 `group: true` 恒返回
//!    `false`），所以父组被 `disabled: true` 时组自己的 fiber 不 dispose，只有子项停。
//!
//! 树构造时默认登记这个载体（[`group_factory`] 挂在 `BuiltinKind::Group` 上）；
//! [`EntryTree::register_builtin`](crate::tree::EntryTree::register_builtin) 可以换掉它。
//! `cordis:include` 的载体不在这里（归 Include 的实现）。

use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, ErrorCode, LocalBoxFuture, Plugin};
use serde_json::Value;

use crate::entry::{entry_of, EntryOptions};
use crate::resolve::{plugin_factory, PluginFactory, CORDIS_GROUP};
use crate::tree::EntryGroup;
use crate::value::ConfigValue;

/// 组子项列表（`config` 是数组）→ 子 entry 列表；不是数组 / 没有 `config` 时给空。
///
/// 两个调用方各带一种形状的 `config`：载体 `apply` 读 fiber 的配置值（dsh 的 `Group.config`），
/// `Entry::update` 读组 entry 的 `options.config`。逐项原样转成 [`EntryOptions`]（校验与 id 分配归
/// `EntryGroup::update` / `EntryGroup::create`）。
pub fn group_children(config: Option<&ConfigValue>) -> Vec<EntryOptions> {
    match config {
        Some(ConfigValue::Array(items)) => items
            .iter()
            .cloned()
            .map(EntryOptions::from_value)
            .collect(),
        _ => Vec::new(),
    }
}

/// `cordis:group` 载体插件（fiber 名字就是内置名 [`CORDIS_GROUP`]）。
///
/// 它本身没有 `inject`：组子树就是它 `apply` 里建的那个 [`EntryGroup`]。
#[derive(Debug, Clone, Copy, Default)]
pub struct GroupCarrier;

impl Plugin for GroupCarrier {
    type Config = Value;

    fn name(&self) -> &str {
        CORDIS_GROUP
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let entry = entry_of(&ctx).ok_or_else(|| {
                CordisError::new(
                    ErrorCode::Internal,
                    "cordis:group must be mounted under an entry",
                )
            })?;
            let tree = entry.tree().ok_or_else(|| {
                CordisError::new(ErrorCode::Internal, "entry tree is no longer alive")
            })?;
            // 组绑在这个插件的 ctx 上（`EntryGroup::new` 回填组 entry 的 `subgroup`）。
            let group = EntryGroup::new(ctx.clone(), &tree);
            // 先挂 disposer 再重排子项：fiber 卸载时按 LIFO 它最后跑，把子树逐个反注册 + dispose。
            let disposer_group = group.clone();
            ctx.effect("cordis:group/stop", move |_scope| {
                Ok(Disposer::from_future(async move {
                    disposer_group.stop().await;
                }))
            })?;
            // 子项列表读 fiber 的配置值（dsh 的 `Group.config`）：`fiber.update(new_config)` 重跑
            // `apply` 时按新配置重排；`Entry::update` 走的是 `EntryGroup::update`（不重启 fiber）。
            let children = group_children(Some(&ConfigValue::from_json(&config)));
            group.update(children).await;
            Ok(())
        })
    }
}

/// `cordis:group` 载体的工厂（树构造时默认登记在 `BuiltinKind::Group` 上）。
pub fn group_factory() -> Rc<dyn PluginFactory> {
    plugin_factory(|| GroupCarrier)
}
