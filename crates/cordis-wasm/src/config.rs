//! 宿主配置（M4 方案 §7.3 的 `WasmConfig`）。

use std::time::Duration;

use cordis_core::{CordisError, ErrorCode};

use crate::limits::WasmLimits;

/// 默认日志 / 观察 label：`wasm`（与 `wasm` 服务同名，宿主可改）。
pub const DEFAULT_LABEL: &str = "wasm";

/// 宿主配置：限额、epoch 自动推进、日志 label、动态服务开关（§7.3）。
///
/// - [`WasmConfig::limits`]：限额（§6.3）；宿主给，清单不能改；
/// - [`WasmConfig::auto_tick`]：epoch 自动推进间隔；`Some(interval)` 时 [`crate::WasmHost`] 起**一个**
///   ticker 线程，每隔 `interval` 只调 `Engine::increment_epoch()`（§2.6 / §9.5 第 8 项；只碰
///   `Engine`、不碰内核 / adapter 的 `!Send` 状态），宿主 drop 时线程停止。`None` = 不起线程（测试与
///   需要确定性的宿主用 [`crate::WasmHost::advance_epoch`] 手动推进，行为与没有自动推进时一致）；
/// - [`WasmConfig::label`]：日志 / 观察面的 label；
/// - [`WasmConfig::dynamic_services`]：默认 `true`；关掉退回「宿主认识所有服务接口」（D-M4-27，
///   动态桥的回退开关）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmConfig {
    /// 限额（§6.3）。
    pub limits: WasmLimits,
    /// epoch 自动推进间隔；`Some(interval)` 时宿主起一个只碰 `Engine` 的 ticker 线程，
    /// `None` = 不起线程、手动（[`crate::WasmHost::advance_epoch`]）。默认 `None` 不动。
    pub auto_tick: Option<Duration>,
    /// 日志 / 观察面的 label（缺省 `wasm`）。
    pub label: String,
    /// 动态服务接口开关（默认 `true`；D-M4-27）。
    pub dynamic_services: bool,
}

impl Default for WasmConfig {
    fn default() -> Self {
        Self {
            limits: WasmLimits::default(),
            auto_tick: None,
            label: DEFAULT_LABEL.to_string(),
            dynamic_services: true,
        }
    }
}

impl WasmConfig {
    /// 配置合法性（错误码 `config.invalid`）：限额合法、`label` 非空、`auto_tick` 非零。
    pub fn validate(&self) -> Result<(), CordisError> {
        self.limits.validate()?;
        if self.label.is_empty() {
            return Err(CordisError::new(
                ErrorCode::ConfigInvalid,
                "wasm config: label must not be empty",
            ));
        }
        if matches!(self.auto_tick, Some(interval) if interval.is_zero()) {
            return Err(CordisError::new(
                ErrorCode::ConfigInvalid,
                "wasm config: auto_tick must be greater than 0 when set",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 默认值：`limits` = 默认限额、`auto_tick = None`、`label = "wasm"`、`dynamic_services = true`（§7.3 / §9.2）。
    #[test]
    fn defaults_match_the_documented_shape() {
        let config = WasmConfig::default();
        assert_eq!(config.limits, WasmLimits::default());
        assert_eq!(config.auto_tick, None);
        assert_eq!(config.label, "wasm");
        assert!(config.dynamic_services);
        assert!(config.validate().is_ok());
    }

    /// `validate`：空 label 与零 auto_tick 被拒（`config.invalid`）。
    #[test]
    fn validate_rejects_empty_label_and_zero_auto_tick() {
        let empty_label = WasmConfig {
            label: String::new(),
            ..WasmConfig::default()
        };
        assert_eq!(
            empty_label.validate().expect_err("空 label").code,
            ErrorCode::ConfigInvalid
        );
        let zero_tick = WasmConfig {
            auto_tick: Some(Duration::ZERO),
            ..WasmConfig::default()
        };
        assert_eq!(
            zero_tick.validate().expect_err("零间隔").code,
            ErrorCode::ConfigInvalid
        );
        let fine = WasmConfig {
            auto_tick: Some(Duration::from_millis(5)),
            ..WasmConfig::default()
        };
        assert!(fine.validate().is_ok());
    }
}
