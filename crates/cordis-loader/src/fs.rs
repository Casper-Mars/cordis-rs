//! 文件访问注入接缝（API-21，设计 §1.3.2 / §6.6）。
//!
//! [`FileStore`] 是 loader 唯一碰文件的方式：读整文件为文本（[`FileStore::read`]）、读整文件为
//! 原始字节（[`FileStore::read_bytes`]，M4 的加性方法，带缺省实现）与写整文件
//! （[`FileStore::write`]，带 `expected` 的原子比较并写）。原子替换与临时文件策略由宿主实现在
//! `write` 内部保证，重试策略不进接口（接口三个方法，其中一个有缺省实现）。
//!
//! 默认实现是 `cordis_runtime::StdFileStore`；测试与构造分支用本模块的 [`MemoryFileStore`]。

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

/// 一次写操作的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    /// 已写入：`expected` 为空（无条件写），或磁盘内容与 `expected` 相符。
    Written,
    /// 磁盘内容与 `expected` 不符（或文件不存在）：没有写，文件保持原样。
    Stale,
}

/// 文件访问失败的原因。
///
/// 三形态只给宿主可读的语义，不暴露 `std::io::Error` 的形态：实现把底层错误归一到这里，
/// loader 按 [`FileError::PermissionDenied`]（保留 journal + warn）与其它失败区别处理。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileError {
    /// 文件不存在（对 `write` 的 `expected=None` 不成立：那时是新建）。
    NotFound,
    /// 没有读 / 写权限（含目标被标成只读）。
    PermissionDenied,
    /// 其它失败，附一段宿主可读的原因（不保证文案稳定）。
    Other(String),
}

impl fmt::Display for FileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => formatter.write_str("file not found"),
            Self::PermissionDenied => formatter.write_str("permission denied"),
            Self::Other(reason) => formatter.write_str(reason),
        }
    }
}

impl std::error::Error for FileError {}

/// 文件访问接口：loader 唯一碰文件的方式（不变式 6）。
///
/// 方法数固定为 3：文本读 [`FileStore::read`]、写 [`FileStore::write`] 与**带缺省实现**的字节读
/// [`FileStore::read_bytes`]（M4 的加性方法）；原子替换、临时文件与重试策略都不进接口
/// （设计 §1.3.2 的退出条件）。
/// 宿主构造 Loader 插件时注入 `Rc<dyn FileStore>`。
pub trait FileStore {
    /// 读整个文件为 UTF-8 文本；文件不存在回 [`FileError::NotFound`]。
    fn read(&self, path: &Path) -> Result<String, FileError>;

    /// 写整个文件（原子替换由实现保证）。
    ///
    /// - `expected = Some(text)`：原子比较并写。仅当文件当前内容仍等于 `text` 时写入并回
    ///   [`WriteOutcome::Written`]；内容不同**或文件不存在**时不写，回 [`WriteOutcome::Stale`]。
    /// - `expected = None`：无条件写（文件不存在则新建）。
    ///
    /// **优先序**：`Stale` 先于 `PermissionDenied` / `NotFound` / `Other` —— `expected` 不符时压根不
    /// 写文件，目标只读与否无关（那是「别人改了文件」的冲突，不是「没权限」）；`expected` 相符
    /// （或为 `None`）之后才轮到权限与其它 IO 失败。
    ///
    /// 失败（[`FileError`]）时目标文件保持写之前的内容，不留半截文件。
    fn write(
        &self,
        path: &Path,
        content: &str,
        expected: Option<&str>,
    ) -> Result<WriteOutcome, FileError>;

    /// 读整个文件为**原始字节**（M4；D-M4-08 / 方案 §6.1、§9.1）：组件产物（`.wasm`）读不了文本，又不想
    /// 另起第二条文件接缝，所以在同一条接缝上加一个方法。
    ///
    /// **缺省实现 = [`FileStore::read`] 的 UTF-8 字节**（`read(path).map(String::into_bytes)`）：既有实现
    /// 一个字不改也能编、也能用在这一条上（读文本文件得到的字节与 `read` 一致）。要真读非文本内容的
    /// 实现（`StdFileStore` / `MemoryFileStore`）覆盖它。
    ///
    /// 失败面与 [`FileStore::read`] 同形：文件不存在回 [`FileError::NotFound`]；读不到回
    /// [`FileError::PermissionDenied`] / [`FileError::Other`]；缺省实现把 `read` 的失败原样上抛
    /// （含「内容不是合法 UTF-8」那一支）。`read` / `write` 的语义一个字不改。
    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, FileError> {
        self.read(path).map(String::into_bytes)
    }
}

