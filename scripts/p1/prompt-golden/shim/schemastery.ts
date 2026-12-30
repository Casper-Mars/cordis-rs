// 保形 shim（@deepseek-ai/schemastery）：SystemPrompt.Config 在类定义期求值，
// 需要 z.object / z.array / z.string / z.boolean / z.number 与 .default() / .volatile() / .description() 链。
// 黄金对拍不读 Config 的校验结果，只求模块能加载。
type Schema = {
  default(value?: unknown): Schema
  volatile(): Schema
  description(text: string): Schema
}

function schema(): Schema {
  const chain: Schema = {
    default: () => chain,
    volatile: () => chain,
    description: () => chain,
  }
  return chain
}

const z = {
  object: (_shape: Record<string, unknown>) => schema(),
  array: (_item: unknown) => schema(),
  string: () => schema(),
  boolean: () => schema(),
  number: () => schema(),
}

export { z }
export default z
