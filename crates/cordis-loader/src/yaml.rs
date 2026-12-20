//! YAML 1.2 core 解析与源码位置（L8）。
//!
//! 语义来源：设计 `docs/tech/m2-config-loader-design-v1.0.md` §6.7（YAML 层的职责 / 位置口径）、
//! §8.7（解析器判据 / 位置链）、D-M2-18 / D-M2-20；账本 `docs/parity.md` L8、L9；行为断言
//! S-YML-01–03；上游 `vendor/include/src/index.ts` 的 `parseEntryYaml` / `unresolvedAliases` /
//! `seek` 与 `scripts/cordis-entry-yaml.spec.ts`、`scripts/cordis-loader-rc9.spec.ts`。
//!
//! 四条口径（写成代码而不是约定）：
//!
//! - **YAML 1.2 core**（不是 1.1）：`yes` / `on` / `no` / `off` 是字符串，`0123` 是十进制 123
//!   （不是八进制 83），`0b101` 是字符串（1.2 core 没有二进制），`2001-01-01` 是字符串（core 没有
//!   时间戳），`0o17` = 15、`0x1F` = 31。只有 plain 标量过 schema；引号与块标量一律是字符串。
//! - **`.json` 与 `.yaml` / `.yml` 走同一条解析**（JSON 是 YAML 1.2 的子集）：位置与形状口径只有一套。
//! - **位置 1 基**：行 1 基、列 1 基，**列按 UTF-16 code units** 计（对齐 dsh 的列号口径；Rust 是
//!   UTF-8，所以由 LineMap 从「字符下标」换算）。
//! - **`!!js` 只识别不求值**（D9）：报 [`YamlErrorKind::ExpressionUnsupported`]，`code()` 是
//!   `config.expression_unsupported`，带源位置，不产出表达式节点。
//!
//! 失败判定沿用 dsh 的顺序：**解析器的 error 先，未知 tag / `!!js` 这类形状错其次，未解析 alias
//! 最后**（dsh 那边 alias 不报错，是 `toJS()` 之后才失败，所以它排在 `document.warnings` 之后）。
//! **第一条即返回**——配置文件的其余部分不再解析。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

use cordis_core::ErrorCode;
use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser, Tag};
use yaml_rust2::scanner::{Marker, ScanError, Scanner, TScalarStyle, Token, TokenType};

use crate::value::{ConfigObject, ConfigValue};

/// YAML core schema 的 tag 前缀（`!!int` 之类的规范形态）。
const CORE_PREFIX: &str = "tag:yaml.org,2002:";

/// Loader 的表达式 tag：`!!js` 的规范形态（认识的 tag，但 M2 不求值）。
const JS_TAG: &str = "tag:yaml.org,2002:js";

/// 定位时最多跳多少次别名（环保护；正常文档用不到，别名链的深度就是跳数）。设计 §8.7 的位置口径。
const MAX_ALIAS_HOPS: usize = 256;

/// 值路径的一段：把「配置值路径」映射到源码位置时用（[`Document::locate`]）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathSeg {
    /// 对象键。
    Key(Rc<str>),
    /// 数组下标。
    Index(usize),
}

/// 源码位置：**1 基**行、**1 基**列，列按 **UTF-16 code units** 计（设计 §6.7、D-M2-20）。
///
/// `Display` 与 [`format_location`] 都打成 `file:line:column`（dsh 的 `formatLocation` 形状）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLocation {
    /// 文件名（调用方给的名字，报错与日志里原样打印）。
    pub filename: String,
    /// 1 基行号。
    pub line: u32,
    /// 1 基列号，按 UTF-16 code units 计。
    pub column: u32,
}

impl fmt::Display for SourceLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.filename, self.line, self.column)
    }
}

/// `file:line:column`（dsh 的 `formatLocation` / `formatIssue` 形状）。
pub fn format_location(location: &SourceLocation) -> String {
    location.to_string()
}

/// 解析失败的分类（`#[non_exhaustive]`：后续实现可能加）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum YamlErrorKind {
    /// 解析器报的语法错。
    Syntax,
    /// 未知 tag（`!!binary` / `!custom` …）——dsh 那边是 warning，这里当致命错（设计的边界）。
    UnknownTag,
    /// 显式 core tag 解不出值（`!!int foo`）。
    InvalidTagValue,
    /// 同一个对象里出现重复键（dsh 的 `Map keys must be unique`）。
    DuplicateKey,
    /// 映射的键不是标量。
    NonScalarKey,
    /// 一份文件里有多份 YAML 文档。
    MultipleDocuments,
    /// `*x` 在整份文档里找不到 `&x`。
    UnresolvedAlias,
    /// `*x` 出现了，但 `&x` 在它后面（dsh 的 `Alias *x must follow its anchor`）。
    AliasBeforeAnchor,
    /// `*x` 指向一个还没解析完的锚点（自引用 / 循环 alias）；`ConfigValue` 是 `Rc` 树，没有环。
    RecursiveAlias,
    /// `!!js`：认识的 tag，但 M2 不求值（D9）。
    ExpressionUnsupported,
}

/// 一次 YAML 解析失败：分类 + 文案 + 源位置。
///
/// `code()` 给出稳定的错误码：`!!js` 是 `config.expression_unsupported`（设计 §7.3 的 loader 族码），
/// 其余解析失败归 `loader.config_file`（`ConfigFileError` 的 `stage = parse`，见 §7.3）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YamlError {
    kind: YamlErrorKind,
    message: String,
    location: SourceLocation,
}

