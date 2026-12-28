//! 凭据来源接缝（P1-03 方案 §6.4）：[`ApiKeySource`] 只回答「按名字读一个 key」。
//!
//! 缺省实现读进程环境（[`ProcessEnvSource`]）；P1-09 换成的凭证服务实现同一个 trait，
//! provider 一行不改。key 的**值**只从这里出，不进任何错误消息 / `Debug` / 日志。

/// 凭据来源端口：按名字读一个 key。
///
/// 缺省 = 进程环境；换成凭据服务（P1-09 的 `credentials`）时实现同一个 trait，不改 provider。
pub trait ApiKeySource {
    /// 读名为 `name` 的凭据；`None` = 没有（或读不出来）—— 由 provider 按名字报缺凭据。
    fn read(&self, name: &str) -> Option<String>;
}

/// 缺省的凭据来源：进程环境（`std::env::var`）。
///
/// 非 UTF-8 的值也按「没有」处理（读不出一个可发送的 key；比把坏值塞进头安全）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessEnvSource;

impl ApiKeySource for ProcessEnvSource {
    fn read(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}
