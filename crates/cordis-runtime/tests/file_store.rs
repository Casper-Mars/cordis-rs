//! API-24 的测试面：`cordis_runtime::StdFileStore` 与 `cordis_loader::fs::MemoryFileStore`
//! 跑**同一组行为断言**（§1.3.2 / §6.6）。
//!
//! 共用断言覆盖：正常读 / 不存在 / 内容被外部改（expected → Stale 且不覆盖）；StdFileStore 再加
//! 真实文件系统上的内容：原子替换后不留临时文件、只读目标被拒、失败不落半截文件、错误归一。

#![cfg(feature = "std-fs")]

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use cordis_loader::fs::{FileError, FileStore, MemoryFileStore, WriteOutcome};
use cordis_runtime::StdFileStore;

// ---------- 共用测试面的夹具 ----------

/// 两种实现共用的测试面：同一组断言通过这个夹具跑在两种存储上。
trait Fixture {
    /// 被测的存储（按宿主注入形状 `dyn FileStore` 用）。
    fn store(&self) -> &dyn FileStore;
    /// 夹具里某个文件名的路径。
    fn path(&self, name: &str) -> PathBuf;
    /// 绕过 `write` 直接改内容：模拟外部进程改了文件。
    fn external_write(&self, path: &Path, content: &str);
    /// 不经过 `FileStore` 看文件的当前内容：不存在回 `None`。
    fn peek(&self, path: &Path) -> Option<String>;
}

/// 共用断言（两种实现的同一套测试面）。
fn run_shared_contract(fixture: &dyn Fixture) {
    let store = fixture.store();

    // 正常读：写入后读回同一内容。
    let file = fixture.path("config.yml");
    assert_eq!(
        store.write(&file, "a: 1\n", None).expect("首次写入"),
        WriteOutcome::Written
    );
    assert_eq!(store.read(&file).expect("读回"), "a: 1\n");
    assert_eq!(fixture.peek(&file).as_deref(), Some("a: 1\n"));

    // expected 匹配：写入成功并读回新内容。
    assert_eq!(
        store
            .write(&file, "a: 2\n", Some("a: 1\n"))
            .expect("比较并写"),
        WriteOutcome::Written
    );
    assert_eq!(store.read(&file).expect("读回新内容"), "a: 2\n");

    // 内容被外部改：expected=旧内容 → Stale，且文件保持外部改动后的内容。
    fixture.external_write(&file, "a: external\n");
    assert_eq!(
        store
            .write(&file, "a: 3\n", Some("a: 2\n"))
            .expect("Stale 不是错误"),
        WriteOutcome::Stale
    );
    assert_eq!(store.read(&file).expect("外部改动保留"), "a: external\n");
    assert_eq!(fixture.peek(&file).as_deref(), Some("a: external\n"));

    // 不存在：read 回 NotFound。
    let missing = fixture.path("missing.yml");
    assert!(
        matches!(store.read(&missing), Err(FileError::NotFound)),
        "不存在的文件应回 NotFound"
    );
    assert_eq!(fixture.peek(&missing), None);

    // expected=Some 而文件不存在：Stale（不是 NotFound），且不创建文件。
    assert_eq!(
        store
            .write(&missing, "x: 1\n", Some("x: 0\n"))
            .expect("缺失文件比较并写"),
        WriteOutcome::Stale
    );
    assert_eq!(fixture.peek(&missing), None, "Stale 不应创建文件");

    // expected=None 是无条件写：文件不存在时新建。
    assert_eq!(
        store.write(&missing, "x: 1\n", None).expect("无条件写"),
        WriteOutcome::Written
    );
    assert_eq!(store.read(&missing).expect("读回新建文件"), "x: 1\n");
}