/// 内存文件存储：测试与给 include / journal 的实现构造分支用的 [`FileStore`] 实现。
///
/// 内容只存在内存里；路径按 [`Path`] 原样当键，不解析相对路径。可按需配置五件事：
///
/// - **下一次写失败**：[`MemoryFileStore::fail_next_write`]（一次性，消费后自动清除，不改文件内容）；
/// - **下一次读失败**：[`MemoryFileStore::fail_next_read`]（一次性，消费后自动清除；优先于正常读，
///   即使文件存在也回配置的错；`read` 与 `read_bytes` 共用这一条）；
/// - **内容被外部改**：[`MemoryFileStore::set_file`] 直接改内容（绕过 `expected` 检查，模拟别的进程写了文件）；
/// - **二进制条目**：[`MemoryFileStore::set_file_bytes`]（M4）存一段原始字节（可以不是合法 UTF-8），
///   [`FileStore::read_bytes`] 原样读回；内容不是合法 UTF-8 时 `read` 回 [`FileError::Other`]
///   （与 `StdFileStore::read` 同口径）。文本与字节条目同一个表：一个路径一份内容，后写的整条替换前者；
/// - **只读**：[`MemoryFileStore::set_read_only`]（写回 [`FileError::PermissionDenied`]，读不受影响；
///   `expected` 不符的 `Stale` 先于只读判断，与 [`FileStore::write`] 的优先序一致）。
#[derive(Debug, Default)]
pub struct MemoryFileStore {
    files: RefCell<BTreeMap<PathBuf, Entry>>,
    read_only: RefCell<BTreeSet<PathBuf>>,
    next_write_error: RefCell<Option<FileError>>,
    next_read_error: RefCell<Option<FileError>>,
}

/// 存储里的一个条目：`write` / `set_file` 落的文本，或 `set_file_bytes` 落的原始字节（M4）。
///
/// 两种条目同一个表：一个路径一份内容（后写的整条替换前者），`read` 读文本面、`read_bytes` 读字节面。
#[derive(Debug, Clone)]
enum Entry {
    /// 文本条目（合法 UTF-8）。
    Text(String),
    /// 原始字节条目（可以不是合法 UTF-8）。
    Bytes(Vec<u8>),
}

impl MemoryFileStore {
    /// 建一个空的存储。
    pub fn new() -> Self {
        Self::default()
    }

    /// 直接设置文件内容，不经过 `write` 的 `expected` 检查。
    ///
    /// 用于预置文件，或模拟外部进程改了（或新建了）文件：之后带旧内容 `expected` 的写会回
    /// [`WriteOutcome::Stale`]。
    pub fn set_file(&self, path: impl Into<PathBuf>, content: impl Into<String>) {
        self.files
            .borrow_mut()
            .insert(path.into(), Entry::Text(content.into()));
    }

    /// 直接设置一个**二进制条目**（M4）：存一段原始字节，不经过 `write` 的 `expected` 检查。
    ///
    /// 用来预置组件产物那类读不了文本的内容：[`FileStore::read_bytes`] 原样读回；内容不是合法 UTF-8 时
    /// [`FileStore::read`] 回 [`FileError::Other`]（与 `StdFileStore::read` 同口径）。
    /// 同一个路径下旧内容被整条替换（文本与字节条目同一个表）。
    pub fn set_file_bytes(&self, path: impl Into<PathBuf>, content: impl Into<Vec<u8>>) {
        self.files
            .borrow_mut()
            .insert(path.into(), Entry::Bytes(content.into()));
    }

