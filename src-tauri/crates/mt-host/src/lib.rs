//! Shared host infrastructure and Service Provider Interface (SPI) for
//! MultiTerminals and its workspace plugins.

use std::sync::atomic::{AtomicU64, Ordering};

pub mod agent_kind;
pub mod agent_policy;
pub mod agent_wire;
pub mod crypto_rand;
pub mod execution_policy;
pub mod fs_atomic;
pub mod git_worktree;
pub mod host_spi;
pub mod json_store;
pub mod lock;
pub mod log;
pub mod loopback_http;
pub mod paths;
pub mod which;

/// An id in the app's own scheme: prefix, timestamp, pid and sequence in base36.
///
/// The sequence distinguishes ids minted concurrently in the same millisecond.
/// The shape is not load-bearing: ids are only ever compared for equality.
pub fn mint_id(prefix: &str) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!(
        "{prefix}_{}_{}_{}",
        base36(now),
        base36(std::process::id() as u64),
        base36(sequence)
    )
}

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn base36(mut n: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_string();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}


/// True when `value` has the 8-4-4-4-12 hex shape of a UUID.
pub fn is_uuid(value: &str) -> bool {
    let widths = [8usize, 4, 4, 4, 12];
    let mut groups = value.split('-');
    let shaped = widths.iter().all(|&width| {
        groups.next().is_some_and(|group| {
            group.len() == width && group.bytes().all(|b| b.is_ascii_hexdigit())
        })
    });
    shaped && groups.next().is_none()
}

/// A random v4 UUID string. Claude Code rejects any other shape for
/// `--session-id`/`--resume`.
pub fn mint_uuid_v4() -> String {
    let mut b = crypto_rand::random_bytes(16);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn rapidly_minted_ids_are_unique() {
        let ids: HashSet<String> = (0..10_000).map(|_| mint_id("p")).collect();
        assert_eq!(ids.len(), 10_000);
    }

    #[test]
    fn uuid_ids_are_shaped_and_unique() {
        let ids: HashSet<String> = (0..1_000).map(|_| mint_uuid_v4()).collect();
        assert_eq!(ids.len(), 1_000);
        assert!(ids.iter().all(|id| is_uuid(id)));
        assert!(is_uuid(&mint_uuid_v4().to_uppercase()));
        for bad in [
            "",
            "bot-auto",
            "8e74119c-3a07-4b1c-9caf",
            "8e74119c-3a07-4b1c-9caf-c55e8b24c3090",
            "zzzzzzzz-3a07-4b1c-9caf-c55e8b24c309",
        ] {
            assert!(!is_uuid(bad), "{bad}");
        }
    }
}