impl YamlError {
    fn new(kind: YamlErrorKind, message: String, location: SourceLocation) -> Self {
        Self {
            kind,
            message,
            location,
        }
    }

    /// 失败分类。
    pub fn kind(&self) -> YamlErrorKind {
        self.kind
    }

    /// 稳定错误码（设计 §7.3 的 loader 族五码）：`!!js` 是 `config.expression_unsupported`，
    /// 其余解析失败归 `loader.config_file`（`ConfigFileError` 的 `stage = parse`）。
    pub fn error_code(&self) -> ErrorCode {
        match self.kind {
            YamlErrorKind::ExpressionUnsupported => ErrorCode::ConfigExpressionUnsupported,
            _ => ErrorCode::LoaderConfigFile,
        }
    }

    /// 稳定可机读的错误码字符串（[`YamlError::error_code`] 的 `as_str()`）。
    pub fn code(&self) -> &'static str {
        self.error_code().as_str()
    }

    /// 给人读的原因（英文句式，对齐 dsh）。
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 出错位置（1 基行 / 列，列按 UTF-16）。
    pub fn location(&self) -> &SourceLocation {
        &self.location
    }
}

impl fmt::Display for YamlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (at {})", self.message, self.location)
    }
}

impl std::error::Error for YamlError {}

/// 字符下标 → 1 基行 / UTF-16 列（设计 §8.7 位置链里 `line_counter` 的落法）。
///
/// 解析器给的 marker 是「字符下标」（`Marker::index`），列是「0 基字符数」；dsh 的列号是
/// **UTF-16 code units**。换算不依赖保留源码字符串：建表时按 `char` 累计 `len_utf16()`。
#[derive(Debug)]
struct LineMap {
    /// 每一行行首的字符下标（第 0 项恒为 0）。
    line_starts: Vec<usize>,
    /// `utf16_prefix[i]` = 第 `i` 个字符之前的 UTF-16 code unit 数（尾部多一格 = 全文总长）。
    utf16_prefix: Vec<u32>,
}

impl LineMap {
    fn new(source: &str) -> Self {
        let mut line_starts = vec![0usize];
        let mut utf16_prefix = Vec::with_capacity(source.len() + 1);
        let mut total = 0u32;
        for (index, ch) in source.chars().enumerate() {
            utf16_prefix.push(total);
            total += ch.len_utf16() as u32;
            if ch == '\n' {
                line_starts.push(index + 1);
            }
        }
        utf16_prefix.push(total);
        Self {
            line_starts,
            utf16_prefix,
        }
    }

    /// 字符下标 → (1 基行, 1 基 UTF-16 列)。越界下标夹到最后。
    fn line_col(&self, offset: usize) -> (u32, u32) {
        let offset = offset.min(self.utf16_prefix.len() - 1);
        let line = match self.line_starts.binary_search(&offset) {
            Ok(index) => index,
            Err(index) => index - 1,
        };
        let line_start = self.line_starts[line];
        let column = self.utf16_prefix[offset] - self.utf16_prefix[line_start] + 1;
        (line as u32 + 1, column)
    }
}

/// 解析出的一份文档：值 + 每个节点的起始位置 + 行表。
///
/// 位置链（设计 §8.7）：解析产出 `Document`（值 + 节点范围 + 行表），[`Document::locate`] 是
/// 「路径 → 位置」的那一步（dsh 的 `seek`：**取最深的已存在祖先**）。patch 覆盖 / patch 内嵌
/// 两支的 `get_location` 在 entry 树的实现里，不在本模块。
#[derive(Debug)]
pub struct Document {
    filename: String,
    value: ConfigValue,
    nodes: Vec<NodeSpan>,
    /// 别名路径 → 它指向的锚点定义（惰性改写用：不复制定义子树，别名炸弹不会放大 `nodes`）。
    alias_sites: Vec<(Vec<PathSeg>, AnchorDefinition)>,
    lines: LineMap,
}

/// 一个节点的起始位置（`path` 是它的值路径，`offset` 是字符下标）。
#[derive(Debug)]
struct NodeSpan {
    path: Vec<PathSeg>,
    offset: usize,
    /// 这是个标量节点（`:235` 的 `isScalar(node)` 那一档）；集合与别名节点为 `false`。
    scalar: bool,
}

impl Document {
    /// 文件名（`SourceLocation::filename` 也是它）。
    pub fn filename(&self) -> &str {
        &self.filename
    }

    /// 解析出来的值。
    pub fn value(&self) -> &ConfigValue {
        &self.value
    }

    /// 取走值（不要位置时用）。
    pub fn into_value(self) -> ConfigValue {
        self.value
    }

    /// 字符下标 → (1 基行, 1 基 UTF-16 列)。
    pub fn line_pos(&self, char_offset: usize) -> (u32, u32) {
        self.lines.line_col(char_offset)
    }

