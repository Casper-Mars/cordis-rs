// 保形 shim（@deepseek-ai/cordis）：只让 pin 的 index.ts 能加载，不构造 SystemPrompt。
// 用到的面：`class SystemPrompt extends Service`、`static inject`、`static Config = ...`、
// 计算键 `[Service.init]`（类定义期求值）、`Context`（只作类型，但值导入要存在）。
/** Cordis 服务的骨架（构造面不参与黄金对拍）。 */
export class Service {
  /** `[Service.init]` 的符号键（类定义期读 `Service.init`）。 */
  static init = Symbol.for('p1-04-golden.cordis.init')

  constructor(..._args: unknown[]) {}
}

/** `Context` 只作类型使用；这里给一个空壳满足值导入。 */
export class Context {}
