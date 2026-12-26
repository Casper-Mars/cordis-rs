// 离线 TS 对拍的模块解析钩子：把 pin 住的 workspace 包指到 .p1-ts-snapshot 里的源码
// （不装 pnpm、不联网；只有 fetch-pin.sh 那一步需要上游 git / npm）。
import { registerHooks } from 'node:module'

const root = new URL('./.p1-ts-snapshot/packages/', import.meta.url)
const map = new Map([
  ['@deepseek-ai/dsh-session-format', 'session/session-format/src/index.ts'],
  ['@deepseek-ai/dsh-session-format-v0-to-v1', 'session/session-format-v0-to-v1/src/index.ts'],
  ['@deepseek-ai/dsh-session-format-v1-to-v2', 'session/session-format-v1-to-v2/src/index.ts'],
  ['@deepseek-ai/dsh-session-format-v2-to-v3', 'session/session-format-v2-to-v3/src/index.ts'],
  ['@deepseek-ai/dsh-session-format-v3-to-v4', 'session/session-format-v3-to-v4/src/index.ts'],
  ['@deepseek-ai/dsh-util-values', 'util/values/src/index.ts'],
  ['@deepseek-ai/dsh-util-time', 'util/time/src/index.ts'],
  // 迁移链（v1→v2）在模块加载期 import 了 dsh-llm 的流装配符号；v4 编解码路径从不调用它，
  // 用一份只保形的 shim 顶上（不引 zod / schemastery / typert 那一串）。
  ['@deepseek-ai/dsh-llm', '../../llm-shim.ts'],
])

registerHooks({
  resolve(specifier, context, nextResolve) {
    const target = map.get(specifier)
    if (target !== undefined) {
      return { url: new URL(target, root).href, shortCircuit: true, format: 'module-typescript' }
    }
    return nextResolve(specifier, context)
  },
})