    /// 路径 → 源码位置（dsh 的 `seek` 口径）：返回**最深的已存在祖先**的起始位置；
    /// 路径为空返回根节点的位置。空文档不会产出 `Document`，所以这里总是有根。
    ///
    /// 别名照 dsh 的方式走，**不复制子树**（每步线性扫 `nodes` 与 `alias_sites`，成本
    /// O(路径长 × (节点数 + 别名数))）：
    ///
    /// - 路径**穿过**别名（还有下一段要走）时改在锚点定义里继续走——dsh 循环头
    ///   `node = node.resolve(document)`；
    /// - 路径**停在**别名上时不解析——dsh 收尾 `isScalar(node) ? node.range : anchor` 里
    ///   `node` 还是 Alias，`isScalar` 为假 ⇒ 取别名节点记下的位置（映射值 = 持有它的键、
    ///   序列项 / 根 = 别名自己）；
    /// - 跳过去之后**下一段取不到**时回退到跳转前的持有位置（dsh 的 `anchor` 只在成功下降时
    ///   更新，`:223` / `:235`）；只有跳过去的定义节点自己是标量时才取那个标量的位置。
    ///
    /// 位置口径的规则正本见设计 §8.7 的「位置口径」条。
    pub fn locate(&self, path: &[PathSeg]) -> Option<SourceLocation> {
        let mut base: Vec<PathSeg> = Vec::new();
        let mut remaining = path;
        let mut hops = 0usize;
        // 答案取哪个节点的 offset：`anchor` 的角色——成功下降一步就换成那一层；跳过别名后只有
        // 「定义节点自己是标量」才换（集合沿用跳转前的那个持有位置）。
        let mut answer = base.clone();
        while !remaining.is_empty() {
            // 还要往下走：当前节点若是别名，跳到锚点定义（环保护：超过跳数就停在这一层）。
            if let Some(target) = self.alias_target(&base) {
                let Some(definition) = target.path.clone() else {
                    // 键上的锚点在模型里没有节点路径：实现直接返回键的位置（结果与 dsh 一致——
                    // dsh 解析出来的是键那个标量，`:235` 返回它的 range）。
                    return Some(self.location_at(target.offset));
                };
                hops += 1;
                if hops > MAX_ALIAS_HOPS {
                    break;
                }
                let scalar = self
                    .nodes
                    .iter()
                    .find(|node| node.path == definition)
                    .is_some_and(|node| node.scalar);
                if scalar {
                    answer = definition.clone();
                }
                base = definition;
                continue;
            }
            let mut next = base.clone();
            next.push(remaining[0].clone());
            // 这一段不存在 ⇒ 停在这一层（最深的已存在祖先）：答案就是 `anchor` 那个位置。
            if !self.nodes.iter().any(|node| node.path == next) {
                break;
            }
            base = next;
            answer = base.clone();
            remaining = &remaining[1..];
        }
        self.nodes
            .iter()
            .find(|node| node.path == answer)
            .map(|node| self.location_at(node.offset))
    }

    fn alias_target(&self, path: &[PathSeg]) -> Option<&AnchorDefinition> {
        self.alias_sites
            .iter()
            .find(|(alias_path, _)| alias_path.as_slice() == path)
            .map(|(_, target)| target)
    }

    fn location_at(&self, offset: usize) -> SourceLocation {
        let (line, column) = self.lines.line_col(offset);
        SourceLocation {
            filename: self.filename.clone(),
            line,
            column,
        }
    }
}

/// 解析配置文本（`.yaml` / `.yml` / `.json` 走同一条）。
///
/// - `Ok(None)`：**空文档**（空串、只有注释、或裸 `---`）——dsh 的 `parseEntryYaml` 返回
///   `undefined` 的那一档；`~` / `null` 是**值**，返回 `Ok(Some(Null))`。
/// - `Ok(Some(document))`：值 + 节点位置。
/// - `Err(error)`：第一条错（顺序见模块文档），带 `filename` 与 1 基行 / UTF-16 列。
///
/// 示例（`!!js` 是认识的 tag，报 `config.expression_unsupported` 且不求值）：
///
/// ```
/// use cordis_loader::yaml::{parse_entry_yaml, YamlErrorKind};
///
/// let error = parse_entry_yaml("cordis.yaml", "- id: a\n  config: !!js process.env.OFF\n").unwrap_err();
/// assert_eq!(error.kind(), YamlErrorKind::ExpressionUnsupported);
/// assert_eq!(error.code(), "config.expression_unsupported");
/// assert_eq!((error.location().line, error.location().column), (2, 16));
/// ```
pub fn parse_entry_yaml(filename: &str, source: &str) -> Result<Option<Document>, YamlError> {
    let lines = LineMap::new(source);
    let aliases = scan_aliases(source);
    let mut builder = Builder::new(filename, &lines, &aliases);
    let mut parser = Parser::new_from_str(source);

    if let Err(error) = parser.load(&mut builder, true) {
        // 解析器先撞上「未知锚点」时，这条其实就是 alias 错（dsh 那边 alias 不报解析错）；dsh 的顺序
        // 是 解析器的 error → warning（未知 tag / !!js）→ alias，所以先看建树时有没有更早的形状错。
        if is_unknown_anchor(&error) {
            if let Some(earlier) = builder.error.take() {
                return Err(earlier);
            }
            if let Some(alias_error) = builder.alias_error() {
                return Err(alias_error);
            }
        }
        return Err(builder.syntax_error(&error));
    }

    if let Some(error) = builder.error.take() {
        return Err(error);
    }
    let Builder {
        root,
        nodes,
        alias_sites,
        empty_document,
        ..
    } = builder;
    match root {
        Some(value) if !empty_document => Ok(Some(Document {
            filename: filename.to_owned(),
            value,
            nodes,
            alias_sites,
            lines,
        })),
        // 空文档：没有文档（空串 / 只有注释）或裸 ---（根节点是空 plain 标量，对齐 dsh 的
        // document.contents === null）。
        _ => Ok(None),
    }
}

