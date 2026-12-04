//! Text form of content digests.

use sha2::{Digest, Sha256};

/// SHA-256 of `bytes`, encoded as lowercase hex.
pub fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    lower_hex(Sha256::digest(bytes))
}

/// Whether `value` is a 64-byte SHA-256 hex digest, in either case.
pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Whether `value` is a 64-byte lowercase SHA-256 hex digest.
pub fn is_lower_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Lowercase hex of `bytes`, two characters per byte.
///
/// Every SHA-256 identity Orbit persists (artifact digests, bundle and
/// generation-image digests, dedupe keys) is the lowercase hex of the raw
/// digest. `sha2` 0.11 outputs no longer implement `LowerHex`, so callers
/// pass the digest here instead of formatting it with `{:x}`; the text is the
/// same.
pub fn lower_hex(bytes: impl AsRef<[u8]>) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        hex.push(char::from(DIGITS[usize::from(byte >> 4)]));
        hex.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    hex
}
