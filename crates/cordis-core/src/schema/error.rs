//! 校验失败与配置路径（S2、S13、API-18）。

use std::fmt;

/// 配置路径的一段（S2）。
///
/// `Display` 的拼法：`Key` 拼 `.key`、`Index` 拼 `[i]`、`DictKey` 拼 `[<key>]`（字典键的占位段，
/// 代替 dsh 的 symbol 形态）、`Wildcard` 拼 `[*]`（数组元素 / 字典值 / 变换内层的 volatile 路径校验段）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PathSeg {
    /// 对象字段或字典值的键名。
    Key(String),
    /// 数组 / 元组 / 联合成员的下标。
    Index(usize),
    /// 字典键位置（键 schema 校验的占位路径段，没有具体键名）。
    DictKey,
    /// 数组元素 / 字典值 / 变换内层的通配位置（volatile 路径校验用）。
    Wildcard,
}

impl fmt::Display for PathSeg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathSeg::Key(key) => write!(f, ".{key}"),
            PathSeg::Index(index) => write!(f, "[{index}]"),
            PathSeg::DictKey => f.write_str("[<key>]"),
            PathSeg::Wildcard => f.write_str("[*]"),
        }
    }
}

/// 配置路径：`$.` / `[i]` / `[<key>]` 的段序列（S2）。
///
/// `Display` 以 `$` 起头；空路径就是 `$`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ConfigPath {
    segments: Vec<PathSeg>,
}

impl ConfigPath {
    /// 空路径（根，显示为 `$`）。
    pub fn new() -> ConfigPath {
        ConfigPath {
            segments: Vec::new(),
        }
    }

    /// 从段序列构造。
    pub fn from_segments(segments: impl IntoIterator<Item = PathSeg>) -> ConfigPath {
        ConfigPath {
            segments: segments.into_iter().collect(),
        }
    }

    /// 段序列。
    pub fn segments(&self) -> &[PathSeg] {
        &self.segments
    }

    /// 是否为空路径（根）。
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// 追加一段。
    pub fn push(&mut self, segment: PathSeg) {
        self.segments.push(segment);
    }

    /// 复制一份并追加一段（解析时构造子路径用）。
    pub fn with(&self, segment: PathSeg) -> ConfigPath {
        let mut path = self.clone();
        path.segments.push(segment);
        path
    }
}

impl From<Vec<PathSeg>> for ConfigPath {
    fn from(segments: Vec<PathSeg>) -> ConfigPath {
        ConfigPath { segments }
    }
}

impl From<ConfigPath> for Vec<PathSeg> {
    fn from(path: ConfigPath) -> Vec<PathSeg> {
        path.segments
    }
}

impl fmt::Display for ConfigPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("$")?;
        for segment in &self.segments {
            write!(f, "{segment}")?;
        }
        Ok(())
    }
}

/// 一条校验失败（S2）：消息主体 + 路径。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    /// 消息主体（保持 dsh 的英文原文；值用 `serde_json` 打印，见 S13 的差异记录）。
    pub message: String,
    /// 出错位置。
    pub path: ConfigPath,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{} {}", self.path, self.message)
        }
    }
}

/// 配置值校验失败（S2、§7.3：与 `EntryValidationError` 是两套形状，不合并）。
///
/// `Display` 打 `invalid config:` 列表（每条是「路径 + 消息」，根路径不带前缀）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationError {
    /// 失败列表（至少一条）。
    pub issues: Vec<Issue>,
}

impl ValidationError {
    /// 单条失败、根路径（`Config::validate` 手写实现的默认错误形状，也供 `Transform` 回调返回）。
    pub fn new(message: impl Into<String>) -> ValidationError {
        ValidationError {
            issues: vec![Issue {
                message: message.into(),
                path: ConfigPath::new(),
            }],
        }
    }

    /// 单条失败、指定路径。
    pub fn at(path: &ConfigPath, message: impl Into<String>) -> ValidationError {
        ValidationError {
            issues: vec![Issue {
                message: message.into(),
                path: path.clone(),
            }],
        }
    }

    /// 用一条 `Issue` 构造。
    pub fn from_issue(issue: Issue) -> ValidationError {
        ValidationError {
            issues: vec![issue],
        }
    }

    /// 给还没带路径的 issue 补上路径（`Transform` 回调返回的错误没有路径；解析器补当前路径）。
    pub fn attach_path(mut self, path: &ConfigPath) -> ValidationError {
        for issue in &mut self.issues {
            if issue.path.is_empty() {
                issue.path = path.clone();
            }
        }
        self
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid config:")?;
        for issue in &self.issues {
            write!(f, "\n  - {issue}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ValidationError {}
