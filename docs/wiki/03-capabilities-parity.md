# 03 · 核心能力清单与 dsh Parity

> 详情：[../technical-design.md](../technical-design.md) §3 · 路线图 M0 产出 `docs/parity.md`

## 必须保留的 11 类核心能力

1. **Context 树**：按名查找服务；`isolate`（服务名→realm label）；`intercept`（按服务的配置层）。
2. **依赖注入与收敛**：`inject` 声明；依赖服务全部就绪才 Active；服务退役自动 Pending/重算。
3. **Fiber 生命周期**：Pending / Loading / Active / Unloading / Failed / Disposed；restart / update；失败隔离。
4. **可逆 Effect**：注册即副作用；按 generation 拥有；LIFO 清理 + 异步等待；卸载期拒绝新注册。
5. **事件系统**：emit / parallel / serial / bail / waterfall 五种派发 + context filter；监听归属 fiber。
6. **配置系统**：schema（校验/默认值/volatile）、表达式、惰性求值（inject 就绪后）、volatile 更新不 remount。
7. **Loader**：entry 树、group、include、patch（含「边插入边索引」）、disabled、isolate/intercept、热重读。
8. **核心插件**：timer、logger-console、include、group、hmr。
9. **HMR**：文件监听 → 依赖分类 → 受影响 fiber 重载 / 失败回滚。
10. **可观测性**：logger / exporter、fiber 与 registry 状态观察。
11. **dsh 层以上**：preset 组合、profile 分层（bundle patch + user patch）。

## dsh 22 条本地补丁里最关键的

- **#6 生命周期重入加固**：effect owner 先注册再执行、unloading 拒绝新 effect、子 fiber 注册顺序/失败隔离 → Rust 版必须从第一天纳入设计（M1 验收）。
- **#15 惰性配置解析**：`internal/config` 在 fiber 激活且 inject 就绪后解析。
- **#22 volatile 配置**：仅 volatile 字段更新不重挂载，发射 `loader/volatile-update`。
- **#11 patch 索引**：`applyEntryPatches` 边插边索引。
- 其他：include 容错刷新与持久化写（#8）、entry disabled 表达式（#18）、fiber 身份修复（#20）、logger exporter 释放（#21）等。Node 专属（#1/#2/#5/#9/#12/#13/#14/#16/#19）在 Rust 侧不适用或换形态。

## M0 要做的事（issue #1）

- 通读 `deepseek-harness/vendor/{cordis,loader,include,hmr,group,timer,logger-console}` 与 `vendor/README.md` 的 22 条补丁。
- 产出 `docs/parity.md`：每条能力/补丁的行为描述、来源文件与测试、Rust 处置（必须/可改形态/不适用/不要）、对应里程碑。
- 产出 `docs/test-baseline.md`：待移植的 dsh 行为用例清单。
- 确认关键决策：表达式方案、preset 归属、动态插件/市场是否保留、宿主语言/插件格式。

## 表达式方案（未决）

- dsh 用 `!!js`（如 `process.platform === 'win32'`）。
- Rust 候选：受限表达式 AST + 宿主函数（`env`/`platform`/`base_url`）或可选内嵌 JS 仅用于表达式。M0 定案。
