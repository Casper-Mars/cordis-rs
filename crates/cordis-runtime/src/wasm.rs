//! `wasm` feature（M4，默认关；D-M4-19）：把 [`cordis_wasm`] 接进执行器 crate 的入口。
//!
//! 关掉时这个模块整块不编、`cordis-wasm` 与 `wasmtime` 都不在本 crate 的依赖树里（§9.1 的
//! tree 断言）。打开后这里再导出宿主面（`WasmHost` / `WasmResolver` / `WasmConfig` / `WasmLimits` /
//! `WasmHostPlugin`）—— T4 的示例宿主 `examples/wasm_host` 从这条路过。

/// 宿主面再导出（与 `cordis_wasm` 同名同物）。
pub use cordis_wasm::{
    WasmConfig, WasmHost, WasmHostPlugin, WasmLimits, WasmResolver, WASM_SERVICE,
};
