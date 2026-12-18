# 模块页：preset 与 profile（dsh 层）

> **后置（不在本项目目标内）**：2026-12-17 边界收口后，preset / profile 属 dsh 产品层，不属「重写 cordis-v4」（`wiki/decisions.md#D14 项目边界`）。本页保留为将来接 dsh 时的事实依据。
>
> 结论先看：**preset 不在内核**。它是 profile 里的一条普通 Loader 行 + 一个注册服务 + 会话侧记录；2026-12-17 人签认 D10，留在 loader / profile 层，落地在 M6（`wiki/decisions.md#D10 preset 归属`）。
> 来源：deepseek-harness 的 `packages/preset/agent-preset`、`packages/preset/agent-preset-registry`、`packages/bundle/*/presets`（基线 commit `d87fa15`）。

## dsh 现在怎么做

- **声明**：一行 `@deepseek-ai/dsh-agent-preset`，`config: { id, name?, description?, order?, plugins }`；`plugins` 就是子插件 entry 列表（id / name / config / disabled / inject）。`static [EntryGroup.key] = true` 让子行的表达式留到子插件自己加载。行 id（`preset-standard`）给 Loader 编辑寻址，`config.id`（`standard`）是会话记录的身份。
- **发行**：5 份 bundle patch（standard / chat / ptc / minimal / cordis），在 `packages/bundle/web-app/presets/*.patch.yml`，sdk-preset 有生成副本。standard 一份约 40 条子插件。
- **服务**：`agentPresets`（`AgentPresetRegistry`，inject loader / sessionProjections / agents）。注册即 effect；每份定义挂成一棵**内存 entry 树**（`PresetTree extends EntryTree`，commit 不落盘），带 revision 与引用计数；定义改或删时旧 revision 退休，已绑定它的会话继续用旧版本；激活失败留在 roster 里带诊断，服务泄漏（`leakedServices`）拒绝挂载。
- **会话绑定**：头里的 `agentPreset` 是创建事实；日志事件 `agent-preset/selected` 记之后的选择。首个回合在已记录的 preset 下开跑之后不能再换（`agent-preset/locked`），`agentPresetSelectable` 投影给 UI。重启恢复按日志投影重建，id 不在 roster 里就拒。
- **默认**：registry 的 `default` 加 volatile 的 `selectedDefault`（用户在 Settings 里选的）；都没有就报 `agent-preset/no-default`，错误里带可用 id 列表。
- **改定义**：没有运行时 API——bundle patch 里 insert 一条 preset 行、或按行 id patch 它，用 `plugin_manager` 装进 profile；Web 编辑器保存时按 id 覆盖 profile patch 的 `config.plugins`，整份替换不合并；plugin-manager 把 preset 行当只读。
- **边界**：preset 不是安全沙箱——YAML 与插件能执行 Host 代码。
- **隔离**：preset 子插件注册在自己的 scope 里；provider 与消费者要共享同一个 `cordis:group` 隔离 realm，看「这个 Agent 的 preset 提供了什么服务」要走 `agentPresets.serviceFor(agent, name)`。

## 对 cordis-rs 的含义（D10 之后）

- 内核只提供底座：scope、service 查询、`inject` / `intercept`。preset 的定义、revision、会话记录都不进内核。
- 要复现「旧会话保留旧 revision」，必须先有 scope 与 session 层；没有这一层，preset 只能降级成一次性配置组合（本页属后置，见 `docs/roadmap.md#8 不在本项目范围（dsh 产品层）`）。
- 契约侧：preset 已随 D14 移出目标、不进任何里程碑（`docs/embedding-contract.md#后置清单`）；能力账本不覆盖 dsh 层的 preset（`docs/parity.md#缺口与未覆盖范围`）。
