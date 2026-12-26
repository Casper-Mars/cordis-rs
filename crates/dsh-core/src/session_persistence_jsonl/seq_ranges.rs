//! `sourceEventSeqs` 的 RLE（方案 §5.5；基线 `session-format-v1-to-v2/src/codec.ts` 的
//! `encodeSeqRanges` / `decodeSeqRanges`）。
//!
//! 落盘形状是「整数与 `[start, end]` 对混排的数组」：`[3, 4, [5, 7]]` 展开成 `[3, 4, 5, 6, 7]`。
//! 编码：输入严格递增时，连续段长度 ≥3 写 `[start, end]`、长度 2 写两个单值、长度 1 写单值；
//! 不严格递增时**原样写整数数组**。解码：逐条判，失败一律 `session.event_envelope`。

use serde_json::Value as JsonValue;

use crate::error::{DshError, ErrorCode};
use crate::session::MAX_SAFE_INTEGER;

fn range_error(detail: impl AsRef<str>) -> DshError {
    DshError::new(
        ErrorCode::EventEnvelope,
        format!("sourceEventSeqs: {}", detail.as_ref()),
    )
}

fn safe_count(value: &JsonValue, subject: &str) -> Result<u64, DshError> {
    value
        .as_u64()
        .filter(|raw| *raw <= MAX_SAFE_INTEGER)
        .ok_or_else(|| {
            range_error(format!(
                "{subject} must be a non-negative safe integer, got {value}"
            ))
        })
}

/// 把展平的源事件引用编成 RLE 数组（§5.5 的编码方向）。
///
/// 非严格递增 → 原样写整数数组；其余按「长度 ≥3 的连续段写 `[start, end]`」压。
pub fn encode_seq_ranges(values: &[u64]) -> Vec<JsonValue> {
    let strictly_increasing = values.windows(2).all(|pair| pair[1] > pair[0]);
    if !strictly_increasing {
        return values
            .iter()
            .map(|value| JsonValue::Number((*value).into()))
            .collect();
    }
    let mut output = Vec::new();
    let mut index = 0usize;
    while index < values.len() {
        let start = values[index];
        let mut end = start;
        while index + 1 < values.len() && values[index + 1] == end + 1 {
            index += 1;
            end += 1;
        }
        if end - start >= 2 {
            output.push(JsonValue::Array(vec![
                JsonValue::Number(start.into()),
                JsonValue::Number(end.into()),
            ]));
        } else {
            output.push(JsonValue::Number(start.into()));
            if end - start == 1 {
                output.push(JsonValue::Number(end.into()));
            }
        }
        index += 1;
    }
    output
}

/// 把 RLE 数组解回展平的源事件引用，并逐条判（§5.5 的解码方向）。
///
/// 规则：区间必须是 `[start, end]` 两元组、`start <= end`、`end < max_entries`、展开后无重复、
/// 每个值都小于 `max_entries`（= 本行的 `seq`）；**出现过区间**时展开结果必须严格递增。
pub fn decode_seq_ranges(value: &JsonValue, max_entries: u64) -> Result<Vec<u64>, DshError> {
    let Some(entries) = value.as_array() else {
        return Err(range_error(format!(
            "must be an array when present, got {value}"
        )));
    };
    let mut output: Vec<u64> = Vec::new();
    let mut has_range = false;
    for entry in entries {
        let Some(pair) = entry.as_array() else {
            output.push(safe_count(entry, "member")?);
            continue;
        };
        if pair.len() != 2 {
            return Err(range_error(format!(
                "range must be a [start, end] pair, got {entry}"
            )));
        }
        let start = safe_count(&pair[0], "range start")?;
        let end = safe_count(&pair[1], "range end")?;
        let span = end.saturating_sub(start).checked_add(1);
        if start > end
            || end >= max_entries
            || span.is_none_or(|span| span > max_entries.saturating_sub(output.len() as u64))
        {
            return Err(range_error(format!(
                "range [{start}, {end}] exceeds the event seq ({max_entries})"
            )));
        }
        let mut current = start;
        while current <= end {
            output.push(current);
            current += 1;
        }
        has_range = true;
    }
    let mut seen = std::collections::BTreeSet::new();
    for source in &output {
        if *source >= max_entries || !seen.insert(*source) {
            return Err(range_error(
                "ranges must contain unique earlier seqs (< the event seq)",
            ));
        }
    }
    if has_range && output.windows(2).any(|pair| pair[1] <= pair[0]) {
        return Err(range_error("ranges must be strictly increasing"));
    }
    Ok(output)
}
