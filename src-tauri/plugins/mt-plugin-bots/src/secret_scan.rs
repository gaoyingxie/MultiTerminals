//! Pre-export secret and credential scanner for bot archives.
//!
//! Runs deterministic, linear-time pattern detectors (zero regex engine dependency,
//! no catastrophic backtracking risk) across all text entries before a `.mtbot.zip`
//! bundle is emitted. Every `SecretFinding` carries a redacted preview that retains
//! at most the first 4 and last 2 characters so full secrets are never echoed back
//! into logs, errors, or UI diagnostics.

use serde::{Deserialize, Serialize};

/// A single potential secret or credential detected in an exported file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretFinding {
    /// Logical path / label of the scanned file (e.g. `"SOUL.md"`, `"memory/notes.md"`).
    pub file: String,
    /// 1-based line number where the match occurred.
    pub line: usize,
    /// Identifier of the detector rule that matched.
    pub rule: String,
    /// Redacted snippet (at most first 4 + last 2 characters; never the full secret).
    pub preview: String,
}

#[derive(Debug, Clone)]
struct RawMatch {
    start: usize,
    end: usize,
    rule: &'static str,
    secret: String,
}

/// Redact a matched secret for safe display.
///
/// Retains only the first 4 and last 2 characters separated by `...`.
/// Short values (<= 8 chars) are fully masked as `"****"` so we never reveal
/// most of a short password or token.
pub fn redact_preview(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() <= 8 {
        return "****".to_string();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 2..].iter().collect();
    format!("{head}...{tail}")
}

/// Scan a single UTF-8 text buffer and return all detected credential findings.
pub fn scan_text(file_label: &str, content: &str) -> Vec<SecretFinding> {
    let mut findings = Vec::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let line_no = idx + 1;
        let matches = scan_line(line);
        for m in matches {
            findings.push(SecretFinding {
                file: file_label.to_string(),
                line: line_no,
                rule: m.rule.to_string(),
                preview: redact_preview(&m.secret),
            });
        }
    }
    findings
}

/// Scan multiple `(file_label, content)` pairs in order.
pub fn scan_entries(entries: &[(String, String)]) -> Vec<SecretFinding> {
    let mut all = Vec::new();
    for (label, content) in entries {
        all.extend(scan_text(label, content));
    }
    all
}

fn scan_line(line: &str) -> Vec<RawMatch> {
    let mut matches: Vec<RawMatch> = Vec::new();

    // 1. Private key PEM headers (high-confidence, line-spanning token).
    detect_private_key_pem(line, &mut matches);

    // 2. Prefix-based high-confidence API keys / tokens (order matters: specific before general).
    detect_prefixed_tokens(
        line,
        "sk-ant-",
        16,
        is_token_char_dash_underscore,
        true,
        "anthropic_api_key",
        &mut matches,
    );
    detect_prefixed_tokens(
        line,
        "sk-proj-",
        16,
        is_token_char_dash_underscore,
        true,
        "openai_project_key",
        &mut matches,
    );
    detect_prefixed_tokens(
        line,
        "sk-",
        20,
        is_token_char_dash_underscore,
        true,
        "openai_api_key",
        &mut matches,
    );
    detect_prefixed_tokens(
        line,
        "github_pat_",
        20,
        is_token_char_underscore,
        false,
        "github_fine_grained_pat",
        &mut matches,
    );
    detect_prefixed_tokens(
        line,
        "ghp_",
        20,
        is_ascii_alnum,
        false,
        "github_pat",
        &mut matches,
    );
    detect_prefixed_tokens(
        line,
        "gho_",
        20,
        is_ascii_alnum,
        false,
        "github_oauth_token",
        &mut matches,
    );
    detect_prefixed_tokens(
        line,
        "xoxb-",
        10,
        is_token_char_dash,
        true,
        "slack_bot_token",
        &mut matches,
    );
    detect_prefixed_tokens(
        line,
        "xoxp-",
        10,
        is_token_char_dash,
        true,
        "slack_user_token",
        &mut matches,
    );

    // 3. Fixed-length structured keys (AWS Access Key ID, Google API Key).
    detect_aws_access_key(line, &mut matches);
    detect_google_api_key(line, &mut matches);

    // 4. Bearer authorization tokens.
    detect_bearer_tokens(line, &mut matches);

    // 5. Generic hardcoded credential assignments (`password=`, `api_key=`, `token=`, etc.).
    detect_hardcoded_assignments(line, &mut matches);

    matches.sort_by_key(|m| m.start);
    matches
}

