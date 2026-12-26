// 离线对拍用的 @deepseek-ai/dsh-llm 保形 shim：只导出 v1→v2 迁移模块在加载期 import 的符号。
// v4 的编解码（encodeHeader / encodeEvent / createDecoder）从不调用它们；真被调到就报错，
// 免得把「迁移链没跑」误当成「跑过了」。
export class AssistantStreamAccumulator {
  constructor() {
    throw new Error('dsh-llm shim: AssistantStreamAccumulator is not executed by the v4 codec')
  }
}

export class BlockAssembler {
  constructor() {
    throw new Error('dsh-llm shim: BlockAssembler is not executed by the v4 codec')
  }
}

export function expandAssistantStream() {
  throw new Error('dsh-llm shim: expandAssistantStream is not executed by the v4 codec')
}
