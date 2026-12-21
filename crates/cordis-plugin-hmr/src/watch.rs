//! 文件监听的注入口（API-29）：[WatchDriver] / [WatchRequest] / [WatchEvent] / [WatchHandle]，
//! 以及测试与宿主都能用的手控驱动 [ManualWatchDriver]。
//!
//! ## 为什么是注入端口
//!
//! 不变式 6：内核与内核插件不碰文件系统。hmr 不直接拿 notify / fs，监听这件事从注入的
//! [WatchDriver] 来；读配置走 Loader 已注入的那份 FileStore（不在本 crate）。
//!
//! ## 硬约束：sink 只能在内核线程上被调用
//!
//! [WatchDriver::watch] 收的 sink 是 `Rc<dyn Fn(WatchEvent)>`（`!Send`）：实现必须把别的线程上的
//! 事件搬回内核线程再调它（默认实现放 cordis-runtime，见 API-32）。手控驱动在测试线程上直接投递。
//!
//! ## 忽略规则的匹配语义归驱动（U-M3-02），但**只有一份实现**
//!
//! [WatchRequest::ignored] 是通配模式字符串列表，hmr 只把它原样传给驱动；匹配由驱动做。
//! 匹配语义的正文是 [matches_ignore_rules]（也导出给宿主与 T7 的 `StdWatchDriver` 用）：
//! `**` 跨段、`*` 段内通配、`?` 单字符，模式可在路径任意位置起匹配（不锚定前缀），命中目录后
//! 其下内容一并忽略。**[ManualWatchDriver] 与 T7 的 `StdWatchDriver` 必须调这同一个函数** ——
//! 别在驱动里再写第二份匹配正文（两份语义一漂移，`ignored` 的行为就不一致了）。
//!
//! 匹配用两行 DP（段级与字符级都是多项式时间）：模式来自用户配置，回溯式通配在
//! `*a*a*a*…` 这类模式上有指数回溯风险，这里不给它留这个面。
//!
//! ## ignore_initial（AC-11 / H1-B4）
//!
//! `ignore_initial = true` 时，挂上监听前的既有文件不算变更（启动期 0 次重载）。
//! [ManualWatchDriver] 的实现口径：[ManualWatchDriver::seed_existing] 记下「挂监听前已存在的文件」，
//! `watch` 时若 `ignore_initial = true` 就不投它们、为 `false` 则补投一次 Added —— 让这个标志在测试里
//! 有可观察的差异。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// 一次监听的请求（API-29）：监听根、忽略模式、是否忽略既有文件。
///
/// - [WatchRequest::roots]：监听根（目录或文件；绝对路径，相对 base 的解析由 hmr 做完再交进来）；
/// - [WatchRequest::ignored]：忽略模式（通配；语义见模块文档，由驱动实现）；
/// - [WatchRequest::ignore_initial]：挂上监听时已存在的文件不算变更（AC-11）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchRequest {
    /// 监听根。
    pub roots: Vec<PathBuf>,
    /// 忽略模式（驱动解释；hmr 原样传）。
    pub ignored: Vec<String>,
    /// 挂上监听前的既有文件是否忽略（true = 不当作变更）。
    pub ignore_initial: bool,
}

/// 事件的种类（[WatchEvent::kind]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WatchEventKind {
    /// 文件被新增。
    Added,
    /// 文件被修改。
    Changed,
    /// 文件被删除。
    Removed,
}

impl WatchEventKind {
    /// 稳定的小写名字（日志 / 诊断用）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Changed => "changed",
            Self::Removed => "removed",
        }
    }
}

impl fmt::Display for WatchEventKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 一个文件变更事件（API-29）：种类 + 路径。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchEvent {
    /// 事件种类。
    pub kind: WatchEventKind,
    /// 变更的路径（驱动给什么就是什么；hmr 不做 realpath 折叠）。
    pub path: PathBuf,
}

impl WatchEvent {
    /// 造一个事件。
    pub fn new(kind: WatchEventKind, path: impl Into<PathBuf>) -> Self {
        Self {
            kind,
            path: path.into(),
        }
    }

