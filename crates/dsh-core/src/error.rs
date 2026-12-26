//! dsh-core 的统一错误类型与错误码表（方案 §6.7）。
//!
//! 错误模型是 **dsh-core 自有**的（D-P1-01-08）：不进内核的 `cordis_core::ErrorCode`。
//! 码是稳定契约（用例按码断言），消息文案可改，但每条都必须回答三个问题（§10.3）：
//! **哪条事件**（类型 + seq 或下标）、**违反哪条规则**、**期望值**（例如缺哪些 seq）。

use std::fmt;

/// dsh-core 的错误码：`session.<reason>`（方案 §6.7 全表；新增码要回 CTO，不在卡里自造）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorCode {
    /// `session.event_envelope`：信封键不在白名单 / 字段类型不对 / `ignorable` 非 `true` /
    /// 核心载荷字段形状不属专门规则的那部分。
    EventEnvelope,
    /// `session.seq_gap`：`seq != 日志下标`、批内不连续。
    SeqGap,
    /// `session.not_json`：载荷不是无损 JSON（含 `data` 载体）。
    NotJson,
    /// `session.surface_metadata`：表面类型无 `surfaceOp`、非表面类型带表面元数据、`surfaceOp` 形状不对。
    SurfaceMetadata,
    /// `session.surface_replace`：replace 的 `startSeq` / `endSeq` 不在表面上、次序颠倒、源事件没覆盖全部被遮蔽节点。
    SurfaceReplace,
    /// `session.surface_head`：节点 0 的系统消息被非 `system/message` 覆盖，或覆盖范围不是一个节点。
    SurfaceHead,
    /// `session.tool_result_rewrite`：`tool/result` 替换改了 `content` 之外的字段。
    ToolResultRewrite,
    /// `session.message_shape`：消息缺 `id`、role 不符、`source` 不合法、`content` 不是数组、`toolCallId` 不匹配。
    MessageShape,
    /// `session.developer_header`：`developer/message` 与 developer role 同进同出、`headerSeq` 与工具新增互为充要、
    /// 工具新增的解析规则。
    DeveloperHeader,
    /// `session.request_header`：`request/header` 的非规范字段（`system` / 空 `tools` / 空 `adapterDefaults` 等）。
    RequestHeader,
    /// `session.tool_result_error`：`tool/result` 带 `error` 但 `message.isError` 不是 `true`。
    ToolResultError,
    /// `session.unknown_event_type`：未知类型且没有 `ignorable`。
    UnknownEventType,
    /// `session.projection_missing`：需要消息投影的事件类型没有注册投影定义。
    ProjectionMissing,
    /// `session.projection_removed`：缓存过它的派生读在定义卸载后拒读。
    ProjectionRemoved,
    /// `session.projection_duplicate`：同一事件类型重复注册投影。
    ProjectionDuplicate,
    /// `session.header_invalid`：header 字段规则（§5.2），含 `seedLength` 出现。
    HeaderInvalid,
    /// `session.inherited_cut`：`isSeeded` 与继承切点不一致 / 切点超界 / 标记不是最后一个。
    InheritedCut,
    /// `session.store_duplicate_id`：store 生命周期：id 已存在。
    StoreDuplicateId,
    /// `session.already_attached`：store 生命周期：会话已在表里。
    AlreadyAttached,
    /// `session.not_live`：store 生命周期：会话不在 store 里（未 enter / 已 detach）。
    NotLive,
    /// `session.already_announced`：store 生命周期：会话已公告过。
    AlreadyAnnounced,
    /// `session.not_announced`：公告完成前 append。
    NotAnnounced,
    /// `session.reentrant_append`：在另一个 append 的发布过程中再 append。
    ReentrantAppend,
    /// `session.data_readonly`：只读数据上 append。
    DataReadonly,
    /// `session.data_unavailable`：本单元内存 provider 不支持的操作（`open` / `fork`）。
    DataUnavailable,
    /// `session.state_unregistered`：状态键未注册。
    StateUnregistered,
    /// `session.state_type_mismatch`：状态键的类型不符。
    StateTypeMismatch,
    /// `session.state_version_conflict`：同一状态键的版本冲突。
    StateVersionConflict,
    /// `session.log_corrupt`：读入的日志整体不合法（表面回放失败等）。
    LogCorrupt,
    /// `session.persistence_not_found`：`open` / `stat` 找不到会话（目录 / 文件不存在）。
    PersistenceNotFound,
    /// `session.persistence_owned`：同进程已有写句柄，或跨进程的文件锁被占（`session.lock`）。
    PersistenceOwned,
    /// `session.persistence_closed`：已关闭的句柄上做任何操作（`close` 自身幂等、不报错）。
    PersistenceClosed,
    /// `session.persistence_io`：读写 / 建目录 / fsync / 截断 / link / 删失败（消息带操作名 + 路径 + 原错）。
    PersistenceIo,
    /// `session.format_unsupported`：世代 > 当前、两种后缀都叫当前世代、`version` ≠ 4、迁移段拒
    /// （已退休形状）、已退休的 `request/header.reason == "fallback"`。
    FormatUnsupported,
    /// `session.cancelled`：取消令牌已触发（取消原语与所有 IO 面共用；reason 在 context）。
    Cancelled,
    /// `session.migration_source_changed`：迁移期间源文件身份变了，或 v3→v4 的父会话子集合变了。
    MigrationSourceChanged,
    /// `session.migration_conflict`：发布时目标世代已存在（另一个进程先发布）。
    MigrationConflict,
}

