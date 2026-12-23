//! Ported from `tests/test-chat-signin.ts`
//! and `src/renderer/chat-signin.ts`.

use crate::model::signin::{
    prompt_failure_fact, sign_in_hint_text, sign_in_refusal, AuthFacts, PromptFailureKind,
};

fn auth_default() -> AuthFacts {
    AuthFacts {
        path: r"C:\Users\me\.pi\agent\auth.json".to_string(),
        provider_count: 0,
        readable: true,
    }
}

#[test]
fn missing_key_is_signin_failure_and_never_reached_agent() {
    let fact = prompt_failure_fact(
        "No API key found for anthropic.\n\nUse /login to log into a provider via OAuth or API key.",
        false,
    );
    assert_eq!(fact.kind, PromptFailureKind::NotSignedIn);
    assert!(fact.sign_in_required);
    assert!(fact.never_reached_agent);
    assert!(
        fact.notice.starts_with("Not sent to the agent"),
        "unexpected notice: {}",
        fact.notice
    );
}

#[test]
fn expired_credential_is_signin_failure() {
    let fact = prompt_failure_fact(
        "Authentication failed for \"anthropic\". Credentials may have expired or network is unavailable. Run '/login anthropic' to re-authenticate.",
        false,
    );
    assert!(fact.sign_in_required);
    assert!(fact.never_reached_agent);
}

#[test]
fn dead_grant_and_expired_refresh_token_and_bare_401_in_refresh() {
    let dead = prompt_failure_fact("OAuth refresh failed for anthropic: invalid_grant", false);
    assert!(dead.sign_in_required, "{dead:?}");

    let expired = prompt_failure_fact(
        "OAuth refresh failed for anthropic: refresh token expired",
        false,
    );
    assert!(expired.sign_in_required, "{expired:?}");

    let bare_401 = prompt_failure_fact(
        "OAuth refresh failed for anthropic: 401 Unauthorized",
        false,
    );
    assert!(bare_401.sign_in_required, "{bare_401:?}");
}

#[test]
fn rate_limited_401_in_refresh_is_provider_rejected() {
    let fact = prompt_failure_fact(
        "OAuth refresh failed for anthropic: 401 rate limit exceeded",
        false,
    );
    assert!(!fact.sign_in_required, "{fact:?}");
    assert_eq!(fact.kind, PromptFailureKind::ProviderRejected);
}

#[test]
fn outer_envelope_status_variants_and_body_number_exclusion() {
    let outer = prompt_failure_fact("401 Unauthorized", false);
    assert!(outer.sign_in_required, "{outer:?}");

    let sdk = prompt_failure_fact("anthropic error (401): bad key", false);
    assert!(sdk.sign_in_required, "{sdk:?}");

    let bare_prefix = prompt_failure_fact("anthropic: 401: bad key", false);
    assert!(bare_prefix.sign_in_required, "{bare_prefix:?}");

    let body_num = prompt_failure_fact("The response was cut off after 401 tokens", false);
    assert!(!body_num.sign_in_required, "{body_num:?}");
}

#[test]
fn no_model_selected_is_provider_rejected_not_signin() {
    let fact = prompt_failure_fact(
        "No model selected.\n\nUse /login to log into a provider.",
        false,
    );
    assert!(!fact.sign_in_required, "{fact:?}");
    assert_eq!(fact.kind, PromptFailureKind::ProviderRejected);
    assert_eq!(fact.notice, "");
}

#[test]
fn ordinary_provider_error_never_claims_not_sent() {
    let fact = prompt_failure_fact("The model is overloaded, try again later", false);
    assert_eq!(fact.kind, PromptFailureKind::ProviderRejected);
    assert!(!fact.never_reached_agent);
}

#[test]
fn accepted_prompt_refusal_did_reach_agent() {
    let fact = prompt_failure_fact("No API key found for anthropic.", true);
    assert!(fact.sign_in_required);
    assert!(!fact.never_reached_agent);
    assert!(
        fact.notice.starts_with("pi turned the message away"),
        "unexpected notice: {}",
        fact.notice
    );
}

#[test]
fn app_side_reasons_and_blank_are_unreachable_and_outrank_quoted_pi_words() {
    for reason in [
        "the agent did not answer",
        "pi did not answer",
        "pi process exited",
        "chat closed",
        "command failed",
    ] {
        let fact = prompt_failure_fact(reason, false);
        assert!(fact.unreachable, "{reason:?}: {fact:?}");
        assert_eq!(fact.kind, PromptFailureKind::Unreachable, "{reason:?}");
        assert!(!fact.sign_in_required, "{reason:?}");
        assert!(!fact.never_reached_agent, "{reason:?}");
    }

    let blank = prompt_failure_fact("   ", false);
    assert_eq!(blank.kind, PromptFailureKind::Unreachable, "{blank:?}");

    // App-side reason wins over a quoted pi refusal.
    let quoted = prompt_failure_fact("pi did not answer (No API key found for anthropic)", false);
    assert_eq!(quoted.kind, PromptFailureKind::Unreachable, "{quoted:?}");
}

