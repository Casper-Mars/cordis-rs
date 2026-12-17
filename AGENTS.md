# AGENTS.md — cordis-rs

面向在本仓库工作的 AI Agent / 贡献者的导航与规则。

## 先读

1. [docs/wiki/README.md](docs/wiki/README.md) — LLM Wiki 入口，按问题找页面。
2. [docs/roadmap.md](docs/roadmap.md) — 里程碑 M0–M6 与退出条件。
3. 相关权威文档：[technical-design.md](docs/technical-design.md) · [plugin-distribution.md](docs/plugin-distribution.md) · [embedding-compatibility.md](docs/embedding-compatibility.md)。

## 当前阶段

- 方案设计完成，代码未开始；下一步是 M0（issue #1）：产出 `docs/parity.md` 与 `docs/test-baseline.md`。
- 未决问题见 [docs/wiki/07-decisions-open-questions.md](docs/wiki/07-decisions-open-questions.md)，未确认前不要按猜测写实现。

## 工作规则

- 文档语言：中文。
- 改设计/路线图/分发方案时，同步更新 `docs/*.md` 与 `docs/wiki/` 相关页面；新 wiki 页面必须在 `docs/wiki/README.md` 的索引表中登记。
- 决策确认后：从 Open 移到 Decisions（写日期与出处），并同步相关文档。
- 本仓库「不逐行翻译 JS Cordis」；保持单线程逻辑内核、Host Ports 注入等设计红线。
- 不修改 `docs/wiki` 之外的源文档粘贴式复制；wiki 只做摘要 + 链接。
- 提交信息遵循 `<type>: <摘要>`（如 `docs: ...`、`feat: ...`）。
