//! 工具序的纯决策面（方案 §6.1 / 附录 B.2；账本 P104-B10 / B11 / B12）。
//!
//! - [`TOOL_ORDER_REST`]：`toolOrder` 的 rest 占位名（`<unlisted-tools>`，全仓唯一一份）；
//! - [`validate_tool_order`]：形状校验——`None`（缺省 / `null`）⇒ `Ok(None)`；重复名 ⇒
//!   [`PromptFault::ToolOrderDuplicate`]；缺 rest ⇒ [`PromptFault::ToolOrderMissingRest`]；
//! - [`order_tools`]：先判 provider 有没有返回保留名（[`PromptFault::ReservedToolName`]）；`order` 为
//!   `None` ⇒ 按名字**稳定**排序；有值 ⇒ 列名逐个校验都在 `known` 里（否则
//!   [`PromptFault::ToolOrderUnknown`]，列全部未知名 + 排序后的 known 或 `(none)`），再按列名展开、
//!   rest 处插入未列名的（按名字排序）；**同名工具保持收集顺序**。
//!
//! 本文件是纯算法：值进值出，不收 `Context`、不碰内部可变状态、不查服务（§4.1 的第三条硬约束）。

use std::cmp::Ordering;
use std::collections::HashSet;

use crate::system_prompt::fault::PromptFault;
use crate::system_prompt::order::compare_names;
use crate::values::ToolSchema;

/// `toolOrder` 的 rest 占位名：未列名的工具按名字序插在这个位置。
pub const TOOL_ORDER_REST: &str = "<unlisted-tools>";

/// 工具名比较：**UTF-16 码元序**（上游 `compareToolNames` 走 `compareNames`）。
pub fn compare_tool_names(a: &ToolSchema, b: &ToolSchema) -> Ordering {
    compare_names(&a.name, &b.name)
}

/// 校验 `toolOrder` 的形状（重复名 + 必须恰有一个 rest 项）。
///
/// 注册名在注册表里查是**装配期**的事（`order_tools`）；这里只看形状，所以插件加载期就能拦下
/// 非法初始值。列序原样回传（不去重、不排序）。
pub fn validate_tool_order(order: Option<&[String]>) -> Result<Option<Vec<String>>, PromptFault> {
    let Some(order) = order else {
        return Ok(None);
    };
    let mut seen: HashSet<&str> = HashSet::new();
    for name in order {
        if !seen.insert(name.as_str()) {
            return Err(PromptFault::ToolOrderDuplicate { name: name.clone() });
        }
    }
    if !seen.contains(TOOL_ORDER_REST) {
        return Err(PromptFault::ToolOrderMissingRest {
            rest: TOOL_ORDER_REST.to_string(),
        });
    }
    Ok(Some(order.to_vec()))
}

/// 按配置的工具序排出本次装配的声明（`known` = 限制前的名字全集，见方案 §4.4 ②）。
///
/// - provider 返回了保留名 ⇒ [`PromptFault::ReservedToolName`]（有没有配置序都查）；
/// - `order` 为 `None` ⇒ 按名字稳定排序（无配置顺序 = 字典序）；
/// - 有值 ⇒ 每个列名（rest 除外）必须在 `known` 里，否则 [`PromptFault::ToolOrderUnknown`]；
///   `known` 有、`schemas` 无（被限制 / 没声明）⇒ 不报错且不出现；
/// - rest 项处插入未列名的（按名字稳定排序）；同名工具保持收集顺序。
pub fn order_tools(
    schemas: Vec<ToolSchema>,
    order: Option<&[String]>,
    known: &HashSet<String>,
) -> Result<Vec<ToolSchema>, PromptFault> {
    if schemas.iter().any(|schema| schema.name == TOOL_ORDER_REST) {
        return Err(PromptFault::ReservedToolName {
            name: TOOL_ORDER_REST.to_string(),
        });
    }
    let Some(order) = order else {
        let mut sorted = schemas;
        sorted.sort_by(compare_tool_names);
        return Ok(sorted);
    };
    let unknown: Vec<String> = order
        .iter()
        .filter(|name| name.as_str() != TOOL_ORDER_REST && !known.contains(name.as_str()))
        .cloned()
        .collect();
    if !unknown.is_empty() {
        let known_names: Vec<String> = known.iter().cloned().collect();
        return Err(PromptFault::ToolOrderUnknown {
            names: unknown,
            known: known_names,
        });
    }
    let listed: HashSet<&str> = order.iter().map(String::as_str).collect();
    let mut rest: Vec<ToolSchema> = schemas
        .iter()
        .filter(|schema| !listed.contains(schema.name.as_str()))
        .cloned()
        .collect();
    rest.sort_by(compare_tool_names);
    let mut result: Vec<ToolSchema> = Vec::new();
    for name in order {
        if name == TOOL_ORDER_REST {
            result.extend(rest.iter().cloned());
        } else {
            result.extend(
                schemas
                    .iter()
                    .filter(|schema| &schema.name == name)
                    .cloned(),
            );
        }
    }
    Ok(result)
}
