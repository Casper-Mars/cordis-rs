# 模块页：DeepSeek 适配器与传输实现（P1 · dsh-core + 两个新成员）

> P1-03（issue #90）：把 Provider 中立的 `llm` 契约面接到一个真服务商上 —— `llm_deepseek`（wire 形状 /
> SSE 分帧 / 翻译 / 序列化 / 回放信封 / 失败归一 / 静态目录）+ `llm_deepseek_api_key`（凭据与连接事实）+
> 传输端口的 ureq 实现 `crates/dsh-transport-ureq/` + 扩展点样例 `crates/dsh-provider-echo/`。
> 行为项账本 [docs/parity-p1.md](../../docs/parity-p1.md) 的 **P103 组 39 行**里本页覆盖 B6 / B18–B28 / B32–B33 / B38–B39。

## 改哪儿

| 要改的东西 | 落点 |
| --- | --- |
| Messages API 的 wire 形状（请求体 / 消息 / 块 / 工具声明）与端点根 `/v1`、beta 名 | `crates/dsh-core/src/llm_deepseek/wire.rs`、`crates/dsh-core/src/llm_deepseek/messages_api.rs` |
| 连接事实与配置解析（含端点安全 `allow_insecure_http`：`http://` 默认拒） | `crates/dsh-core/src/llm_deepseek/config.rs#allow_insecure_http` |
| SSE 字节级分帧（注释心跳 / CRLF / 逐字节 / 多字节被切开 / 未终止的尾不刷出） | `crates/dsh-core/src/llm_deepseek/sse.rs#SseFramer` |
| 事件 → 7 种 chunk 的状态机（含 refusal / 空响应 / 提前 EOF / 工具参数校验） | `crates/dsh-core/src/llm_deepseek/translate.rs#Translator` |
| 请求序列化（相邻合并 / developer 系统更新 / tool 配对 / thinking 与档位） | `crates/dsh-core/src/llm_deepseek/serialize.rs#pub fn serialize` |
| 回放信封 `deepseek-messages` v1（跨模型丢弃 / 不可用就降级） | `crates/dsh-core/src/llm_deepseek/replay.rs#read_replay` |
| HTTP 与 in-band 失败归一、`Retry-After`、响应身份（request / trace id） | `crates/dsh-core/src/llm_deepseek/errors.rs#ResponseIdentity` |
| 适配器本体（impl `LlmAdapter`）与 provider 依赖袋 | `crates/dsh-core/src/llm_deepseek/adapter.rs#DeepSeekAdapter` |
| 两个内置模型与 `resolveModel` 的能力字段 | `crates/dsh-core/src/llm_deepseek/catalog.rs#catalog_model_info` |
| api-key provider（环境变量取 key、注入 `x-api-key`、没设 / 空值两个码）与插件 | `crates/dsh-core/src/llm_deepseek_api_key/provider.rs#DeepSeekApiKeyProvider`（文件：`mod.rs` / `options.rs` / `source.rs` / `provider.rs` / `plugin.rs`——`options.rs` 承接方案 §4.2 原称的 `config.rs`、`source.rs` 是 `ApiKeySource` 接缝落点） |
| 传输端口的 ureq 实现（工作线程 + 通道、socket 上不设读超时也不设整体超时） | `crates/dsh-transport-ureq/src/lib.rs#UreqTransport` |
| 扩展点样例：只写 `stream` 的适配器 + 自己的 `Transport` + 注册路由的 `Plugin` | `crates/dsh-provider-echo/src/lib.rs#EchoAdapter`；用例 `crates/dsh-provider-echo/tests/extension_point.rs#p103_b6_adapter_contract` |
| 行为项账本与例外 | `docs/parity-p1.md#行为项`（P103 组）、`docs/parity-p1.md#例外与差异` |

## 别碰哪儿

