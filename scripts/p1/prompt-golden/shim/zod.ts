// 保形 shim（zod）：projection.ts 在模块加载期求值 stateSchema 的 z.object / z.array / z.string /
// z.boolean / z.number 链；黄金对拍不调用 schema 校验，只求模块能加载。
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
  number: () => schema(),
  boolean: () => schema(),
}

export { z }
export default z
