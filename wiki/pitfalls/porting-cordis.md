# 陷阱页：移植 Cordis 的坑

## 1. 不要一比一翻译 JS

不实现 Proxy、`this` 绑定、GC、模块缓存；用 Rust 机制重建等价能力（`docs/technical-design.md#不逐行复刻 JS 实现细节`）。
- 动态 import → Loader + `PluginLoader` 后端。
- 对象自由传递 → 进程内 `Rc<dyn Any>`；跨边界 resource/句柄，不用 JSON 全量序列化。
- 单线程事件循环 → current_thread + LocalSet。

## 2. 不要让 JSON/.so 做主干

- eavae 的 JSON 边界无法表达 dsh 的工具/Session/Schema 等富对象，等于重设计协议。
- `.so` 动态库仅作受信任内部可选后端；ABI 严格相等、升级成本高（`docs/technical-design.md#两级插件模型`）。

## 3. `!!js` 表达式：已定不做

2026-12-17 人签认 D9：不做配置表达式、不做转换器，dsh profile 接受重写。成本转移到了配置重写：环境值改走 Host 服务 / Port，条件装载（shipped bundle 里 49/92 处 `!!js` 在 `disabled` 上）拆成每形态一份 patch（`docs/technical-design.md#!!js`）。

## 4. 移动端硬约束

- iOS 不能起子进程、不能 JIT → Wasm 必须解释执行（Pulley/wasmi 待验）；原生 `.so`/动态代码加载不允许（`docs/embedding-compatibility.md#不同外壳形态（后置矩阵）`）。
- iOS 背景挂起/生命周期由原生宿主管理，tokio 后台线程需配合。

## 5. 工具执行不能硬编码本机

Web 服务不能给每个租户 root bash；移动端可能没有 shell。`ToolExecutor` 必须从 M1 就抽象（Host Ports）。

## 6. 旧 dsh JS 生态不会自动兼容

现有 `dsh-go-bridge`、媒体插件、provider 补丁等 JS 逻辑需移植或换协议；旧 JS 插件市场不兼容，另建 Wasm 市场。
