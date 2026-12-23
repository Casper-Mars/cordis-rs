//! `grants.json`：宿主授权记录（默认拒绝）。
//!
//! manifest 的 `capabilities` 是**请求**，`grants.json` 是**授权**；本 crate 只提供结构化
//! 读写与默认拒绝语义，真正的授权动作属宿主的用户确认流程（[`Store::record_grants`](crate::Store::record_grants) 供
//! 宿主确认后落记录）。无记录即未授权，不得宣称已授权或已激活。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::store::validate_segment;

/// store 根目录下的授权记录文件名。
pub const GRANTS_FILE: &str = "grants.json";

/// 授权记录：插件名 → 已授权 / 显式拒绝的服务名列表（net/fs 首期一律默认拒绝）。
///
/// 语义（声明式记录，不是运行时授权执行）：
/// - 请求来自 lockfile 里当前版本的 `capabilities.services`；
/// - `plugins` 是显式确认授权的服务；`denied` 是显式拒绝的服务；
/// - 既未授权也未拒绝的请求 = **未确认**，按默认拒绝处理；
/// - 升级新增的服务不会自动进入 `plugins`，必须显式 `grant` 才生效。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grants {
    /// 按插件名索引的已授权服务。
    #[serde(default)]
    pub plugins: BTreeMap<String, Vec<String>>,
    /// 按插件名索引的显式拒绝服务。
    #[serde(default)]
    pub denied: BTreeMap<String, Vec<String>>,
}

/// 单个插件当前的权限确认状态（全部按当前版本请求的服务对齐）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrantsStatus {
    /// manifest 请求的服务（当前锁定版本）。
    pub requested: Vec<String>,
    /// 显式确认授权。
    pub granted: Vec<String>,
    /// 显式拒绝。
    pub denied: Vec<String>,
    /// 既未授权也未拒绝（默认拒绝，待确认）。
    pub unconfirmed: Vec<String>,
}

impl Grants {
    /// 某插件的已授权服务；无记录即空（默认拒绝）。
    pub fn granted_for(&self, name: &str) -> Vec<String> {
        self.plugins.get(name).cloned().unwrap_or_default()
    }

    /// 某插件的显式拒绝服务。
    pub fn denied_for(&self, name: &str) -> Vec<String> {
        self.denied.get(name).cloned().unwrap_or_default()
    }
}

/// 上游 M4 v1.1 的闭集能力词（运行时授权单位）。
pub const CANONICAL_CAPABILITIES: [&str; 4] = ["log", "timer", "effect", "event"];

/// 是否 canonical capability 词。
pub fn is_canonical_capability(word: &str) -> bool {
    CANONICAL_CAPABILITIES.contains(&word)
}

fn normalize(services: &[String], requested: &[String]) -> Vec<String> {
    // 当前版本请求的服务 + canonical 能力词（支持在升级前预授权新增能力；其它未知服务不入账）。
    requested
        .iter()
        .filter(|r| services.iter().any(|s| s == *r))
        .chain(
            services
                .iter()
                .filter(|s| is_canonical_capability(s) && !requested.iter().any(|r| r == *s)),
        )
        .cloned()
        .collect()
}

impl crate::store::Store {
    /// 读取 `grants.json`；不存在时返回空授权（默认拒绝）。
    pub fn load_grants(&self) -> Result<Grants, Error> {
        let path = self.root.join(GRANTS_FILE);
        if !self.io.exists(&path) {
            return Ok(Grants::default());
        }
        let bytes = self.io.read(&path)?;
        serde_json::from_slice(&bytes)
            .map_err(|e| Error::Store(format!("{GRANTS_FILE} 解析失败：{e}")))
    }

