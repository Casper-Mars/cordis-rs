//! 限额（M4 方案 §6.3）：宿主配置给，**清单不能改**（D-M4-14）。
//!
//! 七个字段与默认值逐条对齐 §6.3 的表（默认值是**建议值、未实测**，见方案 §9.5 / U-M4-02）：
//! `fuel` 50_000_000、`time_ms` 250、`tick_ms` 5、`memory_bytes` 32 MiB、`max_handles` 1024、
//! `max_stack_bytes` 512 KiB、`max_instances` 64。
//!
//! 两个纯函数面在这里定死（都给单测）：
//!
//! - [`WasmLimits::epoch_ticks`]：`time_ms` 与 `tick_ms` 换算成 epoch 的 tick 数（`ticks = ceil(time_ms / tick_ms)`，
//!   `time_ms == 0` 表示不设墙钟上限，返回 `None`）；
//! - [`WasmLimits::validate`]：宿主配置的合法性（`max_stack_bytes == 0` 会让 `Engine::new` 失败；
//!   `time_ms > 0` 而 `tick_ms == 0` 换算不出 tick；`max_instances == 0` 被拦成 `config.invalid`（不采用「0 = 一个都不许装」））。

use cordis_core::{CordisError, ErrorCode};

/// `fuel` 默认值：每次调用的燃料上限（兜底；触发 `wasm.limit_fuel`）。
pub const DEFAULT_FUEL: u64 = 50_000_000;
/// `time_ms` 默认值：每次调用的墙钟上限（`0` = 不设，只靠 fuel；触发 `wasm.limit_time`）。
pub const DEFAULT_TIME_MS: u64 = 250;
/// `tick_ms` 默认值：epoch 推进粒度（建议 5 ms，待实测）。
pub const DEFAULT_TICK_MS: u64 = 5;
/// `memory_bytes` 默认值：单实例线性内存上限（32 MiB；触发 `wasm.limit_memory`）。
pub const DEFAULT_MEMORY_BYTES: usize = 32 * 1024 * 1024;
/// `max_handles` 默认值：单实例 resource 句柄上限。
pub const DEFAULT_MAX_HANDLES: u32 = 1024;
/// `max_stack_bytes` 默认值：wasm 栈上限（512 KiB，按 `Config::max_wasm_stack`）。
pub const DEFAULT_MAX_STACK_BYTES: usize = 512 * 1024;
/// `max_instances` 默认值：一个宿主同时活着的实例数上限。
pub const DEFAULT_MAX_INSTANCES: usize = 64;

/// 限额（§6.3）：宿主配置（[`crate::WasmConfig`]）给，清单不能改。
///
/// 字段是公开的 `Copy` 数据：宿主可以直接改，也可以整体用 [`WasmLimits::default`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasmLimits {
    /// 每次调用的燃料上限（兜底；触发 `wasm.limit_fuel`）。
    pub fuel: u64,
    /// 每次调用的墙钟上限（ms；`0` = 不设，即只靠 fuel；触发 `wasm.limit_time`）。
    pub time_ms: u64,
    /// epoch 推进粒度（ms）；精度 = 它与 guest 内检查粒度的和。
    ///
    /// **只是 deadline 的换算单位**：`set_epoch_deadline(ceil(time_ms / tick_ms))`，**不决定** epoch
    /// 多久推一次（那是 [`crate::WasmConfig::auto_tick`] 的 `interval`）。所以 `time_ms` 的墙钟语义
    /// 以 `auto_tick == Some(tick_ms)` 为前提；两者不等时实际到期约 = `ceil(time_ms / tick_ms) × interval`
    /// （例如 `Some(50ms)` + 默认 `tick_ms = 5` + `time_ms = 250` ≈ 2.5 s；`Some(1ms)` 偏紧 5×）。
    /// 是否把这条关系收紧成 `validate` 归方案 / CTO，本卡不改（评审 minor 2）。
    pub tick_ms: u64,
    /// 单实例线性内存上限（字节；触发 `wasm.limit_memory`）。
    pub memory_bytes: usize,
    /// 单实例 resource 句柄上限（`Store::set_max_component_handles`）。
    pub max_handles: u32,
    /// wasm 栈上限（字节；`Config::max_wasm_stack`）。
    pub max_stack_bytes: usize,
    /// 一个宿主同时活着的实例数上限（保护宿主，不是保护插件）。
    ///
    /// **上限判定已实现**（§7.6，T12）：`WasmPlugin::activate` 在 `spawn` / 建 `Store` 之前按
    /// `WasmRegistry::live_count()` 卡它，到上限拒绝装载（`wasm.trap` + message 说明宿主实例数上限）；
    /// 被拒的那次不占名额。默认 64 不动（阈值仍待负责人签字）。`0` 被 [`WasmLimits::validate`]
    /// 拦成 `config.invalid`（不采用「0 = 一个都不许装」的语义）。
    pub max_instances: usize,
}

impl Default for WasmLimits {
    fn default() -> Self {
        Self {
            fuel: DEFAULT_FUEL,
            time_ms: DEFAULT_TIME_MS,
            tick_ms: DEFAULT_TICK_MS,
            memory_bytes: DEFAULT_MEMORY_BYTES,
            max_handles: DEFAULT_MAX_HANDLES,
            max_stack_bytes: DEFAULT_MAX_STACK_BYTES,
            max_instances: DEFAULT_MAX_INSTANCES,
        }
    }
}

