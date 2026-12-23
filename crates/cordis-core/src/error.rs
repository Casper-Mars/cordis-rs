//! 错误模型：`CordisError` 与稳定可机读的 `ErrorCode`（设计 §7.3、契约 API-17）。

use std::fmt;

/// 内核侧错误码（设计 §7.3）。`as_str()` 给出稳定可机读的字符串。
///
/// 分类：`lifecycle.*` / `plugin.*` / `config.*` / `loader.*` / `internal`。`loader.*` 与
/// `config.expression_unsupported` 是 M2 的 loader 族五码（设计 §7.3：模块解析不到、选项校验失败、
/// 配置文件读 / 解析 / 形状失败、`!!js` 不求值、`flush()` 时 journal 非空）。
/// M3 起还有插件包自有的码：`timer.disposed`（M3 方案 §6.5 的第一个，由 `cordis-plugin-timer` 抛）；
/// 以及组合导出用的 `loader.compose_cycle`（include 递归成环，方案 §6.5 / §8.5）——两者都是**加性**的，
/// M2 的 loader 族五码与既有 `as_str()` 一个字不改。
///
/// M4 再添 `wasm.*` 族**十四个**码（M4 方案 §7.5 的码表；D-M4-16）：清单 / 产物 / 版本 / 宿主接口 /
/// 动态服务接口 / 能力 / 服务拒取 / 陷阱 / 三档限额 / 停用后调用 / 热换失败。与 M3 的 `hmr.*` 同口径
/// ——**加性**（`#[non_exhaustive]` 的对外匹配留 `_` 分支仍能编），既有变体与既有 `as_str()` 一个字不改。
/// 内核不认 wasm（不变式 / §1.3.1）：这十四个码只是码表里的稳定字符串，触发点全在 `cordis-wasm`。
///
/// **`#[non_exhaustive]`**：码表后续里程碑会扩（服务表、事件、执行器各自要加码），外部不该对它做
/// 穷尽匹配——和 `std::io::ErrorKind` / `syn` 的 AST 类型一样；匹配时留 `_` 分支即可。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorCode {
    /// `lifecycle.inactive_effect`：卸载期或已 dispose 后注册 effect。
    LifecycleInactiveEffect,
    /// `lifecycle.inactive_context`：在已 dispose 的 fiber 上 plugin / update / restart。
    LifecycleInactiveContext,
    /// `lifecycle.service_conflict`：同 label 重复 provide（落点：`Context::provide`）。
    LifecycleServiceConflict,
    /// `lifecycle.event_signature_conflict`：同名字不同参数类型注册。
    LifecycleEventSignatureConflict,
    /// `lifecycle.event_signature_mismatch`：派发时 hook 签名不匹配（跳过 + 告警）。
    LifecycleEventSignatureMismatch,
    /// `lifecycle.wrong_thread`：API-10 的入口在错线程调用。
    LifecycleWrongThread,
    /// `plugin.invalid`：插件形态非法。
    PluginInvalid,
    /// `plugin.panicked`：apply / 清理 panic。
    PluginPanicked,
    /// `config.invalid`：Config 校验失败。
    ConfigInvalid,
    /// `loader.module_not_found`：entry 的 `name` 解析不到（含 `cordis:` 内置名缺失）。
    LoaderModuleNotFound,
    /// `loader.entry_invalid`：entry 选项校验失败（`EntryValidationError`；校验先于树变更，树不变）。
    LoaderEntryInvalid,
    /// `loader.config_file`：配置文件读 / 解析 / 形状失败（`stage` = read / parse / validate）。
    LoaderConfigFile,
    /// `config.expression_unsupported`：YAML 里出现 `!!js`（D9：不求值，带源位置）。
    ConfigExpressionUnsupported,
    /// `loader.persistence`：`flush()` 时 journal 非空（写失败 / 只读 / 缺文件 / Stale 重试后仍失败）。
    LoaderPersistence,
    /// `timer.disposed`：owner 释放后仍挂着的读取 / 调度被 settle（谁抛：`cordis-plugin-timer` 的
    /// `TimerService`；M3 方案 §6.5 的第一个加性码）。
    TimerDisposed,
    /// `loader.compose_cycle`：组合导出递归跟 `cordis:include` 时成环（方案 §6.5 / §8.5）。
    ///
    /// 是 M3 的**加性**码：M2 的 loader 族五码与既有 `as_str()` 一个字不改。
    LoaderComposeCycle,
    /// `hmr.watch`：watcher 起不来 / 就绪前收到错误（谁抛：`cordis-plugin-hmr` 的 `HmrPlugin`）。
    HmrWatch,
    /// `hmr.artifact`：可替换产物取不到（`HmrPlugin`；带 name 与产物 id）。
    HmrArtifact,
    /// `hmr.reload`：替换激活失败（`HmrPlugin`；带 entry id 与 name）。
    HmrReload,
    /// `wasm.manifest`：清单读不到 / 解析不了 / 字段非法 / 未知字段 / `entry` 越界（M4 方案 §7.5）。
    WasmManifest,
    /// `wasm.artifact`：组件字节读不到 / 不是合法 component / 目标架构不支持。
    WasmArtifact,
    /// `wasm.api_version`：清单 `api` 范围不覆盖宿主契约版本。
    WasmApiVersion,
    /// `wasm.interface_missing`：组件 import 了宿主不认识的**宿主**接口（或事件接口在该 import / export
    /// 的地方缺失）。
    WasmInterfaceMissing,
    /// `wasm.interface_mismatch`：动态服务接口在消费方 import 与提供方 export 的类型结构不一致
    /// （或提供方根本没提供）。
    WasmInterfaceMismatch,
    /// `wasm.interface_unsupported`：动态服务接口的类型走不通动态路径（含 `resource`，或函数返回类型
    /// 不是 `result<_, string>`）。
    WasmInterfaceUnsupported,
    /// `wasm.capability_denied`：组件 import 了某个宿主接口，但清单 `capabilities` 没声明。
    WasmCapabilityDenied,
    /// `wasm.service_denied`：运行期取一个组件没有 import 的服务。
    WasmServiceDenied,
    /// `wasm.trap`：guest 陷阱（panic / unreachable / 越界 / 宿主栈 / 重入深度等运行期错）。
    WasmTrap,
    /// `wasm.limit_time`：epoch 到期（时间上限）。
    WasmLimitTime,
    /// `wasm.limit_memory`：内存限额拒绝。
    WasmLimitMemory,
    /// `wasm.limit_fuel`：燃料耗尽。
    WasmLimitFuel,
    /// `wasm.stopped`：停用后（`Stopped` / `Disposed`）还有进入 guest 的调用。
    WasmStopped,
    /// `wasm.reload`：热换时新版本激活失败。
    WasmReload,
    /// `internal`：未分类内部错误。
    Internal,
}