/// 锚点 / 别名的名字扫描（只看名字与顺序，不建树）。
///
/// 为什么要有这一遍：yaml-rust2 的事件只带 anchor 的**编号**，名字在 scanner 的 token 里；而
/// S-YML-03 要求「未解析 alias」与「alias 在锚点之前」各报一条、文案不同（dsh 的两条文案要带上
/// *名字）。ScanError 只给位置不给名字，所以先用同一份源码扫一遍 token，按文档序判断每个 alias
/// 引用时锚点在不在。
#[derive(Debug, Default)]
struct AliasScan {
    /// 文档里出现过的锚点名字（判断「后面有没有定义」）。
    names: HashSet<String>,
    /// 第一个「引用时锚点还不存在」的 alias：(名字, 字符下标)。
    first_unresolved: Option<(String, usize)>,
}

fn scan_aliases(source: &str) -> AliasScan {
    let mut scan = AliasScan::default();
    let mut seen: HashSet<String> = HashSet::new();
    let mut scanner = Scanner::new(source.chars());
    loop {
        match scanner.next_token() {
            Ok(Some(Token(mark, token))) => match token {
                TokenType::Anchor(name) => {
                    seen.insert(name.clone());
                    scan.names.insert(name);
                }
                TokenType::Alias(name)
                    if !seen.contains(&name) && scan.first_unresolved.is_none() =>
                {
                    scan.first_unresolved = Some((name, mark.index()));
                }
                _ => {}
            },
            Ok(None) => break,
            // 扫描阶段的语法错不在这里报：解析器那一遍会给出（并且优先级更高）。
            Err(_) => break,
        }
    }
    scan
}

/// yaml-rust2 对「alias 指向不存在的锚点」给的 ScanError 文案：判据只认这一处常量，文案一改就会
/// 红在 `the_unknown_anchor_wording_is_pinned` 上（不会静默把 alias 错降级成 Syntax）。
const UNKNOWN_ANCHOR_INFO: &str = "unknown anchor";

/// 解析器的「未知锚点」错就是 alias 错（见 [parse_entry_yaml] 的顺序说明）。
fn is_unknown_anchor(error: &ScanError) -> bool {
    error.info().contains(UNKNOWN_ANCHOR_INFO)
}

/// 建树：事件 → `ConfigValue` + 每个节点的起始位置。
struct Builder<'a> {
    filename: &'a str,
    lines: &'a LineMap,
    aliases: &'a AliasScan,
    stack: Vec<Frame>,
    root: Option<ConfigValue>,
    nodes: Vec<NodeSpan>,
    /// 锚点编号 → 已成形节点（`Rc` 共享：alias 复用同一节点，写回层才看得出共享身份）。
    anchors: HashMap<usize, ConfigValue>,
    /// 锚点编号 → 定义位置（「路径穿过别名」要跳到它，见设计 §8.7）。
    anchor_definitions: HashMap<usize, AnchorDefinition>,
    /// 别名路径 → 它指向的锚点定义（交给 `Document` 做惰性改写，不复制子树）。
    alias_sites: Vec<(Vec<PathSeg>, AnchorDefinition)>,
    /// 第一条形状错（未知 tag / `!!js` / 重复键 / 非标量键 / 多文档 / 循环 alias）。
    error: Option<YamlError>,
    documents: usize,
    empty_document: bool,
}

/// 一个锚点的定义位置（设计 §8.7 的位置口径：dsh 的 `seek` 会 `node = node.resolve(document)` 下潜到
/// 锚点定义，所以别名那条路径要能定位到定义里的节点）。
#[derive(Clone, Debug)]
struct AnchorDefinition {
    /// 定义节点在文档里的路径（值上的锚点：标量 / 集合都有）。键上的锚点没有节点路径（`None`）——
    /// 键在模型里不是节点。
    path: Option<Vec<PathSeg>>,
    /// 定义节点自己的起点（键上的锚点就是那个键的起点）。
    offset: usize,
}

/// 建树用的栈帧。
enum Frame {
    Sequence {
        path: Vec<PathSeg>,
        items: Vec<ConfigValue>,
        anchor: usize,
        start: usize,
    },
    Mapping {
        path: Vec<PathSeg>,
        object: ConfigObject,
        /// 已读出、还没配上值的键（`None` = 下一个节点是键）。
        key: Option<Rc<str>>,
        /// 这个键在源码里的起点：**键持有的集合节点**用它的位置（见 `Builder::push_value`）。
        key_offset: Option<usize>,
        /// 首个键的起点：序列项里的块映射节点取它的位置（yaml-rust2 的 `MappingStart` marker
        /// 落在首个键之后的冒号上，不是集合的起点）。
        first_key_offset: Option<usize>,
        anchor: usize,
        start: usize,
    },
}

impl<'a> Builder<'a> {
    fn new(filename: &'a str, lines: &'a LineMap, aliases: &'a AliasScan) -> Self {
        Self {
            filename,
            lines,
            aliases,
            stack: Vec::new(),
            root: None,
            nodes: Vec::new(),
            anchors: HashMap::new(),
            anchor_definitions: HashMap::new(),
            alias_sites: Vec::new(),
            error: None,
            documents: 0,
            empty_document: false,
        }
    }

    fn location(&self, offset: usize) -> SourceLocation {
        let (line, column) = self.lines.line_col(offset);
        SourceLocation {
            filename: self.filename.to_owned(),
            line,
            column,
        }
    }

    /// 记第一条形状错；记下之后不再建树（但继续把事件吞掉，好让解析器把话说完）。
    fn fail(&mut self, kind: YamlErrorKind, message: String, offset: usize) {
        if self.error.is_none() {
            self.error = Some(YamlError::new(kind, message, self.location(offset)));
        }
    }

    fn syntax_error(&self, error: &ScanError) -> YamlError {
        YamlError::new(
            YamlErrorKind::Syntax,
            error.info().to_owned(),
            self.location(error.marker().index()),
        )
    }

