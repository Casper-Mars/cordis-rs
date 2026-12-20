//! crate 内部的小工具（不对外导出）。
//!
//! - [`next_random`]：匿名 id 的伪随机 32 位源（xorshift64*），entry 树与 patch 模块共用同一份
//!   口径（匿名 id 只有一种随机源，不引入外部 crate）；
//! - [`collect_explicit_ids`]：收集条目（含 group 子条目）里的显式 id —— patch 的 `ensure_ids` /
//!   `ensure_insert_ids`、entry 树的 `AnonymousIds` 与 Include 的 `_assignIds` 共用同一份规则。

use std::collections::HashSet;

use crate::entry::EntryOptions;
use crate::group::group_children;
use crate::value::ConfigValue;

/// xorshift64* 的一步：给匿名 id 一个不依赖外部 crate 的伪随机 32 位值。
///
/// 调用方负责把调用上下文混进 `seed`（树的 `EntryTree` 混 Rc 地址、patch 的
/// `ensure_ids` / `ensure_insert_ids` 混进程内调用计数与切片地址），避免两次独立调用从同一
/// 串 id 起步。
pub(crate) fn next_random(seed: &mut u64) -> u32 {
    let mut state = *seed;
    if state == 0 {
        state = 0x9E37_79B9_7F4A_7C15;
    }
    state ^= state >> 12;
    state ^= state << 25;
    state ^= state >> 27;
    *seed = state;
    ((state.wrapping_mul(0x2545_F491_4F6C_DD1D)) >> 32) as u32
}

/// 收集条目（含 `group: true` 且 `config` 是数组的嵌套子条目）里的显式 id 进 `used`（空串不算
/// id，对齐 dsh 的 `if (options.id)`）。patch 的 `ensure_ids` / `ensure_insert_ids`、entry 树的
/// `AnonymousIds` 与 Include 的 `_assignIds` 共用这一份（不在各模块各写一份）。
pub(crate) fn collect_explicit_ids(entries: &[EntryOptions], used: &mut HashSet<String>) {
    for options in entries {
        if let Some(id) = options.id().filter(|id| !id.is_empty()) {
            used.insert(id.to_owned());
        }
        if options.group() && matches!(options.config(), Some(ConfigValue::Array(_))) {
            let children = group_children(options.config());
            collect_explicit_ids(&children, used);
        }
    }
}
