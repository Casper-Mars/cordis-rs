//! P1-04 / T4 的硬约束源码断言 + 插件接入契约（方案 §4.1 / §4.2 / §6.6 / §9.1；账本 §10 例外 E2 / E3）。
//!
//! 用例名：`p104_bridge_scope`（源码断言，不对应账本行；与 `p1_04_ac*` 同类）。
//!
//! 判据：
//! 1. `crates/dsh-core/src/tools/` 里**没有** `system_prompt` 字样（P1-05 的 E11）；
//! 2. `src/system_prompt/` 只有 `tools_bridge.rs` 一个文件 `use crate::tools`（值层四文件不碰它）；
//! 3. `mod.rs` 声明 `pub mod tools_bridge;` 与模块表一行；`error.rs` 的 37 条 `session.*` 码表不变；
//! 4. `tools/service.rs` 的 `tool_names` 是只读加法（正文 ≤ 5 行、只委托 `layers.names(scope)`、
//!    `CompositionFault` → `ToolFault::Composition`）；既有方法 / 导出仍在；
//! 5. 插件接入：`TOOLS` 解析不到 ⇒ 什么都不注册（空工具集、不报错）；可解析 ⇒ 恰注册一个内置 provider；
//! 6. `tool_names` 访问器的运行面（不选根、只读层表；`restrictable` / `known` 两集合）。

mod support;

use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use dsh_core::error::ErrorCode;
use dsh_core::scope::{create_scope, CreateScopeOptions, ScopeKey};
use dsh_core::system_prompt::context::AssembleContext;
use support::prompt::{prompt_harness, prompt_harness_with_tools};
use support::tools::{success_tool, tools_base};

/// 非注释的 use 语句（多行 use 拼成一条；行注释 / 文档注释跳过）。
fn use_statements(source: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current: Option<String> = None;
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        if current.is_none() {
            if trimmed.starts_with("use ") || trimmed.starts_with("pub use ") {
                current = Some(String::new());
            } else {
                continue;
            }
        }
        if let Some(buffer) = current.as_mut() {
            buffer.push_str(trimmed);
            buffer.push(' ');
            if trimmed.ends_with(';') {
                statements.push(current.take().unwrap_or_default());
            }
        }
    }
    if let Some(tail) = current {
        statements.push(tail);
    }
    statements
}

/// 一个目录下所有 `.rs` 文件（排序）。
fn rust_files(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("read {dir:?}: {err}"))
        .map(|entry| entry.expect("dir entry").path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("rs"))
        .collect();
    paths.sort();
    paths
}