// ---------- 真实文件系统夹具 ----------

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let unique = format!(
            "cordis-file-store-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        fs::create_dir_all(&path).expect("建测试临时目录");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // 测试自己把只读文件改回来前就失败时，尽量别把垃圾留在系统临时目录。
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct StdFixture {
    store: StdFileStore,
    dir: TempDir,
}

impl Fixture for StdFixture {
    fn store(&self) -> &dyn FileStore {
        &self.store
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path.join(name)
    }

    fn external_write(&self, path: &Path, content: &str) {
        fs::write(path, content).expect("外部进程写入");
    }

    fn peek(&self, path: &Path) -> Option<String> {
        fs::read_to_string(path).ok()
    }
}

// ---------- 内存夹具 ----------

struct MemFixture {
    store: MemoryFileStore,
}

impl Fixture for MemFixture {
    fn store(&self) -> &dyn FileStore {
        &self.store
    }

    fn path(&self, name: &str) -> PathBuf {
        PathBuf::from("/memory-scope").join(name)
    }

    fn external_write(&self, path: &Path, content: &str) {
        self.store.set_file(path, content);
    }

    fn peek(&self, path: &Path) -> Option<String> {
        self.store.snapshot(path)
    }
}

// ---------- 同一套断言跑两种实现 ----------

#[test]
fn std_file_store_passes_the_shared_contract() {
    let fixture = StdFixture {
        store: StdFileStore::new(),
        dir: TempDir::new("contract"),
    };
    run_shared_contract(&fixture);
}

#[test]
fn memory_file_store_passes_the_shared_contract() {
    let fixture = MemFixture {
        store: MemoryFileStore::new(),
    };
    run_shared_contract(&fixture);
}

// ---------- StdFileStore：真实文件系统上的额外断言 ----------

/// 目录里只有目标文件：临时文件写完即被 rename / 清掉，不留垃圾。
fn dir_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("列测试目录")
        .map(|entry| {
            entry
                .expect("读目录项")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn atomic_replace_leaves_only_the_target_file() {
    let fixture = StdFixture {
        store: StdFileStore::new(),
        dir: TempDir::new("atomic"),
    };
    let store = &fixture.store;
    let file = fixture.path("config.yml");

    store.write(&file, "a: 1\n", None).expect("首次写入");
    store
        .write(&file, "a: 2\n", Some("a: 1\n"))
        .expect("比较并写");
    assert_eq!(store.read(&file).expect("读回"), "a: 2\n");
    assert_eq!(
        dir_names(&fixture.dir.path),
        vec!["config.yml".to_owned()],
        "成功替换后同目录不该留临时文件"
    );

    // Stale 也不留临时文件（临时文件若已建会被清掉）。
    fs::write(&file, "a: external\n").expect("外部改动");
    assert_eq!(
        store.write(&file, "a: 3\n", Some("a: 2\n")).expect("Stale"),
        WriteOutcome::Stale
    );
    assert_eq!(
        dir_names(&fixture.dir.path),
        vec!["config.yml".to_owned()],
        "Stale 后同目录不该留临时文件"
    );
    assert_eq!(store.read(&file).expect("外部改动保留"), "a: external\n");
}

#[test]
fn read_only_target_is_rejected_with_permission_denied() {
    let fixture = StdFixture {
        store: StdFileStore::new(),
        dir: TempDir::new("readonly"),
    };
    let store = &fixture.store;
    let file = fixture.path("locked.yml");
    store.write(&file, "a: 1\n", None).expect("先写一份");

    set_read_only(&file, true);

    assert_eq!(
        store.write(&file, "a: 2\n", Some("a: 1\n")),
        Err(FileError::PermissionDenied),
        "只读目标应回 PermissionDenied"
    );
    assert_eq!(store.read(&file).expect("只读仍可读"), "a: 1\n");
    assert_eq!(
        dir_names(&fixture.dir.path),
        vec!["locked.yml".to_owned()],
        "被拒绝的写不该留下临时文件"
    );

    // 还原权限，让测试目录能干净删掉。
    set_read_only(&file, false);
}

#[test]
fn stale_expected_is_reported_before_read_only() {
    let fixture = StdFixture {
        store: StdFileStore::new(),
        dir: TempDir::new("stale-readonly"),
    };
    let store = &fixture.store;
    let file = fixture.path("locked.yml");
    store.write(&file, "a: 1\n", None).expect("先写一份");
    // 外部进程改了内容，再把目标标成只读。
    fs::write(&file, "a: external\n").expect("外部改动");
    set_read_only(&file, true);

    assert_eq!(
        store.write(&file, "a: 2\n", Some("a: 1\n")),
        Ok(WriteOutcome::Stale),
        "expected 不符先于只读判断（Stale 根本不写文件）"
    );
    assert_eq!(store.read(&file).expect("外部改动保留"), "a: external\n");

    // expected 匹配时才轮到只读判断。
    assert_eq!(
        store.write(&file, "a: 2\n", Some("a: external\n")),
        Err(FileError::PermissionDenied)
    );
    assert_eq!(store.read(&file).expect("只读仍可读"), "a: external\n");

    set_read_only(&file, false);
}

/// 把文件标成只读 / 恢复可写（Unix 用 `PermissionsExt` 明确给模式，避免 clippy 的
/// `permissions_set_readonly_false`；其它平台走 `Permissions::set_readonly`）。
#[cfg(unix)]
fn set_read_only(path: &Path, read_only: bool) {
    use std::os::unix::fs::PermissionsExt;

    let mode = if read_only { 0o444 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("设置文件权限");
}

#[cfg(not(unix))]
fn set_read_only(path: &Path, read_only: bool) {
    let mut permissions = fs::metadata(path).expect("读元数据").permissions();
    permissions.set_readonly(read_only);
    fs::set_permissions(path, permissions).expect("设置文件权限");
}

#[test]
fn write_failure_leaves_no_partial_file() {
    let fixture = StdFixture {
        store: StdFileStore::new(),
        dir: TempDir::new("failure"),
    };
    let store = &fixture.store;

    // 目标目录不存在：写失败（NotFound），且不落半截文件。
    let orphan = fixture.path("no-such-dir").join("config.yml");
    assert!(
        matches!(
            store.write(&orphan, "a: 1\n", None),
            Err(FileError::NotFound)
        ),
        "不存在的父目录应回 NotFound"
    );
    assert!(!orphan.exists(), "失败的写不该创建文件");
    assert_eq!(
        dir_names(&fixture.dir.path),
        Vec::<String>::new(),
        "失败的写不该在任何地方留临时文件"
    );
}

#[test]
fn unreadable_content_and_directories_map_to_other() {
    let fixture = StdFixture {
        store: StdFileStore::new(),
        dir: TempDir::new("other"),
    };
    let store = &fixture.store;

    // 非 UTF-8 内容：不是 NotFound / PermissionDenied，归一成 Other 并带原因。
    let binary = fixture.path("binary.dat");
    fs::write(&binary, [0xff, 0xfe, 0xfd]).expect("写非 UTF-8 文件");
    match store.read(&binary) {
        Err(FileError::Other(reason)) => assert!(!reason.is_empty(), "Other 要带宿主可读的原因"),
        unexpected => panic!("非 UTF-8 读取应回 Other，实际 {unexpected:?}"),
    }

    // 目标是个目录：同样归一成 Other。
    let dir = fixture.path("a-directory");
    fs::create_dir(&dir).expect("建目录");
    assert!(
        matches!(store.read(&dir), Err(FileError::Other(_))),
        "读目录应归一成 Other"
    );
}

#[test]
fn std_file_store_has_file_store_shape() {
    fn assert_is_file_store<S: FileStore>() {}
    assert_is_file_store::<StdFileStore>();

    // 宿主注入形状：Rc<dyn FileStore>。
    let injected: Rc<dyn FileStore> = Rc::new(StdFileStore::new());
    let missing = Path::new("/cordis-definitely-missing-file-4f6b2c");
    assert!(matches!(injected.read(missing), Err(FileError::NotFound)));
}

/// M4 的加性方法：`StdFileStore::read_bytes` 覆盖缺省实现，真文件按字节读（M4 方案 §6.1 / §9.1）。
///
/// 判据：非 UTF-8 的产物也能**原样**读回（缺省实现走 `read` 会回 Other）；缺文件回 NotFound；
/// `read` 对同一份非 UTF-8 内容仍回 Other（既有语义不变）。
#[test]
fn std_file_store_reads_raw_bytes() {
    let fixture = StdFixture {
        store: StdFileStore::new(),
        dir: TempDir::new("bytes"),
    };
    let store = &fixture.store;

    let artifact = fixture.path("hello.wasm");
    // 一段不合法的 UTF-8 字节（wasm 产物就是这种内容：`\0asm` 魔数开头 + 任意字节）。
    let bytes: Vec<u8> = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0xff, 0xfe];
    fs::write(&artifact, &bytes).expect("写组件产物");

    assert_eq!(
        store.read_bytes(&artifact).expect("字节读回"),
        bytes,
        "真文件按字节读、原样返回"
    );
    assert!(
        matches!(store.read(&artifact), Err(FileError::Other(_))),
        "同一份内容走 read 仍归一到 Other（read 的语义不变）"
    );

    // 文本文件：read_bytes 与 read 的 UTF-8 字节一致（两条路读同一个文件不打架）。
    let text = fixture.path("config.yml");
    store.write(&text, "a: 1\n", None).expect("写文本");
    assert_eq!(
        store.read_bytes(&text).expect("字节读回"),
        b"a: 1\n".to_vec()
    );

    // 缺文件：与 read 同一个错误面。
    let missing = fixture.path("missing.wasm");
    assert_eq!(store.read_bytes(&missing), Err(FileError::NotFound));
}