    /// 写入 `grants.json`：比较并写（Stale 拒绝）+ 临时文件原子替换，单写者口径同
    /// `save_lockfile`。比较是**字节级**的：期望值按写入同款序列化（`serde_json::to_vec_pretty`）
    /// 与盘上字节逐字节比对，外部改动（哪怕语义等价）都会 Stale 拒绝。
    /// 写入面只有宿主确认后的 [`Store::record_grants`](crate::Store::record_grants)；其余调用方只读。
    pub fn save_grants(&self, expected: Option<&Grants>, grants: &Grants) -> Result<(), Error> {
        let path = self.root.join(GRANTS_FILE);
        if let Some(expected) = expected {
            let expected_bytes = serde_json::to_vec_pretty(expected)
                .map_err(|e| Error::Store(format!("{GRANTS_FILE} 序列化失败：{e}")))?;
            if self.io.exists(&path) {
                let current = self.io.read(&path)?;
                if current != expected_bytes {
                    return Err(Error::Store(format!(
                        "{GRANTS_FILE} 已被其他写入者修改（Stale），请重读后重试"
                    )));
                }
            } else if !expected.plugins.is_empty() {
                return Err(Error::Store(format!(
                    "{GRANTS_FILE} 已不存在（Stale），请重读后重试"
                )));
            }
        }
        let bytes = serde_json::to_vec_pretty(grants)
            .map_err(|e| Error::Store(format!("{GRANTS_FILE} 序列化失败：{e}")))?;
        let tmp = self.root.join(format!("{GRANTS_FILE}.tmp-{}", stage_tag()));
        if let Err(e) = self.io.write(&tmp, &bytes) {
            let _ = self.io.remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = self.io.rename(&tmp, &path) {
            let _ = self.io.remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    /// 宿主用户确认后落授权记录（本 crate 不发起授权动作）。
    pub fn record_grants(&self, name: &str, services: Vec<String>) -> Result<Grants, Error> {
        validate_segment(name, "插件名")?;
        let old = self.load_grants()?;
        let mut new = old.clone();
        new.plugins.insert(name.to_owned(), services);
        self.save_grants(Some(&old), &new)?;
        Ok(new)
    }
}

impl crate::store::Store {
    /// 当前版本的权限确认状态：按 lockfile 里请求的 services 对齐 granted / denied，其余为未确认。
    pub fn grants_status(&self, name: &str) -> Result<GrantsStatus, Error> {
        let record = self
            .lock_record(name)
            .ok_or_else(|| Error::Grant(format!("插件 {name} 未安装")))?;
        let requested = record.capabilities.services.clone();
        let grants = self.load_grants()?;
        // 授权/拒绝展示：请求集合 + canonical 能力词（升级前预授权/预拒绝的新增能力也可见）。
        let granted: Vec<String> = grants
            .granted_for(name)
            .into_iter()
            .filter(|s| requested.contains(s) || is_canonical_capability(s))
            .collect();
        let denied_raw = grants.denied_for(name);
        let denied: Vec<String> = denied_raw
            .iter()
            .filter(|d| {
                (requested.contains(d) || is_canonical_capability(d)) && !granted.contains(d)
            })
            .cloned()
            .collect();
        let unconfirmed: Vec<String> = requested
            .iter()
            .filter(|r| !granted.contains(r) && !denied.contains(r))
            .cloned()
            .collect();
        Ok(GrantsStatus {
            requested,
            granted,
            denied,
            unconfirmed,
        })
    }

    /// 显式确认授权：`services` 必须都是当前版本请求的服务（否则 `plugin.grant_invalid`）。
    /// 只写声明式记录（CAS + 临时文件原子替换）；不改变运行时状态、不宣称激活。
    pub fn grant(&self, name: &str, services: &[String]) -> Result<GrantsStatus, Error> {
        let status = self.grants_status(name)?;
        validate_grant_services(name, services, &status.requested)?;
        let old = self.load_grants()?;
        let mut new = old.clone();
        let mut granted = status.granted.clone();
        for s in services {
            if !granted.contains(s) {
                granted.push(s.clone());
            }
        }
        let granted = normalize(&granted, &status.requested);
        let denied: Vec<String> = status
            .denied
            .iter()
            .filter(|d| !granted.contains(d))
            .cloned()
            .collect();
        if granted.is_empty() {
            new.plugins.remove(name);
        } else {
            new.plugins.insert(name.to_owned(), granted);
        }
        if denied.is_empty() {
            new.denied.remove(name);
        } else {
            new.denied.insert(name.to_owned(), denied);
        }
        self.save_grants(Some(&old), &new)?;
        self.grants_status(name)
    }

    /// 显式拒绝：把服务记为 denied 并从 granted 移除（未确认者保持默认拒绝）。
    pub fn deny(&self, name: &str, services: &[String]) -> Result<GrantsStatus, Error> {
        let status = self.grants_status(name)?;
        validate_grant_services(name, services, &status.requested)?;
        let old = self.load_grants()?;
        let mut new = old.clone();
        let granted: Vec<String> = status
            .granted
            .iter()
            .filter(|g| !services.contains(g))
            .cloned()
            .collect();
        let mut denied = status.denied.clone();
        for s in services {
            if !denied.contains(s) {
                denied.push(s.clone());
            }
        }
        let denied = normalize(&denied, &status.requested);
        if granted.is_empty() {
            new.plugins.remove(name);
        } else {
            new.plugins.insert(name.to_owned(), granted);
        }
        if denied.is_empty() {
            new.denied.remove(name);
        } else {
            new.denied.insert(name.to_owned(), denied);
        }
        self.save_grants(Some(&old), &new)?;
        self.grants_status(name)
    }

    /// 撤销授权：把服务从 granted 移除（回到未确认 → 默认拒绝）；不写入 denied。
    pub fn revoke(&self, name: &str, services: &[String]) -> Result<GrantsStatus, Error> {
        let status = self.grants_status(name)?;
        validate_grant_services(name, services, &status.requested)?;
        let old = self.load_grants()?;
        let mut new = old.clone();
        let granted: Vec<String> = status
            .granted
            .iter()
            .filter(|g| !services.contains(g))
            .cloned()
            .collect();
        if granted.is_empty() {
            new.plugins.remove(name);
        } else {
            new.plugins.insert(name.to_owned(), granted);
        }
        self.save_grants(Some(&old), &new)?;
        self.grants_status(name)
    }
}

fn validate_grant_services(
    name: &str,
    services: &[String],
    requested: &[String],
) -> Result<(), Error> {
    if services.is_empty() {
        return Err(Error::Grant("至少指定一个服务".to_owned()));
    }
    for s in services {
        if !requested.iter().any(|r| r == s) && !is_canonical_capability(s) {
            return Err(Error::Grant(format!(
                "插件 {name} 未请求服务 {s}，且不是 canonical 能力词（log/timer/effect/event；请求集合：[{}]）",
                requested.join(", ")
            )));
        }
    }
    Ok(())
}

fn stage_tag() -> String {
    crate::store::next_stage_tag()
}