impl WasmLimits {
    /// 宿主配置合法性（错误码 `config.invalid`）：
    ///
    /// - `max_stack_bytes == 0`：`Engine::new` 会拒绝，提前在这里拦；
    /// - `time_ms > 0` 而 `tick_ms == 0`：换算不出 epoch tick 数（`time_ms == 0` 时不设墙钟上限，
    ///   此时 `tick_ms` 不参与换算，允许为 0）；
    /// - `max_instances == 0`：**不采用「0 = 一个都不许装」的语义**。`live_count() >= 0` 恒真，会让
    ///   所有装载都被拒成 `wasm.trap`（把宿主配置问题报成插件侧的码），且与同结构的 `time_ms == 0`
    ///   = 不设上限的语义相反；所以提前拦成 `config.invalid`（评审 minor 1）。
    pub fn validate(&self) -> Result<(), CordisError> {
        if self.max_stack_bytes == 0 {
            return Err(CordisError::new(
                ErrorCode::ConfigInvalid,
                "wasm limits: max_stack_bytes must be greater than 0",
            ));
        }
        if self.max_instances == 0 {
            return Err(CordisError::new(
                ErrorCode::ConfigInvalid,
                "wasm limits: max_instances must be greater than 0",
            ));
        }
        if self.time_ms > 0 && self.tick_ms == 0 {
            return Err(CordisError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "wasm limits: tick_ms must be greater than 0 when time_ms > 0 (time_ms = {})",
                    self.time_ms
                ),
            ));
        }
        Ok(())
    }

    /// 一次调用允许的 epoch tick 数：`ceil(time_ms / tick_ms)`；`time_ms == 0`（不设墙钟上限）回 `None`。
    ///
    /// `tick_ms == 0` 时按 1 算（[`WasmLimits::validate`] 已拦截 `time_ms > 0 && tick_ms == 0`，
    /// 这里是纯函数的兜底，不 panic）。
    pub fn epoch_ticks(&self) -> Option<u64> {
        if self.time_ms == 0 {
            return None;
        }
        let tick = self.tick_ms.max(1);
        Some(self.time_ms.div_ceil(tick))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §6.3 的七个默认值逐条对表（建议值，未实测；改默认值必须同步方案与文档）。
    #[test]
    fn defaults_match_the_limits_table() {
        let limits = WasmLimits::default();
        assert_eq!(limits.fuel, 50_000_000);
        assert_eq!(limits.time_ms, 250);
        assert_eq!(limits.tick_ms, 5);
        assert_eq!(limits.memory_bytes, 32 * 1024 * 1024);
        assert_eq!(limits.max_handles, 1024);
        assert_eq!(limits.max_stack_bytes, 512 * 1024);
        assert_eq!(limits.max_instances, 64);
        assert!(limits.validate().is_ok());
    }

    /// `epoch_ticks`：`ticks = ceil(time_ms / tick_ms)`；`time_ms == 0` 不设上限回 `None`。
    #[test]
    fn epoch_ticks_rounds_up_and_treats_zero_time_as_no_limit() {
        let mut limits = WasmLimits {
            time_ms: 250,
            tick_ms: 5,
            ..WasmLimits::default()
        };
        assert_eq!(limits.epoch_ticks(), Some(50));
        limits.time_ms = 251;
        assert_eq!(limits.epoch_ticks(), Some(51), "向上取整，不是整除");
        limits.time_ms = 1;
        assert_eq!(limits.epoch_ticks(), Some(1));
        limits.time_ms = 0;
        assert_eq!(limits.epoch_ticks(), None, "0 = 不设墙钟上限");
        limits.tick_ms = 0;
        assert_eq!(
            limits.epoch_ticks(),
            None,
            "time_ms == 0 时 tick_ms 不参与换算"
        );
    }

    /// `validate`：`max_stack_bytes == 0` 与 `time_ms > 0 && tick_ms == 0` 都被拦，错误码 `config.invalid`。
    /// 本用例覆盖这两条；`max_instances == 0` 见 `validate_rejects_zero_max_instances`。
    #[test]
    fn validate_rejects_degenerate_limits() {
        let zero_stack = WasmLimits {
            max_stack_bytes: 0,
            ..WasmLimits::default()
        };
        let error = zero_stack.validate().expect_err("0 栈上限要拒");
        assert_eq!(error.code, ErrorCode::ConfigInvalid);

        let zero_tick = WasmLimits {
            tick_ms: 0,
            ..WasmLimits::default()
        };
        let error = zero_tick
            .validate()
            .expect_err("有墙钟上限时 tick_ms = 0 要拒");
        assert_eq!(error.code, ErrorCode::ConfigInvalid);

        let no_deadline = WasmLimits {
            time_ms: 0,
            tick_ms: 0,
            ..WasmLimits::default()
        };
        assert!(
            no_deadline.validate().is_ok(),
            "不设墙钟上限时 tick_ms 可以为 0"
        );
    }

    /// `validate`：`max_instances == 0` 被拦（`config.invalid`），不采用「0 = 一个都不许装」的语义
    /// （否则 `live_count() >= 0` 恒真，所有装载都被拒成 `wasm.trap` —— 宿主配置问题报成插件侧码）；
    /// `max_instances = 1` 合法（评审 minor 1）。
    #[test]
    fn validate_rejects_zero_max_instances() {
        let zero = WasmLimits {
            max_instances: 0,
            ..WasmLimits::default()
        };
        let error = zero
            .validate()
            .expect_err("0 实例上限要拒成 config.invalid");
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        assert!(
            error.message.contains("max_instances"),
            "消息要点名 max_instances：{}",
            error.message
        );
        let one = WasmLimits {
            max_instances: 1,
            ..WasmLimits::default()
        };
        assert!(one.validate().is_ok(), "max_instances = 1 合法");
    }
}
