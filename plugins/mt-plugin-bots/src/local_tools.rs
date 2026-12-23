//! Local external CLI tool detection (`gh`) and TTL caching for Bot preambles and PR status.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use mt_host::lock::LockOrRecover;
use serde::{Deserialize, Serialize};

use super::types::BotPrStatus;

pub const GH_PROBE_TIMEOUT_MS: u64 = 3_000;
pub const GH_CACHE_TTL_MS: u64 = 5 * 60 * 1000;
pub const PR_STATUS_CACHE_TTL_MS: u64 = 60 * 1000;

const MAX_PR_VIEW_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_PR_CACHE_ENTRIES: usize = 128;
const MAX_PROBE_OUTPUT_BYTES: usize = 16 * 1024;
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(25);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GhAuthStatus {
    pub installed: bool,
    pub authenticated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub checked_at: u64,
}

#[derive(Debug, Clone)]
struct CachedGhEntry { status: GhAuthStatus, cached_at_ms: u64 }

pub struct GhProbeCache {
    ttl_ms: u64,
    inner: Mutex<Option<CachedGhEntry>>,
}

impl GhProbeCache {
    pub fn new(ttl_ms: u64) -> Self { Self { ttl_ms, inner: Mutex::new(None) } }

    pub fn get_or_probe_with<F: FnOnce() -> GhAuthStatus>(&self, now_ms: u64, probe: F) -> GhAuthStatus {
        if let Some(fresh) = self.peek_fresh(now_ms) { return fresh; }
        let status = probe();
        *self.inner.lock_or_recover() = Some(CachedGhEntry { status: status.clone(), cached_at_ms: now_ms });
        status
    }

    pub fn peek_fresh(&self, now_ms: u64) -> Option<GhAuthStatus> {
        let guard = self.inner.lock_or_recover();
        let entry = guard.as_ref()?;
        (now_ms.saturating_sub(entry.cached_at_ms) < self.ttl_ms).then(|| entry.status.clone())
    }

    #[cfg(test)]
    pub fn invalidate(&self) { *self.inner.lock_or_recover() = None; }
}

fn global_gh_cache() -> &'static GhProbeCache {
    static CACHE: OnceLock<GhProbeCache> = OnceLock::new();
    CACHE.get_or_init(|| GhProbeCache::new(GH_CACHE_TTL_MS))
}

pub fn probe_gh_auth() -> GhAuthStatus {
    let now = super::now_ms();
    global_gh_cache().get_or_probe_with(now, || probe_gh_auth_uncached(now))
}

#[cfg(test)]
pub fn peek_cached_gh_auth() -> Option<GhAuthStatus> { global_gh_cache().peek_fresh(super::now_ms()) }

pub(crate) fn gh_status_for_preamble() -> Option<GhAuthStatus> {
    #[cfg(test)] { peek_cached_gh_auth() }
    #[cfg(not(test))] { Some(probe_gh_auth()) }
}

pub fn format_gh_preamble_section(status: &GhAuthStatus) -> String {
    if !status.installed || !status.authenticated { return String::new(); }
    let account_note = status.account.as_deref().map(str::trim).filter(|s| !s.is_empty())
        .map(|a| format!(" (authenticated as `{a}`)")).unwrap_or_default();
    format!(
        "## Local GitHub CLI (gh)\n\
         - The local `gh` CLI is installed and authenticated{account_note}.\n\
         - You can use `gh pr`, `gh issue`, and `gh run` directly to inspect pull requests, issues, and CI runs for linked repositories.\n\
         - Any write or state-changing GitHub action (merging, closing, approving, commenting, or editing) requires owner approval via `mt-bot item ask` first.\n"
    )
}

fn spawn_bounded_reader<R: Read + Send + 'static>(reader: R, max_bytes: usize) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.take(max_bytes as u64).read_to_end(&mut buf);
        buf
    })
}

