//! 工具桥（方案 §4.1 / §4.4 ②③ / §6.6；账本 P104-B10 / B12 / B29；账本 §10 例外 E2 / E3 / E4）。
//!
//! 本文件是 **唯一** `use crate::tools` 的文件（`crates/dsh-core/src/tools/` 里不出现 `system_prompt`
//! 字样，`p104_bridge_scope` 的源码断言守着）：`system_prompt → tools` 的单向依赖只落在这一处。
//!
//! 落三件事：
//!
//! 1. **schema provider**（[`builtin_provider`] / [`tool_provider`]）：`SystemPromptPlugin::apply` 里
//!    仅当 `TOOLS` 可解析时注册的内置 provider。一次装配把可见定义（`StepDeclarations` 扩展给了就用
//!    它声明的条目，否则 `get_all(scope)`）投影成模型可见的 [`ToolSchema`]（`project_tool_schema`），
//!    并给出 `knownNames` = 声明名 ∪ `tool_names(scope).known`（「已知但被限制」的名字在里面 ⇒
//!    `toolOrder` 列它不报错、该工具不出现）；
//! 2. **`guidance` 段派生**（[`guidance_sections`]）：装配第 6 步调用。对每个**可见**定义的
//!    `guidance` 按段名分组（缺省 `tool:<name>`；同名组内按 `get_all` 顺序取**最后一个**作为有效
//!    定义），`order` 按段名表转数字（未知名字 ⇒ [`PromptFault::UnknownSectionOrder`]），
//!    `interpolate: false`（`{{…}}` 原样保留）、文本是静态串；可见链上有**显式同名 `section()`**
//!    的整组跳过（显式赢，账本 E3）；一个都不可见 ⇒ 不派生（不写）；
//! 3. **内置 provider 的解析**（[`builtin_provider`]）：`TOOLS` 解析不到 ⇒ `None`（什么都不注册）；
//!    工具注册表没有活根 ⇒ 贡献空集（不报错）。
//!
//! **上游的实现差异（账本 E3 / E4）**：上游在 `tools.register()` 里顺手注册段落（`tools → system_prompt`
//! 的反向边）；本桥改为**装配时派生**，不往 `PromptLayers` 注册任何东西、也不改工具注册表。
//! 退役通知取「最后一次装配观察到的有效派生定义」的 `retirement`（由 `assemble` 第 3 步的保留表给）。

use std::collections::HashSet;
use std::rc::Rc;

use cordis_core::Context;

use crate::system_prompt::context::AssembleContext;
use crate::system_prompt::fault::PromptFault;
use crate::system_prompt::layers::ToolProvider;
use crate::system_prompt::order::{compare_names, PromptSectionOrder};
use crate::system_prompt::values::{PromptSection, SectionText, ToolProviderResult};
use crate::tools::definition::{project_tool_schema, ToolDefinition, ToolGuidance};
use crate::tools::execution::StepDeclarations;
use crate::tools::service::{ToolsService, TOOLS};
use crate::values::ToolSchema;

/// 由调用方给定的工具注册表造一个内置 provider（[`builtin_provider`] 的显式形）。
///
/// provider 是**无错闭包**（方案 §4.3）：一次装配贡献 = 可见定义的模型可见投影 + `knownNames`
/// （声明名 ∪ `tool_names(scope).known`，按码元名序排序后回传，便于断言）；工具注册表没有活根 /
/// 读贡献失败 ⇒ 贡献空集（不报错）。
pub fn tool_provider(tools: Rc<ToolsService>) -> ToolProvider {
    Rc::new(move |context: &AssembleContext| {
        let scope = context.scope();
        let definitions = visible_definitions(&tools, context);
        let schemas: Vec<ToolSchema> = definitions
            .iter()
            .map(|definition| project_tool_schema(definition))
            .collect();
        let mut known: HashSet<String> = definitions
            .iter()
            .map(|definition| definition.name.clone())
            .collect();
        if let Ok(names) = tools.tool_names(scope) {
            known.extend(names.known);
        }
        let mut known_names: Vec<String> = known.into_iter().collect();
        known_names.sort_by(|left, right| compare_names(left, right));
        ToolProviderResult {
            schemas,
            known_names: Some(known_names),
        }
    })
}

