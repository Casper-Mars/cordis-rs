//! 工具定义（值层；方案 §5.1 / §6.1；账本 P105-B1 / B2 / B3）。
//!
//! 定义是**纯值**：[`define_tool`] / [`try_define_tool`] 不查服务、不注册、不读时钟——不装任何插件
//! 就能造出来并断言语义（P1-13 的六个工具也走这条构造面）。链式构造：
//! `define_tool(name, description, parameters, output, body).timeout_ms(ms).guidance(g)`。
//!
//! - [`ToolDefinition`]：`name` / `description` / `parameters`（原始 JSON Schema，闭集由
//!   `json_schema::assert_supported_schema` 在构造期校验）+ `output` + `execute` + 可选
//!   `timeout_ms` / `guidance`（§5.1 的 7 个字段；上游的 `host` / `origin` / `resolveHost` /
//!   `isConcurrencySafe` / 四个 present·project 回调都不做，账本 §10 例外 E5 / E6 / E7）；
//! - [`ToolOutputDefinition`]：`{ schema, render }` —— 成功值的契约 + 模型可见内容块的纯投影；
//! - [`project_tool_schema`]：模型只看 `name` / `description` / `parameters`（`timeout_ms` /
//!   `output` / `guidance` **一个都不出现**，B3）；
//! - `guidance` 的 system prompt 段落注册随 P1-04（账本 §10 例外 E11），本单元只带字段。
//!
//! 依赖方向（§4.2 规则 ①）：本文件是值层，不 `use` 服务 / 管线 / 钩子 / 会话运行时模块。

use std::fmt;
use std::rc::Rc;

use cordis_core::LocalBoxFuture;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::tools::execution::ToolRunContext;
use crate::tools::json_schema::assert_supported_schema;
use crate::tools::result::{ToolFailure, ToolFault};
use crate::values::{ContentBlock, ToolSchema};

/// 执行体（§5.1）：`args` 是已整形、不可变共享的 JSON（Rust 侧靠不可变共享而非 `deepFreeze`）；
/// 回一个无损 JSON 值（过 `output.schema`）或一个 [`ToolFailure`]。
pub trait ToolBody {
    /// 跑一次工具调用。
    fn call(
        &self,
        args: Rc<JsonValue>,
        run: ToolRunContext,
    ) -> LocalBoxFuture<'static, Result<JsonValue, ToolFailure>>;
}

/// 输出投影的闭包类型：`render(args, value)` → 模型可见内容块。
pub type ToolRender = Rc<dyn Fn(&JsonValue, &JsonValue) -> Vec<ContentBlock>>;

/// 输出声明（§5.2 / P105-B2）：`schema` = 成功值的 JSON Schema；`render` = 从「校验过的参数 + 值」
/// 造模型可见内容块（纯投影；顺序即模型看到的顺序）。`presentationMeta` 不做（账本 §10 例外 E5）。
#[derive(Clone)]
pub struct ToolOutputDefinition {
    /// 成功值的 JSON Schema（关键字闭集，`try_define_tool` 构造期校验）。
    pub schema: JsonValue,
    /// `render(args, value)`：只在值通过 `schema` 之后调；抛 panic 落成 `INVALID_TOOL_OUTPUT`。
    pub render: ToolRender,
}

impl ToolOutputDefinition {
    /// 造一份输出声明（`schema` + `render` 闭包）。
    pub fn new(
        schema: JsonValue,
        render: impl Fn(&JsonValue, &JsonValue) -> Vec<ContentBlock> + 'static,
    ) -> Self {
        Self {
            schema,
            render: Rc::new(render),
        }
    }
}

impl fmt::Debug for ToolOutputDefinition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolOutputDefinition")
            .field("schema", &self.schema)
            .field("render", &"<render>")
            .finish()
    }
}

/// guidance 段落（§5.1）：`section?` / `order` / `text` / `retirement?`。**段落注册归 P1-04**
/// （账本 §10 例外 E11）；本单元只保留字段、不向 system prompt 注册任何段落。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolGuidance {
    /// 段落名（缺省 `tool:<name>` 由 P1-04 决定）。
    pub section: Option<String>,
    /// 段落位置名（上游 `PromptSectionOrderName`；P1-04 的段名表消费）。
    pub order: String,
    /// 段落文本。
    pub text: String,
    /// 没有注册再解析这个段落时给 Session 的提示（P1-04 消费）。
    pub retirement: Option<String>,
}

