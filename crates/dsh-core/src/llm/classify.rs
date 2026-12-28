//! 失败文案的词法分类（P1-03 方案 §5.3 / D-P1-03-07）：上下文超限与额度耗尽。
//!
//! 用词法匹配代替正则（不引 `regex`）：`detail` 是 `type` + `code` + `message` 拼成的一行，
//! 小写化、把 `_` / `-` 归一成空格、按非字母数字切成词之后逐条判（规则表见方案 §5.3）。
//! 失败的值与码表在 [`super::failure`]，这里只做文案判定。

use super::failure::LlmFailureCode;

/// 小写化并把 `_` / `-` 归一成空格（规则表里「同句」的边界按归一词序列判）。
fn normalized(detail: &str) -> String {
    detail
        .to_lowercase()
        .chars()
        .map(|c| if c == '_' || c == '-' { ' ' } else { c })
        .collect()
}

/// 切成小写词（非 ASCII 字母数字都当分隔符）。
fn tokens(detail: &str) -> Vec<String> {
    normalized(detail)
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn is_window_word(word: &str) -> bool {
    matches!(word, "length" | "window")
}

fn is_overflow_word(word: &str) -> bool {
    word.starts_with("exceed") || word.starts_with("overflow")
}

/// 文案是否在说「上下文超限」（方案 §5.3 的规则表，小写化后的 `detail`）。
pub fn is_context_window_exceeded(detail: &str) -> bool {
    let words = tokens(detail);
    let count = words.len();
    for i in 0..count {
        // 规则 1：context length / window 紧跟 exceed* / overflow* / limit exceeded。
        if words[i] == "context" && i + 1 < count && is_window_word(&words[i + 1]) && i + 2 < count
        {
            let next = &words[i + 2];
            let overflow = is_overflow_word(next)
                || (next == "limit" && i + 3 < count && is_overflow_word(&words[i + 3]));
            if overflow {
                return true;
            }
        }
        // 规则 2：maximum / max [allowed | supported] context length / window。
        if words[i] == "maximum" || words[i] == "max" {
            let mut j = i + 1;
            if j < count && (words[j] == "allowed" || words[j] == "supported") {
                j += 1;
            }
            if j + 1 < count && words[j] == "context" && is_window_word(&words[j + 1]) {
                return true;
            }
        }
        // 规则 3：<request | prompt | input | message(s)> [is | are] too large / long for … context
        if matches!(
            words[i].as_str(),
            "request" | "prompt" | "input" | "message" | "messages"
        ) {
            let mut j = i + 1;
            if j < count && (words[j] == "is" || words[j] == "are") {
                j += 1;
            }
            if j + 2 < count
                && words[j] == "too"
                && (words[j + 1] == "large" || words[j + 1] == "long")
                && words[j + 2] == "for"
            {
                // for 之后同一句内（最多再看三个词）出现 context。
                let start = j + 3;
                let end = (start + 3).min(count);
                if (start..end).any(|k| words[k] == "context") {
                    return true;
                }
                // 同义句：… too large / long for (this | the) model。
                if start + 1 < count
                    && (words[start] == "this" || words[start] == "the")
                    && words[start + 1] == "model"
                {
                    return true;
                }
            }
        }
    }
    // 规则 4：context 前后 40 个字符内同时出现 exceed / overflow / larger than。
    let chars: Vec<char> = normalized(detail).chars().collect();
    let needle = ['c', 'o', 'n', 't', 'e', 'x', 't'];
    let mut start = 0;
    while start + needle.len() <= chars.len() {
        if chars[start..start + needle.len()] == needle {
            let from = start.saturating_sub(40);
            let to = (start + needle.len() + 40).min(chars.len());
            let window: String = chars[from..to].iter().collect();
            if window.contains("exceed")
                || window.contains("overflow")
                || window.contains("larger than")
            {
                return true;
            }
        }
        start += 1;
    }
    false
}

/// 文案是否在说「额度耗尽」（方案 §5.3 的规则表，小写化后的 `detail`）。
pub fn is_quota_exceeded(detail: &str) -> bool {
    let words = tokens(detail);
    let count = words.len();
    for i in 0..count {
        // 规则 1：insufficient quota / balance / credit(s)。
        if words[i] == "insufficient"
            && i + 1 < count
            && matches!(
                words[i + 1].as_str(),
                "quota" | "balance" | "credit" | "credits"
            )
        {
            return true;
        }
        // 规则 2：quota / usage limit 后跟 exceeded / exhausted / reached。
        if words[i] == "quota"
            && i + 1 < count
            && matches!(words[i + 1].as_str(), "exceeded" | "exhausted" | "reached")
        {
            return true;
        }
        if words[i] == "usage"
            && i + 2 < count
            && words[i + 1] == "limit"
            && matches!(words[i + 2].as_str(), "exceeded" | "exhausted" | "reached")
        {
            return true;
        }
        // 规则 3：exceed(s | ed) [your | the] [current] quota。
        if words[i].starts_with("exceed") {
            let mut j = i + 1;
            if j < count && (words[j] == "your" || words[j] == "the") {
                j += 1;
            }
            if j < count && words[j] == "current" {
                j += 1;
            }
            if j < count && words[j] == "quota" {
                return true;
            }
        }
        // 规则 4：balance / credit(s) 后跟 exhausted / depleted。
        if matches!(words[i].as_str(), "balance" | "credit" | "credits")
            && i + 1 < count
            && matches!(words[i + 1].as_str(), "exhausted" | "depleted")
        {
            return true;
        }
        // 规则 5：out of credit(s) / budget。
        if words[i] == "out"
            && i + 2 < count
            && words[i + 1] == "of"
            && matches!(words[i + 2].as_str(), "credit" | "credits" | "budget")
        {
            return true;
        }
    }
    false
}

/// 把一行文案分类成对应的失败码：上下文超限 ⇒ `CONTEXT_WINDOW_EXCEEDED`，额度耗尽 ⇒ `QUOTA`，
/// 都不是 ⇒ `None`（由调用方按状态码 / 类型分类）。
pub fn classify_detail(detail: &str) -> Option<LlmFailureCode> {
    if is_context_window_exceeded(detail) {
        Some(LlmFailureCode::ContextWindowExceeded)
    } else if is_quota_exceeded(detail) {
        Some(LlmFailureCode::Quota)
    } else {
        None
    }
}
