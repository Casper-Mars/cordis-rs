//! 文本读取器（P1-03 方案 §4.2 的 `content.rs`）：`extract_text_content`。
//!
//! 只读 `text` 块、按内容顺序拼接；其余块既不产出文本也不产出分隔符。整份 crate 只留这一个
//! 文本读取器，别处不要各写一份。

use crate::values::ContentBlock;

/// 提取并连接内容里的 `text` 块（按内容顺序；其余块不产出文本也不产出分隔符）。
///
/// - `separator`：相邻两块文本之间插入的串（空串 = 直接拼）；
/// - `trim`：每块先 `trim()` 并丢掉空块（空块也不占分隔符）。
///
/// 没有任何 `text` 块时回空串；不改内容。
pub fn extract_text_content(blocks: &[ContentBlock], separator: &str, trim: bool) -> String {
    let mut texts: Vec<String> = blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect();
    if trim {
        texts = texts
            .into_iter()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
            .collect();
    }
    texts.join(separator)
}
