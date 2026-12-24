//! `rscordis` 的 CLI 错误类型、`plugin.*` 码表与退出码映射（M5 方案 §7.3）。
//!
//! - `plugin.*` 是 **CLI 错误码**，不进 `cordis_core::ErrorCode`（D-M5-20）；数据层（`StoreError`）的码
//!   原样转过来（同一个字符串），不重新发明一个码。
//! - 退出码是固定的（§7.3）：0 成功 / 1 用户取消或内部错误 / 2 用法错 / 3 未安装 / 4 校验不通过 /
//!   5 来源不可达或工具不可用 / 6 已落盘但启用失败 / 7 状态冲突 / 8 `doctor` 发现不一致。
//! - 消息里必须带的东西（§7.3 的「消息必须包含」列）由本模块的构造函数兜住，调用方不手拼。

use std::fmt;
use std::time::Duration;

use cordis_plugin_store::StoreError;

// 与数据层共用的那批码：字符串只有一份（store 的 `codes`），这里 re-export，不手抄字面量。
pub use cordis_plugin_store::codes::{
    DIGEST_MISMATCH, ENTRIES_BROKEN, ENTRY_BROKEN, INTERNAL, LOCK_BROKEN, MANIFEST_MISMATCH,
    PACKAGE_INVALID, STORE_MISSING, STORE_ORPHAN, USAGE,
};

/// 参数不合法（§7.3）。消息必须包含「正确用法一行」。
pub const VERSION_REQUIRED: &str = "plugin.version_required";
/// 有名字和版本但找不到来源（§7.3）。消息必须包含「三条来源入口各一行」。
pub const SOURCE_UNRESOLVED: &str = "plugin.source_unresolved";
/// `remove` / `enable` / `disable` 对没装的插件（§7.3）。
pub const NOT_INSTALLED: &str = "plugin.not_installed";
/// `remove <name>@<ver>` 版本不在（§7.3）。
pub const VERSION_NOT_INSTALLED: &str = "plugin.version_not_installed";
/// 插件名撞保留名（§7.3）。
pub const NAME_RESERVED: &str = "plugin.name_reserved";
/// `wkg oci pull` 失败（网络 / 认证 / 404；§7.3）。
pub const SOURCE_UNREACHABLE: &str = "plugin.source_unreachable";
/// 抓索引失败（且无缓存；§7.3）。
pub const INDEX_UNREACHABLE: &str = "plugin.index_unreachable";
/// 索引整份解析不了 / 版本不支持（§7.3）。
pub const INDEX_INVALID: &str = "plugin.index_invalid";
/// `wkg` 不在 PATH（§7.3）。消息必须包含「工具名 + 需要的版本线」。
pub const TOOL_MISSING: &str = "plugin.tool_missing";
/// `wkg` 版本不在支持的线（§7.3）。消息必须包含「实际版本 + 期望线」。
pub const TOOL_VERSION: &str = "plugin.tool_version";
/// 工具非 0 且不属于已知类别（§7.3）。消息必须包含「工具名 + 退出码 + stderr 前 3 行」。
pub const TOOL_FAILED: &str = "plugin.tool_failed";
/// 探针失败（§7.3）。
pub const ACTIVATION_FAILED: &str = "plugin.activation_failed";
/// 探针 30 s 没收敛（§7.3）。消息必须包含「版本 + 超时秒数」。
pub const PROBE_TIMEOUT: &str = "plugin.probe_timeout";
/// 另一个 `rscordis` 持锁 / 同名 entry `id` 行冲突（§7.3）。
pub const STATE_CONFLICT: &str = "plugin.state_conflict";
/// 同 `name@version` 已装但内容不同（§7.3）。
pub const DIGEST_CONFLICT: &str = "plugin.digest_conflict";
/// `vendor.lock` 与 `vendor/` 不一致（§7.3）。
pub const VENDOR_MISMATCH: &str = "plugin.vendor_mismatch";

/// §7.3 码表里全部 `plugin.*` 码（每条一个退出码，见 [`exit_code_for`]）。
pub const ALL_CODES: &[&str] = &[
    USAGE,
    VERSION_REQUIRED,
    SOURCE_UNRESOLVED,
    NOT_INSTALLED,
    VERSION_NOT_INSTALLED,
    DIGEST_MISMATCH,
    MANIFEST_MISMATCH,
    PACKAGE_INVALID,
    NAME_RESERVED,
    SOURCE_UNREACHABLE,
    INDEX_UNREACHABLE,
    INDEX_INVALID,
    TOOL_MISSING,
    TOOL_VERSION,
    TOOL_FAILED,
    ACTIVATION_FAILED,
    PROBE_TIMEOUT,
    STATE_CONFLICT,
    DIGEST_CONFLICT,
    LOCK_BROKEN,
    ENTRIES_BROKEN,
    STORE_MISSING,
    STORE_ORPHAN,
    ENTRY_BROKEN,
    VENDOR_MISMATCH,
    INTERNAL,
];