    /// 查看当前内容（测试断言用，不经过 `read` 的错误路径）：不存在回 `None`。
    ///
    /// 只给文本面：文本条目原样给；字节条目只有内容是合法 UTF-8 时给文本，否则回 `None`
    /// （字节面用 [`FileStore::read_bytes`]）。
    ///
    /// **`None` 不等于「路径不存在」**：它表示「没有这条路径，或者这条路径的内容不是文本」（非 UTF-8 的
    /// 二进制条目）—— 要判存在性用 [`FileStore::read`] / [`FileStore::read_bytes`] 的 [`FileError::NotFound`]。
    pub fn snapshot(&self, path: &Path) -> Option<String> {
        match self.files.borrow().get(path) {
            Some(Entry::Text(text)) => Some(text.clone()),
            Some(Entry::Bytes(bytes)) => String::from_utf8(bytes.clone()).ok(),
            None => None,
        }
    }

    /// 把路径标成只读（`read_only = true`）或取消只读：只读时 `write` 回
    /// [`FileError::PermissionDenied`]，文件内容不变；`read` 照常可用。
    pub fn set_read_only(&self, path: impl Into<PathBuf>, read_only: bool) {
        let path = path.into();
        if read_only {
            self.read_only.borrow_mut().insert(path);
        } else {
            self.read_only.borrow_mut().remove(&path);
        }
    }

    /// 让下一次 `write` 失败并回 `error`。一次性：被消费后自动清除，之后照常写。
    ///
    /// 被只读拒绝的 `write` 不消费这个一次性失败（先判只读）；`expected` 不符回 `Stale` 的 `write`
    /// 也不消费它（`Stale` 先于只读与这次一次性失败）；顺序是 `expected` 复核 → 只读 → 一次性失败。
    pub fn fail_next_write(&self, error: FileError) {
        *self.next_write_error.borrow_mut() = Some(error);
    }

    /// 让下一次读（`read` / `read_bytes` 共用这一条）失败并回 `error`。一次性：被消费后自动清除，
    /// 之后照常读。
    ///
    /// 优先于正常读：即使文件存在也回配置的错（给 include 写回路径的「读失败不把目录覆盖成配置」那一支用）。
    pub fn fail_next_read(&self, error: FileError) {
        *self.next_read_error.borrow_mut() = Some(error);
    }
}

impl FileStore for MemoryFileStore {
    fn read(&self, path: &Path) -> Result<String, FileError> {
        if let Some(error) = self.next_read_error.borrow_mut().take() {
            return Err(error);
        }
        match self.files.borrow().get(path) {
            None => Err(FileError::NotFound),
            Some(Entry::Text(text)) => Ok(text.clone()),
            // 二进制条目读文本面：与 StdFileStore::read 同口径（非 UTF-8 回 Other，不静默丢字节）。
            Some(Entry::Bytes(bytes)) => String::from_utf8(bytes.clone())
                .map_err(|_| FileError::Other("file content is not valid UTF-8".to_owned())),
        }
    }

    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, FileError> {
        // 一次性读失败与 read 共用一条（读这一面只有这一个错误注入口）。
        if let Some(error) = self.next_read_error.borrow_mut().take() {
            return Err(error);
        }
        match self.files.borrow().get(path) {
            None => Err(FileError::NotFound),
            Some(Entry::Text(text)) => Ok(text.clone().into_bytes()),
            Some(Entry::Bytes(bytes)) => Ok(bytes.clone()),
        }
    }

    fn write(
        &self,
        path: &Path,
        content: &str,
        expected: Option<&str>,
    ) -> Result<WriteOutcome, FileError> {
        // 优先序与 FileStore::write 的契约一致：expected 不符（Stale）先于只读与一次性写失败。
        let mut files = self.files.borrow_mut();
        if let Some(expected) = expected {
            // 当前内容按字节与 expected 比：文本条目就是字符串相等，二进制条目比它的字节。
            let current = match files.get(path) {
                Some(Entry::Text(text)) => text.as_bytes() == expected.as_bytes(),
                Some(Entry::Bytes(bytes)) => bytes.as_slice() == expected.as_bytes(),
                None => false,
            };
            if !current {
                return Ok(WriteOutcome::Stale);
            }
        }
        if self.read_only.borrow().contains(path) {
            return Err(FileError::PermissionDenied);
        }
        if let Some(error) = self.next_write_error.borrow_mut().take() {
            return Err(error);
        }
        files.insert(path.to_path_buf(), Entry::Text(content.to_owned()));
        Ok(WriteOutcome::Written)
    }
}