    fn alias_error(&self) -> Option<YamlError> {
        let (name, offset) = self.aliases.first_unresolved.as_ref()?;
        let (kind, message) = if self.aliases.names.contains(name) {
            (
                YamlErrorKind::AliasBeforeAnchor,
                format!("Alias *{name} must follow its anchor"),
            )
        } else {
            (
                YamlErrorKind::UnresolvedAlias,
                format!("Unresolved alias: *{name}"),
            )
        };
        Some(YamlError::new(kind, message, self.location(*offset)))
    }

    /// 下一个节点是不是映射的键。
    fn expecting_key(&self) -> bool {
        matches!(self.stack.last(), Some(Frame::Mapping { key: None, .. }))
    }

    /// 记下一个键：键名 + 它的起点（键持有的集合值要用这个位置）。
    fn start_key(&mut self, text: Rc<str>, offset: usize) {
        if let Some(Frame::Mapping {
            key,
            key_offset,
            first_key_offset,
            ..
        }) = self.stack.last_mut()
        {
            *key = Some(text);
            *key_offset = Some(offset);
            if first_key_offset.is_none() {
                *first_key_offset = Some(offset);
            }
        }
    }

    /// 下一个值节点的路径（键位置返回 `None`）。
    fn value_path(&self) -> Option<Vec<PathSeg>> {
        match self.stack.last() {
            None => Some(Vec::new()),
            Some(Frame::Sequence { path, items, .. }) => {
                let mut path = path.clone();
                path.push(PathSeg::Index(items.len()));
                Some(path)
            }
            Some(Frame::Mapping { path, key, .. }) => key.as_ref().map(|name| {
                let mut path = path.clone();
                path.push(PathSeg::Key(name.clone()));
                path
            }),
        }
    }

    fn handle(&mut self, event: Event, offset: usize) {
        if self.error.is_some() {
            return;
        }
        match event {
            Event::StreamStart | Event::StreamEnd | Event::DocumentEnd | Event::Nothing => {}
            Event::DocumentStart => {
                self.documents += 1;
                if self.documents > 1 {
                    self.fail(
                        YamlErrorKind::MultipleDocuments,
                        "Source contains multiple documents".into(),
                        offset,
                    );
                }
            }
            Event::Scalar(text, style, anchor, tag) => {
                self.scalar(&text, style, anchor, tag.as_ref(), offset)
            }
            Event::SequenceStart(anchor, tag) => {
                self.start_collection(anchor, tag.as_ref(), offset, true)
            }
            Event::MappingStart(anchor, tag) => {
                self.start_collection(anchor, tag.as_ref(), offset, false)
            }
            Event::SequenceEnd | Event::MappingEnd => self.end_collection(offset),
            Event::Alias(id) => self.alias(id, offset),
        }
    }

    fn scalar(
        &mut self,
        text: &str,
        style: TScalarStyle,
        anchor: usize,
        tag: Option<&Tag>,
        offset: usize,
    ) {
        if self.expecting_key() {
            // 键位与值位走**同一份** tag 校验：`!!js` 是认识的 tag（D9 → 报错带位置），未知 tag 与
            // 解不出的 core tag 同样不能因为「它是个键」就漏过去。
            let resolved = match resolve_scalar(text, style, tag) {
                Ok(value) => value,
                Err(ScalarError::Expression(expression)) => {
                    self.fail(
                        YamlErrorKind::ExpressionUnsupported,
                        format!("YAML config expressions (!!js) are not supported; replace {expression:?} with a static value"),
                        offset,
                    );
                    return;
                }
                Err(ScalarError::UnknownTag(tag)) => {
                    self.fail(
                        YamlErrorKind::UnknownTag,
                        format!("Unresolved tag: {tag}"),
                        offset,
                    );
                    return;
                }
                Err(ScalarError::InvalidValue(tag)) => {
                    self.fail(
                        YamlErrorKind::InvalidTagValue,
                        format!("Cannot resolve a scalar with tag {tag}"),
                        offset,
                    );
                    return;
                }
            };
            // 键名取原文（`123: v` 的键就是 "123"，与 core 解出的值无关）；键上的锚点登记的是
            // **core 解出来的值**（`&a 1: v` 之后 `other: *a` 是数字 `1`，与 dsh 一致——值位不丢类型），
            // 定义位置就是这个键的起点。
            if anchor != 0 {
                self.anchor_definitions
                    .insert(anchor, AnchorDefinition { path: None, offset });
                self.anchors.insert(anchor, resolved);
            }
            self.start_key(Rc::from(text), offset);
            return;
        }
        match resolve_scalar(text, style, tag) {
            Ok(value) => {
                // 根节点是「无 tag 的 plain 空标量」⇒ 空文档（裸 ---），对齐 dsh 的 contents === null。
                if self.stack.is_empty() && text.is_empty() && style == TScalarStyle::Plain && tag.is_none() {
                    self.empty_document = true;
                    return;
                }
                self.push_value(value, offset, anchor, true);
            }
            Err(ScalarError::Expression(expression)) => self.fail(
                YamlErrorKind::ExpressionUnsupported,
                format!("YAML config expressions (!!js) are not supported; replace {expression:?} with a static value"),
                offset,
            ),
            Err(ScalarError::UnknownTag(tag)) => self.fail(YamlErrorKind::UnknownTag, format!("Unresolved tag: {tag}"), offset),
            Err(ScalarError::InvalidValue(tag)) => {
                self.fail(YamlErrorKind::InvalidTagValue, format!("Cannot resolve a scalar with tag {tag}"), offset);
            }
        }
    }

