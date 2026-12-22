//! Transient error classification and interruptible backoff for Bot automation retries.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use mt_host::lock::LockOrRecover;

pub const DEFAULT_MAX_ATTEMPTS: u32 = 3;
pub const DEFAULT_BACKOFF_SECS: &[u64] = &[15, 45];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryDecision {
    pub retryable: bool,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub backoff_secs: &'static [u64],
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self { max_attempts: DEFAULT_MAX_ATTEMPTS, backoff_secs: DEFAULT_BACKOFF_SECS }
    }
}

impl RetryPolicy {
    pub fn delay_for_retry(&self, failed_attempt: u32) -> Option<Duration> {
        if failed_attempt == 0 || failed_attempt >= self.max_attempts { return None; }
        let idx = (failed_attempt - 1) as usize;
        let secs = self.backoff_secs.get(idx).or_else(|| self.backoff_secs.last()).copied().unwrap_or(0);
        Some(Duration::from_secs(secs))
    }
}

/// Ordered classification table: fatal auth/CLI errors first, then retryable transient classes.
const ERROR_RULES: &[(bool, &str, &[&str], &[&str])] = &[
    (false, "auth_error", &["401", "403"], &[
        "invalid api key", "invalid_api_key", "authentication", "unauthorized", "unauthenticated",
        "auth failed", "auth error", "auth_error", "invalid auth", "forbidden", "invalid token",
        "expired token", "access denied",
    ]),
    (false, "command_not_found", &[], &[
        "command not found", "is not recognized as an internal or external command",
        "program not found", "executable file not found", "cannot find the file",
    ]),
    (false, "unknown_agent", &[], &["unknown agent", "unsupported agent"]),
    (false, "invalid_argument", &[], &[
        "invalid argument", "unknown flag", "unrecognized option", "invalid model", "model not found",
    ]),
    (true, "rate_limit", &["429"], &["rate limit", "rate_limit", "ratelimit", "too many requests", "quota"]),
    (true, "overloaded", &["529"], &["overloaded", "overloaded_error", "server is busy", "at capacity"]),
    (true, "timeout", &[], &["timeout", "timed out", "time out", "etimedout", "deadline exceeded"]),
    (true, "network_error", &[], &[
        "connection reset", "econnreset", "connection refused", "econnrefused", "connection aborted",
        "econnaborted", "broken pipe", "epipe", "stream disconnected", "unexpected eof",
        "socket hang up", "network error", "ehostunreach", "enetunreach", "tls handshake",
    ]),
    (true, "transient_upstream", &["502", "503", "504"], &[
        "temporarily unavailable", "service unavailable", "bad gateway", "gateway timeout",
        "internal server error",
    ]),
];

pub fn classify_error(err: &str) -> RetryDecision {
    let lower = err.to_ascii_lowercase();
    let trimmed = lower.trim();
    if trimmed.is_empty() {
        return RetryDecision { retryable: false, reason: "non_retryable" };
    }
    for &(retryable, reason, codes, keywords) in ERROR_RULES {
        if codes.iter().any(|c| contains_status_code(trimmed, c)) || keywords.iter().any(|k| trimmed.contains(k)) {
            return RetryDecision { retryable, reason };
        }
    }
    RetryDecision { retryable: false, reason: "non_retryable" }
}

pub fn sleep_interruptible(duration: Duration, stop: &AtomicBool, wake: &(Mutex<()>, Condvar)) -> bool {
    if stop.load(Ordering::Acquire) { return false; }
    if duration.is_zero() { return true; }
    let deadline = Instant::now() + duration;
    let (lock, cvar) = wake;
    let mut guard = lock.lock_or_recover();
    loop {
        if stop.load(Ordering::Acquire) { return false; }
        let now = Instant::now();
        if now >= deadline { return true; }
        let (next_guard, wait_res) = cvar
            .wait_timeout(guard, deadline.saturating_duration_since(now))
            .unwrap_or_else(|e| e.into_inner());
        guard = next_guard;
        if stop.load(Ordering::Acquire) { return false; }
        if wait_res.timed_out() { return true; }
    }
}

