//! 推式回调 `ChunkSink`（P1-03 方案 §6.2 / D-P1-03-04）：单方法端口。
//!
//! 适配器把 chunk 逐个推进 sink；sink 的错误原样回传（适配器不吞）。`LlmRuntime` 自己包一个
//! 归一化 sink，调用方拿到的是它外面这层。

use super::chunk::StreamChunk;
use super::failure::LlmError;

/// 推式 chunk 接收方：一个方法，收一个 chunk。
pub trait ChunkSink {
    /// 收一个 chunk；出错就原样把错误回给适配器。
    ///
    /// # Errors
    ///
    /// 接收方自己的失败（例如下游写入失败）。
    fn chunk(&mut self, chunk: StreamChunk) -> Result<(), LlmError>;
}