fn run_gh_bounded(gh_exe: &str, args: &[&str], cwd: Option<&Path>, timeout: Duration, max_stdout: usize) -> Option<(String, String)> {
    let mut cmd = Command::new(gh_exe);
    cmd.args(args).env("GH_PROMPT_DISABLED", "1").env("NO_COLOR", "1")
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = cwd.filter(|d| d.is_dir()) { cmd.current_dir(dir); }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let stdout_h = child.stdout.take().map(|r| spawn_bounded_reader(r, max_stdout));
    let stderr_h = child.stderr.take().map(|r| spawn_bounded_reader(r, MAX_PROBE_OUTPUT_BYTES));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() >= deadline => { let _ = child.kill(); let _ = child.wait(); break None; }
            Ok(None) => thread::sleep(WAIT_POLL_INTERVAL),
            Err(_) => { let _ = child.kill(); let _ = child.wait(); break None; }
        }
    }?;
    if !status.success() { return None; }
    let read_h = |h: Option<thread::JoinHandle<Vec<u8>>>| {
        h.and_then(|j| j.join().ok()).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
    };
    Some((read_h(stdout_h), read_h(stderr_h)))
}

fn probe_gh_auth_uncached(checked_at: u64) -> GhAuthStatus {
    let Some(gh_exe) = mt_host::which::which("gh") else {
        return GhAuthStatus { installed: false, authenticated: false, account: None, checked_at };
    };
    match run_gh_bounded(&gh_exe, &["auth", "status"], None, Duration::from_millis(GH_PROBE_TIMEOUT_MS), MAX_PROBE_OUTPUT_BYTES) {
        Some((stdout, stderr)) => GhAuthStatus {
            installed: true, authenticated: true,
            account: parse_gh_auth_account(&format!("{stdout}\n{stderr}")),
            checked_at,
        },
        None => GhAuthStatus { installed: true, authenticated: false, account: None, checked_at },
    }
}

pub(crate) fn parse_gh_auth_account(output: &str) -> Option<String> {
    for raw_line in output.lines() {
        let line = raw_line.trim();
        let lower = line.to_ascii_lowercase();
        if line.is_empty() || lower.contains("token") { continue; }
        let Some(pos) = lower.find("logged in to ") else { continue };
        let mut parts = line[pos + "logged in to ".len()..].split_whitespace();
        let (Some(raw_host), Some(kw), Some(raw_user)) = (parts.next(), parts.next(), parts.next()) else { continue };
        if !kw.eq_ignore_ascii_case("account") && !kw.eq_ignore_ascii_case("as") { continue; }
        let (host, user) = (sanitize_ident(raw_host)?, sanitize_ident(raw_user)?);
        return Some(if host.eq_ignore_ascii_case("github.com") { user } else { format!("{user}@{host}") });
    }
    None
}

fn sanitize_ident(raw: &str) -> Option<String> {
    let t = raw.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | '\'' | '"' | '`'));
    (!t.is_empty() && t.len() <= 128 && t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .then(|| t.to_string())
}

#[derive(Debug, Clone)]
struct CachedPrEntry { status: Option<BotPrStatus>, cached_at_ms: u64 }

pub struct PrStatusCache {
    ttl_ms: u64,
    inner: Mutex<HashMap<(String, String), CachedPrEntry>>,
}

impl PrStatusCache {
    pub fn new(ttl_ms: u64) -> Self { Self { ttl_ms, inner: Mutex::new(HashMap::new()) } }

    pub fn get_or_fetch_with<F: FnOnce() -> Option<BotPrStatus>>(
        &self, repo_path: &str, pr_ref: &str, now_ms: u64, fetch: F,
    ) -> Option<BotPrStatus> {
        let key = (repo_path.trim().to_string(), pr_ref.trim().to_string());
        if let Some(entry) = self.inner.lock_or_recover().get(&key) {
            if now_ms.saturating_sub(entry.cached_at_ms) < self.ttl_ms { return entry.status.clone(); }
        }
        let fresh = fetch();
        let mut guard = self.inner.lock_or_recover();
        if guard.len() >= MAX_PR_CACHE_ENTRIES {
            guard.retain(|_, v| now_ms.saturating_sub(v.cached_at_ms) < self.ttl_ms);
            if guard.len() >= MAX_PR_CACHE_ENTRIES { guard.clear(); }
        }
        guard.insert(key, CachedPrEntry { status: fresh.clone(), cached_at_ms: now_ms });
        fresh
    }
}