    /// 新增事件。
    pub fn added(path: impl Into<PathBuf>) -> Self {
        Self::new(WatchEventKind::Added, path)
    }

    /// 修改事件。
    pub fn changed(path: impl Into<PathBuf>) -> Self {
        Self::new(WatchEventKind::Changed, path)
    }

    /// 删除事件。
    pub fn removed(path: impl Into<PathBuf>) -> Self {
        Self::new(WatchEventKind::Removed, path)
    }
}

/// 启动监听的失败（[WatchDriver::watch] 的 `Err`）。
///
/// HmrPlugin 把它包成 `hmr.watch` 上抛（就绪前的错误按错误，方案 §8.3 第 2 步）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchError {
    /// 人类可读的原因。
    pub message: String,
}

impl WatchError {
    /// 用一句原因造一个失败。
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// 原因文本。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for WatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for WatchError {}

/// 注入口：文件监听的驱动（API-29；默认实现在 cordis-runtime，测试用 [ManualWatchDriver]）。
pub trait WatchDriver {
    /// 起监听：成功返回句柄，失败返回 [WatchError]（HmrPlugin 以 `hmr.watch` 上抛）。
    ///
    /// sink 只能在内核线程上被调用（见模块文档）。
    ///
    /// # Errors
    ///
    /// 驱动起不来（后端不可用 / 监听根非法）时返回 [WatchError]。
    fn watch(
        &self,
        request: WatchRequest,
        sink: Rc<dyn Fn(WatchEvent)>,
    ) -> Result<Rc<dyn WatchHandle>, WatchError>;
}

/// 一次监听的句柄（API-29）：释放时先关它（H1-B5：cleanup 第一件事是 close）。
pub trait WatchHandle {
    /// 关掉监听（消费句柄；幂等）。
    fn close(self: Rc<Self>);
    /// 是否已经关了。
    fn closed(&self) -> bool;
}

/// 手控监听驱动（测试 / 宿主自测用）：在同一线程上直接投事件，不起任何真实监听。
///
/// - [ManualWatchDriver::emit] 投一个事件（按当前请求的 ignored 过滤；监听已关就不投）；
/// - [ManualWatchDriver::request] 读 hmr 交过来的请求（断言 roots / ignored / ignore_initial）；
/// - [ManualWatchDriver::fail_next] 让下一次 [WatchDriver::watch] 以给定的错误失败（H1-B3 的就绪前错误）；
/// - [ManualWatchDriver::seed_existing] 记一个「挂监听前已存在的文件」（AC-11 的 ignore_initial 语义）。
pub struct ManualWatchDriver {
    inner: Rc<ManualInner>,
}

struct ManualInner {
    state: RefCell<ManualState>,
    fail_next: RefCell<Option<WatchError>>,
    existing: RefCell<Vec<PathBuf>>,
}

#[derive(Default)]
struct ManualState {
    request: Option<WatchRequest>,
    sink: Option<Rc<dyn Fn(WatchEvent)>>,
    closed: Option<Rc<Cell<bool>>>,
}

impl fmt::Debug for ManualWatchDriver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.inner.state.borrow();
        formatter
            .debug_struct("ManualWatchDriver")
            .field("watching", &state.sink.is_some())
            .field("closed", &self.closed())
            .finish()
    }
}

impl Default for ManualWatchDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl ManualWatchDriver {
    /// 造一个手控驱动（还没起监听）。
    pub fn new() -> Self {
        Self {
            inner: Rc::new(ManualInner {
                state: RefCell::new(ManualState::default()),
                fail_next: RefCell::new(None),
                existing: RefCell::new(Vec::new()),
            }),
        }
    }

    /// 让下一次 [WatchDriver::watch] 以这个错误失败（只生效一次）。
    pub fn fail_next(&self, error: WatchError) {
        *self.inner.fail_next.borrow_mut() = Some(error);
    }

