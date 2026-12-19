//! API-21 的测试面：`fs::FileStore` / `WriteOutcome` / `FileError` / `MemoryFileStore`（设计 §6.6 的 S-FS-01 前半）。
//!
//! 四态：正常读 / 不存在 / 只读 / 内容被外部改；外加一次性写失败与 API 形状断言。

use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_loader::fs::{FileError, FileStore, MemoryFileStore, WriteOutcome};

fn path(name: &str) -> PathBuf {
    PathBuf::from("/memory-scope").join(name)
}

// ---------- API-21 形状（编译期） ----------

// 这里刻意把完整签名写出来：签名用例要的就是这个「复杂类型」。
#[allow(clippy::type_complexity)]
fn assert_file_store_shape() {
    let _: fn(&(dyn FileStore + 'static), &Path) -> Result<String, FileError> =
        <dyn FileStore as FileStore>::read;
    let _: fn(
        &(dyn FileStore + 'static),
        &Path,
        &str,
        Option<&str>,
    ) -> Result<WriteOutcome, FileError> = <dyn FileStore as FileStore>::write;
}

#[test]
fn exposes_file_store_trait_and_memory_store() {
    assert_file_store_shape();
    // 宿主注入形状：Rc<dyn FileStore>（Loader 构造时用）。
    let read_only: Rc<dyn FileStore> = Rc::new(MemoryFileStore::new());
    assert!(matches!(
        read_only.read(&path("absent.yml")),
        Err(FileError::NotFound)
    ));
}

// ---------- 四态 ----------

#[test]
fn read_returns_what_write_stored() {
    let store = MemoryFileStore::new();
    let file = path("config.yml");

    assert_eq!(
        store
            .write(
                &file, "a: 1
", None
            )
            .expect("无条件写"),
        WriteOutcome::Written
    );
    assert_eq!(store.read(&file).expect("读回"), "a: 1\n");
    assert_eq!(store.snapshot(&file).as_deref(), Some("a: 1\n"));
}

#[test]
fn missing_file_reads_as_not_found() {
    let store = MemoryFileStore::new();
    assert_eq!(store.read(&path("absent.yml")), Err(FileError::NotFound));
    assert_eq!(store.snapshot(&path("absent.yml")), None);
}

#[test]
fn read_only_path_rejects_write_with_permission_denied() {
    let store = MemoryFileStore::new();
    let file = path("locked.yml");
    store
        .write(
            &file, "a: 1
", None,
        )
        .expect("先写一份");
    store.set_read_only(&file, true);

    assert_eq!(
        store.write(
            &file,
            "a: 2
",
            Some(
                "a: 1
"
            )
        ),
        Err(FileError::PermissionDenied)
    );
    assert_eq!(store.read(&file).expect("只读仍可读"), "a: 1\n");
    assert_eq!(store.snapshot(&file).as_deref(), Some("a: 1\n"));

    // 取消只读后恢复可写。
    store.set_read_only(&file, false);
    assert_eq!(
        store
            .write(
                &file,
                "a: 2
",
                Some(
                    "a: 1
"
                )
            )
            .expect("取消只读后可写"),
        WriteOutcome::Written
    );
    assert_eq!(store.read(&file).expect("读回新内容"), "a: 2\n");
}

#[test]
fn externally_modified_file_makes_expected_write_stale() {
    let store = MemoryFileStore::new();
    let file = path("config.yml");
    store
        .write(
            &file, "a: 1
", None,
        )
        .expect("先写一份");

    // 外部进程改了文件内容（绕过 write 的 expected 检查）。
    store.set_file(&file, "a: external\n");

    assert_eq!(
        store
            .write(
                &file,
                "a: 2
",
                Some(
                    "a: 1
"
                )
            )
            .expect("Stale 不是错误"),
        WriteOutcome::Stale
    );
    // 不覆盖别人的改动。
    assert_eq!(store.read(&file).expect("外部改动保留"), "a: external\n");
    assert_eq!(store.snapshot(&file).as_deref(), Some("a: external\n"));
}

// ---------- expected 的其余分支 ----------

#[test]
fn matching_expected_writes_and_missing_file_with_expected_is_stale() {
    let store = MemoryFileStore::new();
    let file = path("config.yml");

    // expected=Some 且文件不存在：Stale，不创建文件。
    assert_eq!(
        store
            .write(
                &file,
                "a: 1
",
                Some(
                    "a: 0
"
                )
            )
            .expect("缺失文件比较并写"),
        WriteOutcome::Stale
    );
    assert_eq!(store.snapshot(&file), None);

    // expected 匹配：写入成功。
    store
        .write(
            &file, "a: 1
", None,
        )
        .expect("先写一份");
    assert_eq!(
        store
            .write(
                &file,
                "a: 2
",
                Some(
                    "a: 1
"
                )
            )
            .expect("比较并写"),
        WriteOutcome::Written
    );
    assert_eq!(store.read(&file).expect("读回"), "a: 2\n");
}

#[test]
fn unconditional_write_overwrites_regardless_of_content() {
    let store = MemoryFileStore::new();
    let file = path("config.yml");
    store
        .write(
            &file, "a: 1
", None,
        )
        .expect("先写一份");
    store.set_file(&file, "a: external\n");

    assert_eq!(
        store
            .write(
                &file, "a: 2
", None
            )
            .expect("无条件写"),
        WriteOutcome::Written
    );
    assert_eq!(store.read(&file).expect("读回"), "a: 2\n");
}

// ---------- 一次性写失败（设计 §6.6 可配置项） ----------

#[test]
fn fail_next_write_applies_once_and_keeps_content() {
    let store = MemoryFileStore::new();
    let file = path("config.yml");
    store
        .write(
            &file, "a: 1
", None,
        )
        .expect("先写一份");

    store.fail_next_write(FileError::Other("disk full".to_owned()));
    assert_eq!(
        store.write(
            &file,
            "a: 2
",
            Some(
                "a: 1
"
            )
        ),
        Err(FileError::Other("disk full".to_owned()))
    );
    assert_eq!(store.snapshot(&file).as_deref(), Some("a: 1\n"));

    // 一次性：下一次写照常成功。
    assert_eq!(
        store
            .write(
                &file,
                "a: 2
",
                Some(
                    "a: 1
"
                )
            )
            .expect("第二次写"),
        WriteOutcome::Written
    );
    assert_eq!(store.read(&file).expect("读回"), "a: 2\n");
}

#[test]
fn fail_next_write_with_permission_denied_surface() {
    let store = MemoryFileStore::new();
    let file = path("config.yml");
    store.fail_next_write(FileError::PermissionDenied);
    assert_eq!(
        store.write(
            &file, "a: 1
", None
        ),
        Err(FileError::PermissionDenied)
    );
    assert_eq!(store.snapshot(&file), None);
}

// ---------- 一次性读失败（后续 Include / patch 卡的「读失败不把目录覆盖成配置」注入点） ----------

#[test]
fn fail_next_read_applies_once_and_keeps_content() {
    let store = MemoryFileStore::new();
    let file = path("config.yml");
    store.set_file(&file, "a: 1\n");

    store.fail_next_read(FileError::Other("disk unreadable".to_owned()));
    assert_eq!(
        store.read(&file),
        Err(FileError::Other("disk unreadable".to_owned()))
    );
    // 一次性：下一次读正常。
    assert_eq!(store.read(&file).expect("第二次读"), "a: 1\n");

    // 读失败优先于 NotFound：缺失文件也先回配置的错。
    store.fail_next_read(FileError::PermissionDenied);
    assert_eq!(
        store.read(&path("absent.yml")),
        Err(FileError::PermissionDenied)
    );
    assert_eq!(store.read(&path("absent.yml")), Err(FileError::NotFound));
    // 读失败不改内容。
    assert_eq!(store.snapshot(&file).as_deref(), Some("a: 1\n"));
}

// ---------- expected 优先于只读 ----------

#[test]
fn stale_expected_is_reported_before_read_only() {
    let store = MemoryFileStore::new();
    let file = path("locked.yml");
    store.set_file(&file, "a: external\n");
    store.set_read_only(&file, true);

    // 别人改了文件（expected 不符）→ Stale，不是 PermissionDenied（Stale 先于只读判断）。
    assert_eq!(
        store.write(&file, "a: 2\n", Some("a: 1\n")),
        Ok(WriteOutcome::Stale)
    );
    assert_eq!(store.snapshot(&file).as_deref(), Some("a: external\n"));

    // expected 匹配时才轮到只读判断。
    assert_eq!(
        store.write(&file, "a: 2\n", Some("a: external\n")),
        Err(FileError::PermissionDenied)
    );
    assert_eq!(store.snapshot(&file).as_deref(), Some("a: external\n"));
}

// ---------- 错误与结果的形态 ----------

#[test]
fn file_error_has_three_forms_and_write_outcome_two() {
    let forms = [
        FileError::NotFound,
        FileError::PermissionDenied,
        FileError::Other("boom".to_owned()),
    ];
    assert!(matches!(forms[0], FileError::NotFound));
    assert!(matches!(forms[1], FileError::PermissionDenied));
    assert!(matches!(&forms[2], FileError::Other(reason) if reason == "boom"));

    // Display / Error：宿主可读，不依赖 std::io::Error 的 Debug 形态。
    assert_eq!(forms[0].to_string(), "file not found");
    assert_eq!(forms[1].to_string(), "permission denied");
    assert_eq!(forms[2].to_string(), "boom");
    let as_error: &dyn std::error::Error = &forms[2];
    assert_eq!(as_error.to_string(), "boom");

    assert_ne!(WriteOutcome::Written, WriteOutcome::Stale);
    let outcomes = [WriteOutcome::Written, WriteOutcome::Stale];
    assert!(matches!(outcomes[0], WriteOutcome::Written));
    assert!(matches!(outcomes[1], WriteOutcome::Stale));
}