fn global_pr_status_cache() -> &'static PrStatusCache {
    static CACHE: OnceLock<PrStatusCache> = OnceLock::new();
    CACHE.get_or_init(|| PrStatusCache::new(PR_STATUS_CACHE_TTL_MS))
}

pub(crate) fn build_gh_pr_view_args(pr_ref: &str) -> Option<Vec<String>> {
    let trimmed = pr_ref.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') { return None; }
    let mut args = vec!["pr".into(), "view".into()];
    if !trimmed.contains("://") {
        if let Some((repo_slug, num)) = trimmed.split_once('#') {
            let (num, repo_slug) = (num.trim(), repo_slug.trim());
            if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
                if repo_slug.is_empty() {
                    args.push(num.into());
                } else if repo_slug.contains('/') && !repo_slug.starts_with('-') && !repo_slug.chars().any(char::is_whitespace) {
                    args.extend([num.into(), "-R".into(), repo_slug.into()]);
                } else { return None; }
            } else { args.push(trimmed.into()); }
        } else { args.push(trimmed.into()); }
    } else { args.push(trimmed.into()); }
    args.extend(["--json".into(), "number,state,title,url,mergeable,statusCheckRollup".into()]);
    Some(args)
}

pub(crate) fn parse_gh_pr_view_json(stdout: &str, fetched_at: u64) -> Option<BotPrStatus> {
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).ok()?;
    let number = v.get("number")?.as_u64()?;
    let state = v.get("state")?.as_str()?.trim().to_string();
    let title = v.get("title")?.as_str()?.trim().to_string();
    let url = v.get("url")?.as_str()?.trim().to_string();
    if state.is_empty() || url.is_empty() { return None; }
    let mergeable = v.get("mergeable").and_then(|m| m.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(ToOwned::to_owned);
    let checks_summary = v.get("statusCheckRollup").and_then(|r| r.as_array()).and_then(|a| summarize_pr_checks(a));
    Some(BotPrStatus { number, state, title, url, mergeable, checks_summary, fetched_at })
}

fn summarize_pr_checks(items: &[serde_json::Value]) -> Option<String> {
    if items.is_empty() { return None; }
    let (mut passed, mut failed, mut pending, total) = (0usize, 0usize, 0usize, items.len());
    for entry in items {
        let up = |k: &str| entry.get(k).and_then(|v| v.as_str()).unwrap_or("").to_ascii_uppercase();
        let (conclusion, status, state) = (up("conclusion"), up("status"), up("state"));
        if !conclusion.is_empty() {
            if matches!(conclusion.as_str(), "SUCCESS" | "NEUTRAL" | "SKIPPED") { passed += 1; } else { failed += 1; }
        } else if !state.is_empty() {
            match state.as_str() { "SUCCESS" => passed += 1, "FAILURE" | "ERROR" => failed += 1, _ => pending += 1 }
        } else if status == "COMPLETED" { passed += 1; } else { pending += 1; }
    }
    let mut parts = vec![format!("{passed}/{total} passed")];
    if failed > 0 { parts.push(format!("{failed} failed")); }
    if pending > 0 { parts.push(format!("{pending} pending")); }
    Some(parts.join(", "))
}

