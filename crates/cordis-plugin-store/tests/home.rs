//! home 布局解析：`--home` > `CORDIS_HOME` > `$HOME/.cordis`；规范化；写命令建缺失目录。

mod support;

use std::path::Path;

use cordis_plugin_store::codes;
use cordis_plugin_store::Home;
use support::TempDir;

#[test]
fn explicit_home_wins_over_environment_and_user_home() {
    let cwd = Path::new("/work/elsewhere");
    let home = Home::resolve(
        Some(Path::new("/opt/cordis")),
        Some(Path::new("/env/cordis")),
        Some(Path::new("/home/dev")),
        cwd,
    )
    .expect("explicit home");
    assert_eq!(home.root(), Path::new("/opt/cordis"));
}

#[test]
fn cordis_home_wins_over_user_home() {
    let home = Home::resolve(
        None,
        Some(Path::new("/env/cordis")),
        Some(Path::new("/home/dev")),
        Path::new("/work/elsewhere"),
    )
    .expect("CORDIS_HOME");
    assert_eq!(home.root(), Path::new("/env/cordis"));
}

#[test]
fn user_home_defaults_to_dot_cordis() {
    let home = Home::resolve(
        None,
        None,
        Some(Path::new("/home/dev")),
        Path::new("/work/elsewhere"),
    )
    .expect("user home");
    assert_eq!(home.root(), Path::new("/home/dev/.cordis"));
}

#[test]
fn no_home_anywhere_is_a_usage_error() {
    let error = Home::resolve(None, None, None, Path::new("/work")).expect_err("no home");
    assert_eq!(error.code(), codes::USAGE);
    assert!(error.message().contains("--home"));
}

#[test]
fn relative_paths_are_normalized_against_the_current_directory() {
    let home = Home::resolve(
        Some(Path::new("nested/../my-home")),
        None,
        None,
        Path::new("/work/cwd"),
    )
    .expect("relative home");
    assert_eq!(home.root(), Path::new("/work/cwd/my-home"));
    assert!(home.root().is_absolute());

    let home = Home::resolve(
        Some(Path::new("../my-home")),
        None,
        None,
        Path::new("/work/cwd"),
    )
    .expect("relative home with parent");
    assert_eq!(home.root(), Path::new("/work/my-home"));

    let home = Home::resolve(
        None,
        Some(Path::new("./cordis-home")),
        None,
        Path::new("/work/cwd"),
    )
    .expect("relative CORDIS_HOME");
    assert_eq!(home.root(), Path::new("/work/cwd/cordis-home"));

    let home = Home::resolve(None, None, Some(Path::new(".")), Path::new("/work/cwd"))
        .expect("relative HOME");
    assert_eq!(home.root(), Path::new("/work/cwd/.cordis"));
}

#[test]
fn layout_paths_all_live_under_the_home_root() {
    let temp = TempDir::new("layout");
    let home = Home::resolve(Some(temp.path()), None, None, Path::new("/work")).expect("home");
    let root = home.root();
    for path in [
        home.cordis_yaml(),
        home.plugins_yaml(),
        home.lock_file(),
        home.plugins_dir(),
        home.version_dir("hello", "0.1.0"),
        home.vendor_dir(),
        home.vendor_lock(),
        home.index_sources_yaml(),
        home.host_yaml(),
        home.cache_indexes_dir(),
        home.lock_guard(),
        home.tmp_dir(),
    ] {
        assert!(
            path.starts_with(root),
            "{} must live under {}",
            path.display(),
            root.display()
        );
    }
    assert_eq!(home.cordis_yaml(), root.join("cordis.yaml"));
    assert_eq!(home.plugins_yaml(), root.join("plugins.yaml"));
    assert_eq!(home.lock_file(), root.join("cordis.lock"));
    assert_eq!(
        home.version_dir("hello", "0.1.0"),
        root.join("plugins/hello/0.1.0")
    );
    assert_eq!(home.lock_guard(), root.join(".lock"));
    assert_eq!(home.tmp_dir(), root.join(".tmp"));
}

#[test]
fn ensure_dirs_creates_missing_directories_but_never_cordis_yaml() {
    let temp = TempDir::new("ensure");
    let home = Home::resolve(
        Some(&temp.join("fresh-home")),
        None,
        None,
        Path::new("/work"),
    )
    .expect("home");
    assert!(!home.root().exists());
    home.ensure_dirs().expect("ensure dirs");
    assert!(home.root().is_dir());
    assert!(home.plugins_dir().is_dir());
    assert!(home.tmp_dir().is_dir());
    assert!(
        !home.cordis_yaml().exists(),
        "CLI 不创建也不改写 cordis.yaml"
    );
    assert!(!home.lock_file().exists());
    assert!(!home.plugins_yaml().exists());
    home.ensure_dirs().expect("ensure dirs is idempotent");
}

#[test]
fn discover_with_an_explicit_home_ignores_the_environment() {
    let temp = TempDir::new("discover");
    let home = Home::discover(Some(&temp.join("explicit"))).expect("discover");
    assert_eq!(home.root(), temp.join("explicit"));
    assert!(home.root().is_absolute());
}
