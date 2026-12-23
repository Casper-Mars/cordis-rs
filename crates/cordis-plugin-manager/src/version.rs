//! 三条独立版本轴：
//!
//! - [`PluginVersion`]：`manifest.version`，插件自身的语义化版本，决定 store 目录与 lockfile 钉住；
//! - [`ApiRange`]：`manifest.api`，插件可兼容的**宿主插件 API** 版本范围（如 `>=0.2 <0.3`），
//!   对应 WIT `cordis:plugin@0.2.0` 这条轴；
//! - [`HostApiVersion`]：宿主实际实现的插件 API 版本，只与 [`ApiRange`] 比对。
//!
//! 不与内核库契约版本（`docs/embedding-contract.md` v1.9）、路线图版本（v0.7）或插件自身版本混淆。

use semver::{Version, VersionReq};

use crate::error::Error;

/// 插件自身版本（`manifest.version`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginVersion(pub Version);

/// 插件可兼容的宿主插件 API 版本范围（`manifest.api`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiRange(pub VersionReq);

/// 宿主实际实现的插件 API 版本（WIT 插件 API 轴）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostApiVersion(pub Version);

impl PluginVersion {
    /// 解析插件自身版本；非法则报 [`Error::Version`]。
    pub fn parse(text: &str) -> Result<Self, Error> {
        Version::parse(text)
            .map(Self)
            .map_err(|e| Error::Version(format!("manifest.version = {text} 不是合法 semver：{e}")))
    }
}

impl ApiRange {
    /// 解析插件 API 兼容范围；空串 / 空白 / 非法范围都报 [`Error::Version`]。
    /// 同时接受空格分隔（`>=0.2 <0.3`，文档原口径）与逗号分隔（`>=0.2, <0.3`），
    /// 只在比较器边界补逗号，不改动操作符后的版本语义。
    pub fn parse(text: &str) -> Result<Self, Error> {
        let normalized = normalize_range(text)?;
        VersionReq::parse(&normalized)
            .map(Self)
            .map_err(|e| Error::Version(format!("manifest.api = {text} 不是合法 semver 范围：{e}")))
    }
}

/// 把空格 / 逗号分隔的比较器统一成 `VersionReq` 接受的逗号分隔形式。
/// 首尾逗号与连续逗号都是空比较器，显式拒绝。
fn normalize_range(text: &str) -> Result<String, Error> {
    let trimmed = text.trim();
    if trimmed.starts_with(',') || trimmed.ends_with(',') || trimmed.contains(",,") {
        return Err(Error::Version(format!(
            "manifest.api = {text} 含空比较器（首尾或连续逗号）"
        )));
    }
    let tokens: Vec<&str> = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return Err(Error::Version("manifest.api 不能为空".to_owned()));
    }
    let is_operator = |s: &str| matches!(s, ">" | ">=" | "<" | "<=" | "=" | "~" | "^");
    let mut comparators: Vec<String> = Vec::new();
    let mut idx = 0;
    while idx < tokens.len() {
        let token = tokens[idx];
        if is_operator(token) {
            idx += 1;
            if idx >= tokens.len() || is_operator(tokens[idx]) {
                return Err(Error::Version(format!(
                    "manifest.api = {text} 操作符后缺少版本"
                )));
            }
            comparators.push(format!("{token}{}", tokens[idx]));
        } else {
            comparators.push(token.to_owned());
        }
        idx += 1;
    }
    Ok(comparators.join(","))
}

impl HostApiVersion {
    /// 解析宿主插件 API 版本；非法则报 [`Error::Version`]。
    pub fn parse(text: &str) -> Result<Self, Error> {
        Version::parse(text)
            .map(Self)
            .map_err(|e| Error::Version(format!("宿主插件 API 版本 {text} 不是合法 semver：{e}")))
    }
}

/// 只比对 `manifest.api` 与宿主插件 API 版本；插件自身版本与内核契约版本不参与此判定。
pub fn check_api_compatibility(range: &ApiRange, host: &HostApiVersion) -> Result<(), Error> {
    if range.0.matches(&host.0) {
        Ok(())
    } else {
        Err(Error::ApiIncompatible {
            range: range.0.to_string(),
            host: host.0.to_string(),
        })
    }
}
