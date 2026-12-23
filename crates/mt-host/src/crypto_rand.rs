//! Cryptographically secure random bytes, hex/token generators, and constant-time comparison.
//!
//! Centralizes the OS CSPRNG plumbing (`BCryptGenRandom` on Windows, `/dev/urandom` on Unix)
//! so callers across `mt-host`, `mt-core`, and plugins never duplicate unsafe FFI blocks.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::log;

const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Fill `buf` strictly from the operating system's cryptographic RNG.
///
/// Returns an error rather than silently degrading if the OS RNG fails.
pub fn try_fill_bytes(buf: &mut [u8]) -> Result<(), String> {
    if buf.is_empty() {
        return Ok(());
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::Security::Cryptography::{
            BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        };

        // BCryptGenRandom takes a `u32` byte count; chunk large buffers safely.
        for chunk in buf.chunks_mut(u32::MAX as usize) {
            let status = unsafe {
                BCryptGenRandom(
                    std::ptr::null_mut(),
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            if status != 0 {
                return Err(format!("BCryptGenRandom failed with NTSTATUS 0x{status:08x}"));
            }
        }
        Ok(())
    }

    #[cfg(all(unix, not(windows)))]
    {
        use std::fs::File;
        use std::io::Read;

        let mut file = File::open("/dev/urandom")
            .map_err(|e| format!("failed to open /dev/urandom: {e}"))?;
        file.read_exact(buf)
            .map_err(|e| format!("failed to read /dev/urandom: {e}"))?;
        Ok(())
    }

    #[cfg(not(any(windows, unix)))]
    {
        let _ = buf;
        Err("no OS cryptographic RNG backend available on this target".to_string())
    }
}

/// Fill `buf` from the OS CSPRNG, falling back to a logged xorshift mixer if the
/// OS RNG unexpectedly returns an error.
///
/// Use this on paths where failing to mint a token/id should not crash the app;
/// use [`try_fill_bytes`] when cryptographic failure must abort the operation.
pub fn fill_bytes(buf: &mut [u8]) {
    if buf.is_empty() {
        return;
    }
    if let Err(err) = try_fill_bytes(buf) {
        log::log(
            "crypto_rand",
            "OS random generator failed; falling back to weaker mixer",
            Some(&err),
        );
        fill_fallback_bytes(buf);
    }
}

/// Return `len` random bytes sourced from [`fill_bytes`].
pub fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    fill_bytes(&mut buf);
    buf
}

/// Return a lowercase hexadecimal string encoding `bytes` random bytes (`2 * bytes` chars).
pub fn random_hex(bytes: usize) -> String {
    encode_hex(&random_bytes(bytes))
}

/// Return a URL-safe base64 (unpadded, RFC 4648 §5) token encoding `bytes` random bytes.
///
/// For example, `random_token(32)` yields a 43-character 256-bit bearer token suitable
/// for HTTP `Authorization: Bearer ...` headers without escaping.
pub fn random_token(bytes: usize) -> String {
    encode_base64url(&random_bytes(bytes))
}

/// Constant-time equality check for secret byte slices (such as bearer tokens).
///
/// Always compares every byte when lengths match so timing does not leak prefix matches.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn encode_base64url(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8) | (bytes[i + 2] as u32);
        out.push(BASE64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(BASE64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(BASE64URL_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        out.push(BASE64URL_ALPHABET[(n & 0x3f) as usize] as char);
        i += 3;
    }
    match bytes.len() - i {
        1 => {
            let n = (bytes[i] as u32) << 16;
            out.push(BASE64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
            out.push(BASE64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        }
        2 => {
            let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8);
            out.push(BASE64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
            out.push(BASE64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
            out.push(BASE64URL_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        }
        _ => {}
    }
    out
}

fn fill_fallback_bytes(buf: &mut [u8]) {
    static NEXT_SEED: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut state = nanos
        ^ (std::process::id() as u64).rotate_left(17)
        ^ NEXT_SEED
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    if state == 0 {
        state = 0xD1B5_4A32_D192_ED03;
    }
    for byte in buf.iter_mut() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *byte = (state & 0xFF) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn try_fill_bytes_produces_non_zero_high_entropy_data() {
        let mut buf = [0u8; 256];
        try_fill_bytes(&mut buf).unwrap();
        assert!(buf.iter().any(|&b| b != 0), "256 random bytes must not be all zero");

        // 256 uniform random bytes should hit many distinct byte values (expected ~162).
        let unique: HashSet<u8> = buf.iter().copied().collect();
        assert!(
            unique.len() >= 100,
            "expected healthy byte diversity, got only {} distinct values",
            unique.len()
        );
    }

    #[test]
    fn empty_requests_succeed() {
        let mut empty = [];
        try_fill_bytes(&mut empty).unwrap();
        assert!(random_bytes(0).is_empty());
        assert!(random_hex(0).is_empty());
        assert!(random_token(0).is_empty());
    }

    #[test]
    fn random_hex_has_exact_length_lowercase_hex_and_uniqueness() {
        let samples: HashSet<String> = (0..512).map(|_| random_hex(16)).collect();
        assert_eq!(samples.len(), 512);
        for s in &samples {
            assert_eq!(s.len(), 32);
            assert!(
                s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "unexpected char in hex string: {s}"
            );
        }
    }

    #[test]
    fn random_token_is_url_safe_unpadded_and_unique() {
        let samples: HashSet<String> = (0..512).map(|_| random_token(32)).collect();
        assert_eq!(samples.len(), 512);
        for token in &samples {
            assert_eq!(token.len(), 43);
            assert!(
                token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
                "token contains non-url-safe char: {token}"
            );
        }
        // Check remainder lengths 1 and 2 as well.
        assert_eq!(random_token(1).len(), 2);
        assert_eq!(random_token(2).len(), 3);
        assert_eq!(random_token(3).len(), 4);
    }

    #[test]
    fn base64url_matches_rfc4648_vectors() {
        assert_eq!(encode_base64url(b""), "");
        assert_eq!(encode_base64url(b"f"), "Zg");
        assert_eq!(encode_base64url(b"fo"), "Zm8");
        assert_eq!(encode_base64url(b"foo"), "Zm9v");
        assert_eq!(encode_base64url(b"\xfb\xff\xfe"), "-__-");
    }

    #[test]
    fn constant_time_eq_checks_exact_equality() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"secret-token", b"secret-token"));
        assert!(!constant_time_eq(b"secret-token", b"secret-tokeN"));
        assert!(!constant_time_eq(b"secret", b"secret-longer"));
    }

    #[test]
    fn fallback_mixer_produces_distinct_non_zero_output() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        fill_fallback_bytes(&mut a);
        fill_fallback_bytes(&mut b);
        assert!(a.iter().any(|&x| x != 0));
        assert_ne!(a, b);
    }
}
