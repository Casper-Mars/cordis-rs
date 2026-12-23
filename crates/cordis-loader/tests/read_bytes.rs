//! M4 的加性文件接缝面：`FileStore::read_bytes`（D-M4-08 / 方案 §6.1、§9.1）。
//!
//! 判据三条：① 缺省实现 = `read` 的 UTF-8 字节 —— 既有实现只写 `read` / `write` 也能编、也能用这一条；
//! ② `MemoryFileStore` 能存一段非 UTF-8 字节并原样读回（`set_file_bytes` + `read_bytes`）；
//! ③ `read` / `write` 的既有语义一个字不改（文本条目照旧）。
//!
//! 真文件的字节读在 `cordis-runtime` 的 `StdFileStore`（本 crate 不碰文件系统，不变式 6）。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_loader::fs::{FileError, FileStore, MemoryFileStore, WriteOutcome};

fn path(name: &str) -> PathBuf {
    PathBuf::from("/memory-scope").join(name)
}

// ---------- 形状（编译期） ----------

fn assert_read_bytes_shape() {
    let _: fn(&(dyn FileStore + 'static), &Path) -> Result<Vec<u8>, FileError> =
        <dyn FileStore as FileStore>::read_bytes;
}

/// 只实现 `read` / `write` 的**既有形态**实现：缺省的 `read_bytes` 就够，一个字不改也能编。
struct TextOnlyStore {
    files: RefCell<BTreeMap<PathBuf, String>>,
}

impl TextOnlyStore {
    fn new() -> Self {
        Self {
            files: RefCell::new(BTreeMap::new()),
        }
    }
}

impl FileStore for TextOnlyStore {
    fn read(&self, path: &Path) -> Result<String, FileError> {
        self.files
            .borrow()
            .get(path)
            .cloned()
            .ok_or(FileError::NotFound)
    }

    fn write(
        &self,
        path: &Path,
        content: &str,
        expected: Option<&str>,
    ) -> Result<WriteOutcome, FileError> {
        let mut files = self.files.borrow_mut();
        if let Some(expected) = expected {
            if files.get(path).map(String::as_str) != Some(expected) {
                return Ok(WriteOutcome::Stale);
            }
        }
        files.insert(path.to_path_buf(), content.to_owned());
        Ok(WriteOutcome::Written)
    }
}

// ---------- 缺省实现 ----------

/// 缺省 `read_bytes` = `read` 的 UTF-8 字节；`read` 的失败（如 NotFound）原样上抛。
#[test]
fn default_read_bytes_returns_the_utf8_bytes_of_read() {
    assert_read_bytes_shape();
    let store = TextOnlyStore::new();
    let file = path("config.yml");
    store.write(&file, "a: 1\n", None).expect("写");

    assert_eq!(
        store.read_bytes(&file).expect("缺省 read_bytes"),
        b"a: 1\n".to_vec(),
        "缺省实现 = read 的 UTF-8 字节"
    );
    assert_eq!(
        store.read(&file).expect("read"),
        "a: 1\n",
        "read 的语义不变"
    );
    assert_eq!(
        store.read_bytes(&path("absent.yml")),
        Err(FileError::NotFound),
        "缺省实现把 read 的失败原样上抛"
    );

    // 宿主注入形状同样走缺省方法（dyn FileStore 上也有它）。
    let injected: Rc<dyn FileStore> = Rc::new(TextOnlyStore::new());
    assert!(matches!(
        injected.read_bytes(&path("absent.yml")),
        Err(FileError::NotFound)
    ));
}

// ---------- MemoryFileStore 的二进制条目 ----------

/// 二进制条目：存一段非 UTF-8 字节能原样读回；文本面 `read` 对它是 Other（与 StdFileStore 同口径）。
#[test]
fn memory_store_round_trips_non_utf8_bytes() {
    let store = MemoryFileStore::new();
    let artifact = path("hello.wasm");
    let bytes: Vec<u8> = vec![0x00, 0x61, 0x73, 0x6d, 0xff, 0xfe, 0x80];

    store.set_file_bytes(&artifact, bytes.clone());

    assert_eq!(
        store.read_bytes(&artifact).expect("字节读回"),
        bytes,
        "原样读回（含非 UTF-8 字节）"
    );
    match store.read(&artifact) {
        Err(FileError::Other(reason)) => {
            assert!(!reason.is_empty(), "非 UTF-8 的文本读要带宿主可读的原因")
        }
        unexpected => panic!("非 UTF-8 内容的文本读应回 Other，实际 {unexpected:?}"),
    }
    assert_eq!(
        store.snapshot(&artifact),
        None,
        "文本快照对非 UTF-8 的字节条目给 None（字节面用 read_bytes）"
    );
}

/// 文本条目 / 合法 UTF-8 的字节条目：`read_bytes` 与 `read` 给同一份内容的两个面；
/// 不存在的路径两边都是 NotFound。
#[test]
fn memory_store_reads_text_entries_as_bytes() {
    let store = MemoryFileStore::new();
    let file = path("config.yml");
    assert_eq!(
        store.write(&file, "a: 1\n", None).expect("写"),
        WriteOutcome::Written
    );
    assert_eq!(
        store.read(&file).expect("read"),
        "a: 1\n",
        "read 的既有语义不变"
    );
    assert_eq!(
        store.read_bytes(&file).expect("read_bytes"),
        b"a: 1\n".to_vec()
    );
    assert_eq!(store.snapshot(&file).as_deref(), Some("a: 1\n"));

    let utf8 = path("utf8.dat");
    store.set_file_bytes(&utf8, "你好\n".as_bytes().to_vec());
    assert_eq!(store.read(&utf8).expect("文本面"), "你好\n");
    assert_eq!(
        store.read_bytes(&utf8).expect("字节面"),
        "你好\n".as_bytes().to_vec()
    );
    assert_eq!(store.snapshot(&utf8).as_deref(), Some("你好\n"));

    assert_eq!(
        store.read_bytes(&path("absent.wasm")),
        Err(FileError::NotFound)
    );
    assert_eq!(store.read(&path("absent.wasm")), Err(FileError::NotFound));
}

/// 一次性读失败对 `read_bytes` 同样生效（读这一面只有这一个注入口），且消费一次就清。
#[test]
fn one_shot_read_error_also_covers_read_bytes() {
    let store = MemoryFileStore::new();
    let file = path("hello.wasm");
    store.set_file_bytes(&file, vec![0xff, 0x00]);
    store.fail_next_read(FileError::PermissionDenied);

    assert_eq!(store.read_bytes(&file), Err(FileError::PermissionDenied));
    assert_eq!(
        store.read_bytes(&file).expect("一次性：第二次照常读"),
        vec![0xff, 0x00]
    );
}

/// `write` 的既有优先序不变，并在二进制条目上也有定义：expected 与当前字节不符 → Stale（先于只读判断、
/// 且不改内容）；expected 相符（或为 None）之后才轮到只读与写入；无条件写把字节条目换成文本条目。
#[test]
fn write_keeps_its_contract_against_binary_entries() {
    let store = MemoryFileStore::new();
    let file = path("hello.wasm");
    store.set_file_bytes(&file, vec![0xff, 0xfe]);

    // expected 与当前字节不符 → Stale，内容不动。
    assert_eq!(
        store.write(&file, "text", Some("other")).expect("比较并写"),
        WriteOutcome::Stale
    );
    assert_eq!(
        store.read_bytes(&file).expect("内容没被改"),
        vec![0xff, 0xfe]
    );

    // Stale 先于只读判断；expected=None 时才轮到只读。
    store.set_read_only(&file, true);
    assert_eq!(
        store.write(&file, "text", Some("other")).expect("Stale"),
        WriteOutcome::Stale
    );
    assert_eq!(
        store.write(&file, "text", None),
        Err(FileError::PermissionDenied),
        "无条件写撞上只读 → PermissionDenied"
    );
    assert_eq!(
        store.read_bytes(&file).expect("内容没被改"),
        vec![0xff, 0xfe]
    );
    store.set_read_only(&file, false);

    // expected 与当前字节相符 → 写入，字节条目换成文本条目（一个路径一份内容）。
    let utf8 = path("utf8.dat");
    store.set_file_bytes(&utf8, "abc".as_bytes().to_vec());
    assert_eq!(
        store
            .write(&utf8, "xyz", Some("abc"))
            .expect("字节相符的比较并写"),
        WriteOutcome::Written
    );
    assert_eq!(store.read(&utf8).expect("文本面"), "xyz");
    assert_eq!(store.read_bytes(&utf8).expect("字节面"), b"xyz".to_vec());
}