fn spans_overlap(existing: &[RawMatch], start: usize, end: usize) -> bool {
    existing.iter().any(|m| start < m.end && end > m.start)
}

fn is_left_boundary(bytes: &[u8], idx: usize, disallow_dash: bool) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = bytes[idx - 1];
    if prev.is_ascii_alphanumeric() || prev == b'_' {
        return false;
    }
    if disallow_dash && prev == b'-' {
        return false;
    }
    true
}

fn is_ascii_alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn is_token_char_underscore(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_token_char_dash(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

fn is_token_char_dash_underscore(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn is_bearer_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

fn detect_private_key_pem(line: &str, out: &mut Vec<RawMatch>) {
    const PREFIX: &str = "-----BEGIN ";
    const SUFFIX: &str = "PRIVATE KEY-----";
    let mut search_from = 0usize;
    while let Some(rel_start) = line[search_from..].find(PREFIX) {
        let start = search_from + rel_start;
        let after_prefix = start + PREFIX.len();
        if let Some(rel_end) = line[after_prefix..].find(SUFFIX) {
            let middle = &line[after_prefix..after_prefix + rel_end];
            // Valid PEM labels between BEGIN and PRIVATE KEY contain only uppercase letters,
            // digits, spaces, or hyphens (e.g. "", "RSA ", "EC ", "OPENSSH ", "ENCRYPTED ").
            let valid_label = middle.len() <= 32
                && middle
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ' || b == b'-');
            if valid_label {
                let end = after_prefix + rel_end + SUFFIX.len();
                if !spans_overlap(out, start, end) {
                    out.push(RawMatch {
                        start,
                        end,
                        rule: "private_key_pem",
                        secret: line[start..end].to_string(),
                    });
                }
                search_from = end;
                continue;
            }
        }
        search_from = after_prefix;
    }
}

fn detect_prefixed_tokens(
    line: &str,
    prefix: &str,
    min_body_len: usize,
    body_pred: fn(u8) -> bool,
    disallow_left_dash: bool,
    rule: &'static str,
    out: &mut Vec<RawMatch>,
) {
    let bytes = line.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel_start) = line[search_from..].find(prefix) {
        let start = search_from + rel_start;
        let body_start = start + prefix.len();
        if is_left_boundary(bytes, start, disallow_left_dash) {
            let mut end = body_start;
            while end < bytes.len() && body_pred(bytes[end]) {
                end += 1;
            }
            if end - body_start >= min_body_len && !spans_overlap(out, start, end) {
                out.push(RawMatch {
                    start,
                    end,
                    rule,
                    secret: line[start..end].to_string(),
                });
                search_from = end;
                continue;
            }
        }
        search_from = body_start;
    }
}

fn detect_aws_access_key(line: &str, out: &mut Vec<RawMatch>) {
    const PREFIX: &str = "AKIA";
    let bytes = line.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel_start) = line[search_from..].find(PREFIX) {
        let start = search_from + rel_start;
        let body_start = start + PREFIX.len();
        let end = body_start + 16;
        if end <= bytes.len() && is_left_boundary(bytes, start, false) {
            let body_ok = bytes[body_start..end]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
            let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
            if body_ok && right_ok && !spans_overlap(out, start, end) {
                out.push(RawMatch {
                    start,
                    end,
                    rule: "aws_access_key_id",
                    secret: line[start..end].to_string(),
                });
                search_from = end;
                continue;
            }
        }
        search_from = body_start;
    }
}

fn detect_google_api_key(line: &str, out: &mut Vec<RawMatch>) {
    const PREFIX: &str = "AIza";
    let bytes = line.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel_start) = line[search_from..].find(PREFIX) {
        let start = search_from + rel_start;
        let body_start = start + PREFIX.len();
        let end = body_start + 35;
        if end <= bytes.len() && is_left_boundary(bytes, start, true) {
            let body_ok = bytes[body_start..end]
                .iter()
                .all(|&b| is_token_char_dash_underscore(b));
            let right_ok =
                end == bytes.len() || !is_token_char_dash_underscore(bytes[end]);
            if body_ok && right_ok && !spans_overlap(out, start, end) {
                out.push(RawMatch {
                    start,
                    end,
                    rule: "google_api_key",
                    secret: line[start..end].to_string(),
                });
                search_from = end;
                continue;
            }
        }
        search_from = body_start;
    }
}