pub(crate) fn contains_status_code(haystack: &str, code: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut search_from = 0;
    while let Some(rel) = haystack[search_from..].find(code) {
        let start = search_from + rel;
        let end = start + code.len();
        let before_digit = start > 0 && bytes[start - 1].is_ascii_digit();
        let after_digit = end < bytes.len() && bytes[end].is_ascii_digit();
        if !before_digit && !after_digit { return true; }
        search_from = start + 1;
    }
    false
}
#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;

    use super::*;

    #[test]
    fn classifies_transient_errors_as_retryable() {
        let cases = [
            ("HTTP 429 Too Many Requests", "rate_limit"),
            ("Rate limit exceeded, retry after 10s", "rate_limit"),
            ("API quota temporarily exhausted", "rate_limit"),
            ("Anthropic API overloaded_error", "overloaded"),
            ("status 529: upstream overloaded", "overloaded"),
            ("Request timeout waiting for model", "timeout"),
            ("operation timed out after 30s", "timeout"),
            ("read tcp: connection reset by peer", "network_error"),
            ("ECONNRESET on RPC socket", "network_error"),
            ("write failed: broken pipe", "network_error"),
            ("SSE stream disconnected unexpectedly", "network_error"),
            ("HTTP 502 Bad Gateway", "transient_upstream"),
            ("503 Service Unavailable", "transient_upstream"),
            ("Upstream temporarily unavailable", "transient_upstream"),
        ];

        for (msg, expected_reason) in cases {
            let decision = classify_error(msg);
            assert!(
                decision.retryable,
                "expected '{msg}' to be retryable (got {:?})",
                decision
            );
            assert_eq!(
                decision.reason, expected_reason,
                "unexpected reason for '{msg}'"
            );
        }
    }

    #[test]
    fn classifies_fatal_and_unknown_errors_as_non_retryable() {
        let cases = [
            ("HTTP 401 Unauthorized", "auth_error"),
            ("403 Forbidden: missing scope", "auth_error"),
            ("Invalid API key provided", "auth_error"),
            ("Authentication failed for workspace", "auth_error"),
            ("pi: command not found", "command_not_found"),
            ("Unknown agent: foo", "unknown_agent"),
            ("Invalid argument: --bogus", "invalid_argument"),
            ("Failed to process item 14290", "non_retryable"),
            ("", "non_retryable"),
            ("unexpected JSON schema mismatch", "non_retryable"),
        ];

        for (msg, expected_reason) in cases {
            let decision = classify_error(msg);
            assert!(
                !decision.retryable,
                "expected '{msg}' to be non-retryable (got {:?})",
                decision
            );
            assert_eq!(
                decision.reason, expected_reason,
                "unexpected reason for '{msg}'"
            );
        }
    }

    #[test]
    fn default_retry_policy_backoff_schedule() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.max_attempts, DEFAULT_MAX_ATTEMPTS);
        assert_eq!(policy.max_attempts, 3);
        assert_eq!(policy.delay_for_retry(0), None);
        assert_eq!(policy.delay_for_retry(1), Some(Duration::from_secs(15)));
        assert_eq!(policy.delay_for_retry(2), Some(Duration::from_secs(45)));
        assert_eq!(policy.delay_for_retry(3), None);
        assert_eq!(policy.delay_for_retry(4), None);
    }

    #[test]
    fn custom_retry_policy_clamps_to_last_backoff() {
        let policy = RetryPolicy {
            max_attempts: 5,
            backoff_secs: &[5, 20],
        };
        assert_eq!(policy.delay_for_retry(1), Some(Duration::from_secs(5)));
        assert_eq!(policy.delay_for_retry(2), Some(Duration::from_secs(20)));
        assert_eq!(policy.delay_for_retry(3), Some(Duration::from_secs(20)));
        assert_eq!(policy.delay_for_retry(4), Some(Duration::from_secs(20)));
        assert_eq!(policy.delay_for_retry(5), None);
    }

    #[test]
    fn sleep_interruptible_completes_when_not_stopped() {
        let stop = AtomicBool::new(false);
        let wake = (Mutex::new(()), Condvar::new());
        let completed = sleep_interruptible(Duration::from_millis(20), &stop, &wake);
        assert!(completed);
    }

    #[test]
    fn sleep_interruptible_returns_false_immediately_when_already_stopped() {
        let stop = AtomicBool::new(true);
        let wake = (Mutex::new(()), Condvar::new());
        let started = Instant::now();
        let completed = sleep_interruptible(Duration::from_secs(10), &stop, &wake);
        assert!(!completed);
        assert!(started.elapsed() < Duration::from_millis(200));
    }

    #[test]
    fn sleep_interruptible_wakes_promptly_on_stop_signal() {
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(()), Condvar::new()));

        let stop_bg = Arc::clone(&stop);
        let wake_bg = Arc::clone(&wake);
        let signaller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(25));
            stop_bg.store(true, Ordering::Release);
            let (lock, cvar) = &*wake_bg;
            let _guard = lock.lock_or_recover();
            cvar.notify_all();
        });

        let started = Instant::now();
        let completed = sleep_interruptible(Duration::from_secs(5), &stop, &wake);
        signaller.join().unwrap();

        assert!(!completed);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "sleep_interruptible took too long to wake: {:?}",
            started.elapsed()
        );
    }
}