    /// 记一个「挂监听前已存在的文件」（见模块文档的 ignore_initial 口径）。
    pub fn seed_existing(&self, path: impl Into<PathBuf>) {
        self.inner.existing.borrow_mut().push(path.into());
    }

    /// hmr 交过来的请求（还没起监听是 `None`）。
    pub fn request(&self) -> Option<WatchRequest> {
        self.inner.state.borrow().request.clone()
    }

    /// 监听句柄是否已经关了（还没起监听算「已关」）。
    pub fn closed(&self) -> bool {
        let state = self.inner.state.borrow();
        match &state.closed {
            Some(flag) => flag.get(),
            None => true,
        }
    }

    /// 投一个事件：过了忽略规则且监听还开着就交给 sink，返回 `true`；被忽略 / 没人听 / 已关返回 `false`。
    ///
    /// 不按 roots 过滤（手控驱动只模拟「事件到达」这一半；roots 断言走 [ManualWatchDriver::request]）。
    pub fn emit(&self, event: WatchEvent) -> bool {
        let (sink, ignored) = {
            let state = self.inner.state.borrow();
            let Some(flag) = &state.closed else {
                return false;
            };
            if flag.get() {
                return false;
            }
            let Some(request) = &state.request else {
                return false;
            };
            let Some(sink) = &state.sink else {
                return false;
            };
            (sink.clone(), request.ignored.clone())
        };
        if matches_ignore_rules(&event.path, &ignored) {
            return false;
        }
        sink(event);
        true
    }

    /// 投一个修改事件（[ManualWatchDriver::emit] 的简写）。
    pub fn emit_changed(&self, path: impl Into<PathBuf>) -> bool {
        self.emit(WatchEvent::changed(path))
    }
}

impl WatchDriver for ManualWatchDriver {
    fn watch(
        &self,
        request: WatchRequest,
        sink: Rc<dyn Fn(WatchEvent)>,
    ) -> Result<Rc<dyn WatchHandle>, WatchError> {
        if let Some(error) = self.inner.fail_next.borrow_mut().take() {
            return Err(error);
        }
        let closed = Rc::new(Cell::new(false));
        let existing = self.inner.existing.borrow().clone();
        {
            let mut state = self.inner.state.borrow_mut();
            state.request = Some(request.clone());
            state.sink = Some(sink.clone());
            state.closed = Some(closed.clone());
        }
        // 挂监听前的既有文件：ignore_initial = true 不当作变更；false 补投一次 Added。
        if !request.ignore_initial {
            for path in existing {
                if !matches_ignore_rules(&path, &request.ignored) {
                    sink(WatchEvent::added(path));
                }
            }
        }
        Ok(Rc::new(ManualWatchHandle { closed }))
    }
}

struct ManualWatchHandle {
    closed: Rc<Cell<bool>>,
}

impl fmt::Debug for ManualWatchHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManualWatchHandle")
            .field("closed", &self.closed.get())
            .finish()
    }
}

impl WatchHandle for ManualWatchHandle {
    fn close(self: Rc<Self>) {
        self.closed.set(true);
    }

    fn closed(&self) -> bool {
        self.closed.get()
    }
}

/// 路径是否命中忽略模式（U-M3-02 的匹配语义正文，**一份实现**）。
///
/// 语义：`**` 跨段、`*` 段内通配、`?` 单字符；模式可在路径任意位置起匹配（不按前缀 `/` 锚定），
/// 命中一个目录后它下面的内容一并忽略（前缀语义）。[ManualWatchDriver] 与 T7 的
/// `StdWatchDriver` 都调这一份，别另写第二份匹配正文。
///
/// 复杂度：段级与字符级都用 DP（多项式），模式来自用户配置，不留回溯式通配的指数面。
pub fn matches_ignore_rules(path: &Path, ignored: &[String]) -> bool {
    let parts: Vec<String> = path
        .components()
        .filter_map(|component| component.as_os_str().to_str().map(str::to_owned))
        .collect();
    ignored.iter().any(|pattern| glob_match(pattern, &parts))
}