    fn start_collection(
        &mut self,
        anchor: usize,
        tag: Option<&Tag>,
        offset: usize,
        sequence: bool,
    ) {
        if self.expecting_key() {
            self.fail(
                YamlErrorKind::NonScalarKey,
                "Map keys must be scalars".into(),
                offset,
            );
            return;
        }
        // 集合上的 tag：core 的 !!seq / !!map 认（没有额外语义），!!js 与其它一律拒。
        if let Some(tag) = tag {
            let canonical = canonical_tag(tag);
            let wanted = if sequence { "seq" } else { "map" };
            if canonical == JS_TAG {
                self.fail(
                    YamlErrorKind::ExpressionUnsupported,
                    format!("YAML config expressions (!!js) are not supported; replace the {wanted} with a static value"),
                    offset,
                );
                return;
            }
            if canonical != format!("{CORE_PREFIX}{wanted}") {
                // core tag 打在不相搭的集合上（`!!seq {…}` / `!!str [...]`）：这是「认识的 tag
                // 解不出值」，不是未知 tag。
                self.fail(
                    YamlErrorKind::InvalidTagValue,
                    format!("Cannot resolve a collection with tag {canonical}"),
                    offset,
                );
                return;
            }
        }
        let Some(path) = self.value_path() else {
            self.fail(
                YamlErrorKind::NonScalarKey,
                "Map keys must be scalars".into(),
                offset,
            );
            return;
        };
        self.stack.push(if sequence {
            Frame::Sequence {
                path,
                items: Vec::new(),
                anchor,
                start: offset,
            }
        } else {
            Frame::Mapping {
                path,
                object: ConfigObject::new(),
                key: None,
                key_offset: None,
                first_key_offset: None,
                anchor,
                start: offset,
            }
        });
    }

    fn end_collection(&mut self, offset: usize) {
        let Some(frame) = self.stack.pop() else {
            self.fail(
                YamlErrorKind::Syntax,
                "unbalanced collection end".into(),
                offset,
            );
            return;
        };
        match frame {
            Frame::Sequence {
                items,
                anchor,
                start,
                ..
            } => self.push_value(ConfigValue::array(items), start, anchor, false),
            Frame::Mapping {
                object,
                anchor,
                start,
                first_key_offset,
                ..
            } => {
                // 序列项里的块映射取它自己首个键的位置（yaml-rust2 的 `MappingStart` marker 落在
                // 首个键之后的冒号上）；被键持有的映射另算——见 [`Builder::push_value`]。
                let position = first_key_offset.unwrap_or(start);
                self.push_value(ConfigValue::object(object), position, anchor, false)
            }
        }
    }

    fn alias(&mut self, id: usize, offset: usize) {
        if self.expecting_key() {
            // 别名也能当键（上游 YAML 库接受）：指向标量的别名用它的文本作键名；
            // 指向集合的别名当键才报 `NonScalarKey`（键在模型里只有字符串，不做复杂键）。
            match self.anchors.get(&id) {
                Some(value) => match key_text(value) {
                    Some(text) => self.start_key(Rc::from(text.as_str()), offset),
                    None => self.fail(
                        YamlErrorKind::NonScalarKey,
                        "Map keys must be scalars".into(),
                        offset,
                    ),
                },
                None => self.fail(
                    YamlErrorKind::RecursiveAlias,
                    "Alias refers to an anchor that has not finished parsing".into(),
                    offset,
                ),
            }
            return;
        }
        let Some(value) = self.anchors.get(&id).cloned() else {
            self.fail(
                YamlErrorKind::RecursiveAlias,
                "Alias refers to an anchor that has not finished parsing".into(),
                offset,
            );
            return;
        };
        // 位置口径见设计 §8.7：dsh 的 `seek` 只在循环头解析别名（`vendor/include/src/index.ts:220`），
        // 收尾 `isScalar(node) ? node.range : anchor`（`:235`）面对的 `node` 还是 Alias 节点本身
        // ⇒ **路径停在别名上一律取「持有它的位置」**（映射值 = 持有它的键、序列项 / 根 = 别名自己）。
        // `is_scalar = false` 一次覆盖这三种落点；路径**穿过**别名时由 `Document::locate` 按
        // `alias_sites` 跳到定义里继续走（惰性，不复制子树）。
        if let Some(alias_path) = self.value_path() {
            if let Some(definition) = self.anchor_definitions.get(&id).cloned() {
                self.alias_sites.push((alias_path, definition));
            }
        }
        // 共享节点：克隆 ConfigValue 只动 Rc，alias 与锚点上的节点身份相同（S21）。
        self.push_value(value, offset, 0, false);
    }