impl ErrorCode {
    /// 稳定可机读的错误码字符串（设计 §7.3 的码表左列）。
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::LifecycleInactiveEffect => "lifecycle.inactive_effect",
            ErrorCode::LifecycleInactiveContext => "lifecycle.inactive_context",
            ErrorCode::LifecycleServiceConflict => "lifecycle.service_conflict",
            ErrorCode::LifecycleEventSignatureConflict => "lifecycle.event_signature_conflict",
            ErrorCode::LifecycleEventSignatureMismatch => "lifecycle.event_signature_mismatch",
            ErrorCode::LifecycleWrongThread => "lifecycle.wrong_thread",
            ErrorCode::PluginInvalid => "plugin.invalid",
            ErrorCode::PluginPanicked => "plugin.panicked",
            ErrorCode::ConfigInvalid => "config.invalid",
            ErrorCode::LoaderModuleNotFound => "loader.module_not_found",
            ErrorCode::LoaderEntryInvalid => "loader.entry_invalid",
            ErrorCode::LoaderConfigFile => "loader.config_file",
            ErrorCode::ConfigExpressionUnsupported => "config.expression_unsupported",
            ErrorCode::LoaderPersistence => "loader.persistence",
            ErrorCode::TimerDisposed => "timer.disposed",
            ErrorCode::LoaderComposeCycle => "loader.compose_cycle",
            ErrorCode::HmrWatch => "hmr.watch",
            ErrorCode::HmrArtifact => "hmr.artifact",
            ErrorCode::HmrReload => "hmr.reload",
            ErrorCode::WasmManifest => "wasm.manifest",
            ErrorCode::WasmArtifact => "wasm.artifact",
            ErrorCode::WasmApiVersion => "wasm.api_version",
            ErrorCode::WasmInterfaceMissing => "wasm.interface_missing",
            ErrorCode::WasmInterfaceMismatch => "wasm.interface_mismatch",
            ErrorCode::WasmInterfaceUnsupported => "wasm.interface_unsupported",
            ErrorCode::WasmCapabilityDenied => "wasm.capability_denied",
            ErrorCode::WasmServiceDenied => "wasm.service_denied",
            ErrorCode::WasmTrap => "wasm.trap",
            ErrorCode::WasmLimitTime => "wasm.limit_time",
            ErrorCode::WasmLimitMemory => "wasm.limit_memory",
            ErrorCode::WasmLimitFuel => "wasm.limit_fuel",
            ErrorCode::WasmStopped => "wasm.stopped",
            ErrorCode::WasmReload => "wasm.reload",
            ErrorCode::Internal => "internal",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 内核统一错误类型（API-17）：`code` 稳定、`message` 给人读、`details` 放补充信息。
///
/// 是纯数据（`Clone`），可以离开内核线程。
///
/// **`#[non_exhaustive]`**：结构体后续里程碑可能加字段（例如阶段 / 所属 fiber 身份），外部用
/// `CordisError::new(..)` / `with_detail(..)` 构造、用 `..` 解构，不要写结构体字面量。
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CordisError {
    /// 稳定可机读的错误码。
    pub code: ErrorCode,
    /// 人类可读的消息。
    pub message: String,
    /// 额外细节（路径、阶段、来源等）。
    pub details: Vec<String>,
}

impl CordisError {
    /// 用错误码与消息造一个错误。
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: Vec::new(),
        }
    }

    /// 追加一条细节。
    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.details.push(detail.into());
        self
    }
}

