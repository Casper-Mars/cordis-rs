// 保形 shim（@deepseek-ai/dsh-scope）：index.ts 的 import / 类字段初始化要用这些名字；
// 黄金对拍不装配 SystemPrompt，所以全是空壳。
export class ScopedLayers {
  constructor(..._args: unknown[]) {}
}

export class NamedEntries {
  constructor(..._args: unknown[]) {}
}

export class AnonymousEntries {
  constructor(..._args: unknown[]) {}
}

export function scopeTarget(_service: unknown, scope: unknown): unknown {
  return { service: _service, scope }
}
