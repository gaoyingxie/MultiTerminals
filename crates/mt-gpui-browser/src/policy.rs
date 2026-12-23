//! Strict URL scheme policy for the local browser window.
//!
//! Only `http://` and `https://` navigations are permitted. Local file paths,
//! browser internal pages (`edge://`, `chrome://`, `about:`), and executable
//! pseudo-schemes (`javascript:`, `data:`, `vbscript:`) are always blocked.

use std::fmt;

/// Why a candidate URL was rejected by the browser navigation policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlPolicyError {
    EmptyUrl,
    InvalidCharacters,
    MissingScheme,
    BlockedScheme(String),
    MissingHost,
}

impl fmt::Display for UrlPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyUrl => write!(f, "Enter a URL to navigate."),
            Self::InvalidCharacters => write!(f, "URL contains invalid control characters."),
            Self::MissingScheme => write!(f, "URL must use http:// or https://."),
            Self::BlockedScheme(scheme) => {
                write!(f, "Blocked URL scheme \"{scheme}:\" (only http:// and https:// are allowed).")
            }
            Self::MissingHost => write!(f, "URL is missing a host name."),
        }
    }
}

impl std::error::Error for UrlPolicyError {}

/// Validate an explicit navigation URL against the strict `http://` / `https://` whitelist.
pub fn validate_url(raw: &str) -> Result<String, UrlPolicyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(UrlPolicyError::EmptyUrl);
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(UrlPolicyError::InvalidCharacters);
    }

    let Some(colon) = trimmed.find(':') else {
        return Err(UrlPolicyError::MissingScheme);
    };
    let scheme = &trimmed[..colon];
    if !is_valid_scheme_syntax(scheme) {
        return Err(UrlPolicyError::MissingScheme);
    }
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "http" && scheme_lower != "https" {
        return Err(UrlPolicyError::BlockedScheme(scheme_lower));
    }

    let rest = &trimmed[colon + 1..];
    let Some(after_slashes) = rest.strip_prefix("//") else {
        return Err(UrlPolicyError::MissingHost);
    };
    let authority = after_slashes
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host_part = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    if !has_non_empty_host(host_part) {
        return Err(UrlPolicyError::MissingHost);
    }

    Ok(format!("{scheme_lower}://{after_slashes}"))
}

/// Fast boolean predicate suitable for `wry`'s navigation and new-window handlers.
pub fn is_allowed_navigation_url(raw: &str) -> bool {
    validate_url(raw).is_ok()
}

/// True when `s` conforms to RFC 3986 scheme syntax (`ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`).
pub(crate) fn is_valid_scheme_syntax(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn has_non_empty_host(host_part: &str) -> bool {
    if host_part.is_empty() || host_part.bytes().any(|b| b.is_ascii_whitespace()) {
        return false;
    }
    if let Some(rest) = host_part.strip_prefix('[') {
        let Some((ipv6, tail)) = rest.split_once(']') else {
            return false;
        };
        if ipv6.is_empty() {
            return false;
        }
        return match tail {
            "" => true,
            port_part => port_part
                .strip_prefix(':')
                .is_some_and(is_valid_port),
        };
    }
    match host_part.split_once(':') {
        Some((host, port)) => !host.is_empty() && is_valid_port(port),
        None => true,
    }
}

pub(crate) fn is_valid_port(port: &str) -> bool {
    !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_http_and_https_including_localhost_and_ports() {
        for url in [
            "http://localhost:3000",
            "http://localhost:3000/api?q=1#top",
            "http://127.0.0.1:5173",
            "http://[::1]:8080/dashboard",
            "https://example.com",
            "HTTPS://Example.COM/path",
            "  http://localhost:4000/  ",
        ] {
            let parsed = validate_url(url);
            assert!(parsed.is_ok(), "expected allowed: {url} -> {parsed:?}");
            assert!(is_allowed_navigation_url(url), "expected predicate true: {url}");
        }
    }

    #[test]
    fn rejects_all_dangerous_and_non_web_schemes() {
        let blocked = [
            ("file:///C:/Windows/System32/cmd.exe", "file"),
            ("FILE:///etc/passwd", "file"),
            ("edge://settings", "edge"),
            ("edge://flags", "edge"),
            ("chrome://settings", "chrome"),
            ("chrome-extension://abcdef/index.html", "chrome-extension"),
            ("javascript:alert(1)", "javascript"),
            ("JaVaScRiPt:void(0)", "javascript"),
            ("data:text/html,<script>alert(1)</script>", "data"),
            ("vbscript:msgbox(1)", "vbscript"),
            ("about:blank", "about"),
            ("blob:https://example.com/123", "blob"),
            ("ftp://files.example.com/a.zip", "ftp"),
            ("ws://localhost:3000/socket", "ws"),
            ("wss://localhost:3000/socket", "wss"),
            ("mailto:user@example.com", "mailto"),
        ];
        for (url, expected_scheme) in blocked {
            assert_eq!(
                validate_url(url),
                Err(UrlPolicyError::BlockedScheme(expected_scheme.to_string())),
                "must block {url}"
            );
            assert!(!is_allowed_navigation_url(url), "predicate must reject {url}");
        }
    }

    #[test]
    fn rejects_empty_control_chars_and_missing_hosts() {
        assert_eq!(validate_url(""), Err(UrlPolicyError::EmptyUrl));
        assert_eq!(validate_url("   "), Err(UrlPolicyError::EmptyUrl));
        assert_eq!(
            validate_url("http://localhost:3000\n"),
            Ok("http://localhost:3000".to_string())
        );
        assert_eq!(
            validate_url("http://localhost:3000/\r\nX-Injected: 1"),
            Err(UrlPolicyError::InvalidCharacters)
        );
        assert_eq!(validate_url("http://"), Err(UrlPolicyError::MissingHost));
        assert_eq!(validate_url("https:///only-path"), Err(UrlPolicyError::MissingHost));
        assert_eq!(validate_url("http://localhost:99999"), Err(UrlPolicyError::MissingHost));
        assert_eq!(validate_url("http://localhost:0"), Err(UrlPolicyError::MissingHost));
        assert_eq!(validate_url("http://[::1"), Err(UrlPolicyError::MissingHost));
        assert_eq!(validate_url("http:example.com"), Err(UrlPolicyError::MissingHost));
        assert_eq!(validate_url("localhost"), Err(UrlPolicyError::MissingScheme));
    }
}
