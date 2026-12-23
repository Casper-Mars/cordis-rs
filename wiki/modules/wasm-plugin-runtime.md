# 模块页：Wasm Component 插件运行时

> 代码已落地（**M4 已完成（2026-12-23）**：**K-2 首轮复核已签（2026-12-23）：可接受（未触发）**；实现与三条退出条件已具备（2026-12-23，T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）；T11 资源实测与 K-2 复核材料已交并已签）—— 本页对应 `crates/cordis-wasm`（宿主侧）与 `guest/cordis-plugin-sdk`（guest 侧，独立 workspace），均已交付；契约见 `docs/embedding-contract.md` 的 API-35 / 36 / 38 / 50 行。

## 契约

- WIT world：插件生命周期、service 提供/获取、event 订阅/派发、effect/disposer、logger、timer；对象能力用 `resource` 句柄。
- 宿主与插件共享同一份 WIT；接口按版本发布；新增接口需同步升级 WIT/宿主。
- 宿主侧用 `wasmtime` + `bindgen!` 生成类型化绑定（`docs/plugin-distribution.md#Component::from_file`）。

## 加载与隔离

- `Component::from_file` 读取校验编译；`Linker` 只暴露 manifest 授权的 imports；WASI 能力按 Store 配置。
- 每插件实例独立 `Store`：fuel/epoch、内存上限；缺失 import 或 API 版本不兼容在实例化前失败。
- 卸载 = drop Store/Instance；热换 = 新 component 实例化成功后再切换，失败保留旧实例。
- 插件 panic/陷阱转 fiber 失败并给出可读错误。

## 语义映射

- 插件注册的 effect 在卸载时按序执行；插件事件与宿主总线的双向桥接。
- 用 WIT resource 表达宿主对象；定义对象生命周期与错误映射。

## 验收（M4，issue #5）

加载 → 激活 → 提供服务/消费服务 → 事件 → 卸载清理全流程；权限/限额生效；内核零特化（`docs/roadmap.md#M4`）。
若 WIT 无法表达核心服务/effect 语义：回退原生插件或评估子进程 RPC，并记录结论。