/// 码 → 退出码（§7.3 的固定表；`wasm.*` 类 M4 码归 4，未知码按内部错误归 1）。
pub fn exit_code_for(code: &str) -> u8 {
    match code {
        USAGE | VERSION_REQUIRED | SOURCE_UNRESOLVED => 2,
        NOT_INSTALLED | VERSION_NOT_INSTALLED => 3,
        DIGEST_MISMATCH | MANIFEST_MISMATCH | PACKAGE_INVALID | NAME_RESERVED => 4,
        SOURCE_UNREACHABLE | INDEX_UNREACHABLE | INDEX_INVALID | TOOL_MISSING | TOOL_VERSION
        | TOOL_FAILED => 5,
        ACTIVATION_FAILED | PROBE_TIMEOUT => 6,
        STATE_CONFLICT | DIGEST_CONFLICT | LOCK_BROKEN | ENTRIES_BROKEN => 7,
        // `plugin.store_missing` 一律 8：§7.3 写「8（`doctor`）/ 解析期失败」，两个入口共用这一档
        // （T4 / T6 沿用；`doctor` 的「有错误级 finding → 8」与解析期失败落到同一个退出码）。
        STORE_MISSING | STORE_ORPHAN | ENTRY_BROKEN | VENDOR_MISMATCH => 8,
        INTERNAL => 1,
        other if other.starts_with("wasm.") => 4,
        _ => 1,
    }
}

/// CLI 错误：稳定码 + 消息；`detail` 是只在 `--verbose` 下给全量的原始输出（§7.3 的转译表）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    code: &'static str,
    message: String,
    detail: Option<String>,
}

