//! 本地 store（由调用方指定根目录）、`cordis.lock` 与原子安装 / 失败恢复。
//!
//! 二进制 IO 全部走 [`HostIo`]，内核与 loader 不碰文件系统。安装阶段**不执行插件代码**，
//! 不依赖签名算法或 Wasm 运行时。回滚与激活只使用宿主注入的签名策略，
//! 安装结果不代表已激活。

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::io::{HostIo, StdHostIo};
use crate::manifest::{parse_manifest, Capabilities, Manifest, PACKAGE_FILE};
use crate::version::{check_api_compatibility, ApiRange, HostApiVersion};

/// 包目录内的 manifest 文件名。
pub const MANIFEST_FILE: &str = "manifest.yaml";
/// store 根目录下的锁文件名。
pub const LOCKFILE: &str = "cordis.lock";
const STAGING_DIR: &str = ".staging";

static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

/// 宿主侧验签结论：由宿主验签器（如 `cordis-plugin-distribution`）给出，本 crate 不做签名算法。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignatureInfo {
    /// 是否已用宿主信任根真实验签通过。
    pub verified: bool,
    /// 验证通过的信任根 key id（仅 verified 时为 Some）。
    pub key_id: Option<String>,
}

impl SignatureInfo {
    /// 未验签（本地路径安装或缺省）。
    pub fn unverified() -> Self {
        Self::default()
    }

    /// 已由信任根验证通过。
    pub fn verified(key_id: impl Into<String>) -> Self {
        Self {
            verified: true,
            key_id: Some(key_id.into()),
        }
    }
}

/// 由宿主注入的包签名校验器；manager 不实现签名算法。
pub trait PackageSignatureVerifier: std::fmt::Debug {
    /// 使用调用方信任根校验这份清单；`required` 时拒绝没有签名的包。
    fn verify(
        &self,
        runtime_manifest: &[u8],
        manifest: &Manifest,
        required: bool,
    ) -> Result<SignatureInfo, Error>;
}

/// lockfile 中的一条版本记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionRecord {
    /// 插件自身版本（store 子目录名）。
    pub version: String,
    /// 安装来源（调用方给出的本地路径）。
    pub source: String,
    /// 包目录内的 `.wasm` 文件名。
    pub entry: String,
    /// 产物 sha256 digest。
    pub digest: String,
    /// manifest 声明的宿主 API 兼容范围。
    pub api: String,
    /// 权限请求（未授权）。
    #[serde(default)]
    pub capabilities: Capabilities,
    /// 安装时宿主是否已用信任根验证签名。
    #[serde(default)]
    pub signature_verified: bool,
    /// 验证通过的信任根 key id。
    #[serde(default)]
    pub signed_by: Option<String>,
}

impl VersionRecord {
    /// 解析锁定记录里的宿主插件 API 兼容范围。
    pub fn api_range(&self) -> Result<ApiRange, Error> {
        ApiRange::parse(&self.api)
    }

    /// 从已校验 manifest 与来源路径构造记录。
    pub fn from_manifest(manifest: &Manifest, source: &Path) -> Self {
        Self::from_manifest_with(
            manifest,
            &source.display().to_string(),
            &SignatureInfo::unverified(),
        )
    }

    /// 以来源标签（本地路径或 OCI ref）与验签结论构造记录。
    pub fn from_manifest_with(
        manifest: &Manifest,
        source_label: &str,
        signature: &SignatureInfo,
    ) -> Self {
        Self {
            version: manifest.version.clone(),
            source: source_label.to_owned(),
            entry: manifest.entry.clone(),
            digest: manifest.digest.clone(),
            api: manifest.api.clone(),
            capabilities: manifest.capabilities.clone(),
            signature_verified: signature.verified,
            signed_by: signature.key_id.clone(),
        }
    }
}

/// 一个插件的锁定条目：只留「新 → 旧」一级（与 loader 重装回滚同口径）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockEntry {
    /// 当前锁定版本。
    pub current: VersionRecord,
    /// 上一次锁定的版本（升级后保留、回滚后对调）。
    #[serde(default)]
    pub previous: Option<VersionRecord>,
    /// 声明式启用意图（默认 false = 禁用）；不等于已激活（激活需 #5 运行时）。
    #[serde(default)]
    pub enabled: bool,
}

/// `cordis.lock` 内容。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lockfile {
    /// 按插件名索引的锁定条目。
    #[serde(default)]
    pub plugins: BTreeMap<String, LockEntry>,
}

