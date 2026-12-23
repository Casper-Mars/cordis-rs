//! Issue #6 定义的宿主命令名；旧 cordis 入口继续使用同一实现。

#[path = "cordis.rs"]
mod command;

fn main() -> std::process::ExitCode {
    command::main()
}
