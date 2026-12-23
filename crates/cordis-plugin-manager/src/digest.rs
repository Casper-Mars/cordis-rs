//! 产物 digest 解析与校验：`sha256:<64 位十六进制>`。

use std::fmt::Write as _;

use sha2::Digest as _;

use crate::error::Error;

/// digest 前缀（只接受 sha256，首期口径）。
pub const DIGEST_PREFIX: &str = "sha256:";

/// 规范化后的产物 sha256 digest（前缀 + 64 位小写十六进制）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digest {
    full: String,
}

impl Digest {
    /// 解析 `sha256:<64 位十六进制>`；大小写十六进制都接受，统一归一成小写。
    pub fn parse(text: &str) -> Result<Self, Error> {
        let hex = text
            .strip_prefix(DIGEST_PREFIX)
            .ok_or_else(|| Error::Digest(format!("digest 必须以 {DIGEST_PREFIX} 开头：{text}")))?;
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Digest(format!(
                "digest 必须是 64 位十六进制 sha256：{text}"
            )));
        }
        Ok(Self {
            full: format!("{DIGEST_PREFIX}{}", hex.to_ascii_lowercase()),
        })
    }

    /// 计算字节片的 sha256 digest。
    pub fn of_bytes(bytes: &[u8]) -> Self {
        let hash = sha2::Sha256::digest(bytes);
        let mut hex = String::with_capacity(64);
        for byte in hash.iter() {
            let _ = write!(&mut hex, "{byte:02x}");
        }
        Self {
            full: format!("{DIGEST_PREFIX}{hex}"),
        }
    }

    /// 规范字符串形式（`sha256:<小写十六进制>`）。
    pub fn as_str(&self) -> &str {
        &self.full
    }

    /// 比对期望 digest 与实际字节；不符报 [`Error::Digest`] 并同时给出期望与实际值。
    pub fn verify(&self, bytes: &[u8]) -> Result<(), Error> {
        let actual = Self::of_bytes(bytes);
        let diff = self
            .full
            .as_bytes()
            .iter()
            .zip(actual.full.as_bytes().iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b));
        if diff == 0 {
            Ok(())
        } else {
            Err(Error::DigestMismatch {
                expected: self.full.clone(),
                actual: actual.full,
            })
        }
    }
}

/// 一步完成「解析期望 digest + 比对产物字节」。
pub fn verify_artifact(expected: &str, bytes: &[u8]) -> Result<(), Error> {
    Digest::parse(expected)?.verify(bytes)
}