impl CliError {
    /// 用码与消息造一个错误（消息里必须带 §7.3「消息必须包含」列的东西，优先用本模块的构造函数）。
    ///
    /// `code` 必须是 [`ALL_CODES`] 里的 `plugin.*` 码或 M4 的 `wasm.*` 码：拼错的码会静默落到退出 1，
    /// 所以在 debug 构建里直接断言住（新码要先回 CTO 改方案、再进 [`ALL_CODES`]）。
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        debug_assert!(
            code.starts_with("wasm.") || ALL_CODES.contains(&code),
            "unknown CLI error code `{code}`: add it to the §7.3 table (ALL_CODES) first"
        );
        Self {
            code,
            message: message.into(),
            detail: None,
        }
    }

    /// 附上只在 `--verbose` 下打印的原始输出（工具完整 stderr、目录清单等）。
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// 稳定可机读的错误码（`plugin.*` / `wasm.*`）。
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// 给人读的消息（带 §7.3 要求的字段）。
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 只在 `--verbose` 下打印的原始输出。
    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    /// 这个错误对应的进程退出码（§7.3 的固定表）。
    pub fn exit_code(&self) -> u8 {
        exit_code_for(self.code)
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for CliError {}

/// 数据层错误原样转成 CLI 错误：码与消息不变，退出码按同一张表。
impl From<StoreError> for CliError {
    fn from(error: StoreError) -> Self {
        CliError::new(error.code(), error.message().to_owned())
    }
}

/// `plugin.usage`（退出 2）：消息里带「正确用法一行」。
pub fn usage_error(usage_line: &str, what: impl AsRef<str>) -> CliError {
    CliError::new(
        USAGE,
        format!("{}\nusage: {usage_line}", what.as_ref().trim_end()),
    )
}

/// `plugin.usage`（退出 2）的「这条命令还没实现」形态：带命令的正确用法一行。
pub fn not_implemented(usage_line: &str, command: &str) -> CliError {
    usage_error(
        usage_line,
        format!("`{command}` is not available yet (command surface skeleton)"),
    )
}

/// `plugin.version_required`（退出 2）：消息必须包含「提示用 `name@version` 或 `--source`」。
pub fn version_required(name: &str) -> CliError {
    CliError::new(
        VERSION_REQUIRED,
        format!(
            "plugin `{name}` needs a version: use `{name}@<version>` (for example `{name}@0.1.0`) \
             or pass a source with `--source <ref|path>`"
        ),
    )
}

/// `plugin.source_unresolved`（退出 2）：消息必须包含「三条来源入口各一行」。
pub fn source_unresolved(name: &str, version: &str) -> CliError {
    CliError::new(
        SOURCE_UNRESOLVED,
        format!(
            "cannot resolve a source for `{name}@{version}`; give one of the three source entries:\n  \
             --source <ref|path>  explicit OCI ref or local path\n  \
             --registry <host>    build the ref from `--registry` or host.yaml's default registry\n  \
             index                configure an index source so `{name}@{version}` resolves from the index"
        ),
    )
}

/// `plugin.source_unreachable`（退出 5）：`--offline` 下需要网络时的形态（§5.7）。
pub fn source_blocked_by_offline(reference: &str) -> CliError {
    CliError::new(
        SOURCE_UNREACHABLE,
        format!(
            "source `{reference}` needs the network but `--offline` is on; \
             offline options: a local file (`--source <path>` or a path spec) or a vendored component (`--vendor`)"
        ),
    )
}

/// `plugin.package_invalid`（退出 4）：`wkg oci pull` 落成的 `.wasm` 不是恰好一个。
///
/// 消息必须包含「期望『恰好一个 `.wasm`』」。
pub fn pull_artifact_count(
    reference: &str,
    dir: &std::path::Path,
    found: &[String],
    detail: Option<String>,
) -> CliError {
    let found_text = if found.is_empty() {
        "none".to_owned()
    } else {
        found.join(", ")
    };
    let error = CliError::new(
        PACKAGE_INVALID,
        format!(
            "wkg oci pull `{reference}` left {} `.wasm` file(s) in {} (found: {found_text}); \
             expected exactly one `.wasm` component",
            found.len(),
            dir.display()
        ),
    );
    match detail {
        Some(detail) => error.with_detail(detail),
        None => error,
    }
}

/// `plugin.tool_missing`（退出 5）：消息必须包含「工具名 + 需要的版本线」。
pub fn tool_missing(version_line: &str, detail: &str) -> CliError {
    CliError::new(
        TOOL_MISSING,
        format!(
            "the `wkg` tool is required (wkg {version_line}) but was not found: set `CORDIS_WKG` \
             to an absolute path or put `wkg` on `PATH`; offline: use `--offline` with a local file \
             or a vendored component"
        ),
    )
    .with_detail(detail.to_owned())
}

/// `plugin.tool_version`（退出 5）：消息必须包含「实际版本 + 期望线」。
pub fn tool_version(actual: &str, version_line: &str) -> CliError {
    CliError::new(
        TOOL_VERSION,
        format!("`wkg` version `{actual}` is not supported; expected wkg {version_line}"),
    )
}

/// `plugin.tool_failed`（退出 5）：消息必须包含「工具名 + 退出码 + stderr 前 3 行」。
///
/// `target` 是失败的那条命令（如 `wkg oci push <ref>`、`wkg --version`），消息里原样出现。
pub fn tool_failed(
    target: &str,
    exit: Option<i32>,
    stderr: &str,
    detail: Option<String>,
) -> CliError {
    let code_text = match exit {
        Some(code) => format!("exit code {code}"),
        None => "no exit code".to_owned(),
    };
    let error = CliError::new(
        TOOL_FAILED,
        format!(
            "`{target}` failed with {code_text}; stderr:\n{}",
            first_lines(stderr, 3)
        ),
    );
    match detail {
        Some(detail) => error.with_detail(detail),
        None => error,
    }
}

/// `plugin.source_unreachable`（退出 5）：消息必须包含「ref + 工具 stderr 前 3 行 + 离线入口提示」。
pub fn pull_failed(
    reference: &str,
    exit: Option<i32>,
    stderr: &str,
    detail: Option<String>,
) -> CliError {
    let code_text = match exit {
        Some(code) => format!("exit code {code}"),
        None => "no exit code".to_owned(),
    };
    let error = CliError::new(
        SOURCE_UNREACHABLE,
        format!(
            "`wkg oci pull {reference}` failed with {code_text}; stderr:\n{}; \
             offline options: a local file (`--source <path>`) or a vendored component (`--vendor`)",
            first_lines(stderr, 3)
        ),
    );
    match detail {
        Some(detail) => error.with_detail(detail),
        None => error,
    }
}

/// 工具超时后的失败消息：`pull` 归 `plugin.source_unreachable`，`push` / 版本检查归 `plugin.tool_failed`。
///
/// 两种归口都按退出码 5（§7.3：来源不可达或工具不可用）；消息写清超时秒数。
pub fn tool_timed_out(
    operation: &str,
    reference: Option<&str>,
    timeout: Duration,
    stderr: &str,
) -> CliError {
    let seconds = format_duration(timeout);
    let target = match reference {
        Some(reference) => format!("`wkg oci {operation} {reference}`"),
        None => format!("`wkg {operation}`"),
    };
    let message = format!(
        "{target} timed out after {seconds}; stderr:\n{}{}",
        first_lines(stderr, 3),
        match operation {
            "pull" => "; offline options: a local file (`--source <path>`) or a vendored component (`--vendor`)",
            _ => "",
        }
    );
    let code = match operation {
        "pull" => SOURCE_UNREACHABLE,
        _ => TOOL_FAILED,
    };
    let error = CliError::new(code, message);
    if stderr.is_empty() {
        error
    } else {
        error.with_detail(stderr.to_owned())
    }
}

/// `plugin.internal`（退出 1）：关停期间收到第二个信号 → 不等关停，立刻退出（§5.5 第 10 步）。
pub fn interrupted() -> CliError {
    CliError::new(
        INTERNAL,
        "a second signal arrived during shutdown; exiting immediately",
    )
}

/// 输出文本的前 `count` 行（非空行也算一行；保持原顺序）。
pub fn first_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.lines().take(count).collect();
    lines.join("\n")
}

/// 超时的可读写法：整秒写 `Ns`，不足一秒写 `Nms`（测试用短超时，消息不写「0s」）。
pub fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds > 0 && duration.subsec_nanos() == 0 {
        format!("{seconds}s")
    } else {
        format!("{}ms", duration.as_millis())
    }
}
