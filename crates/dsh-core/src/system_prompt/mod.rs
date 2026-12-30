//! 系统提示词装配（P1-04，issue #91）：值层与纯算法层（段 / context 的值、装配面、来源记录、投影状态、
//! 错误面、段序与 context 序常量表、渲染 / 工具序 / 准入判定）、注册表面（层表 + 两个事件的钩子链）、
//! `systemSections` 投影、服务与装配管线（`SystemPrompt` / `SystemPromptPlugin` / 配置五字段 / 三个内建段）。
//! 工具桥（`tools_bridge`）与写入（`system_updates`）由 T4 / T5 在同一目录追加（方案 §4.1 / §10.3）。
//!
//! | 子模块 | 层 | 职责 |
//! |---|---|---|
//! | [`values`] | 值 | 段 / context / 装配面 / 渲染面（`RenderedSection`）/ `source.sections` 记录（`SectionState`）/ 投影状态（`SectionAdmissions`）/ 有序变量表（`PromptVariables`） |
//! | [`context`] | 值 | `AssembleContext`（session / scope / cancel + `TypeId` 扩展袋）、`PromptKind` / `PromptOwner` |
//! | [`fault`] | 值 | `PromptFault`（19 变体、`#[non_exhaustive]`、`Display` + `Error`）与逐条文案函数 |
//! | [`order`] | 值 | `PromptSectionOrder`（33）/ `PromptContextOrder`（8）+ 数值位置 + `from_name` + 码元名序 `compare_names` |
//! | [`render`] | 纯算法 | `interpolate`（严格插值四类报错）/ `render_prompt` / `render_context_sections` / `join_context_sections` / `render_context_snapshot` |
//! | [`tool_order`] | 纯算法 | `TOOL_ORDER_REST` / `validate_tool_order` / `order_tools` / `compare_tool_names` |
//! | [`admission`] | 纯算法 | `assemble_system_admission`（§6.9 第一层的判定表）/ `assert_distinct_sections` / 三条 supersession + 两条默认 replacement + 默认 retirement / `SystemPromptSource` 读写 |
//! | [`projection`] | 纯算法 | `systemSections` 投影（key / `stateVersion: 4` / 空状态 / 两条事件 fold：`compaction/summary` 置待重建、`system/message` 按 `source.sections` 合并） |
//! | [`layers`] | 注册表面 | `PromptLayers`（全局 + 作用域层的五类注册；线性扫、近者遮蔽、空层 prune）+ `RetainedSources`（每会话保留表） |
//! | [`hooks`] | 注册表面 | `system-prompt/assemble`（同步 waterfall、按作用域过滤）与 `system-prompt/change`（emit、不过滤）两条钩子链 + `AssembleNext` |
//! | [`service`] | 服务 | `SystemPrompt`（注册面 + `assemble` 10 步 + `refresh_context` + 配置五字段 + 三个内建段 + `diagnostics`）+ `SystemPromptPlugin` + `SystemPromptConfig` + `SYSTEM_PROMPT` |
//! | [`tools_bridge`] | 桥（**唯一** `use crate::tools` 的文件） | schema provider（`builtin_provider` / `tool_provider`：`get_all` 或步声明 + `project_tool_schema` + `tool_names`）+ `guidance` 段派生（`guidance_sections`） |
//!
//! 依赖方向（方案 §4.1 / §4.2，可断言）：
//!
//! 1. 值层四个文件（`values` / `context` / `fault` / `order`）不 `use` 服务与注册表面
//!    （`service` / `layers` / `hooks` / `tools_bridge` / `projection`）与 `cordis_core`；
//! 2. `render` / `tool_order` / `admission` 的公开函数不收 `Context`、不碰内部可变状态——值进值出；
//! 3. `Session` 句柄在这里转一手（照 P1-05 的 `tools/mod.rs` 先例）：模块根 `use crate::session_store::Session;`，
//!    值层文件只写 `use crate::system_prompt::Session;`，四个值层文件的正文一个 `session_store` 都不出现。
//!
//! 纯函数面（§6.1）与上游的逐函数对照见方案附录 B.2；文案是上游逐字（只把异常类型名换掉，消息体不动）。

// 值层唯一的会话转手：`system_prompt` 认识 `session_store` 只落在模块根这一行（照 P1-05 的
// `tools/mod.rs` 先例，D-P1-05-09）；values / context / fault / order 四个值层文件的正文
// 不出现 `session_store`（`p104_value_layer_source_scope` 的源码断言守着）。
use crate::session_store::Session;

pub mod admission;
pub mod context;
pub mod fault;
pub mod order;
pub mod render;
pub mod tool_order;
pub mod values;

pub mod hooks;
pub mod layers;
pub mod projection;
pub mod service;
pub mod tools_bridge;
