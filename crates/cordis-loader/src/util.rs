//! crate 内部的小工具（不对外导出）。
//!
//! - [`next_random`]：匿名 id 的伪随机 32 位源（xorshift64*），entry 树与 patch 模块共用同一份
//!   口径（匿名 id 只有一种随机源，不引入外部 crate）。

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