pub fn fetch_pr_status(repo_path: &str, pr_ref: &str) -> Option<BotPrStatus> {
    let args = build_gh_pr_view_args(pr_ref)?;
    let now = super::now_ms();
    global_pr_status_cache().get_or_fetch_with(repo_path, pr_ref, now, || {
        let gh_exe = mt_host::which::which("gh")?;
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let cwd = (!repo_path.trim().is_empty()).then(|| Path::new(repo_path.trim()));
        let (stdout, _) = run_gh_bounded(&gh_exe, &arg_refs, cwd, Duration::from_millis(GH_PROBE_TIMEOUT_MS), MAX_PR_VIEW_OUTPUT_BYTES)?;
        parse_gh_pr_view_json(&stdout, now)
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn cache_hits_within_ttl_and_reprobes_after_expiry() {
        let cache = GhProbeCache::new(GH_CACHE_TTL_MS);
        let calls = AtomicUsize::new(0);

        let first = cache.get_or_probe_with(10_000, || {
            calls.fetch_add(1, Ordering::SeqCst);
            GhAuthStatus {
                installed: true,
                authenticated: true,
                account: Some("octocat".into()),
                checked_at: 10_000,
            }
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(first.account.as_deref(), Some("octocat"));

        // Still inside 5-minute TTL: probe closure must NOT run again.
        let cached = cache.get_or_probe_with(10_000 + GH_CACHE_TTL_MS - 1, || {
            calls.fetch_add(1, Ordering::SeqCst);
            GhAuthStatus {
                installed: true,
                authenticated: false,
                account: None,
                checked_at: 999_999,
            }
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(cached, first);
        assert_eq!(
            cache.peek_fresh(10_000 + GH_CACHE_TTL_MS - 1),
            Some(first.clone())
        );

        // At TTL boundary: cache expires and probe runs again.
        assert_eq!(cache.peek_fresh(10_000 + GH_CACHE_TTL_MS), None);
        let refreshed = cache.get_or_probe_with(10_000 + GH_CACHE_TTL_MS, || {
            calls.fetch_add(1, Ordering::SeqCst);
            GhAuthStatus {
                installed: true,
                authenticated: false,
                account: None,
                checked_at: 10_000 + GH_CACHE_TTL_MS,
            }
        });
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(!refreshed.authenticated);
        assert_eq!(refreshed.account, None);

        // Explicit invalidate forces a re-probe even at the same timestamp.
        cache.invalidate();
        let after_invalidate = cache.get_or_probe_with(10_000 + GH_CACHE_TTL_MS, || {
            calls.fetch_add(1, Ordering::SeqCst);
            GhAuthStatus {
                installed: true,
                authenticated: true,
                account: Some("hubot".into()),
                checked_at: 10_000 + GH_CACHE_TTL_MS,
            }
        });
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(after_invalidate.account.as_deref(), Some("hubot"));
    }

    #[test]
    fn preamble_section_for_not_installed_unauthenticated_and_authenticated() {
        let not_installed = GhAuthStatus {
            installed: false,
            authenticated: false,
            account: None,
            checked_at: 1,
        };
        assert!(format_gh_preamble_section(&not_installed).is_empty());

        let unauthenticated = GhAuthStatus {
            installed: true,
            authenticated: false,
            account: None,
            checked_at: 2,
        };
        assert!(format_gh_preamble_section(&unauthenticated).is_empty());

        let authenticated = GhAuthStatus {
            installed: true,
            authenticated: true,
            account: Some("octocat".into()),
            checked_at: 3,
        };
        let section = format_gh_preamble_section(&authenticated);
        assert!(section.starts_with("## Local GitHub CLI (gh)\n"));
        assert!(section.contains("`octocat`"));
        assert!(section.contains("gh pr"));
        assert!(section.contains("gh issue"));
        assert!(section.contains("gh run"));
        assert!(section.contains("mt-bot item ask"));

        let authenticated_no_account = GhAuthStatus {
            installed: true,
            authenticated: true,
            account: None,
            checked_at: 4,
        };
        let section_no_acct = format_gh_preamble_section(&authenticated_no_account);
        assert!(section_no_acct.starts_with("## Local GitHub CLI (gh)\n"));
        assert!(!section_no_acct.contains("authenticated as"));
    }

    #[test]
    fn parses_account_across_gh_versions_without_touching_tokens() {
        let modern_output = "\
github.com
  ✓ Logged in to github.com account octocat (keyring)
  - Active account: true
  - Git operations protocol: https
  - Token: gho_SUPERSECRETTOKENVALUE1234567890
";
        assert_eq!(
            parse_gh_auth_account(modern_output).as_deref(),
            Some("octocat")
        );

        let legacy_output = "\
github.com
  ✓ Logged in to github.com as hubot-ci (C:\\Users\\dev\\.config\\gh\\hosts.yml)
  ✓ Token: *******************
";
        assert_eq!(
            parse_gh_auth_account(legacy_output).as_deref(),
            Some("hubot-ci")
        );

        let enterprise_output = "\
ghe.internal.example
  ✓ Logged in to ghe.internal.example account alice (keyring)
";
        assert_eq!(
            parse_gh_auth_account(enterprise_output).as_deref(),
            Some("alice@ghe.internal.example")
        );

        let token_only = "Token: ghp_should_never_be_parsed\n";
        assert_eq!(parse_gh_auth_account(token_only), None);

        let logged_out = "You are not logged into any GitHub hosts. To log in, run: gh auth login\n";
        assert_eq!(parse_gh_auth_account(logged_out), None);
    }

    #[test]
    fn pr_view_args_and_json_parsing() {
        assert_eq!(build_gh_pr_view_args(""), None);
        assert_eq!(build_gh_pr_view_args("--help"), None);
        assert_eq!(
            build_gh_pr_view_args("#42").unwrap(),
            vec![
                "pr",
                "view",
                "42",
                "--json",
                "number,state,title,url,mergeable,statusCheckRollup"
            ]
        );
        assert_eq!(
            build_gh_pr_view_args("acme/app#99").unwrap(),
            vec![
                "pr",
                "view",
                "99",
                "-R",
                "acme/app",
                "--json",
                "number,state,title,url,mergeable,statusCheckRollup"
            ]
        );
        assert_eq!(
            build_gh_pr_view_args("https://github.com/acme/app/pull/99").unwrap(),
            vec![
                "pr",
                "view",
                "https://github.com/acme/app/pull/99",
                "--json",
                "number,state,title,url,mergeable,statusCheckRollup"
            ]
        );

        let raw = r#"{
            "number": 99,
            "state": "OPEN",
            "title": "Add item links",
            "url": "https://github.com/acme/app/pull/99",
            "mergeable": "MERGEABLE",
            "statusCheckRollup": [
                {"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SUCCESS"},
                {"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "FAILURE"},
                {"__typename": "StatusContext", "state": "PENDING"}
            ]
        }"#;
        let parsed = parse_gh_pr_view_json(raw, 123_456).unwrap();
        assert_eq!(parsed.number, 99);
        assert_eq!(parsed.state, "OPEN");
        assert_eq!(parsed.title, "Add item links");
        assert_eq!(parsed.url, "https://github.com/acme/app/pull/99");
        assert_eq!(parsed.mergeable.as_deref(), Some("MERGEABLE"));
        assert_eq!(
            parsed.checks_summary.as_deref(),
            Some("1/3 passed, 1 failed, 1 pending")
        );
        assert_eq!(parsed.fetched_at, 123_456);
    }

    #[test]
    fn pr_status_cache_respects_60s_ttl() {
        let cache = PrStatusCache::new(PR_STATUS_CACHE_TTL_MS);
        let calls = AtomicUsize::new(0);
        let sample = BotPrStatus {
            number: 7,
            state: "OPEN".into(),
            title: "Test PR".into(),
            url: "https://github.com/acme/app/pull/7".into(),
            mergeable: Some("MERGEABLE".into()),
            checks_summary: Some("2/2 passed".into()),
            fetched_at: 1_000,
        };

        let first = cache.get_or_fetch_with("/repo", "acme/app#7", 1_000, || {
            calls.fetch_add(1, Ordering::SeqCst);
            Some(sample.clone())
        });
        assert_eq!(first, Some(sample.clone()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Within 60s -> cached
        let cached = cache.get_or_fetch_with("/repo", "acme/app#7", 1_000 + 59_999, || {
            calls.fetch_add(1, Ordering::SeqCst);
            None
        });
        assert_eq!(cached, Some(sample));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // After 60s -> refetched
        let refreshed = cache.get_or_fetch_with("/repo", "acme/app#7", 1_000 + 60_000, || {
            calls.fetch_add(1, Ordering::SeqCst);
            None
        });
        assert_eq!(refreshed, None);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
