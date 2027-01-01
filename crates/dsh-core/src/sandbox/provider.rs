//! 沙箱接缝的端口：`SandboxProvider` trait + 服务键 `SANDBOX`（方案 §6.6）。
//!
//! 服务键与 `FS` 同形（`ServiceKey<Rc<dyn SandboxProvider>>`，V0 的 M1 已核过内核接受性）：
//! 提供方写 `ctx.provide(&SANDBOX, Rc::new(provider))`，消费方经 `ctx.get(&SANDBOX)` 拿
//! `Rc<Rc<dyn SandboxProvider>>` 再 auto-deref 调方法。
//!
//! **fail-closed 契约**：`confine` 要么给出真受约束的 argv，要么在包装 / runner 执行时失败；静默返回
//! 未约束的 argv 是禁止的。P1 不 spawn 任何进程 —— 本卡只落接缝，真 spawn 在 P1-08。

use std::rc::Rc;

use cordis_core::ServiceKey;

use crate::cancel::CancelToken;
use crate::sandbox::values::{
    ConfinedArgv, SandboxBackendDescription, SandboxFault, SandboxPolicy,
};

/// 服务键：`sandbox`（方案 §6.6；与 `FS` 同形：`ServiceKey<Rc<dyn SandboxProvider>>`）。
pub const SANDBOX: ServiceKey<Rc<dyn SandboxProvider>> = ServiceKey::new("sandbox");

/// 同世界进程围栏的服务接缝（上游 `SandboxProvider` 抽象类）：接缝只回答「要 spawn 什么 argv」与
/// 「选中的后端是什么」，**不**负责 spawn。
///
/// 容器 / microVM / 远端执行换掉的是外面那层能力接缝；这个服务与主机共享同一个内核与文件系统。
pub trait SandboxProvider {
    /// 把 `argv` 包成在 `policy` 下受约束执行的 argv：调用方拿返回值替换自己的 argv 去 spawn。
    ///
    /// `argv` 是调用方**正要 spawn 的那个 argv**（程序 + 参数），不是 shell 字符串 —— shell 形的调用方
    /// 自己传 `["bash", "-c", command]`。
    ///
    /// 错误是 [`SandboxFault`]（方案 §4.4 ① 的扁平错误面），由 [`crate::sandbox::SandboxUnavailableError`]
    /// / [`crate::sandbox::SandboxPreparationError`] / [`crate::sandbox::SandboxInvalidRootError`] 等具名
    /// 错误经 `SandboxFault::from(error)` 转来；调用方按 `code` 分流。
    fn confine(
        &self,
        argv: &[String],
        policy: &SandboxPolicy,
        cancel: Option<&CancelToken>,
    ) -> Result<ConfinedArgv, SandboxFault>;

    /// 报告一个**已经选中**或**不探针就静态可知**的后端：只回事实，不包 argv、不准备状态、不跑探针。
    ///
    /// 默认实现回 `Ok(None)`（= 「还没选定」）：与方案 §6.6 的 `Ok(None)` 默认体同形；上游基类另有
    /// abort 检查，本接缝没有取消码（`cancel` 是 `Option<&CancelToken>` 的入参，不是错误码）故不查。
    fn describe(
        &self,
        _cancel: Option<&CancelToken>,
    ) -> Result<Option<SandboxBackendDescription>, SandboxFault> {
        Ok(None)
    }
}