fn detect_bearer_tokens(line: &str, out: &mut Vec<RawMatch>) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i + 7 <= len {
        // Match ASCII case-insensitive "Bearer" followed by whitespace.
        if bytes[i..i + 6].eq_ignore_ascii_case(b"bearer")
            && matches!(bytes[i + 6], b' ' | b'\t')
            && is_left_boundary(bytes, i, false)
        {
            let mut tok_start = i + 6;
            while tok_start < len && matches!(bytes[tok_start], b' ' | b'\t') {
                tok_start += 1;
            }
            let mut tok_end = tok_start;
            while tok_end < len && is_bearer_token_char(bytes[tok_end]) {
                tok_end += 1;
            }
            if tok_end - tok_start >= 20 && !spans_overlap(out, tok_start, tok_end) {
                out.push(RawMatch {
                    start: tok_start,
                    end: tok_end,
                    rule: "bearer_token",
                    secret: line[tok_start..tok_end].to_string(),
                });
                i = tok_end;
                continue;
            }
        }
        i += 1;
    }
}

const ASSIGNMENT_KEYS: &[(&str, &str)] = &[
    ("password", "hardcoded_password"),
    ("passwd", "hardcoded_password"),
    ("api_key", "hardcoded_api_key"),
    ("apikey", "hardcoded_api_key"),
    ("api-key", "hardcoded_api_key"),
    ("secret_key", "hardcoded_secret"),
    ("client_secret", "hardcoded_secret"),
    ("access_token", "hardcoded_token"),
    ("auth_token", "hardcoded_token"),
    ("token", "hardcoded_token"),
];

fn detect_hardcoded_assignments(line: &str, out: &mut Vec<RawMatch>) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        // Try matching one of the assignment key identifiers at position `i`.
        let mut matched_key: Option<(&str, &'static str)> = None;
        if is_left_boundary(bytes, i, true) {
            for &(key, rule) in ASSIGNMENT_KEYS {
                let key_len = key.len();
                if i + key_len <= len && bytes[i..i + key_len].eq_ignore_ascii_case(key.as_bytes())
                {
                    let after_key = i + key_len;
                    let right_ok = after_key == len
                        || !(bytes[after_key].is_ascii_alphanumeric()
                            || bytes[after_key] == b'_'
                            || bytes[after_key] == b'-');
                    if right_ok {
                        matched_key = Some((key, rule));
                        break;
                    }
                }
            }
        }

        let Some((key, rule)) = matched_key else {
            i += 1;
            continue;
        };

        let mut p = i + key.len();
        // Allow optional closing quote on JSON/YAML keys (e.g. `"api_key": "..."`).
        if p < len && matches!(bytes[p], b'"' | b'\'') {
            p += 1;
        }
        while p < len && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        if p >= len || !matches!(bytes[p], b'=' | b':') {
            i += key.len();
            continue;
        }
        // Skip `==` / `:=` / `::` comparisons or type annotations.
        if p + 1 < len && matches!(bytes[p + 1], b'=' | b':') {
            i = p + 2;
            continue;
        }
        p += 1;
        while p < len && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        if p >= len {
            break;
        }

        let (val_start, val_end, next_i) = if matches!(bytes[p], b'"' | b'\'') {
            let quote = bytes[p];
            let start = p + 1;
            let mut end = start;
            while end < len && bytes[end] != quote {
                if bytes[end] == b'\\' && end + 1 < len {
                    end += 2;
                    continue;
                }
                end += 1;
            }
            let next = if end < len { end + 1 } else { end };
            (start, end, next)
        } else {
            let start = p;
            let mut end = start;
            while end < len
                && !matches!(
                    bytes[end],
                    b' ' | b'\t' | b',' | b';' | b')' | b']' | b'}' | b'#' | b'"' | b'\''
                )
            {
                end += 1;
            }
            (start, end, end)
        };

        if val_end > val_start {
            let value = &line[val_start..val_end];
            if is_plausible_hardcoded_secret(value) && !spans_overlap(out, val_start, val_end) {
                out.push(RawMatch {
                    start: val_start,
                    end: val_end,
                    rule,
                    secret: value.to_string(),
                });
            }
        }

        i = next_i.max(i + key.len());
    }
}

