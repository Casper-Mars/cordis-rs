//! `rscordis` 二进制入口：argv 交给 [rscordis::run_cli]，它的返回值就是进程退出码。

use std::process::ExitCode;

fn main() -> ExitCode {
    ExitCode::from(rscordis::run_cli(std::env::args_os()))
}
