//! 故障分类（M4 方案 §5.3 的分类表 / §7.5 的码表）。
//!
//! **分类算法（§5.3，唯一一份）**：先看 `HostState` 的 limiter 拒绝标记（内存）→ `wasm.limit_memory`；
//! 否则看 wasmtime 的 trap：`OutOfFuel` → `wasm.limit_fuel`，`Interrupt` → `wasm.limit_time`；
//! 其余 → `wasm.trap`。
//!
//! [`classify`] 是纯函数（拿 limiter 标记 + trap 值判四类），[`classify_error`] 是从 wasmtime 的
//! `Error` 里取 trap 再调它的薄壳；[`fault_error`] 把分类结果落成带码的 [`CordisError`]，
//! `message` 里带插件名、入口与 trap 原文（§7.5 的「消息里必须有什么」）。

use cordis_core::{CordisError, ErrorCode};
use wasmtime::Trap;

/// limiter 拒绝标记（§5.3：limiter 拒绝时在 `HostState` 里置一个 `denied = Memory` 标记）。
///
/// 本期只有内存一种（线性内存 / 表超限都归这里）；要更细是加性的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// 内存限额拒绝（`StoreLimits` 的 `memory_growing` 回 `false`）。
    Memory,
}

/// 故障四类（§5.3 的分类表）：`limit_memory` / `limit_fuel` / `limit_time` / `trap`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WasmFault {
    /// limiter 拒绝（内存超限）→ `wasm.limit_memory`。
    LimitMemory,
    /// 燃料耗尽 → `wasm.limit_fuel`。
    LimitFuel,
    /// epoch 到期 → `wasm.limit_time`。
    LimitTime,
    /// 其余 guest 陷阱 → `wasm.trap`。
    Trap,
}

impl WasmFault {
    /// 这一类的稳定错误码。
    pub fn code(self) -> ErrorCode {
        match self {
            Self::LimitMemory => ErrorCode::WasmLimitMemory,
            Self::LimitFuel => ErrorCode::WasmLimitFuel,
            Self::LimitTime => ErrorCode::WasmLimitTime,
            Self::Trap => ErrorCode::WasmTrap,
        }
    }
}

/// 纯函数分类（§5.3）：**先看 limiter 拒绝标记**（内存）→ `limit_memory`；否则看 trap：
/// `OutOfFuel` → `limit_fuel`，`Interrupt` → `limit_time`，其余（含没有 trap）→ `trap`。
///
/// limiter 标记优先于 trap：内存超限时 wasmtime 也可能同时报别的错，但根因是限额（§5.3）。
pub fn classify(denied: Option<Denied>, trap: Option<Trap>) -> WasmFault {
    if denied == Some(Denied::Memory) {
        return WasmFault::LimitMemory;
    }
    match trap {
        Some(Trap::OutOfFuel) => WasmFault::LimitFuel,
        Some(Trap::Interrupt) => WasmFault::LimitTime,
        _ => WasmFault::Trap,
    }
}

/// 从 wasmtime 的 `Error` 里取 trap（自身或 root cause 上的 `Trap`）再调 [`classify`]。
pub fn classify_error(denied: Option<Denied>, error: &wasmtime::Error) -> WasmFault {
    let trap = error
        .downcast_ref::<Trap>()
        .copied()
        .or_else(|| error.root_cause().downcast_ref::<Trap>().copied());
    classify(denied, trap)
}

/// 把分类结果落成 [`CordisError`]：`message` = 插件名 + 入口 + trap 原文（§7.5）。
///
/// `plugin` 是清单名，`entry` 是发生地的入口名（`init` / `on-event` / 服务调用名等），
/// `detail` 是 trap 原文或限额说明。
pub fn fault_error(fault: WasmFault, plugin: &str, entry: &str, detail: &str) -> CordisError {
    CordisError::new(
        fault.code(),
        format!("plugin `{plugin}` at `{entry}`: {detail}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §5.3 的四种分类：构造的 trap 与 limiter 拒绝各自落到对的码（纯函数级）。
    #[test]
    fn classify_maps_traps_and_limiter_denials_to_the_four_faults() {
        assert_eq!(classify(None, Some(Trap::OutOfFuel)), WasmFault::LimitFuel);
        assert_eq!(classify(None, Some(Trap::Interrupt)), WasmFault::LimitTime);
        assert_eq!(
            classify(None, Some(Trap::UnreachableCodeReached)),
            WasmFault::Trap
        );
        assert_eq!(classify(None, Some(Trap::StackOverflow)), WasmFault::Trap);
        assert_eq!(classify(None, None), WasmFault::Trap, "没有 trap 也归 trap");
        assert_eq!(classify(Some(Denied::Memory), None), WasmFault::LimitMemory);
    }

    /// limiter 标记优先于 trap（先看 `denied` 再看 trap，§5.3）。
    #[test]
    fn limiter_denial_takes_precedence_over_trap() {
        assert_eq!(
            classify(Some(Denied::Memory), Some(Trap::OutOfFuel)),
            WasmFault::LimitMemory
        );
        assert_eq!(
            classify(Some(Denied::Memory), Some(Trap::Interrupt)),
            WasmFault::LimitMemory
        );
        assert_eq!(
            classify(Some(Denied::Memory), Some(Trap::UnreachableCodeReached)),
            WasmFault::LimitMemory
        );
    }

    /// 四类各自映射到 §7.5 的稳定码。
    #[test]
    fn faults_map_to_the_stable_error_codes() {
        assert_eq!(WasmFault::LimitMemory.code().as_str(), "wasm.limit_memory");
        assert_eq!(WasmFault::LimitFuel.code().as_str(), "wasm.limit_fuel");
        assert_eq!(WasmFault::LimitTime.code().as_str(), "wasm.limit_time");
        assert_eq!(WasmFault::Trap.code().as_str(), "wasm.trap");
    }

    /// `classify_error` 从 `wasmtime::Error` 里取 trap（构造 `Trap` 转 `Error`）；消息带插件名与入口。
    #[test]
    fn classify_error_reads_the_trap_out_of_a_wasmtime_error() {
        let out_of_fuel: wasmtime::Error = Trap::OutOfFuel.into();
        assert_eq!(classify_error(None, &out_of_fuel), WasmFault::LimitFuel);
        let interrupt: wasmtime::Error = Trap::Interrupt.into();
        assert_eq!(classify_error(None, &interrupt), WasmFault::LimitTime);
        let plain: wasmtime::Error = Trap::UnreachableCodeReached.into();
        assert_eq!(classify_error(None, &plain), WasmFault::Trap);
        assert_eq!(
            classify_error(Some(Denied::Memory), &out_of_fuel),
            WasmFault::LimitMemory
        );

        let error = fault_error(WasmFault::LimitFuel, "hello", "start", "all fuel consumed");
        assert_eq!(error.code, ErrorCode::WasmLimitFuel);
        assert_eq!(
            error.message,
            "plugin `hello` at `start`: all fuel consumed"
        );
    }
}