fn is_plausible_hardcoded_secret(raw: &str) -> bool {
    let val = raw.trim();
    if val.len() < 8 {
        return false;
    }
    // Reject obvious template variables / environment expansions / placeholders.
    if val.contains("${")
        || val.contains("{{")
        || val.contains("}}")
        || val.starts_with('$')
        || val.starts_with('%')
        || val.starts_with('<')
        || val.ends_with('>')
        || val.contains('*')
        || val.starts_with("env:")
        || val.starts_with("http://")
        || val.starts_with("https://")
    {
        return false;
    }
    // Reject strings composed entirely of a single repeated placeholder character (e.g. "xxxxxxxx").
    if let Some(first) = val.chars().next() {
        if val.chars().all(|c| c == first) {
            return false;
        }
    }
    let lower = val.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "placeholder"
            | "redacted"
            | "changeme"
            | "change_me"
            | "change-me"
            | "undefined"
            | "required"
            | "optional"
            | "disabled"
            | "your_token"
            | "your_api_key"
            | "your-api-key"
            | "your_password"
            | "your-password"
            | "example_token"
            | "example-token"
    ) || lower.starts_with("your_")
        || lower.starts_with("your-")
        || lower.starts_with("replace_")
        || lower.starts_with("replace-")
    {
        return false;
    }
    // Require at least one alphanumeric character.
    val.bytes().any(|b| b.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_preview_keeps_only_first_4_and_last_2_chars() {
        let secret = "sk-proj-1234567890abcdefghij";
        let preview = redact_preview(secret);
        assert_eq!(preview, "sk-p...ij");
        assert!(!preview.contains("123456"));
        assert!(!preview.contains(secret));

        // Short secrets (<= 8 chars) are completely masked.
        assert_eq!(redact_preview("short123"), "****");
        assert_eq!(redact_preview("abc"), "****");
    }

    #[test]
    fn detects_openai_and_anthropic_keys_without_double_reporting() {
        let text = "\
# Notes
anthropic = sk-ant-api03-1234567890abcdef1234567890
project = sk-proj-abcdef1234567890abcdef12
legacy = sk-1234567890abcdefghijklmnop
benign = task-1234567890abcdefghijklmnop
";
        let findings = scan_text("SOUL.md", text);
        assert_eq!(findings.len(), 3, "findings: {findings:?}");
        assert_eq!(findings[0].line, 2);
        assert_eq!(findings[0].rule, "anthropic_api_key");
        assert_eq!(findings[0].preview, "sk-a...90");

        assert_eq!(findings[1].line, 3);
        assert_eq!(findings[1].rule, "openai_project_key");
        assert_eq!(findings[1].preview, "sk-p...12");

        assert_eq!(findings[2].line, 4);
        assert_eq!(findings[2].rule, "openai_api_key");
        assert_eq!(findings[2].preview, "sk-1...op");
    }

    #[test]
    fn detects_github_slack_aws_google_pem_and_bearer() {
        let text = "\
ghp_1234567890abcdefghij1234567890ab
gho_abcdefghijklmnopqrstuvwxyz123456
github_pat_11AAAAAA0123456789_abcdefghijklmnop
xoxb-1234567890-1234567890-abcdef
xoxp-1234567890-abcdef123456
aws = AKIAIOSFODNN7EXAMPLE
google = AIzaSyD-1234567890abcdefGHIJKLMNOPQRSTU
-----BEGIN RSA PRIVATE KEY-----
Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.payload
";
        let findings = scan_text("memory/ops.md", text);
        let rules: Vec<&str> = findings.iter().map(|f| f.rule.as_str()).collect();
        assert_eq!(
            rules,
            vec![
                "github_pat",
                "github_oauth_token",
                "github_fine_grained_pat",
                "slack_bot_token",
                "slack_user_token",
                "aws_access_key_id",
                "google_api_key",
                "private_key_pem",
                "bearer_token",
            ]
        );
        // Verify none of the full secrets appear in any preview.
        for f in &findings {
            assert_eq!(f.file, "memory/ops.md");
            assert!(f.preview.len() <= 9, "preview too long: {}", f.preview);
        }
    }

    #[test]
    fn detects_hardcoded_assignments_and_ignores_placeholders() {
        let text = "\
password=superSecretValue99
api_key=\"live_key_9876543210\"
\"token\": \"tok_prod_abcdef123456\"
password=${DB_PASSWORD}
api_key=<your-api-key>
token=your_api_key_here
password=xxxxxxxxxxxx
if password == expected_password:
";
        let findings = scan_text("skills/deploy/SKILL.md", text);
        assert_eq!(findings.len(), 3, "findings: {findings:?}");
        assert_eq!(findings[0].line, 1);
        assert_eq!(findings[0].rule, "hardcoded_password");
        assert_eq!(findings[0].preview, "supe...99");

        assert_eq!(findings[1].line, 2);
        assert_eq!(findings[1].rule, "hardcoded_api_key");
        assert_eq!(findings[1].preview, "live...10");

        assert_eq!(findings[2].line, 3);
        assert_eq!(findings[2].rule, "hardcoded_token");
        assert_eq!(findings[2].preview, "tok_...56");
    }

    #[test]
    fn assignment_wrapping_known_prefix_only_reports_specific_rule() {
        let text = "api_key=\"sk-proj-1234567890abcdef123456\"\n";
        let findings = scan_text("SOUL.md", text);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule, "openai_project_key");
    }

    #[test]
    fn scan_entries_aggregates_across_files_and_clean_docs_pass() {
        let clean = vec![
            (
                "SOUL.md".to_string(),
                "# Reviewer Bot\n\nReviews pull requests using local `gh` CLI.\n".to_string(),
            ),
            (
                "skills/review/SKILL.md".to_string(),
                "Use `Bearer <token>` or `$GITHUB_TOKEN` when documenting auth.\n".to_string(),
            ),
        ];
        assert!(scan_entries(&clean).is_empty());

        let dirty = vec![
            clean[0].clone(),
            (
                "memory/leak.md".to_string(),
                "remember key AKIA0123456789ABCDEF\n".to_string(),
            ),
        ];
        let hits = scan_entries(&dirty);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].file, "memory/leak.md");
        assert_eq!(hits[0].line, 1);
        assert_eq!(hits[0].rule, "aws_access_key_id");
        assert_eq!(hits[0].preview, "AKIA...EF");
    }

    #[test]
    fn handles_unicode_context_and_private_key_variants() {
        let text = "\
中文说明：不要提交 -----BEGIN PRIVATE KEY----- 或 -----BEGIN OPENSSH PRIVATE KEY-----
备注：密钥 ghp_ABCDEF1234567890abcdef1234567890 仅用于测试
普通字段：tokenizer=not_a_secret_key_value
";
        let findings = scan_text("notes.md", text);
        assert_eq!(findings.len(), 3, "findings: {findings:?}");
        assert_eq!(findings[0].rule, "private_key_pem");
        assert_eq!(findings[1].rule, "private_key_pem");
        assert_eq!(findings[2].rule, "github_pat");
        assert_eq!(findings[2].line, 2);
        assert_eq!(findings[2].preview, "ghp_...90");
    }

    #[test]
    fn rejects_short_or_malformed_prefixed_tokens() {
        let text = "\
sk-short123
ghp_tooShort
AKIA123456789012345
AIzaTooShort
Bearer short_token
";
        assert!(scan_text("benign.md", text).is_empty());
    }
}