/// `SystemPromptPlugin::apply` 用：**仅当 `TOOLS` 可解析时**回内置 provider，解析不到 ⇒ `None`
/// （插件什么都不注册；装配出空工具集、不报错）。
pub fn builtin_provider(ctx: &Context) -> Option<ToolProvider> {
    let tools = ctx.get(&TOOLS)?;
    Some(tool_provider(tools))
}

/// 装配第 6 步：从可见工具定义派生 `guidance` 段（方案 §4.4 ③ / §6.6）。
///
/// - 定义来源与 schema provider 同一条（`StepDeclarations` 扩展给了就用它，否则 `get_all(scope)`）；
/// - 段名：`guidance.section`，缺省 `tool:<name>`；
/// - 同名组内按定义序取**最后一个**（它的 section / order / text / retirement 整体说了算）；
/// - 显式同名 `section()`（`explicit_names` 里的名字）存在 ⇒ 整组跳过（显式赢）；
/// - `order`：`PromptSectionOrder::from_name`，不在表里 ⇒ [`PromptFault::UnknownSectionOrder`]；
/// - `interpolate: false`（工具指引里的 `{{…}}` 原样保留）；文本 = 静态串；
/// - 一个可见定义都没有（或 `TOOLS` 不可解析）⇒ 空 `Vec`（不写）。
///
/// # Errors
///
/// [`PromptFault::UnknownSectionOrder`]：有效定义（同名组的最后一个）的 `guidance.order` 不在段名表里。
pub fn guidance_sections(
    ctx: &Context,
    context: &AssembleContext,
    explicit_names: &HashSet<String>,
) -> Result<Vec<PromptSection>, PromptFault> {
    let Some(tools) = ctx.get(&TOOLS) else {
        return Ok(Vec::new());
    };
    let definitions = visible_definitions(&tools, context);
    derive_guidance(&definitions, explicit_names)
}

/// 派生的纯形（[`guidance_sections`] 去掉 `TOOLS` 解析那一步）：定义进、段定义出。
pub(crate) fn derive_guidance(
    definitions: &[Rc<ToolDefinition>],
    explicit_names: &HashSet<String>,
) -> Result<Vec<PromptSection>, PromptFault> {
    // 段名 → (工具名, 有效 guidance)；同名组内后写覆盖（按定义序取最后一个）。
    let mut effective: Vec<(String, String, ToolGuidance)> = Vec::new();
    for definition in definitions {
        let Some(guidance) = definition.guidance.as_ref() else {
            continue;
        };
        let name = guidance
            .section
            .clone()
            .unwrap_or_else(|| format!("tool:{}", definition.name));
        if explicit_names.contains(&name) {
            continue;
        }
        match effective
            .iter_mut()
            .find(|(existing, _, _)| *existing == name)
        {
            Some(slot) => {
                slot.1 = definition.name.clone();
                slot.2 = guidance.clone();
            }
            None => effective.push((name, definition.name.clone(), guidance.clone())),
        }
    }
    let mut sections = Vec::with_capacity(effective.len());
    for (name, tool, guidance) in effective {
        let order = PromptSectionOrder::from_name(&guidance.order)
            .ok_or_else(|| PromptFault::UnknownSectionOrder {
                tool,
                name: guidance.order.clone(),
            })?
            .order();
        let mut section =
            PromptSection::new(name, order, SectionText::Static(guidance.text)).interpolate(false);
        section.retirement = guidance.retirement;
        sections.push(section);
    }
    Ok(sections)
}

/// 本次装配的可见工具定义：`StepDeclarations` 扩展给了就取它声明的条目（P1-06 只填不改），
/// 否则 `get_all(scope)`；注册表没有活根 / 读贡献失败 ⇒ 空集。
fn visible_definitions(
    tools: &Rc<ToolsService>,
    context: &AssembleContext,
) -> Vec<Rc<ToolDefinition>> {
    match context.extension::<StepDeclarations>() {
        Some(step) => step.declarations().to_vec(),
        None => tools.get_all(context.scope()).unwrap_or_default(),
    }
}