- **服务商字样只许留在这两个模块**：`crates/dsh-core/src/llm/` 里出现服务商名就会让 `p103_b6_llm_stays_provider_neutral` 红；`dsh-core` 也不为某个 provider 开口子。
- **`dsh-core` 不碰网络**：HTTP 只在 `crates/dsh-transport-ureq/`（全仓库第二处碰网络与 TLS，与 `rscordis` 的索引抓取同一套 ureq 2.x + rustls + `webpki-roots`）；`dsh-core` 的依赖面仍是 `cordis-core` + `serde` / `serde_json` / `zstd`（`scripts/check-deps.sh` 第 16 / 18 / 20 条）。
- **`std::net` 只许在 `crates/dsh-transport-ureq/tests/`**（本机回环用例）；`src/` 仍禁 `std::net` / `std::fs` / `std::process`，`dsh-core` 的 tests/ 也仍禁 `std::net`（依赖门第 6 条那条 grep）。
- **失败归一的文件叫 `errors`**，不叫 `transport`（D-P1-03-25）：`llm::transport` 是对外的端口，`llm_deepseek::errors` 是协议侧的失败映射，职责不同，别合并。
- **不含凭据实现与重试循环**：本模块对一个 429 只发一次请求；凭据只从 `DeepSeekProvider` 这个抽象拿；重试决策在 `llm_retry`、等待与事件 append 归 P1-06。
- **端点默认拒 `http://`**：凭据头不能落明文链路；要发明文得显式放行（`allow_insecure_http`，回环用例才开）；删掉这条默认拒会让 `p103_b39_secure_endpoint` 红。
- **样例 provider 不是产品面**：`crates/dsh-provider-echo/` 是夹具（`publish = false`、不进 P1-14 的最小 profile、不进发布产物）；别把它当第二个官方 provider 维护。
- **联网用例只有一条**（`crates/dsh-transport-ureq/tests/p1_03_live_deepseek.rs`，标了 ignore 属性 + `DEEPSEEK_API_KEY` 开关）：CI 不跑，别在 `dsh-core` 侧再建一条（`dsh-core` 不许依赖传输实现）。

## 为什么

- **端口在 `dsh-core`、实现在独立 crate**（ADR v1.1 / D22）：流式要「单次读时间片 + 累计空闲预算」，用 ureq 就必然引 `ureq`（+ rustls 闭包）——放进 `dsh-core` 会把产品层的依赖面撕开；搬出去后 `dsh-core` 的压缩依赖面一条都没松。
- **时间语义在消费者侧**：工作线程发请求 / 读正文，socket 上不设读超时也不设整体超时；等响应头与读正文都由消费者按 `read_slice` 在通道上分片等（`recv_timeout`），取消在片界查。**残余代价**：被放弃的请求可能长期占一条 I/O 线程 + 一个连接（账本 §10 第 22 行 / ADR §6 ⑥）。
- **错误正文不属契约**：只钉码与消息要点；超过 64 KiB 的错误正文截断（已知，见方案 §12.1 风险表）。
- **凭据不进 `Debug` / 错误消息**：`p103_b32_api_key_provider` 连 `{:?}` 输出一起断言，消息里只许有变量名与 provider。
- **口径**：`Retry-After` 只认「非负整数秒」与 IMF-fixdate（RFC 850 / asctime 不出值、退回本地退避，不发错值）；工具 `input` 的多键字面量按 serde_json 的字母序 —— 两条都在 `docs/parity-p1.md#例外与差异`。

## 例外（不在 §9 编号里）

同页 `docs/parity-p1.md#例外与差异` 的第 16–26 行：本页相关的有第 18 / 20 / 22 / 23 / 24 / 25 / 26 行（`delayMs` 取整、裸 `chunk` 记录丢多余键、传输的两阶段等待与残余代价、UTF-16 码元计长、`llm::transport` 三个 `pub` 项、`Retry-After` 格式面、工具 `input` 键序）。

## 相关

- [同单元的另两页：LLM 接口契约面](llm.md)、[计量（token-meter）](token-meter.md)
- [ops：插件分发与 `rscordis`](plugin-store.md)（ureq 的第一处用法：索引抓取）
- 选型记录：`cordis-rs-issue90-P1-03-传输与TLS选型-ADR-v1.1.md`（§4 证据 E8 / E9、§6 ① / ⑥ 的关闭与残余风险）
- 技术方案：`cordis-rs-issue90-P1-03-LLM接口契约与DeepSeek适配器-技术方案-v1.0.md`（§5.6 传输契约 / §6.3 适配器 / §6.7 传输）
- 门禁命令：`bash scripts/check-deps.sh`（第 6 / 19 / 20 条）、`cargo test -p dsh-core -p dsh-transport-ureq -p dsh-provider-echo`