/// 从 `source` 里 `marker` 开始的函数定义正文（花括号之间）的**非空行**。
fn fn_body_lines(source: &str, marker: &str) -> Vec<String> {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing {marker}"));
    let rest = &source[start..];
    let open = rest.find('{').expect("fn body opens");
    let mut depth = 0usize;
    let mut end = None;
    for (index, byte) in rest[open..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(open + index);
                    break;
                }
            }
            _ => {}
        }
    }
    let end = end.expect("fn body closes");
    rest[open + 1..end]
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// P1-04 / T4 的硬约束源码断言 + 插件接入契约。
#[test]
fn p104_bridge_scope() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let prompt_dir = crate_dir.join("src/system_prompt");
    let tools_dir = crate_dir.join("src/tools");

    // ---- 1. src/tools/ 里没有 system_prompt 字样（P1-05 的 E11）----
    let tools_files = rust_files(&tools_dir);
    assert!(!tools_files.is_empty(), "src/tools/ has source files");
    for path in &tools_files {
        let source = fs::read_to_string(path).unwrap_or_else(|err| panic!("read {path:?}: {err}"));
        assert!(
            !source.contains("system_prompt"),
            "src/tools/ must not name system_prompt: {path:?}"
        );
    }

    // ---- 2. 只有 tools_bridge 一个文件 use crate::tools ----
    let prompt_files = rust_files(&prompt_dir);
    let mut bridge_users: Vec<String> = Vec::new();
    for path in &prompt_files {
        let source = fs::read_to_string(path).unwrap_or_else(|err| panic!("read {path:?}: {err}"));
        if use_statements(&source)
            .iter()
            .any(|statement| statement.contains("crate::tools"))
        {
            bridge_users.push(
                path.file_name()
                    .expect("file name")
                    .to_string_lossy()
                    .to_string(),
            );
        }
    }
    assert_eq!(
        bridge_users,
        vec!["tools_bridge.rs".to_string()],
        "tools_bridge.rs is the only file that uses crate::tools"
    );
    assert!(
        prompt_dir.join("tools_bridge.rs").is_file(),
        "src/system_prompt/tools_bridge.rs exists"
    );

    // 值层四个文件既不 use 服务 / 注册表面，也不碰工具注册表（方案 §4.1 硬约束 1 / 2）。
    for module in ["values", "context", "fault", "order"] {
        let source = fs::read_to_string(prompt_dir.join(format!("{module}.rs")))
            .unwrap_or_else(|err| panic!("read {module}.rs: {err}"));
        for statement in use_statements(&source) {
            assert!(
                !statement.contains("crate::tools") && !statement.contains("tools_bridge"),
                "src/system_prompt/{module}.rs is the value layer and must not reach tools: {statement}"
            );
            assert!(
                !statement.contains("::service") && !statement.contains("::layers"),
                "src/system_prompt/{module}.rs is the value layer and must not import the service surface: {statement}"
            );
        }
    }

    // ---- 3. mod.rs 声明 + 模块表；error.rs 的 37 条 session.* 码表不变 ----
    let mod_source = fs::read_to_string(prompt_dir.join("mod.rs")).expect("read mod.rs");
    assert!(
        mod_source.contains("pub mod tools_bridge;"),
        "src/system_prompt/mod.rs declares the tools_bridge submodule"
    );
    assert!(
        mod_source.contains("tools_bridge`]"),
        "src/system_prompt/mod.rs carries the tools_bridge row in the module table"
    );
    assert_eq!(
        ErrorCode::ALL.len(),
        37,
        "error.rs keeps the 37 session.* codes (PromptFault is not in the code table, E11)"
    );

    // ---- 4. tools/service.rs 的 tool_names 是只读加法 ----
    let tools_service =
        fs::read_to_string(tools_dir.join("service.rs")).expect("read src/tools/service.rs");
    assert!(
        tools_service.contains(
            "pub fn tool_names(&self, scope: Option<&ScopeKey>) -> Result<ToolNames, ToolFault>"
        ),
        "tool_names has the documented read-only signature"
    );
    let body = fn_body_lines(&tools_service, "pub fn tool_names(");
    assert!(
        body.len() <= 5,
        "tool_names stays a 5-line-or-less read-only addition (got {body:?})"
    );
    let body_text = body.join(" ");
    assert!(
        body_text.contains("layers.names(scope)"),
        "tool_names only delegates to ToolLayers::names: {body_text}"
    );
    assert!(
        body_text.contains("ToolFault::Composition"),
        "CompositionFault maps to ToolFault::Composition: {body_text}"
    );
    // 既有方法与导出仍在（纯加法）。
    for method in [
        "pub fn register(",
        "pub fn include(",
        "pub fn restrict(",
        "pub fn get_all(",
        "pub fn get(",
        "pub fn on_change(",
        "pub fn diagnostics(",
    ] {
        assert!(
            tools_service.contains(method),
            "src/tools/service.rs keeps {method}"
        );
    }
    let tools_mod = fs::read_to_string(tools_dir.join("mod.rs")).expect("read src/tools/mod.rs");
    assert!(
        tools_mod.contains("ToolNames") && tools_mod.contains("pub use layers::{"),
        "src/tools/mod.rs still re-exports the layers surface (ToolNames included)"
    );

    // ---- 5. 插件接入：TOOLS 解析不到 ⇒ 什么都不注册；可解析 ⇒ 恰一个内置 provider ----
    {
        let harness = prompt_harness();
        assert_eq!(
            harness.prompt.diagnostics().tool_providers,
            0,
            "without TOOLS the plugin registers no built-in provider"
        );
        let assembly = harness
            .assemble(&AssembleContext::new())
            .expect("assemble without a tools service");
        assert!(assembly.tools.is_empty(), "an empty tool set, no error");
        assert_eq!(harness.prompt.diagnostics().assemblies, 1);
    }
    {
        let harness = prompt_harness_with_tools();
        assert_eq!(
            harness.prompt.prompt.diagnostics().tool_providers,
            1,
            "with TOOLS the plugin registers exactly one built-in provider"
        );
        harness
            .tools
            .register(&harness.prompt.root, Rc::new(success_tool("bash")))
            .expect("register bash");
        let assembly = harness
            .prompt
            .assemble(&AssembleContext::new())
            .expect("assemble with tools");
        assert_eq!(
            assembly
                .tools
                .iter()
                .map(|schema| schema.name.as_str())
                .collect::<Vec<_>>(),
            vec!["bash"],
            "the built-in provider contributes the visible tool definitions"
        );
    }

    // ---- 6. tool_names 访问器的运行面：只读层表、不选根 ----
    {
        let base = tools_base();
        base.tools
            .register(&base.root, Rc::new(success_tool("global")))
            .expect("register global tool");
        let key = ScopeKey::new();
        let scope = create_scope(
            &base.root,
            key.clone(),
            &CreateScopeOptions { parent: None },
        )
        .expect("scope");
        base.tools
            .register(scope.ctx(), Rc::new(success_tool("own")))
            .expect("register scoped tool");
        let names = base.tools.tool_names(Some(&key)).expect("tool_names");
        assert!(
            names.restrictable.contains("global"),
            "inherited names are restrictable"
        );
        assert!(
            !names.restrictable.contains("own"),
            "own registrations are not restrictable"
        );
        assert!(
            names.known.contains("global") && names.known.contains("own"),
            "known = restrictable union own layer"
        );
        // 没有活根时 get_all 仍回 RegistryUnavailable（既有行为），tool_names 读层表不选根。
        assert!(
            base.tools.get_all(None).is_err(),
            "get_all keeps requiring a live root"
        );
        let names = base
            .tools
            .tool_names(None)
            .expect("tool_names without a root");
        assert!(names.known.contains("global"));
    }
}