impl fmt::Display for CordisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)?;
        for detail in &self.details {
            write!(f, " ({detail})")?;
        }
        Ok(())
    }
}

impl std::error::Error for CordisError {}

/// 配置校验失败（API-7）。转成 `CordisError` 时得到 `config.invalid`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError {
    /// 人类可读的校验失败原因。
    pub message: String,
}

impl ConfigError {
    /// 造一个校验失败。
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

impl From<ConfigError> for CordisError {
    fn from(value: ConfigError) -> Self {
        CordisError::new(ErrorCode::ConfigInvalid, value.message)
    }
}

impl From<crate::schema::ValidationError> for CordisError {
    fn from(value: crate::schema::ValidationError) -> Self {
        // 值校验失败统一走 config.invalid（§7.3）；消息是 invalid config: 列表。
        CordisError::new(ErrorCode::ConfigInvalid, value.to_string())
    }
}

/// 内核内部用的小工具：造 `lifecycle.inactive_effect`。
pub(crate) fn inactive_effect(what: &str) -> CordisError {
    CordisError::new(
        ErrorCode::LifecycleInactiveEffect,
        format!("effect registration rejected: {what}"),
    )
}

/// 内核内部用的小工具：造 `lifecycle.inactive_context`。
pub(crate) fn inactive_context(what: &str) -> CordisError {
    CordisError::new(
        ErrorCode::LifecycleInactiveContext,
        format!("fiber is not active: {what}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 设计 §7.3：loader 族五码的机读字符串是码表左列，`Display` 与 `as_str()` 同步。
    ///
    /// 五个码分别对应：`name` 解析不到 / 选项校验失败 / 配置文件失败 / `!!js` 不求值 / journal 落盘失败。
    #[test]
    fn loader_error_codes_use_the_design_strings() {
        let cases = [
            (ErrorCode::LoaderModuleNotFound, "loader.module_not_found"),
            (ErrorCode::LoaderEntryInvalid, "loader.entry_invalid"),
            (ErrorCode::LoaderConfigFile, "loader.config_file"),
            (
                ErrorCode::ConfigExpressionUnsupported,
                "config.expression_unsupported",
            ),
            (ErrorCode::LoaderPersistence, "loader.persistence"),
        ];
        for (code, text) in cases {
            assert_eq!(code.as_str(), text, "as_str 是码表左列");
            assert_eq!(code.to_string(), text, "Display 跟 as_str 走同一份字符串");
        }
    }

    /// M3 方案 §6.5 的第一行：`timer.disposed` 是 `ErrorCode` 的加性码，机读字符串与 `Display` 同步。
    #[test]
    fn timer_disposed_code_uses_the_design_string() {
        assert_eq!(ErrorCode::TimerDisposed.as_str(), "timer.disposed");
        assert_eq!(ErrorCode::TimerDisposed.to_string(), "timer.disposed");
    }

    /// M3 方案 §6.5 的 HMR 三码（`hmr.watch` / `hmr.artifact` / `hmr.reload`）是加性码，机读字符串与
    /// `Display` 同步；前面卡的码一个不变。
    #[test]
    fn hmr_error_codes_use_the_design_strings() {
        let cases = [
            (ErrorCode::HmrWatch, "hmr.watch"),
            (ErrorCode::HmrArtifact, "hmr.artifact"),
            (ErrorCode::HmrReload, "hmr.reload"),
        ];
        for (code, text) in cases {
            assert_eq!(code.as_str(), text, "as_str 是码表左列");
            assert_eq!(code.to_string(), text, "Display 跟 as_str 走同一份字符串");
        }
        assert_eq!(ErrorCode::TimerDisposed.as_str(), "timer.disposed");
        assert_eq!(
            ErrorCode::LoaderComposeCycle.as_str(),
            "loader.compose_cycle"
        );
    }

    /// M4 方案 §7.5 的码表：`wasm.*` 十四个码是 `ErrorCode` 的加性变体，`as_str()` 各返回码表左列的
    /// 稳定字符串、`Display` 与它同步；既有变体（含 M3 的 `hmr.*`）的字符串一个字不变。
    #[test]
    fn wasm_error_codes_use_the_design_strings() {
        let cases = [
            (ErrorCode::WasmManifest, "wasm.manifest"),
            (ErrorCode::WasmArtifact, "wasm.artifact"),
            (ErrorCode::WasmApiVersion, "wasm.api_version"),
            (ErrorCode::WasmInterfaceMissing, "wasm.interface_missing"),
            (ErrorCode::WasmInterfaceMismatch, "wasm.interface_mismatch"),
            (
                ErrorCode::WasmInterfaceUnsupported,
                "wasm.interface_unsupported",
            ),
            (ErrorCode::WasmCapabilityDenied, "wasm.capability_denied"),
            (ErrorCode::WasmServiceDenied, "wasm.service_denied"),
            (ErrorCode::WasmTrap, "wasm.trap"),
            (ErrorCode::WasmLimitTime, "wasm.limit_time"),
            (ErrorCode::WasmLimitMemory, "wasm.limit_memory"),
            (ErrorCode::WasmLimitFuel, "wasm.limit_fuel"),
            (ErrorCode::WasmStopped, "wasm.stopped"),
            (ErrorCode::WasmReload, "wasm.reload"),
        ];
        assert_eq!(cases.len(), 14, "§7.5 的码表正好十四个码");
        for (code, text) in cases {
            assert_eq!(code.as_str(), text, "as_str 是码表左列");
            assert_eq!(code.to_string(), text, "Display 跟 as_str 走同一份字符串");
        }
        // 既有码不变（M1 内核码 / M2 loader 族 / M3 的 timer 与 hmr）。
        assert_eq!(
            ErrorCode::LifecycleServiceConflict.as_str(),
            "lifecycle.service_conflict"
        );
        assert_eq!(ErrorCode::LoaderPersistence.as_str(), "loader.persistence");
        assert_eq!(ErrorCode::TimerDisposed.as_str(), "timer.disposed");
        assert_eq!(ErrorCode::HmrReload.as_str(), "hmr.reload");
        assert_eq!(ErrorCode::Internal.as_str(), "internal");
    }
}
