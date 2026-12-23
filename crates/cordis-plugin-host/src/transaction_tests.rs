use std::cell::Cell;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use cordis_plugin_manager::{Error, HostIo, LOCKFILE};

use super::*;

#[derive(Debug)]
struct FailCommit(Rc<Cell<bool>>);

impl HostIo for FailCommit {
    fn read(&self, path: &Path) -> Result<Vec<u8>, Error> {
        StdHostIo.read(path)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
        StdHostIo.write(path, bytes)
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), Error> {
        StdHostIo.create_dir_all(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), Error> {
        if to.file_name().is_some_and(|name| name == LOCKFILE) && self.0.replace(false) {
            return Err(Error::WriteFailed(
                "injected lock publication failure".to_owned(),
            ));
        }
        StdHostIo.rename(from, to)
    }

    fn remove_dir_all(&self, path: &Path) -> Result<(), Error> {
        StdHostIo.remove_dir_all(path)
    }

    fn remove_dir(&self, path: &Path) -> Result<(), Error> {
        StdHostIo.remove_dir(path)
    }

    fn remove_file(&self, path: &Path) -> Result<(), Error> {
        StdHostIo.remove_file(path)
    }

    fn exists(&self, path: &Path) -> bool {
        StdHostIo.exists(path)
    }
}

struct TestStore(PathBuf);

impl TestStore {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let root = std::env::temp_dir().canonicalize().unwrap();
        let path = root.join(format!(
            "cordis-transaction-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cordis-wasm/tests/fixtures")
        .join(name)
}

fn exercise_failed_publication(fail_restore: bool) {
    let temp = TestStore::new();
    install_local(&temp.0, CONTRACT_VERSION, &fixture("greeter-provider")).unwrap();
    let injected = Rc::new(Cell::new(false));
    let store = Store::new(
        temp.0.clone(),
        Box::new(FailCommit(injected.clone())),
        HostApiVersion::parse(CONTRACT_VERSION).unwrap(),
    )
    .unwrap();
    let mut session = HostSession::with_store(store, None).unwrap();
    let name = "greeter-provider";
    session.store().grant(name, &["log".to_owned()]).unwrap();
    session.enable(name).unwrap();
    session.upgrade(name, &fixture("reload-provider")).unwrap();
    let original = session.active_for(name).unwrap();
    let original_lock = std::fs::read(temp.0.join(LOCKFILE)).unwrap();
    let original_grants = session.store().load_grants().unwrap();
    let original_files = session.fs.get(&virtual_dir(name)).unwrap();
    assert!(session
        .fs
        .read_bytes(&virtual_dir(name).join("greeter_provider.wasm"))
        .is_err());
    injected.set(true);
    session.fail_restore_read = fail_restore;
    let error = session
        .rollback(name)
        .expect_err("failed lock publication is reported");
    assert_eq!(error.code, "plugin.write_failed");
    assert!(error.message.contains("injected lock publication failure"));
    assert!(error.message.contains("lock_committed=false"));
    assert!(error.message.contains("runtime_files_restored=true"));
    assert_eq!(std::fs::read(temp.0.join(LOCKFILE)).unwrap(), original_lock);
    assert_eq!(session.store().load_grants().unwrap(), original_grants);
    assert_eq!(session.fs.get(&virtual_dir(name)).unwrap(), original_files);
    assert!(session
        .fs
        .read_bytes(&virtual_dir(name).join("greeter_provider.wasm"))
        .is_err());
    if fail_restore {
        assert!(
            error.message.contains("injected restore read failure"),
            "{error}"
        );
        assert!(error.message.contains("runtime_restored=false"), "{error}");
        assert!(session.active_for(name).is_none());
        assert_eq!(session.live_resources().stores, 0);
        assert_eq!(session.live_resources().timer_pending, 0);
        assert!(session.entry_phase(name).is_none());
    } else {
        assert!(error.message.contains("runtime_restored=true"), "{error}");
        let restored = session.active_for(name).expect("real restored instance");
        assert_eq!(restored.version, original.version);
        assert_ne!(restored.instance_id, original.instance_id);
        assert_eq!(session.live_resources().stores, 1);
        assert!(session.session_inconsistencies(name).is_empty());
    }
    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.live_stores, 0);
    assert_eq!(shutdown.active_instances, 0);
    assert_eq!(shutdown.event_hooks, 0);
    assert_eq!(shutdown.timer_pending, 0);
}

#[test]
fn rollback_commit_io_error_restores_the_previous_running_snapshot() {
    exercise_failed_publication(false);
}

#[test]
fn rollback_restore_error_reports_both_errors_and_retires_the_candidate() {
    exercise_failed_publication(true);
}

#[test]
fn discarding_a_revalidated_entry_releases_actual_guest_event_hooks() {
    cordis_wasm::bind_event!(PING: "hello/ping" => "hello-ping": u32);
    cordis_wasm::bind_event!(PONG: "hello/pong" => "hello-pong": String);
    let temp = TestStore::new();
    let store = open_store(temp.0.clone(), CONTRACT_VERSION).unwrap();
    store.install(&fixture("event-guest")).unwrap();
    store
        .grant("event-guest", &["log".to_owned(), "event".to_owned()])
        .unwrap();
    let mut session = HostSession::build_with(store, None, |timer| {
        Contract::builder()
            .timer(timer)
            .event(PING)
            .event(PONG)
            .build()
    })
    .unwrap();
    let baseline = session.live_resources();
    session.enable("event-guest").unwrap();
    assert_eq!(
        session.live_resources().event_hooks,
        baseline.event_hooks + 1
    );
    session
        .store()
        .revoke("event-guest", &["event".to_owned()])
        .unwrap();
    assert_eq!(
        session.activate("event-guest").unwrap_err().code,
        "plugin.grant_required"
    );
    assert_eq!(session.live_resources(), baseline);
    assert!(session.entry_phase("event-guest").is_none());
    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.event_hooks, 0);
}