    /// 把一个已成形节点挂到父容器上，并记下它的起始位置。
    ///
    /// 位置规则只有一份，正本在设计 §8.7 的「位置口径」条（对齐 dsh 的 `seek`：标量取自己的 range，
    /// 非标量取「持有它的位置」）；这里只落实现：`is_scalar` 为真走「自己的起点」，为假且被映射键
    /// 持有就走那个键的起点（序列项 / 根走 `start`）。别名一律 `is_scalar = false`（dsh 的收尾
    /// `isScalar(node)` 对 Alias 节点为假）。
    fn push_value(&mut self, value: ConfigValue, start: usize, anchor: usize, is_scalar: bool) {
        enum Target {
            Root,
            Sequence {
                path: Vec<PathSeg>,
                index: usize,
            },
            Mapping {
                path: Vec<PathSeg>,
                key: Rc<str>,
                key_offset: Option<usize>,
            },
            MissingKey,
            DuplicateKey(Rc<str>),
        }
        let target = match self.stack.last() {
            None => Target::Root,
            Some(Frame::Sequence { path, items, .. }) => Target::Sequence {
                path: path.clone(),
                index: items.len(),
            },
            Some(Frame::Mapping {
                path,
                key,
                object,
                key_offset,
                ..
            }) => match key {
                None => Target::MissingKey,
                Some(name) if object.contains_key(name) => Target::DuplicateKey(name.clone()),
                Some(name) => Target::Mapping {
                    path: path.clone(),
                    key: name.clone(),
                    key_offset: *key_offset,
                },
            },
        };
        let (node_path, node_position) = match target {
            Target::Root => {
                self.root = Some(value.clone());
                (Vec::new(), start)
            }
            Target::Sequence { path, index } => {
                if let Some(Frame::Sequence { items, .. }) = self.stack.last_mut() {
                    items.push(value.clone());
                }
                (extend_path(path, PathSeg::Index(index)), start)
            }
            Target::Mapping {
                path,
                key,
                key_offset,
            } => {
                if let Some(Frame::Mapping {
                    object, key: slot, ..
                }) = self.stack.last_mut()
                {
                    *slot = None;
                    object.insert(key.clone(), value.clone());
                }
                let position = if is_scalar {
                    start
                } else {
                    key_offset.unwrap_or(start)
                };
                (extend_path(path, PathSeg::Key(key)), position)
            }
            Target::MissingKey => {
                self.fail(
                    YamlErrorKind::NonScalarKey,
                    "Map keys must be scalars".into(),
                    start,
                );
                return;
            }
            Target::DuplicateKey(name) => {
                self.fail(
                    YamlErrorKind::DuplicateKey,
                    format!("Map keys must be unique: {name}"),
                    start,
                );
                return;
            }
        };
        self.nodes.push(NodeSpan {
            path: node_path.clone(),
            offset: node_position,
            scalar: is_scalar,
        });
        if anchor != 0 {
            // 记下定义：路径穿过别名时改到这里继续走（定义节点的路径 + 它自己的起点），见设计 §8.7。
            self.anchor_definitions.insert(
                anchor,
                AnchorDefinition {
                    path: Some(node_path),
                    offset: node_position,
                },
            );
            self.anchors.insert(anchor, value);
        }
    }
}

impl MarkedEventReceiver for Builder<'_> {
    fn on_event(&mut self, ev: Event, mark: Marker) {
        self.handle(ev, mark.index());
    }
}

fn extend_path(mut path: Vec<PathSeg>, segment: PathSeg) -> Vec<PathSeg> {
    path.push(segment);
    path
}

/// 标量解不出来时的分类（映射到 [YamlErrorKind]）。
enum ScalarError {
    /// `!!js`：认识但不求值。
    Expression(String),
    /// 不认识的 tag（规范形态）。
    UnknownTag(String),
    /// 认识的 tag 但值不合语法（`!!int foo`）。
    InvalidValue(String),
}

/// tag 的规范形态：`handle + suffix`。
///
/// yaml-rust2 把 `!!` 归一成 `tag:yaml.org,2002:`、`!custom` 留成 `!` + `custom`、
/// `!<tag:yaml.org,2002:js>` 是空 handle + 全名——三种写法在这里落到同一个字符串上。
fn canonical_tag(tag: &Tag) -> String {
    format!("{}{}", tag.handle, tag.suffix)
}

/// 别名指向的标量 → 它能当键名的那段文本（集合不能当键：键在模型里只有字符串）。
///
/// 非字符串标量的文本口径按 **JS 的 `String()`**（dsh 那边键就是对象属性名）：`1.0` → `"1"`、
/// `NaN` → `"NaN"`、`Infinity` → `"Infinity"`、`-Infinity` → `"-Infinity"`。（≥1e21 的有限值
/// 这里给十进制全写、JS 给指数写法——差异记在设计 §8.7。）
fn key_text(value: &ConfigValue) -> Option<String> {
    match value {
        ConfigValue::Null => Some("null".to_owned()),
        ConfigValue::Bool(flag) => Some(flag.to_string()),
        ConfigValue::Int(number) => Some(number.to_string()),
        ConfigValue::Float(number) => Some(if number.is_nan() {
            "NaN".to_owned()
        } else if *number == f64::INFINITY {
            "Infinity".to_owned()
        } else if *number == f64::NEG_INFINITY {
            "-Infinity".to_owned()
        } else if *number == 0.0 {
            // JS 的 `String(-0)` 是 "0"（Rust 的 Display 给 "-0"）。
            "0".to_owned()
        } else {
            format!("{number}")
        }),
        ConfigValue::Str(text) => Some(text.to_string()),
        ConfigValue::Array(_) | ConfigValue::Object(_) => None,
    }
}

/// 标量 → `ConfigValue`（YAML 1.2 core，外加「`!!js` 是认识的 tag」）。
fn resolve_scalar(
    text: &str,
    style: TScalarStyle,
    tag: Option<&Tag>,
) -> Result<ConfigValue, ScalarError> {
    let Some(tag) = tag else {
        return Ok(match style {
            // 只有 plain 标量过 schema；引号与块标量一律是字符串（"~" 是那个字符串，'12' 是字符串）。
            TScalarStyle::Plain => core_plain(text),
            _ => ConfigValue::str(text),
        });
    };
    let canonical = canonical_tag(tag);
    if canonical == JS_TAG {
        return Err(ScalarError::Expression(text.to_owned()));
    }
    let Some(suffix) = canonical.strip_prefix(CORE_PREFIX) else {
        return Err(ScalarError::UnknownTag(canonical));
    };
    match suffix {
        "str" => Ok(ConfigValue::str(text)),
        "null" => core_null(text).ok_or(ScalarError::InvalidValue(canonical)),
        "bool" => core_bool(text).ok_or(ScalarError::InvalidValue(canonical)),
        "int" => core_int(text).ok_or(ScalarError::InvalidValue(canonical)),
        "float" => core_float(text)
            .map(ConfigValue::Float)
            .ok_or(ScalarError::InvalidValue(canonical)),
        _ => Err(ScalarError::UnknownTag(canonical)),
    }
}