fn glob_match(pattern: &str, parts: &[String]) -> bool {
    let segments: Vec<&str> = pattern
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.is_empty() {
        return false;
    }
    // 模式可以在路径的任意一段起匹配（不锚定前缀）。
    (0..parts.len()).any(|start| segments_match(&segments, &parts[start..]))
}

/// 段级 DP：`dp[i][j]` = 模式前 `i` 段能匹配路径前 `j` 段。
///
/// - `**` 可以吃零段或多段；
/// - 其它段逐段比（[component_match]）；
/// - **模式吃完即命中**（前缀语义）：任意 `j` 可达都算命中 —— 后面的段都在被忽略的路径之下。
///
/// 复杂度 O(模式段数 × 路径段数²)（外层对起点各跑一次 DP）；模式段数与路径段数都是配置 / 路径量级。
fn segments_match(pattern: &[&str], parts: &[String]) -> bool {
    let p = pattern.len();
    let m = parts.len();
    let mut dp = vec![vec![false; m + 1]; p + 1];
    dp[0][0] = true;
    for i in 1..=p {
        if pattern[i - 1] == "**" {
            for j in 0..=m {
                // `**` 吃零段（保留上一行）……
                if dp[i - 1][j] {
                    dp[i][j] = true;
                }
                // ……或再吃一段（同一行往右推）。
                if j > 0 && dp[i][j - 1] {
                    dp[i][j] = true;
                }
            }
        } else {
            for j in 1..=m {
                if dp[i - 1][j - 1] && component_match(pattern[i - 1], &parts[j - 1]) {
                    dp[i][j] = true;
                }
            }
        }
    }
    dp[p].iter().any(|hit| *hit)
}

/// 单段通配：`*` 匹配任意字符序列、`?` 匹配一个字符，其余按字面比（两行 DP，无回溯）。
fn component_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    // dp[j] = 模式前 i 个字符能匹配文本前 j 个字符
    let mut dp = vec![false; text.len() + 1];
    dp[0] = true;
    for &ch in &pattern {
        let mut next = vec![false; text.len() + 1];
        match ch {
            '*' => {
                // 吃零个字符（dp[j]）或再吃一个（next[j-1]）
                next[0] = dp[0];
                for j in 1..=text.len() {
                    next[j] = dp[j] || next[j - 1];
                }
            }
            '?' => {
                next[1..].copy_from_slice(&dp[..text.len()]);
            }
            literal => {
                for j in 1..=text.len() {
                    next[j] = dp[j - 1] && text[j - 1] == literal;
                }
            }
        }
        dp = next;
    }
    dp[text.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ignored(path: &str, patterns: &[&str]) -> bool {
        let patterns: Vec<String> = patterns.iter().map(|p| (*p).to_owned()).collect();
        matches_ignore_rules(Path::new(path), &patterns)
    }

    #[test]
    fn ignore_rules_match_nested_directories_and_wildcards() {
        assert!(ignored("/proj/node_modules/pkg/x.js", &["**/node_modules"]));
        assert!(ignored("/proj/.git/config", &["**/.git"]));
        assert!(ignored("src/a.ts", &["src/*.ts"]));
        assert!(ignored("/proj/src/a1.ts", &["src/a?.ts"]));
        assert!(!ignored("/proj/src/a.ts", &["**/node_modules"]));
        assert!(!ignored("/proj/rows/b.js", &["**/node_modules", "**/.git"]));
        assert!(!ignored("/proj/rows/b.js", &[]));
    }

    #[test]
    fn pathological_wildcards_do_not_backtrack_exponentially() {
        // 回溯式实现在这个输入上要跑几万年；DP 是毫秒级。
        let pattern = "*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*b";
        let text = "a".repeat(40);
        assert!(!component_match(pattern, &text));
        assert!(!ignored(
            &format!("/proj/{}", "a".repeat(40)),
            &[&format!("**/{pattern}")]
        ));
        // 段级 `**` 连写也不回溯。
        assert!(ignored("/proj/a/b/c", &["**/**/**/c"]));
    }
}
