//! HmrPlugin 的配置（方案 §6.4 / §9.3）。
//!
//! 三个键：`root`（监听根，相对 `base_url` 解析）、`debounce_ms`（收敛窗口，复用 timer 的 debounce）、
//! `ignored`（忽略模式，原样传给注入的 WatchDriver）。默认值：`["."]` / `100` /
//! `["**/node_modules", "**/.git"]`（对齐账本 H1 的 Hmr.Config，H1-B5）。

use cordis_core::{Config, ValidationError};
use serde_json::{Map, Value};

/// HmrPlugin 的配置（API-29；方案 §9.3 的默认值表）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HmrConfig {
    /// 监听根（相对 `base_url` 解析；默认 `["."]`）。
    pub root: Vec<String>,
    /// 收敛窗口毫秒数（默认 100；复用 timer 的 debounce）。
    pub debounce_ms: u32,
    /// 忽略模式（默认 `["**/node_modules", "**/.git"]`；匹配归注入的 WatchDriver）。
    pub ignored: Vec<String>,
}

impl Default for HmrConfig {
    /// 方案 §9.3 / 账本 H1 的默认值：`root = ["."]`、`debounce_ms = 100`、
    /// `ignored = ["**/node_modules", "**/.git"]`。
    fn default() -> Self {
        Self {
            root: vec![".".to_owned()],
            debounce_ms: 100,
            ignored: vec!["**/node_modules".to_owned(), "**/.git".to_owned()],
        }
    }
}

impl Config for HmrConfig {
    /// 从原始配置解析：`null` 当全文缺省；只认对象形状，未知键与类型不符都报校验错误。
    ///
    /// # Errors
    ///
    /// 形状不对、键名未知、字段类型不符时返回校验错误。
    fn validate(raw: &Value) -> Result<Self, ValidationError> {
        if raw.is_null() {
            return Ok(Self::default());
        }
        let Value::Object(map) = raw else {
            return Err(ValidationError::new("hmr config must be an object"));
        };
        let mut config = Self::default();
        for (key, value) in map {
            match key.as_str() {
                "root" => config.root = parse_string_list(value, "root")?,
                "debounce_ms" => config.debounce_ms = parse_debounce(value)?,
                "ignored" => config.ignored = parse_string_list(value, "ignored")?,
                other => {
                    return Err(ValidationError::new(format!(
                        "unknown hmr config key: {other}"
                    )));
                }
            }
        }
        Ok(config)
    }

    /// 把有效配置导出成原始形状（三个键全落）。
    fn to_raw(&self) -> Value {
        let mut map = Map::new();
        map.insert(
            "root".to_owned(),
            Value::Array(self.root.iter().cloned().map(Value::String).collect()),
        );
        map.insert(
            "debounce_ms".to_owned(),
            Value::Number(u64::from(self.debounce_ms).into()),
        );
        map.insert(
            "ignored".to_owned(),
            Value::Array(self.ignored.iter().cloned().map(Value::String).collect()),
        );
        Value::Object(map)
    }
}

fn parse_string_list(value: &Value, key: &str) -> Result<Vec<String>, ValidationError> {
    let Value::Array(items) = value else {
        return Err(ValidationError::new(format!(
            "hmr config: {key} must be an array of strings"
        )));
    };
    items
        .iter()
        .map(|item| match item {
            Value::String(text) => Ok(text.clone()),
            _ => Err(ValidationError::new(format!(
                "hmr config: {key} must be an array of strings"
            ))),
        })
        .collect()
}

fn parse_debounce(value: &Value) -> Result<u32, ValidationError> {
    match value {
        Value::Number(number) => number
            .as_u64()
            .and_then(|ms| u32::try_from(ms).ok())
            .ok_or_else(|| {
                ValidationError::new("hmr config: debounce_ms must be a non-negative integer")
            }),
        _ => Err(ValidationError::new(
            "hmr config: debounce_ms must be a non-negative integer",
        )),
    }
}
