//! 产物指纹（M4 方案 §6.2 的 `artifact` 字段）。
//!
//! 方案给两种落法：有 `sha2` 时用组件字节的 sha256 前 16 位；**不引 `sha2` 时用字节长 + 首尾 8 字节**
//! （§6.2 明写的退路；`sha2` 在 §5.2 是「可选」依赖）。本卡取后者：少一个依赖，指纹仍然确定性、
//! 对「同字节同指纹、改一处就变」够用（它是观察面字段，不是安全边界）。

/// 产物指纹：`<字节长>-<首 8 字节>-<末 8 字节>`（每段 16 位十六进制、大端、不足补 0）。
///
/// - 同一段字节永远给同一串；
/// - 长度不同 / 首 8 字节不同 / 末 8 字节不同 → 指纹不同；
/// - 空字节也稳定（`0-0000000000000000-0000000000000000`）。
///
/// 例：`b"hello"` → `5-68656c6c6f000000-68656c6c6f000000`。
pub fn artifact_fingerprint(bytes: &[u8]) -> String {
    let len = bytes.len();
    let first = edge_u64(bytes, false);
    let last = edge_u64(bytes, true);
    format!("{len}-{first:016x}-{last:016x}")
}

/// 首 / 尾 8 字节折成一个 `u64`（右侧补 0；`tail = true` 时取末尾 8 字节）。
fn edge_u64(bytes: &[u8], tail: bool) -> u64 {
    let mut buf = [0u8; 8];
    let start = if tail {
        bytes.len().saturating_sub(8)
    } else {
        0
    };
    let slice = &bytes[start..bytes.len().min(start + 8)];
    buf[..slice.len()].copy_from_slice(slice);
    u64::from_be_bytes(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 确定性：同字节同指纹；空字节有稳定形状。
    #[test]
    fn fingerprint_is_deterministic() {
        assert_eq!(
            artifact_fingerprint(b""),
            "0-0000000000000000-0000000000000000"
        );
        assert_eq!(
            artifact_fingerprint(b"hello"),
            "5-68656c6c6f000000-68656c6c6f000000"
        );
        assert_eq!(
            artifact_fingerprint(b"hello"),
            artifact_fingerprint(b"hello")
        );
    }

    /// 长度 / 首 8 字节 / 末 8 字节任一不同，指纹就不同（热换靠它看产物变没变）。
    #[test]
    fn fingerprint_changes_when_length_head_or_tail_changes() {
        let base = b"0123456789abcdef";
        assert_ne!(
            artifact_fingerprint(base),
            artifact_fingerprint(b"0123456789abcde")
        );
        assert_ne!(
            artifact_fingerprint(base),
            artifact_fingerprint(b"X123456789abcdef")
        );
        assert_ne!(
            artifact_fingerprint(base),
            artifact_fingerprint(b"0123456789abcdeX")
        );
        assert_eq!(
            artifact_fingerprint(base),
            artifact_fingerprint(b"0123456789abcdef"),
            "同一段字节重复算要相等"
        );
    }
}