#[test]
fn sign_in_refusal_composites_match_oracle() {
    let no_models = "pi did not answer within 15s (pi said: No models available. Use /login to log into a provider via OAuth or API key.)";
    assert_eq!(
        sign_in_refusal(no_models).as_deref(),
        Some("pi has no model it can sign in to.")
    );

    let missing_key =
        "pi refused to list its commands (pi said: No API key found for the selected model.)";
    assert_eq!(
        sign_in_refusal(missing_key).as_deref(),
        Some("pi has no API key for the selected model.")
    );

    let expired = "pi did not answer within 15s (pi said: Authentication failed for \"anthropic\". Run '/login anthropic' to re-authenticate.)";
    assert!(sign_in_refusal(expired).is_some());

    let dead_grant =
        "pi did not answer within 15s (pi said: OAuth refresh failed for anthropic: invalid_grant)";
    assert!(sign_in_refusal(dead_grant).is_some());

    let rate_limited =
        "pi did not answer within 15s (pi said: OAuth refresh failed for anthropic: 401 rate limit)";
    assert_eq!(sign_in_refusal(rate_limited), None);

    assert_eq!(sign_in_refusal("pi did not answer within 15s"), None);
    assert_eq!(sign_in_refusal(""), None);
    assert_eq!(
        sign_in_refusal(r"Working directory does not exist: C:\gone"),
        None
    );
}

#[test]
fn sign_in_hint_text_appends_auth_only_when_readable_and_empty() {
    let refusal = "pi has no model it can sign in to.";

    let empty = auth_default();
    assert_eq!(
        sign_in_hint_text(refusal, Some(&empty)),
        r"pi has no model it can sign in to. C:\Users\me\.pi\agent\auth.json holds no stored credentials."
    );

    let populated = AuthFacts {
        provider_count: 1,
        ..auth_default()
    };
    assert_eq!(sign_in_hint_text(refusal, Some(&populated)), refusal);

    let unreadable = AuthFacts {
        readable: false,
        ..auth_default()
    };
    assert_eq!(sign_in_hint_text(refusal, Some(&unreadable)), refusal);

    assert_eq!(sign_in_hint_text(refusal, None), refusal);
}

// --- Oracle classifier contract cases from `src/renderer/chat-signin.ts` ---

#[test]
fn expired_refresh_token_allows_intervening_words_on_same_line() {
    // Oracle regex: /refresh[\s_]?token|expired|[\r\n\u2028\u2029]/gi
    // Words between "refresh token" and "expired" on the same line must NOT reset state.
    let fact = prompt_failure_fact(
        "OAuth refresh failed for anthropic: refresh token has expired",
        false,
    );
    assert!(
        fact.sign_in_required,
        "expected 'refresh token has expired' to be sign_in_required: {fact:?}"
    );
}

#[test]
fn access_token_expired_is_not_expired_refresh_token() {
    // Oracle matches only "refresh[\s_]?token", NOT standalone "token".
    let fact = prompt_failure_fact(
        "OAuth refresh failed for anthropic: access token expired",
        false,
    );
    assert!(
        !fact.sign_in_required,
        "expected 'access token expired' NOT to match refresh_token: {fact:?}"
    );
}

#[test]
fn unicode_line_separators_break_refresh_token_expired_pair() {
    for sep in ['\u{2028}', '\u{2029}'] {
        let msg = format!("OAuth refresh failed for anthropic: refresh token{sep}expired");
        let fact = prompt_failure_fact(&msg, false);
        assert!(
            !fact.sign_in_required,
            "expected unicode separator U+{:04X} to break pair: {fact:?}",
            sep as u32
        );
    }
}

#[test]
fn revoked_requires_word_boundary() {
    // Oracle regex: /\brevoked\b/i — "unrevoked" must NOT match.
    let fact = prompt_failure_fact(
        "OAuth refresh failed for anthropic: token unrevoked",
        false,
    );
    assert!(
        !fact.sign_in_required,
        "expected 'unrevoked' NOT to match dead grant: {fact:?}"
    );
}

#[test]
fn temporary_oauth_failure_matches_rate_limit_variants_and_word_bounded_codes() {
    // Oracle regex: /rate.?limit/i and /\b(?:408|425|429|5\d{2})\b/
    for variant in [
        "OAuth refresh failed for anthropic: 401 rate-limit exceeded",
        "OAuth refresh failed for anthropic: 401 rate_limit exceeded",
    ] {
        let fact = prompt_failure_fact(variant, false);
        assert!(
            !fact.sign_in_required,
            "expected {variant:?} to be treated as temporary failure: {fact:?}"
        );
    }

    // "err500" does not have a word boundary before 500, so it is NOT temporary HTTP 500.
    let err500 = prompt_failure_fact("OAuth refresh failed for anthropic: 401 err500", false);
    assert!(
        err500.sign_in_required,
        "expected 'err500' NOT to suppress 401 as temporary 5xx: {err500:?}"
    );
}

#[test]
fn http_error_status_envelope_case_insensitivity_and_prefix_rules() {
    // Oracle: /^[^\r\n:()]+ error \(([1-5]\d{2})\):/i
    let upper = prompt_failure_fact("anthropic Error (401): bad key", false);
    assert!(
        upper.sign_in_required,
        "expected case-insensitive 'Error (401):' to match: {upper:?}"
    );

    // Leading spaces disqualify /^([1-5]\d{2}).../.
    let leading_space = prompt_failure_fact("  401 Unauthorized", false);
    assert!(
        !leading_space.sign_in_required,
        "expected leading-space 401 NOT to match outer envelope: {leading_space:?}"
    );

    // Colon in prefix disqualifies /^[^\r\n:()]+ error \(([1-5]\d{2})\):/i.
    let colon_prefix = prompt_failure_fact("foo:bar error (401): bad key", false);
    assert!(
        !colon_prefix.sign_in_required,
        "expected colon in prefix NOT to match SDK envelope: {colon_prefix:?}"
    );
}