/// 成功结果：一律 inactive + signature_unverified，避免误报已验签或已激活。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// 插件名。
    pub name: String,
    /// 本次落地/锁定的版本。
    pub version: String,
    /// 命中的产物 digest。
    pub digest: String,
    /// manifest 声明的 API 范围。
    pub api: String,
    /// 权限请求（services，未授权）。
    pub requested_services: Vec<String>,
    /// 宿主已授权的服务（来自 grants.json；无记录即默认拒绝）。
    pub granted_services: Vec<String>,
    /// 显式拒绝的服务（grants.json denied）。
    pub denied_services: Vec<String>,
    /// 既未授权也未拒绝的服务（未确认 → 默认拒绝）。
    pub unconfirmed_services: Vec<String>,
    /// 升级本次新增请求、且尚未授权的服务（grant_review_required 时由 CLI 展示）。
    pub newly_requested_services: Vec<String>,
    /// 升级引入了旧版本未请求过的新权限，需宿主重新确认。
    pub grant_review_required: bool,
    /// 是否已用宿主信任根真实验签通过。
    pub signature_verified: bool,
    /// 验证通过的信任根 key id。
    pub signed_by: Option<String>,
    /// 声明式启用意图（默认 false）；activation 仍需 #5 运行时。
    pub enabled: bool,
    /// true = 安装不激活插件。
    pub inactive: bool,
    /// true = 未做真实验签（与 signature_verified 互补）。
    pub signature_unverified: bool,
}

/// 查询面结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectOutcome {
    /// 插件名。
    pub name: String,
    /// 当前锁定版本。
    pub current: VersionRecord,
    /// 上一版本（如有）。
    pub previous: Option<VersionRecord>,
    /// 已授权服务（grants.json；无记录即默认拒绝）。
    pub granted_services: Vec<String>,
    /// 显式拒绝的服务（grants.json denied）。
    pub denied_services: Vec<String>,
    /// 既未授权也未拒绝的服务（未确认 → 默认拒绝）。
    pub unconfirmed_services: Vec<String>,
    /// 是否已用宿主信任根真实验签通过。
    pub signature_verified: bool,
    /// 验证通过的信任根 key id。
    pub signed_by: Option<String>,
    /// 声明式启用意图（默认 false）；activation 仍需 #5 运行时。
    pub enabled: bool,
    /// true = 未激活。
    pub inactive: bool,
    /// true = 未验签（与 signature_verified 互补）。
    pub signature_unverified: bool,
}

/// 从同一份原始字节解析、校验过身份和摘要的插件包。
/// 签名信任与运行时授权另由宿主策略校验。
#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedPackage {
    /// 从这两份 YAML 解析出的包信息。
    pub manifest: Manifest,
    /// 运行时读取和验签所用的原始清单。
    pub manifest_yaml: Vec<u8>,
    /// 包侧车原始字节。
    pub package_yaml: Vec<u8>,
    /// 由包内摘要约束的组件原始字节。
    pub wasm: Vec<u8>,
}

/// 本地包三元组：`(manifest.yaml, cordis-package.yaml, 产物字节)`。
type PackageBytes = (Vec<u8>, Vec<u8>, Vec<u8>);

/// 尚未写入 store 的切换计划。宿主可以先试运行目标，再提交版本指针。
#[derive(Debug)]
pub struct VersionChange {
    root: PathBuf,
    expected: Lockfile,
    package: VerifiedPackage,
    target: VersionRecord,
    kind: ChangeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChangeKind {
    Upgrade,
    Rollback,
}

impl VersionChange {
    /// 切换前的当前版本。
    pub fn prior(&self) -> &VersionRecord {
        &self.expected.plugins[&self.package.manifest.name].current
    }

    /// 待提交的目标版本。
    pub fn target(&self) -> &VersionRecord {
        &self.target
    }

    /// 经校验的目标包。热换必须使用这些确切字节。
    pub fn package(&self) -> &VerifiedPackage {
        &self.package
    }
}

/// 本地插件 store：根目录由调用方指定，二进制 IO 由调用方注入。
#[derive(Debug)]
pub struct Store {
    pub(crate) root: PathBuf,
    pub(crate) io: Box<dyn HostIo>,
    host_api: HostApiVersion,
    signature_verifier: Option<Box<dyn PackageSignatureVerifier>>,
}

impl Store {
    /// 构造 store；`root` 不得含 `..` 路径段，`host_api` 由调用方注入（不硬编码 `0.2.0`）。
    pub fn new(
        root: PathBuf,
        io: Box<dyn HostIo>,
        host_api: HostApiVersion,
    ) -> Result<Self, Error> {
        if root.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(Error::PathEscape(format!(
                "store 根目录不得含 ..：{}",
                root.display()
            )));
        }
        Ok(Self {
            root,
            io,
            host_api,
            signature_verifier: None,
        })
    }

    /// 使用 [`StdHostIo`] 的便捷构造。
    pub fn with_std_io(root: PathBuf, host_api: HostApiVersion) -> Result<Self, Error> {
        Self::new(root, Box::new(StdHostIo), host_api)
    }

    /// 为运行前及回滚时的重验配置宿主验签器。
    pub fn with_signature_verifier(mut self, verifier: Box<dyn PackageSignatureVerifier>) -> Self {
        self.signature_verifier = Some(verifier);
        self
    }

    /// 调用方指定的 store 根目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 构造时注入的宿主插件 API 版本。
    pub fn host_api(&self) -> &HostApiVersion {
        &self.host_api
    }

    /// 宿主 IO 引用（CLI/doctor 只读探测用）。
    pub fn io_ref(&self) -> &dyn HostIo {
        self.io.as_ref()
    }

