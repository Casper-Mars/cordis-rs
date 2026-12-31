// 保形 shim（@deepseek-ai/dsh-llm）：admission.ts 只用 createMessage。
// 上游是 deepFreeze(structuredClone({ ...input, id: randomUUID() }))；这里给固定 id
// （对拍两边形如都先剥掉 id，见 fixtures/p1-04/README.md「对拍口径」）。
const FIXED_ID = '00000000-0000-4000-8000-000000000000'

/** 与上游同形：`{ ...input, id }`（input 带 role / content / source）。 */
export function createMessage<T extends Record<string, unknown>>(input: T): T & { id: string } {
  return { ...structuredClone(input), id: FIXED_ID }
}
