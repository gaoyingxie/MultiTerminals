//! Pi credential refusal classification and auth.json hint formatting.

use std::sync::OnceLock;

use regex::Regex;

use super::util::compile_regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptFailureKind { NotSignedIn, ProviderRejected, Unreachable }

impl PromptFailureKind {
    pub fn as_str(self) -> &'static str {
        match self { Self::NotSignedIn => "notSignedIn", Self::ProviderRejected => "providerRejected", Self::Unreachable => "unreachable" }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptFailureFact {
    pub kind: PromptFailureKind,
    pub sign_in_required: bool,
    pub never_reached_agent: bool,
    pub unreachable: bool,
    pub notice: String,
}

const MISSING_KEY_PREFIX: &str = "No API key found for ";
const APP_SIDE_REASONS: &[&str] = &[
    "the agent did not answer", "pi did not answer", "pi process exited", "chat closed", "command failed",
];

fn re_cached(slot: &'static OnceLock<Option<Regex>>, pat: &str) -> Option<&'static Regex> {
    slot.get_or_init(|| compile_regex(pat)).as_ref()
}
fn dead_oauth_grant(text: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    re_cached(&RE, r"(?i)invalid_grant|invalid_token|unauthorized_client|\brevoked\b").is_some_and(|r| r.is_match(text))
}
fn is_temporary(text: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    re_cached(&RE, r"(?i)timeout|network|fetch failed|ECONN(?:REFUSED|RESET)|ETIMEDOUT|ETIMEOUT|ENOTFOUND|ENETUNREACH|EHOSTUNREACH|FailedToOpenSocket|EAI_AGAIN|socket hang up|\b(?:408|425|429|5\d{2})\b|rate.?limit|too many requests|temporar|unavailable|forbidden|permission_denied|cloudflare|captcha")
        .is_some_and(|r| r.is_match(text))
}
fn has_expired_refresh_token(error: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = re_cached(&RE, r"(?i)refresh[\s_]?token|expired|[\r\n\u{2028}\u{2029}]") else { return false; };
    let mut seen = false;
    for m in re.find_iter(error) {
        let p = m.as_str();
        if p.eq_ignore_ascii_case("expired") { if seen { return true; } }
        else { seen = p.chars().count() > 1; }
    }
    false
}
fn contains_bounded_401(text: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    re_cached(&RE, r"\b401\b").is_some_and(|r| r.is_match(text))
}
fn pi_http_error_status(error: &str) -> Option<u32> {
    static R1: OnceLock<Option<Regex>> = OnceLock::new();
    static R2: OnceLock<Option<Regex>> = OnceLock::new();
    static R3: OnceLock<Option<Regex>> = OnceLock::new();
    let cap = re_cached(&R1, r"^([1-5]\d{2})(?:[ \t:]|$)").and_then(|r| r.captures(error))
        .or_else(|| re_cached(&R2, r"(?i)^[^\r\n:()]+ error \(([1-5]\d{2})\):").and_then(|r| r.captures(error)))
        .or_else(|| re_cached(&R3, r"^[^\r\n:()]+: ([1-5]\d{2}):").and_then(|r| r.captures(error)))?;
    cap.get(1)?.as_str().parse().ok()
}

fn oauth_refresh_dead(text: &str) -> bool {
    dead_oauth_grant(text) || has_expired_refresh_token(text) || (contains_bounded_401(text) && !is_temporary(text))
}

fn pi_sign_in_required(error: &str) -> bool {
    if error.starts_with(MISSING_KEY_PREFIX)
        || (error.starts_with("Authentication failed for ") && error.contains("Run '/login "))
    {
        return true;
    }
    if error.starts_with("OAuth refresh failed for ") { return oauth_refresh_dead(error); }
    pi_http_error_status(error) == Some(401)
}

pub fn prompt_failure_fact(error: &str, accepted: bool) -> PromptFailureFact {
    let unreachable = error.trim().is_empty() || APP_SIDE_REASONS.iter().any(|r| error.contains(r));
    let sign_in_required = !unreachable && pi_sign_in_required(error);
    let kind = if unreachable { PromptFailureKind::Unreachable }
        else if sign_in_required { PromptFailureKind::NotSignedIn }
        else { PromptFailureKind::ProviderRejected };
    let never_reached_agent = sign_in_required && !accepted;
    let notice = match kind {
        PromptFailureKind::NotSignedIn if never_reached_agent => "Not sent to the agent: pi has no working credentials for this model.".into(),
        PromptFailureKind::NotSignedIn => "pi turned the message away: its credentials for this model no longer work.".into(),
        PromptFailureKind::Unreachable => "The chat never got an answer from pi.".into(),
        PromptFailureKind::ProviderRejected => String::new(),
    };
    PromptFailureFact { kind, sign_in_required, never_reached_agent, unreachable, notice }
}

pub fn sign_in_refusal(text: &str) -> Option<String> {
    if text.is_empty() { return None; }
    if text.contains("No models available.") { return Some("pi has no model it can sign in to.".into()); }
    if text.contains(MISSING_KEY_PREFIX) { return Some("pi has no API key for the selected model.".into()); }
    if text.contains("Authentication failed for ") && text.contains("Run '/login ") {
        return Some("pi's credentials for this provider are no longer accepted.".into());
    }
    if let Some(i) = text.find("OAuth refresh failed for ") {
        if oauth_refresh_dead(&text[i..]) {
            return Some("pi could not refresh this provider's credentials.".into());
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthFacts { pub readable: bool, pub provider_count: usize, pub path: String }

pub fn sign_in_hint_text(refusal: &str, auth: Option<&AuthFacts>) -> String {
    match auth {
        Some(a) if a.readable && a.provider_count == 0 => format!("{refusal} {} holds no stored credentials.", a.path),
        _ => refusal.into(),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_key_prefix_is_not_signed_in_and_never_reached() {
        let fact = prompt_failure_fact("No API key found for openai/gpt", false);
        assert_eq!(fact.kind, PromptFailureKind::NotSignedIn);
        assert!(fact.sign_in_required);
        assert!(fact.never_reached_agent);
        assert!(!fact.unreachable);
        assert_eq!(fact.notice, "Not sent to the agent: pi has no working credentials for this model.");
        assert_eq!(fact.kind.as_str(), "notSignedIn");
    }

    #[test]
    fn accepted_refusal_keeps_credentials_but_does_not_claim_never_reached() {
        let fact = prompt_failure_fact("No API key found for x", true);
        assert!(fact.sign_in_required);
        assert!(!fact.never_reached_agent);
        assert_eq!(fact.notice, "pi turned the message away: its credentials for this model no longer work.");
    }

    #[test]
    fn app_side_reasons_are_unreachable_not_credential() {
        for error in ["", "   ", "the agent did not answer", "pi process exited", "chat closed", "command failed"] {
            let fact = prompt_failure_fact(error, false);
            assert_eq!(fact.kind, PromptFailureKind::Unreachable, "{error:?}");
            assert!(!fact.sign_in_required);
            assert!(fact.unreachable);
            assert_eq!(fact.notice, "The chat never got an answer from pi.");
        }
    }

    #[test]
    fn provider_error_is_unclassified_and_has_no_notice() {
        let fact = prompt_failure_fact("context length exceeded", false);
        assert_eq!(fact.kind, PromptFailureKind::ProviderRejected);
        assert_eq!(fact.notice, "");
        assert!(!fact.sign_in_required && !fact.unreachable);
    }

    #[test]
    fn authentication_failed_prefix_requires_login_hint() {
        let fact = prompt_failure_fact("Authentication failed for anthropic. Run '/login anthropic'", false);
        assert!(fact.sign_in_required);
        assert_eq!(fact.kind, PromptFailureKind::NotSignedIn);
        let no_hint = prompt_failure_fact("Authentication failed for anthropic", false);
        assert!(!no_hint.sign_in_required);
    }

    #[test]
    fn oauth_dead_grant_and_expired_refresh_token_are_sign_in() {
        let dead = prompt_failure_fact("OAuth refresh failed for anthropic: invalid_grant", false);
        assert!(dead.sign_in_required);
        let expired = prompt_failure_fact("OAuth refresh failed for anthropic: refresh_token expired", false);
        assert!(expired.sign_in_required);
        // Across a newline the pair does not count.
        let crossed = prompt_failure_fact("OAuth refresh failed for anthropic: refresh token\nexpired later", false);
        assert!(!crossed.sign_in_required);
        let revoked = prompt_failure_fact("OAuth refresh failed for anthropic: token revoked", false);
        assert!(revoked.sign_in_required);
    }

    #[test]
    fn oauth_401_is_credential_unless_temporary_failure() {
        let bare = prompt_failure_fact("OAuth refresh failed for anthropic: HTTP 401", false);
        assert!(bare.sign_in_required);
        let temporary = prompt_failure_fact("OAuth refresh failed for anthropic: 401 rate limit", false);
        assert!(!temporary.sign_in_required);
        let timeout = prompt_failure_fact("OAuth refresh failed for anthropic: 401 timeout", false);
        assert!(!timeout.sign_in_required);
        let status429 = prompt_failure_fact("OAuth refresh failed for anthropic: 429", false);
        assert!(!status429.sign_in_required);
    }

    #[test]
    fn http_status_envelope_only() {
        assert_eq!(pi_http_error_status("401 Unauthorized"), Some(401));
        assert_eq!(pi_http_error_status("401: nope"), Some(401));
        assert_eq!(pi_http_error_status("Provider error (401): body"), Some(401));
        assert_eq!(pi_http_error_status("Provider: 403: body"), Some(403));
        assert_eq!(pi_http_error_status("request failed with 401 in body"), None);
        assert_eq!(pi_http_error_status("4010 ok"), None);
    }

    #[test]
    fn bare_401_reply_is_sign_in_and_other_statuses_are_not() {
        let fact = prompt_failure_fact("401 Unauthorized", false);
        assert!(fact.sign_in_required);
        let rate_limited = prompt_failure_fact("429 Too Many Requests", false);
        assert!(!rate_limited.sign_in_required);
        let server = prompt_failure_fact("503 Service Unavailable", false);
        assert!(!server.sign_in_required);
    }

    #[test]
    fn sign_in_refusal_matches_anywhere_in_composite() {
        assert_eq!(
            sign_in_refusal("probe failed: stderr: No models available."),
            Some("pi has no model it can sign in to.".into())
        );
        assert_eq!(
            sign_in_refusal("No API key found for anthropic"),
            Some("pi has no API key for the selected model.".into())
        );
        assert_eq!(
            sign_in_refusal("stderr: Authentication failed for x. Run '/login x'"),
            Some("pi's credentials for this provider are no longer accepted.".into())
        );
        assert_eq!(
            sign_in_refusal("OAuth refresh failed for x: invalid_token"),
            Some("pi could not refresh this provider's credentials.".into())
        );
        assert_eq!(sign_in_refusal("OAuth refresh failed for x: network timeout"), None);
        assert_eq!(sign_in_refusal(""), None);
        assert_eq!(sign_in_refusal("something else"), None);
    }

    #[test]
    fn sign_in_refusal_ignores_401_inside_non_oauth_errors() {
        assert_eq!(sign_in_refusal("HTTP 401 Unauthorized"), None);
        assert_eq!(sign_in_refusal("No models available. 401"), Some("pi has no model it can sign in to.".into()));
    }

    #[test]
    fn hint_text_only_appends_when_readable_and_empty() {
        let refusal = "pi has no model it can sign in to.";
        let empty = AuthFacts { readable: true, provider_count: 0, path: "C:/Users/me/.pi/agent/auth.json".into() };
        assert_eq!(
            sign_in_hint_text(refusal, Some(&empty)),
            "pi has no model it can sign in to. C:/Users/me/.pi/agent/auth.json holds no stored credentials."
        );
        let with_providers = AuthFacts { provider_count: 1, ..empty.clone() };
        assert_eq!(sign_in_hint_text(refusal, Some(&with_providers)), refusal);
        let unreadable = AuthFacts { readable: false, provider_count: 0, ..empty };
        assert_eq!(sign_in_hint_text(refusal, Some(&unreadable)), refusal);
        assert_eq!(sign_in_hint_text(refusal, None), refusal);
    }
}