/// YAML 1.2 core schema 的 plain 标量解析（§10.3.2）：null → bool → int → float → 字符串。
///
/// 不做 1.1 的那些形态：`yes` / `on` / `no` / `off` 不是布尔，`0123` 是十进制 123（不是八进制
/// 83），`0b101` 是字符串，`2001-01-01` 是字符串，`1_000` 是字符串，六十进制（`1:30`）是字符串。
fn core_plain(text: &str) -> ConfigValue {
    if let Some(value) = core_null(text) {
        return value;
    }
    if let Some(value) = core_bool(text) {
        return value;
    }
    if let Some(value) = core_int(text) {
        return value;
    }
    if let Some(value) = core_float(text) {
        return ConfigValue::Float(value);
    }
    ConfigValue::str(text)
}

fn core_null(text: &str) -> Option<ConfigValue> {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => Some(ConfigValue::Null),
        _ => None,
    }
}

fn core_bool(text: &str) -> Option<ConfigValue> {
    match text {
        "true" | "True" | "TRUE" => Some(ConfigValue::Bool(true)),
        "false" | "False" | "FALSE" => Some(ConfigValue::Bool(false)),
        _ => None,
    }
}

/// core schema 的整数字法：`[-+]?[0-9]+`（十进制，前导零照算十进制）/ `0o[0-7]+` / `0x[0-9a-fA-F]+`。
///
/// 十进制溢出 `i64` 时落成 `Float`（JS 只有一个 number，这里保留「数值还是数值」）；连 `i128`
/// 都放不下的整数由 `core_plain` 落到 `core_float`（纯数字串是合法浮点字法），同样是 `Float`。
fn core_int(text: &str) -> Option<ConfigValue> {
    let (radix, digits, negative) = if let Some(hex) = text.strip_prefix("0x") {
        (16, hex, false)
    } else if let Some(octal) = text.strip_prefix("0o") {
        (8, octal, false)
    } else {
        match text.as_bytes().first() {
            Some(b'-') => (10, &text[1..], true),
            Some(b'+') => (10, &text[1..], false),
            _ => (10, text, false),
        }
    };
    if digits.is_empty() || !digits.bytes().all(|byte| char::from(byte).is_digit(radix)) {
        return None;
    }
    let magnitude = i128::from_str_radix(digits, radix).ok()?;
    let value = if negative { -magnitude } else { magnitude };
    Some(match i64::try_from(value) {
        Ok(int) => ConfigValue::Int(int),
        Err(_) => ConfigValue::Float(value as f64),
    })
}

/// core schema 的浮点字法：`[-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?`，
/// 外加 `.inf` / `.Inf` / `.INF` 与 `.nan` / `.NaN` / `.NAN`。
fn core_float(text: &str) -> Option<f64> {
    match text {
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => return Some(f64::INFINITY),
        "-.inf" | "-.Inf" | "-.INF" => return Some(f64::NEG_INFINITY),
        ".nan" | ".NaN" | ".NAN" => return Some(f64::NAN),
        _ => {}
    }
    if !is_core_float_syntax(text) {
        return None;
    }
    text.parse::<f64>().ok()
}

fn is_core_float_syntax(text: &str) -> bool {
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(index) => (&text[..index], Some(&text[index + 1..])),
        None => (text, None),
    };
    let mantissa = mantissa.strip_prefix(['+', '-']).unwrap_or(mantissa);
    let digits_only = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    let mantissa_ok = match mantissa.strip_prefix('.') {
        Some(fraction) => !fraction.is_empty() && digits_only(fraction),
        None => match mantissa.find('.') {
            Some(index) => {
                let whole = &mantissa[..index];
                !whole.is_empty() && digits_only(whole) && digits_only(&mantissa[index + 1..])
            }
            None => !mantissa.is_empty() && digits_only(mantissa),
        },
    };
    let exponent_ok = exponent.is_none_or(|part| {
        let part = part.strip_prefix(['+', '-']).unwrap_or(part);
        !part.is_empty() && digits_only(part)
    });
    mantissa_ok && exponent_ok
}

/// 钉住 yaml-rust2 的文案：`is_unknown_anchor` 靠 [`UNKNOWN_ANCHOR_INFO`] 判定「这条 ScanError 是
/// alias 错而不是语法错」，crate 改文案这条会红，而不是静默降级。
#[cfg(test)]
mod wording_tests {
    use super::UNKNOWN_ANCHOR_INFO;
    use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
    use yaml_rust2::scanner::Marker;

    struct Sink;

    impl MarkedEventReceiver for Sink {
        fn on_event(&mut self, _event: Event, _mark: Marker) {}
    }

    #[test]
    fn the_unknown_anchor_wording_is_pinned() {
        let mut parser = Parser::new_from_str("- id: a\n  config: *missing\n");
        let error = parser
            .load(&mut Sink, true)
            .expect_err("unresolved alias should fail the parse");
        assert!(
            error.info().contains(UNKNOWN_ANCHOR_INFO),
            "yaml-rust2 changed the unresolved-alias wording: {}",
            error.info()
        );
    }
}