impl ErrorCode {
    /// 全部码（§6.7 的 37 个 = P1-01 的 29 个 + P1-02 新增的 8 个），供诊断 / 自检用。
    pub const ALL: [ErrorCode; 37] = [
        ErrorCode::EventEnvelope,
        ErrorCode::SeqGap,
        ErrorCode::NotJson,
        ErrorCode::SurfaceMetadata,
        ErrorCode::SurfaceReplace,
        ErrorCode::SurfaceHead,
        ErrorCode::ToolResultRewrite,
        ErrorCode::MessageShape,
        ErrorCode::DeveloperHeader,
        ErrorCode::RequestHeader,
        ErrorCode::ToolResultError,
        ErrorCode::UnknownEventType,
        ErrorCode::ProjectionMissing,
        ErrorCode::ProjectionRemoved,
        ErrorCode::ProjectionDuplicate,
        ErrorCode::HeaderInvalid,
        ErrorCode::InheritedCut,
        ErrorCode::StoreDuplicateId,
        ErrorCode::AlreadyAttached,
        ErrorCode::NotLive,
        ErrorCode::AlreadyAnnounced,
        ErrorCode::NotAnnounced,
        ErrorCode::ReentrantAppend,
        ErrorCode::DataReadonly,
        ErrorCode::DataUnavailable,
        ErrorCode::StateUnregistered,
        ErrorCode::StateTypeMismatch,
        ErrorCode::StateVersionConflict,
        ErrorCode::LogCorrupt,
        ErrorCode::PersistenceNotFound,
        ErrorCode::PersistenceOwned,
        ErrorCode::PersistenceClosed,
        ErrorCode::PersistenceIo,
        ErrorCode::FormatUnsupported,
        ErrorCode::Cancelled,
        ErrorCode::MigrationSourceChanged,
        ErrorCode::MigrationConflict,
    ];

    /// 落盘 / 断言用的稳定字符串（`session.<reason>`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorCode::EventEnvelope => "session.event_envelope",
            ErrorCode::SeqGap => "session.seq_gap",
            ErrorCode::NotJson => "session.not_json",
            ErrorCode::SurfaceMetadata => "session.surface_metadata",
            ErrorCode::SurfaceReplace => "session.surface_replace",
            ErrorCode::SurfaceHead => "session.surface_head",
            ErrorCode::ToolResultRewrite => "session.tool_result_rewrite",
            ErrorCode::MessageShape => "session.message_shape",
            ErrorCode::DeveloperHeader => "session.developer_header",
            ErrorCode::RequestHeader => "session.request_header",
            ErrorCode::ToolResultError => "session.tool_result_error",
            ErrorCode::UnknownEventType => "session.unknown_event_type",
            ErrorCode::ProjectionMissing => "session.projection_missing",
            ErrorCode::ProjectionRemoved => "session.projection_removed",
            ErrorCode::ProjectionDuplicate => "session.projection_duplicate",
            ErrorCode::HeaderInvalid => "session.header_invalid",
            ErrorCode::InheritedCut => "session.inherited_cut",
            ErrorCode::StoreDuplicateId => "session.store_duplicate_id",
            ErrorCode::AlreadyAttached => "session.already_attached",
            ErrorCode::NotLive => "session.not_live",
            ErrorCode::AlreadyAnnounced => "session.already_announced",
            ErrorCode::NotAnnounced => "session.not_announced",
            ErrorCode::ReentrantAppend => "session.reentrant_append",
            ErrorCode::DataReadonly => "session.data_readonly",
            ErrorCode::DataUnavailable => "session.data_unavailable",
            ErrorCode::StateUnregistered => "session.state_unregistered",
            ErrorCode::StateTypeMismatch => "session.state_type_mismatch",
            ErrorCode::StateVersionConflict => "session.state_version_conflict",
            ErrorCode::LogCorrupt => "session.log_corrupt",
            ErrorCode::PersistenceNotFound => "session.persistence_not_found",
            ErrorCode::PersistenceOwned => "session.persistence_owned",
            ErrorCode::PersistenceClosed => "session.persistence_closed",
            ErrorCode::PersistenceIo => "session.persistence_io",
            ErrorCode::FormatUnsupported => "session.format_unsupported",
            ErrorCode::Cancelled => "session.cancelled",
            ErrorCode::MigrationSourceChanged => "session.migration_source_changed",
            ErrorCode::MigrationConflict => "session.migration_conflict",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// dsh-core 的统一错误：稳定码 + 可读消息 + 可选原始错误（`session.log_corrupt` 的 `context`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DshError {
    code: ErrorCode,
    message: String,
    context: Option<Box<DshError>>,
}

impl DshError {
    /// 用码与消息构造。
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        DshError {
            code,
            message: message.into(),
            context: None,
        }
    }

    /// 稳定错误码。
    pub fn code(&self) -> ErrorCode {
        self.code
    }

    /// 可读消息（含事件类型与 seq 或下标；文案允许改，用例只断言片段）。
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 原始错误（`session.log_corrupt` 等带上下文的码）。
    pub fn context(&self) -> Option<&DshError> {
        self.context.as_deref()
    }

    /// 挂上原始错误，保留本层的码与消息。
    #[must_use]
    pub fn with_context(mut self, context: DshError) -> Self {
        self.context = Some(Box::new(context));
        self
    }
}

impl fmt::Display for DshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)?;
        if let Some(context) = &self.context {
            write!(f, " (caused by: {context})")?;
        }
        Ok(())
    }
}

impl std::error::Error for DshError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.context
            .as_deref()
            .map(|err| err as &(dyn std::error::Error + 'static))
    }
}
