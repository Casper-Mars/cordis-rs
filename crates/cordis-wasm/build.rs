//! 构建期把「组件 fixture 目录」定成常量 `CORDIS_WASM_FIXTURE_PATH`（方案 §9.2 第 3 条）。
//!
//! 默认是仓库内的 `crates/cordis-wasm/tests/fixtures`（提交进仓库的最小 hello / fail_configure 组件）；
//! CI 用环境变量 `CORDIS_WASM_FIXTURE_DIR` 指到刚编出来的产物目录（不依赖提交的二进制是否与源码同步）。
//!
//! 为什么要构建期定：测试里读 fixture 用 `include_bytes!` / `include_str!`（`include!` 只吃字面量），
//! 而本仓库的依赖边界门禁**不许 crates/ 下直接调文件系统**（不变式 6：文件读写只走注入的
//! `FileStore`，`crates/cordis-runtime/` 之外一处都不许）。所以 fixture 路径在编译期定死，
//! 测试的运行期不做文件系统调用（`cargo:rerun-if-env-changed` 让环境变量一改就重编）。
fn main() {
    println!("cargo:rerun-if-env-changed=CORDIS_WASM_FIXTURE_DIR");
    println!("cargo:rerun-if-changed=build.rs");

    let directory = match std::env::var("CORDIS_WASM_FIXTURE_DIR") {
        Ok(value) if !value.is_empty() => value,
        _ => {
            let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
                .expect("CARGO_MANIFEST_DIR is always set by cargo");
            format!("{manifest_dir}/tests/fixtures")
        }
    };
    println!("cargo:rustc-env=CORDIS_WASM_FIXTURE_PATH={directory}");
}
