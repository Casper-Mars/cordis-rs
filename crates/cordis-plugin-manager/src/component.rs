//! 组件接口静态检查（不执行插件代码）：校验 WebAssembly component 二进制并列出 imports/exports。
//!
//! 真实 WIT world 尚未定义（#5 需求阶段），因此这里只做**结构化报告**：列出组件顶层
//! import/export 名称，并提供 `unsatisfied_imports(host_known)` 让宿主把 #5 Linker 可满足的
//! 集合注入进来比对；不硬编码任何 WIT 版本或 host import 名单。

use crate::error::Error;

/// 组件二进制头：`\0asm` + component layer 版本 `0x0d 0x00 0x01 0x00`。
const COMPONENT_HEADER: [u8; 8] = [0x00, 0x61, 0x73, 0x6d, 0x0d, 0x00, 0x01, 0x00];

/// 组件接口静态报告：顶层 import / export 名称（保持出现顺序）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComponentInterface {
    /// 组件 import 名称（如 `cordis:plugin/host`）。
    pub imports: Vec<String>,
    /// 组件 export 名称（如 `pricing`）。
    pub exports: Vec<String>,
}

impl ComponentInterface {
    /// 给定宿主可满足的 import 集合，返回组件请求但宿主未提供的 import。
    pub fn unsatisfied_imports(&self, host_known: &[String]) -> Vec<String> {
        self.imports
            .iter()
            .filter(|i| !host_known.iter().any(|k| k == *i))
            .cloned()
            .collect()
    }
}

/// 校验产物是合法 WebAssembly component（不是 core module）并返回接口报告。
///
/// 错误码 `plugin.component_invalid`：魔数/层版本不对、组件结构校验失败、或 section 解析失败。
pub fn check_component(bytes: &[u8]) -> Result<ComponentInterface, Error> {
    if bytes.len() < 4 || &bytes[..4] != b"\0asm" {
        return Err(Error::ComponentInvalid(
            "不是 wasm 二进制（缺少 \\0asm 魔数）".to_owned(),
        ));
    }
    if bytes.len() < 8 || bytes[..8] != COMPONENT_HEADER {
        return Err(Error::ComponentInvalid(
            "不是 WebAssembly component（需要 component layer 0x0d 0x00 0x01 0x00；core module 0x01 0x00 0x00 0x00 不被接受）"
                .to_owned(),
        ));
    }
    let mut validator = wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all());
    validator
        .validate_all(bytes)
        .map_err(|e| Error::ComponentInvalid(format!("组件结构校验失败：{e}")))?;
    let mut imports = Vec::new();
    let mut exports = Vec::new();
    for payload in wasmparser::Parser::new(0x1000d).parse_all(bytes) {
        let payload =
            payload.map_err(|e| Error::ComponentInvalid(format!("组件 section 解析失败：{e}")))?;
        match payload {
            wasmparser::Payload::ComponentImportSection(reader) => {
                for item in reader {
                    let item = item.map_err(|e| {
                        Error::ComponentInvalid(format!("import section 解析失败：{e}"))
                    })?;
                    imports.push(item.name.0.to_owned());
                }
            }
            wasmparser::Payload::ComponentExportSection(reader) => {
                for item in reader {
                    let item = item.map_err(|e| {
                        Error::ComponentInvalid(format!("export section 解析失败：{e}"))
                    })?;
                    exports.push(item.name.0.to_owned());
                }
            }
            _ => {}
        }
    }
    Ok(ComponentInterface { imports, exports })
}