/// 一个工具定义（§5.1 的 7 个字段）：模型可见的三件套 + 输出声明 + 执行体 + 可选超时 / guidance。
/// 纯值：`Clone`（共享 `Rc` 闭包与体），不挂 `Context`、不查服务。
#[derive(Clone)]
pub struct ToolDefinition {
    /// 工具名（非空；`run_code` 是保留名，由 `restrict` 拒而不是构造拒）。
    pub name: String,
    /// 模型可见描述（`define_tool` 恒给 `Some`；空串按「给了但空」原样）。
    pub description: Option<String>,
    /// 原始 JSON Schema 对象（闭集；模型可见）。
    pub parameters: JsonValue,
    /// 成功值的契约（schema + render）。
    pub output: ToolOutputDefinition,
    /// 执行体。
    pub execute: Rc<dyn ToolBody>,
    /// 协作式超时预算（毫秒；`None` = 无死亡线；**不下发模型** —— `project_tool_schema` 剔掉它）。
    pub timeout_ms: Option<u64>,
    /// guidance 段落（段落注册归 P1-04）。
    pub guidance: Option<ToolGuidance>,
}

impl fmt::Debug for ToolDefinition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolDefinition")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("parameters", &self.parameters)
            .field("output", &self.output)
            .field("execute", &"<body>")
            .field("timeout_ms", &self.timeout_ms)
            .field("guidance", &self.guidance)
            .finish()
    }
}

impl ToolDefinition {
    /// 协作式超时预算（链式；毫秒）。**唯一读它在 `deadline_for` 与 `project_tool_schema` 的剔除**。
    pub fn timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }

    /// guidance 段落（链式；段落注册归 P1-04）。
    pub fn guidance(mut self, guidance: ToolGuidance) -> Self {
        self.guidance = Some(guidance);
        self
    }
}

/// 构造工具定义（链式，纯，不查服务、不注册）。**失败即 panic**：这是 [`try_define_tool`] 的
/// panic 版本，给「定义写死在代码里」的调用方（P1-13 的六个工具）。
///
/// # Panics
///
/// 当 [`try_define_tool`] 会回 `Err(ToolFault)` 时（名字空 / `parameters` 不是对象 /
/// `parameters` 或 `output.schema` 违约关键字闭集）panic，消息是
/// `tool definition is invalid: <ToolFault 的 Display>` —— 例如
/// `tool definition is invalid: unsupported JSON schema: schema.pattern is not a supported keyword (...)`
/// （走 Display，不是 Debug 形态；逐条违规都在里面）。
pub fn define_tool(
    name: &str,
    description: &str,
    parameters: JsonValue,
    output: ToolOutputDefinition,
    body: Rc<dyn ToolBody>,
) -> ToolDefinition {
    match try_define_tool(name, description, parameters, output, body) {
        Ok(definition) => definition,
        Err(fault) => panic!("tool definition is invalid: {fault}"),
    }
}

/// 构造工具定义并回构造期失败（§6.1）。三档拒绝的变体与**稳定消息**（T2 / T3 断言时直接用常量 /
/// 构造器，不手抄文案）：
///
/// | 触发 | 变体 | 消息 |
/// |---|---|---|
/// | 名字空 | `ToolFault::InvalidDefinition`（[`ToolFault::empty_tool_name`]） | `EMPTY_TOOL_NAME_MESSAGE`：`tool name must not be empty` |
/// | `parameters` 不是 JSON 对象 | `ToolFault::InvalidDefinition`（[`ToolFault::non_object_parameters`]） | `non_object_parameters_message(name)`：`tool "<name>" parameters must be a JSON Schema object` |
/// | `parameters` 或 `output.schema` 违约关键字闭集 | `ToolFault::UnsupportedSchema { violations }` | Display = `unsupported JSON schema: <违规以 "; " 拼接>`（违规逐条是 `路径.关键字 ...`） |
///
/// # Errors
///
/// `ToolFault::InvalidDefinition`：名字空 / `parameters` 不是 JSON 对象（消息见上表）。
/// `ToolFault::UnsupportedSchema`：schema 违约关键字闭集（`assert_supported_schema` 的违规原样带上）。
pub fn try_define_tool(
    name: &str,
    description: &str,
    parameters: JsonValue,
    output: ToolOutputDefinition,
    body: Rc<dyn ToolBody>,
) -> Result<ToolDefinition, ToolFault> {
    if name.is_empty() {
        return Err(ToolFault::empty_tool_name());
    }
    if !parameters.is_object() {
        return Err(ToolFault::non_object_parameters(name));
    }
    if let Err(violations) = assert_supported_schema(&parameters) {
        return Err(ToolFault::UnsupportedSchema { violations });
    }
    if let Err(violations) = assert_supported_schema(&output.schema) {
        return Err(ToolFault::UnsupportedSchema { violations });
    }
    Ok(ToolDefinition {
        name: name.to_string(),
        description: Some(description.to_string()),
        parameters,
        output,
        execute: body,
        timeout_ms: None,
        guidance: None,
    })
}

/// 模型可见投影（§6.1 / P105-B3）：**只** `name` / `description` / `parameters`；
/// `timeout_ms` / `output` / `guidance` 必须剔掉（模型看到的键集恰为那三个）。
pub fn project_tool_schema(definition: &ToolDefinition) -> ToolSchema {
    ToolSchema {
        defer_loading: None,
        name: definition.name.clone(),
        description: definition.description.clone(),
        parameters: Some(definition.parameters.clone()),
        extra: JsonMap::new(),
    }
}