    /// 读取 `cordis.lock`；不存在时返回空锁文件。
    pub fn load_lockfile(&self) -> Result<Lockfile, Error> {
        let path = self.root.join(LOCKFILE);
        if !self.io.exists(&path) {
            return Ok(Lockfile::default());
        }
        let bytes = self.io.read(&path)?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| Error::Store(format!("{LOCKFILE} 不是合法 UTF-8")))?;
        serde_yaml::from_str(text).map_err(|e| Error::Store(format!("{LOCKFILE} 解析失败：{e}")))
    }

    /// 写入 `cordis.lock`：先按 `expected` 做比较并写（Stale 拒绝），再写同目录临时文件
    /// 原子替换；写或替换失败都清掉临时文件，不留残留。
    ///
    /// 单写者假设（#6 首期口径）：比较与替换之间没有跨进程文件锁，并发写同一个 store
    /// 的行为未定义；同一时刻只允许一个写入者（宿主进程）持有 store。
    pub fn save_lockfile(&self, expected: Option<&Lockfile>, lock: &Lockfile) -> Result<(), Error> {
        let path = self.root.join(LOCKFILE);
        if let Some(expected) = expected {
            let expected_text = serde_yaml::to_string(expected)
                .map_err(|e| Error::Store(format!("{LOCKFILE} 序列化失败：{e}")))?;
            if self.io.exists(&path) {
                let current = self.io.read(&path)?;
                if current != expected_text.as_bytes() {
                    return Err(Error::Store(format!(
                        "{LOCKFILE} 已被其他写入者修改（Stale），请重读后重试"
                    )));
                }
            } else if !expected.plugins.is_empty() {
                return Err(Error::Store(format!(
                    "{LOCKFILE} 已不存在（Stale），请重读后重试"
                )));
            }
        }
        let text = serde_yaml::to_string(lock)
            .map_err(|e| Error::Store(format!("{LOCKFILE} 序列化失败：{e}")))?;
        let tmp = self
            .root
            .join(format!("{LOCKFILE}.tmp-{}", next_stage_tag()));
        if let Err(e) = self.io.write(&tmp, text.as_bytes()) {
            let _ = self.io.remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = self.io.rename(&tmp, &path) {
            let _ = self.io.remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    /// 原子安装：解析 → 校验 API 与 digest → 暂存 → 复核落盘字节 → 提升 → 登记 lockfile。
    /// 任一步失败都清理暂存并回滚已提升目录，保证 store 与 lockfile 与安装前一致。
    /// 从本地包目录安装（等价于 `install_bytes`，来源标签为路径，签名状态未验签）。
    pub fn install(&self, source_dir: &Path) -> Result<Outcome, Error> {
        let (manifest_bytes, package_bytes, artifact_bytes) = self.read_package(source_dir)?;
        self.install_bytes(
            &source_dir.display().to_string(),
            &manifest_bytes,
            &package_bytes,
            &artifact_bytes,
            SignatureInfo::unverified(),
        )
    }

    /// 从已拉取的字节安装：manifest 与产物在内存中校验（api / digest），再暂存、复核落盘字节、
    /// 原子提升并登记 lockfile。`signature` 由宿主验签器（如 OCI 分发链路）给出并写入 lock。
    pub fn install_bytes(
        &self,
        source_label: &str,
        manifest_yaml: &[u8],
        package_yaml: &[u8],
        artifact_bytes: &[u8],
        signature: SignatureInfo,
    ) -> Result<Outcome, Error> {
        let staged = self.stage_bytes(manifest_yaml, package_yaml, artifact_bytes)?;
        let name = staged.manifest.name.clone();
        let mut lock = match self.load_lockfile() {
            Ok(lock) => lock,
            Err(e) => {
                self.cleanup_staging(&staged.staging);
                self.cleanup_staging_root();
                return Err(e);
            }
        };
        // 大小写不敏感查重：避免 Windows 上 Demo / demo 落成同一目录。
        if let Some(existing) = lock.plugins.keys().find(|k| k.eq_ignore_ascii_case(&name)) {
            self.cleanup_staging(&staged.staging);
            self.cleanup_staging_root();
            return Err(Error::Store(format!(
                "插件名 {name} 与已安装的 {existing} 冲突（含大小写碰撞），请走 upgrade"
            )));
        }
        let promotion = self.promote_staged(&staged, true);
        self.cleanup_staging_root();
        let target = promotion?;
        let expected = lock.clone();
        lock.plugins.insert(
            name.clone(),
            LockEntry {
                current: VersionRecord::from_manifest_with(
                    &staged.manifest,
                    source_label,
                    &signature,
                ),
                previous: None,
                enabled: false,
            },
        );
        if let Err(e) = self.save_lockfile(Some(&expected), &lock) {
            self.rollback_promoted(&target);
            self.cleanup_empty_plugin_dir(&target);
            self.cleanup_staging_root();
            return Err(e);
        }
        self.cleanup_staging_root();
        self.outcome_for(&name, &lock.plugins[&name].current, Vec::new(), false)
    }

    /// 升级：新版本落到并存目录，校验通过后原子切换指针并保留旧版本；失败则旧状态不变。
    /// 从本地包目录升级（等价于 `upgrade_bytes`，来源标签为路径，签名状态未验签）。
    pub fn upgrade(&self, name: &str, source_dir: &Path) -> Result<Outcome, Error> {
        let (manifest_bytes, package_bytes, artifact_bytes) = self.read_package(source_dir)?;
        self.upgrade_bytes(
            name,
            &source_dir.display().to_string(),
            &manifest_bytes,
            &package_bytes,
            &artifact_bytes,
            SignatureInfo::unverified(),
        )
    }

    /// 从已拉取的字节升级。无运行时的调用者可一步提交。
    pub fn upgrade_bytes(
        &self,
        name: &str,
        source_label: &str,
        manifest_yaml: &[u8],
        package_yaml: &[u8],
        artifact_bytes: &[u8],
        signature: SignatureInfo,
    ) -> Result<Outcome, Error> {
        let change = self.prepare_upgrade_bytes(
            name,
            source_label,
            manifest_yaml,
            package_yaml,
            artifact_bytes,
            signature,
        )?;
        self.commit_version_change(change)
    }

    /// 校验升级目标并生成只读的切换计划，此时不暂存文件或改写 lock。
    pub fn prepare_upgrade_bytes(
        &self,
        name: &str,
        source_label: &str,
        manifest_yaml: &[u8],
        package_yaml: &[u8],
        artifact_bytes: &[u8],
        signature: SignatureInfo,
    ) -> Result<VersionChange, Error> {
        let expected = self.load_lockfile()?;
        let old = expected
            .plugins
            .get(name)
            .ok_or_else(|| Error::Store(format!("插件 {name} 未安装")))?;
        let package = self.validate_package(manifest_yaml, package_yaml, artifact_bytes)?;
        if package.manifest.name != name {
            return Err(Error::Manifest(format!(
                "manifest.name = {} 与待升级插件 {name} 不符",
                package.manifest.name
            )));
        }
        if package.manifest.version == old.current.version {
            return Err(Error::Store(format!(
                "插件 {name} 已是版本 {}",
                old.current.version
            )));
        }
        if old.current.signature_verified && !signature.verified {
            return Err(Error::Signature {
                code: "plugin.signature_missing",
                reason: "已验签的安装不能升级为未验签版本".to_owned(),
            });
        }
        self.require_permissions(name, &package.manifest.capabilities)?;
        let target = VersionRecord::from_manifest_with(&package.manifest, source_label, &signature);
        Ok(VersionChange {
            root: self.root.clone(),
            expected,
            package,
            target,
            kind: ChangeKind::Upgrade,
        })
    }

    /// 校验回滚目标的字节、宿主 API、实时授权与签名策略；不改写 lock。
    pub fn prepare_rollback(&self, name: &str) -> Result<VersionChange, Error> {
        let expected = self.load_lockfile()?;
        let entry = expected
            .plugins
            .get(name)
            .ok_or_else(|| Error::Store(format!("插件 {name} 未安装")))?;
        let target = entry
            .previous
            .clone()
            .ok_or_else(|| Error::Store(format!("插件 {name} 没有可回滚的上一版本")))?;
        let package = self.read_locked_package(name, &target)?;
        self.check_activation(&package, &target, entry.current.signature_verified)?;
        Ok(VersionChange {
            root: self.root.clone(),
            expected,
            package,
            target,
            kind: ChangeKind::Rollback,
        })
    }

    /// 读取并校验实际用于激活的包，包含宿主 API、授权与独立的签名判断。
    pub fn read_activation_package(
        &self,
        name: &str,
        record: &VersionRecord,
    ) -> Result<VerifiedPackage, Error> {
        let package = self.read_locked_package(name, record)?;
        self.check_activation(&package, record, false)?;
        Ok(package)
    }

    /// 对拟升级或回滚的内存包执行宿主运行前校验。
    pub fn check_version_activation(&self, change: &VersionChange) -> Result<(), Error> {
        self.check_activation(
            &change.package,
            &change.target,
            change.prior().signature_verified,
        )
    }

    /// 对先前已绑定到本会话的只读包快照重查实时授权和信任。
    /// 宿主恢复旧实例前使用；不从可能已变化的磁盘替换快照字节。
    pub fn check_activation_snapshot(
        &self,
        package: &VerifiedPackage,
        record: &VersionRecord,
    ) -> Result<(), Error> {
        if package.manifest.version != record.version
            || package.manifest.digest != record.digest
            || package.manifest.entry != record.entry
            || package.manifest.api != record.api
            || package.manifest.capabilities != record.capabilities
        {
            return Err(Error::Manifest("运行快照与此前版本记录不一致".to_owned()));
        }
        self.check_activation(package, record, false)
    }

    fn check_activation(
        &self,
        package: &VerifiedPackage,
        record: &VersionRecord,
        require_signed_source: bool,
    ) -> Result<(), Error> {
        check_api_compatibility(&package.manifest.api_range()?, &self.host_api)?;
        let required =
            require_signed_source || record.signature_verified || record.signed_by.is_some();
        let has_signature = package.manifest.signature.is_some();
        let verification = match &self.signature_verifier {
            Some(verifier) => {
                verifier.verify(&package.manifest_yaml, &package.manifest, required)?
            }
            None if !required && !has_signature => SignatureInfo::unverified(),
            None => {
                return Err(Error::Signature {
                    code: if has_signature {
                        "plugin.signature_unknown_key"
                    } else {
                        "plugin.signature_missing"
                    },
                    reason: "需要可由宿主信任根验证的包签名，请配置 --trust-root".to_owned(),
                })
            }
        };
        if (required || has_signature) && !verification.verified {
            return Err(Error::Signature {
                code: "plugin.signature_missing",
                reason: "该包必须使用可信签名".to_owned(),
            });
        }
        if record.signed_by.is_some() && record.signed_by != verification.key_id {
            return Err(Error::Signature {
                code: "plugin.signature_invalid",
                reason: "已验证的签名者与安装记录不一致".to_owned(),
            });
        }
        self.require_permissions(&package.manifest.name, &record.capabilities)
    }

    fn require_permissions(&self, name: &str, caps: &Capabilities) -> Result<(), Error> {
        if !caps.net.is_empty()
            || !caps.fs.is_empty()
            || caps
                .services
                .iter()
                .any(|cap| !crate::is_canonical_capability(cap))
        {
            return Err(Error::Manifest(
                "宿主仅支持 log/timer/effect/event 能力".to_owned(),
            ));
        }
        let grants = self.load_grants()?;
        let granted = grants.granted_for(name);
        let denied = grants.denied_for(name);
        let missing: Vec<String> = caps
            .services
            .iter()
            .filter(|cap| !granted.contains(cap) || denied.contains(cap))
            .cloned()
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(Error::GrantRequired(missing))
        }
    }

    /// 提交已准备的版本切换。仅在 lock 原子写入成功之后才清理滑出历史的旧目录。
    pub fn commit_version_change(&self, change: VersionChange) -> Result<Outcome, Error> {
        if change.root != self.root {
            return Err(Error::Store("切换计划不属于当前 store".to_owned()));
        }
        let name = &change.package.manifest.name;
        let old = &change.expected.plugins[name];
        // 计划可以跨宿主层传递，不能沿用另一会话的 API 或签名策略结论。
        check_api_compatibility(&change.target.api_range()?, &self.host_api)?;
        if change.kind == ChangeKind::Rollback || self.signature_verifier.is_some() {
            self.check_version_activation(&change)?;
        } else {
            self.require_permissions(name, &change.target.capabilities)?;
        }
        let promoted = match change.kind {
            ChangeKind::Upgrade => {
                let staged = self.stage_package(&change.package)?;
                let result = self.promote_staged(&staged, false);
                self.cleanup_staging_root();
                Some(result?)
            }
            ChangeKind::Rollback => {
                // 重新确认将要登记的目录仍是用于本次试运行的精确字节。
                if self.read_locked_package(name, &change.target)? != change.package {
                    return Err(Error::Store("回滚目标在准备后发生变化".to_owned()));
                }
                None
            }
        };
        let mut lock = change.expected.clone();
        lock.plugins.insert(
            name.clone(),
            LockEntry {
                current: change.target.clone(),
                previous: Some(old.current.clone()),
                enabled: old.enabled,
            },
        );
        if let Err(e) = self.save_lockfile(Some(&change.expected), &lock) {
            if let Some(target) = promoted {
                self.rollback_promoted(&target);
            }
            return Err(e);
        }
        if change.kind == ChangeKind::Upgrade {
            if let Some(fell_out) = &old.previous {
                if fell_out.version != change.target.version
                    && fell_out.version != old.current.version
                {
                    if let Ok(orphan) = self.plugin_dir(name, &fell_out.version) {
                        if self.io.exists(&orphan) {
                            let _ = self.io.remove_dir_all(&orphan);
                        }
                    }
                }
            }
        }
        let newly_requested = if change.kind == ChangeKind::Upgrade {
            change
                .target
                .capabilities
                .services
                .iter()
                .filter(|cap| !old.current.capabilities.services.contains(cap))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        self.outcome_for(name, &change.target, newly_requested, old.enabled)
    }

    /// 回滚：全部前置条件通过且目标目录未变化时才切换指针。
    pub fn rollback(&self, name: &str) -> Result<Outcome, Error> {
        self.commit_version_change(self.prepare_rollback(name)?)
    }

    /// 移除：按 lockfile（权威记录）→ grants → 目录的顺序，全部用比较并写摘除该插件的
    /// 记录；任一步失败按已改步骤逆序回滚（lock 与 grants 写回、目录不动），保证失败后
    /// 旧状态不变、不留悬空记录。
    pub fn remove(&self, name: &str) -> Result<(), Error> {
        let old_lock = self.load_lockfile()?;
        if !old_lock.plugins.contains_key(name) {
            return Err(Error::Store(format!("插件 {name} 未安装")));
        }
        validate_segment(name, "插件名")?;
        let old_grants = self.load_grants()?;
        let mut new_lock = old_lock.clone();
        new_lock.plugins.remove(name);
        let mut new_grants = old_grants.clone();
        new_grants.plugins.remove(name);
        new_grants.denied.remove(name);
        let grants_changed =
            old_grants.plugins.contains_key(name) || old_grants.denied.contains_key(name);

        self.save_lockfile(Some(&old_lock), &new_lock)?;
        if grants_changed {
            if let Err(e) = self.save_grants(Some(&old_grants), &new_grants) {
                let _ = self.save_lockfile(Some(&new_lock), &old_lock);
                return Err(e);
            }
        }
        let dir = self.root.join(name);
        if self.io.exists(&dir) {
            if let Err(e) = self.io.remove_dir_all(&dir) {
                let _ = self.save_lockfile(Some(&new_lock), &old_lock);
                if grants_changed {
                    let _ = self.save_grants(Some(&new_grants), &old_grants);
                }
                return Err(e);
            }
        }
        Ok(())
    }

    /// 汇总成功结果：权限请求/已授权分别取自 lock 记录与 grants.json（默认拒绝）。
    ///
    /// 成功路径上 grants 读取失败降级为空（granted=[]），不把已完成的安装/升级报成 Err；
    /// 严格报错的面在 `load_grants` / `inspect` / `doctor`。
    fn outcome_for(
        &self,
        name: &str,
        record: &VersionRecord,
        newly_requested: Vec<String>,
        enabled: bool,
    ) -> Result<Outcome, Error> {
        let requested = record.capabilities.services.clone();
        let (granted_raw, denied_raw) = self
            .load_grants()
            .map(|g| (g.granted_for(name), g.denied_for(name)))
            .unwrap_or_default();
        let granted: Vec<String> = granted_raw
            .iter()
            .filter(|s| requested.contains(s) || crate::grants::is_canonical_capability(s))
            .cloned()
            .collect();
        let denied: Vec<String> = denied_raw
            .iter()
            .filter(|d| {
                (requested.contains(d) || crate::grants::is_canonical_capability(d))
                    && !granted.contains(d)
            })
            .cloned()
            .collect();
        let unconfirmed: Vec<String> = requested
            .iter()
            .filter(|r| !granted.contains(r) && !denied.contains(r))
            .cloned()
            .collect();
        let review = newly_requested
            .iter()
            .any(|svc| !granted.contains(svc) && !denied.contains(svc));
        Ok(Outcome {
            name: name.to_owned(),
            version: record.version.clone(),
            digest: record.digest.clone(),
            api: record.api.clone(),
            requested_services: requested,
            granted_services: granted,
            denied_services: denied,
            unconfirmed_services: unconfirmed,
            newly_requested_services: newly_requested.clone(),
            grant_review_required: review,
            signature_verified: record.signature_verified,
            signed_by: record.signed_by.clone(),
            enabled,
            inactive: true,
            signature_unverified: !record.signature_verified,
        })
    }

    /// 设置声明式启用意图（enable/disable）：比较并写 lockfile；已同值幂等返回 Ok。
    /// 只记录意图，不加载代码、不改变激活状态（激活属 #5 运行时）。
    pub fn set_enabled(&self, name: &str, enabled: bool) -> Result<(), Error> {
        let old_lock = self.load_lockfile()?;
        let entry = old_lock
            .plugins
            .get(name)
            .ok_or_else(|| Error::Store(format!("插件 {name} 未安装")))?;
        if entry.enabled == enabled {
            return Ok(());
        }
        validate_segment(name, "插件名")?;
        let mut new_lock = old_lock.clone();
        if let Some(e) = new_lock.plugins.get_mut(name) {
            e.enabled = enabled;
        }
        self.save_lockfile(Some(&old_lock), &new_lock)
    }

    /// 当前锁定版本的记录（供 grants 状态计算；不存在或 lock 损坏返回 None）。
    pub fn lock_record(&self, name: &str) -> Option<VersionRecord> {
        self.load_lockfile()
            .ok()?
            .plugins
            .get(name)
            .map(|e| e.current.clone())
    }

    /// 查询锁定状态（不含激活/验签/授权断言）。
    pub fn inspect(&self, name: &str) -> Result<InspectOutcome, Error> {
        let lock = self.load_lockfile()?;
        let entry = lock
            .plugins
            .get(name)
            .ok_or_else(|| Error::Store(format!("插件 {name} 未安装")))?;
        let grants = self.load_grants()?;
        let requested = entry.current.capabilities.services.clone();
        let granted_raw = grants.granted_for(name);
        let denied_raw = grants.denied_for(name);
        let granted: Vec<String> = granted_raw
            .iter()
            .filter(|s| requested.contains(s) || crate::grants::is_canonical_capability(s))
            .cloned()
            .collect();
        let denied: Vec<String> = denied_raw
            .iter()
            .filter(|d| {
                (requested.contains(d) || crate::grants::is_canonical_capability(d))
                    && !granted.contains(d)
            })
            .cloned()
            .collect();
        let unconfirmed: Vec<String> = requested
            .iter()
            .filter(|r| !granted.contains(r) && !denied.contains(r))
            .cloned()
            .collect();
        Ok(InspectOutcome {
            name: name.to_owned(),
            current: entry.current.clone(),
            previous: entry.previous.clone(),
            granted_services: granted,
            denied_services: denied,
            unconfirmed_services: unconfirmed,
            signature_verified: entry.current.signature_verified,
            signed_by: entry.current.signed_by.clone(),
            enabled: entry.enabled,
            inactive: true,
            signature_unverified: !entry.current.signature_verified,
        })
    }

    /// 对 store 内某版本目录里的产物做组件接口静态检查（`doctor`/`inspect` 用）。
    pub fn check_locked_component(
        &self,
        name: &str,
        record: &VersionRecord,
    ) -> Result<crate::component::ComponentInterface, Error> {
        let dir = self.plugin_dir(name, &record.version)?;
        let artifact = self.io.read(&dir.join(&record.entry))?;
        crate::component::check_component(&artifact)
    }

    /// 读取并核对同一份包字节与 lock 记录。此步骤不声称验签或授权。
    pub fn read_locked_package(
        &self,
        name: &str,
        record: &VersionRecord,
    ) -> Result<VerifiedPackage, Error> {
        let dir = self.plugin_dir(name, &record.version)?;
        let manifest_yaml = self.io.read(&dir.join(MANIFEST_FILE))?;
        let package_yaml = self.io.read(&dir.join(PACKAGE_FILE))?;
        let manifest = parse_package_metadata(&manifest_yaml, &package_yaml)?;
        if manifest.name != name
            || manifest.version != record.version
            || manifest.digest != record.digest
            || manifest.entry != record.entry
            || manifest.api != record.api
            || manifest.capabilities != record.capabilities
        {
            return Err(Error::Manifest(format!(
                "store 内 {name}@{} 与 lockfile 记录不一致",
                record.version
            )));
        }
        // 路径来自已经解析并校验过的 manifest，而非未经检查的 lock 字符串。
        let wasm = self.io.read(&dir.join(&manifest.entry))?;
        manifest.artifact_digest()?.verify(&wasm)?;
        Ok(VerifiedPackage {
            manifest,
            manifest_yaml,
            package_yaml,
            wasm,
        })
    }

    /// 校验安装的包与 lock 记录一致（doctor/inspect 的结构和摘要检查）。
    pub fn verify_locked_artifact(&self, name: &str, record: &VersionRecord) -> Result<(), Error> {
        self.read_locked_package(name, record).map(|_| ())
    }

    /// 读包 → 校验 → 暂存到 store 的 `.staging` 并复核落盘字节。
    /// 从本地包目录读 manifest 与产物字节（不校验签名，签名由调用方/验签器负责）。
    fn read_package(&self, source_dir: &Path) -> Result<PackageBytes, Error> {
        let manifest_bytes = self.io.read(&source_dir.join(MANIFEST_FILE))?;
        let package_bytes = self.io.read(&source_dir.join(PACKAGE_FILE))?;
        let text = std::str::from_utf8(&manifest_bytes)
            .map_err(|_| Error::Manifest("manifest.yaml 不是合法 UTF-8".to_owned()))?;
        let package_text = std::str::from_utf8(&package_bytes)
            .map_err(|_| Error::Manifest("cordis-package.yaml 不是合法 UTF-8".to_owned()))?;
        let parsed = parse_manifest(text, package_text)?;
        let artifact_bytes = self.io.read(&source_dir.join(&parsed.manifest.entry))?;
        Ok((manifest_bytes, package_bytes, artifact_bytes))
    }

    fn validate_package(
        &self,
        manifest_yaml: &[u8],
        package_yaml: &[u8],
        artifact_bytes: &[u8],
    ) -> Result<VerifiedPackage, Error> {
        let manifest = parse_package_metadata(manifest_yaml, package_yaml)?;
        check_api_compatibility(&manifest.api_range()?, &self.host_api)?;
        manifest.artifact_digest()?.verify(artifact_bytes)?;
        crate::component::check_component(artifact_bytes)?;
        Ok(VerifiedPackage {
            manifest,
            manifest_yaml: manifest_yaml.to_vec(),
            package_yaml: package_yaml.to_vec(),
            wasm: artifact_bytes.to_vec(),
        })
    }

    fn stage_bytes(
        &self,
        manifest_yaml: &[u8],
        package_yaml: &[u8],
        artifact_bytes: &[u8],
    ) -> Result<StagedPackage, Error> {
        let package = self.validate_package(manifest_yaml, package_yaml, artifact_bytes)?;
        self.stage_package(&package)
    }

    /// 暂存后复核全部原始字节，避免落盘成功但保存了与验签材料不同的包。
    fn stage_package(&self, package: &VerifiedPackage) -> Result<StagedPackage, Error> {
        let staging = self.root.join(STAGING_DIR).join(next_stage_tag());
        let result = (|| {
            self.io.create_dir_all(&staging)?;
            let files = [
                (MANIFEST_FILE, &package.manifest_yaml),
                (PACKAGE_FILE, &package.package_yaml),
                (package.manifest.entry.as_str(), &package.wasm),
            ];
            for (name, bytes) in files {
                self.io.write(&staging.join(name), bytes)?;
            }
            for (name, bytes) in files {
                if self.io.read(&staging.join(name))? != *bytes {
                    return Err(Error::WriteFailed(format!("暂存写后复核：{name} 字节不符")));
                }
            }
            Ok(StagedPackage {
                manifest: package.manifest.clone(),
                staging: staging.clone(),
            })
        })();
        if result.is_err() {
            self.cleanup_staging(&staging);
        }
        result
    }

    /// 把暂存目录原子提升为 `<root>/<name>/<version>`。
    ///
    /// `reclaim_orphan = true`（仅 install）：该插件名在 lockfile 里没有记录（查重已通过），
    /// 目标目录却是上次「写锁成功、删目录前崩溃」留下的孤儿，回收后重试；upgrade 不回收，
    /// 同版本目录已存在一律报错。
    fn promote_staged(
        &self,
        staged: &StagedPackage,
        reclaim_orphan: bool,
    ) -> Result<PathBuf, Error> {
        let target = self.plugin_dir(&staged.manifest.name, &staged.manifest.version)?;
        if self.io.exists(&target) {
            if !reclaim_orphan {
                self.cleanup_staging(&staged.staging);
                return Err(Error::Store(format!(
                    "目标目录已存在：{}",
                    target.display()
                )));
            }
            if let Err(error) = self.io.remove_dir_all(&target) {
                self.cleanup_staging(&staged.staging);
                return Err(error);
            }
        }
        if let Err(e) = self
            .io
            .create_dir_all(target.parent().unwrap_or(self.root.as_path()))
        {
            self.cleanup_staging(&staged.staging);
            return Err(e);
        }
        if let Err(e) = self.io.rename(&staged.staging, &target) {
            self.cleanup_staging(&staged.staging);
            return Err(e);
        }
        Ok(target)
    }

    /// 计算并校验 `<root>/<name>/<version>` 的包含性（doctor/CLI 探测共用）。
    pub fn plugin_dir(&self, name: &str, version: &str) -> Result<PathBuf, Error> {
        validate_segment(name, "插件名")?;
        validate_segment(version, "插件版本")?;
        let dir = self.root.join(name).join(version);
        if !dir.starts_with(&self.root) {
            return Err(Error::PathEscape(format!(
                "目标路径越出 store 根：{}",
                dir.display()
            )));
        }
        Ok(dir)
    }

    fn cleanup_staging(&self, path: &Path) {
        let _ = self.io.remove_dir_all(path);
    }

    /// 清掉空的 `.staging` 根目录（install/upgrade 收尾调用，失败忽略）。
    fn cleanup_staging_root(&self) {
        let _ = self.io.remove_dir(&self.root.join(STAGING_DIR));
    }

    /// 清掉 install 回滚后残留的空 `<root>/<name>` 目录（升级场景父目录含旧版本，不得调用）。
    fn cleanup_empty_plugin_dir(&self, target: &Path) {
        if let Some(parent) = target.parent() {
            let _ = self.io.remove_dir(parent);
        }
    }

    fn rollback_promoted(&self, target: &Path) {
        let _ = self.io.remove_dir_all(target);
    }
}

fn parse_package_metadata(manifest_yaml: &[u8], package_yaml: &[u8]) -> Result<Manifest, Error> {
    let runtime = std::str::from_utf8(manifest_yaml)
        .map_err(|_| Error::Manifest(format!("{MANIFEST_FILE} 不是合法 UTF-8")))?;
    let package = std::str::from_utf8(package_yaml)
        .map_err(|_| Error::Manifest(format!("{PACKAGE_FILE} 不是合法 UTF-8")))?;
    Ok(parse_manifest(runtime, package)?.manifest)
}

struct StagedPackage {
    manifest: Manifest,
    staging: PathBuf,
}

/// 校验单个目录段名，阻断 `/`、`\`、`:`、`..`、隐藏文件、尾点/尾空格、白空控制字符与
/// Windows 保留设备名。
pub(crate) fn validate_segment(seg: &str, what: &str) -> Result<(), Error> {
    if seg.is_empty()
        || seg.starts_with('.')
        || seg.ends_with('.')
        || seg.contains("..")
        || seg.contains('/')
        || seg.contains('\\')
        || seg.contains(':')
        || seg.chars().any(|c| c.is_control() || c.is_whitespace())
        || crate::manifest::is_windows_reserved_basename(seg)
    {
        return Err(Error::PathEscape(format!(
            "{what} 不是安全的单个目录名：{seg}"
        )));
    }
    Ok(())
}

pub(crate) fn next_stage_tag() -> String {
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos}-{seq}")
}
