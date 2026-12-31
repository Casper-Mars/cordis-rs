// P1-04 黄金对照的离线模块解析钩子：5 个外部模块（4 个 @deepseek-ai/* + zod）指到 shim/*.ts。
// 相对导入（./admission.ts / ./projection.ts）照走 .p1-ts-snapshot/ 里的副本。
// 不装 npm、不联网：node 24 的 type stripping + node:module 的 registerHooks。
import { registerHooks } from 'node:module'

const shim = new URL('./shim/', import.meta.url)
const map = new Map([
  ['@deepseek-ai/cordis', 'cordis.ts'],
  ['@deepseek-ai/schemastery', 'schemastery.ts'],
  ['@deepseek-ai/dsh-scope', 'dsh-scope.ts'],
  ['@deepseek-ai/dsh-llm', 'dsh-llm.ts'],
  ['zod', 'zod.ts'],
])

registerHooks({
  resolve(specifier, context, nextResolve) {
    const target = map.get(specifier)
    if (target !== undefined) {
      return { url: new URL(target, shim).href, shortCircuit: true, format: 'module-typescript' }
    }
    return nextResolve(specifier, context)
  },
})
