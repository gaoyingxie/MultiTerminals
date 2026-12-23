//! Fail-closed security policy for the in-process CDP agent bridge.
//!
//! By default only `http://` / `https://` URLs targeting `localhost`,
//! `127.0.0.1`, or `[::1]` (with optional valid ports) are permitted,
//! Bot sessions are denied, sensitive CDP methods are blocked, and
//! screenshot writes are confined to controlled `.png` locations.

use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::policy::{is_valid_port, is_valid_scheme_syntax};

/// Security configuration for `/v1/browser/*` agent bridge operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserCdpPolicy {
    /// When `true` (the default), only loopback hosts (`localhost`, `127.0.0.1`, `[::1]`)
    /// plus any explicitly configured [`Self::allowed_hosts`] are permitted.
    pub localhost_only: bool,
    /// Optional explicit opt-in hostname allowlist (exact lowercase hostname match).
    /// Empty by default.
    pub allowed_hosts: Vec<String>,
    /// Whether Bot sessions (`X-MT-Bot-Id` / `X-MT-Bot-Session-Id`) may invoke
    /// the browser CDP bridge. Disabled (`false`) by default.
    pub allow_bot_sessions: bool,
}

impl Default for BrowserCdpPolicy {
    fn default() -> Self {
        Self {
            localhost_only: true,
            allowed_hosts: Vec::new(),
            allow_bot_sessions: false,
        }
    }
}

/// Reason a URL, CDP method, session, or screenshot path was denied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CdpPolicyError {
    EmptyUrl,
    InvalidCharacters,
    MissingScheme,
    BlockedScheme(String),
    InvalidAuthority(String),
    HostNotAllowed(String),
    BlockedCdpMethod(String),
    BotSessionDenied,
    InvalidScreenshotPath(String),
}

impl CdpPolicyError {
    /// HTTP status code appropriate for this policy denial.
    pub fn status_code(&self) -> u16 {
        match self {
            Self::EmptyUrl
            | Self::InvalidCharacters
            | Self::MissingScheme
            | Self::InvalidAuthority(_)
            | Self::InvalidScreenshotPath(_) => 400,
            Self::BlockedScheme(_)
            | Self::HostNotAllowed(_)
            | Self::BlockedCdpMethod(_)
            | Self::BotSessionDenied => 403,
        }
    }
}

impl fmt::Display for CdpPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyUrl => write!(f, "URL must not be empty."),
            Self::InvalidCharacters => write!(f, "URL contains invalid control or whitespace characters."),
            Self::MissingScheme => {
                write!(f, "URL must specify http:// or https:// (for example http://localhost:3000).")
            }
            Self::BlockedScheme(scheme) => write!(
                f,
                "Blocked URL scheme \"{scheme}:\" (only http:// and https:// are allowed)."
            ),
            Self::InvalidAuthority(detail) => write!(f, "Invalid URL authority: {detail}."),
            Self::HostNotAllowed(host) => write!(
                f,
                "Host \"{host}\" is blocked by browser bridge policy (only localhost, 127.0.0.1, and [::1] are allowed by default)."
            ),
            Self::BlockedCdpMethod(method) => {
                write!(f, "CDP method \"{method}\" is blocked by browser bridge security policy.")
            }
            Self::BotSessionDenied => write!(
                f,
                "Browser CDP bridge is disabled for Bot sessions by default."
            ),
            Self::InvalidScreenshotPath(detail) => {
                write!(f, "Invalid screenshot output path: {detail}")
            }
        }
    }
}

impl std::error::Error for CdpPolicyError {}

/// Strict fail-closed validation of a URL for agent browser navigation or inspection.
pub fn validate_cdp_url(raw: &str, policy: &BrowserCdpPolicy) -> Result<String, CdpPolicyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CdpPolicyError::EmptyUrl);
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(CdpPolicyError::InvalidCharacters);
    }

    let Some(colon) = trimmed.find(':') else {
        return Err(CdpPolicyError::MissingScheme);
    };
    let scheme = &trimmed[..colon];
    if !is_valid_scheme_syntax(scheme) {
        return Err(CdpPolicyError::MissingScheme);
    }
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "http" && scheme_lower != "https" {
        return Err(CdpPolicyError::BlockedScheme(scheme_lower));
    }

    let rest = &trimmed[colon + 1..];
    let Some(after_slashes) = rest.strip_prefix("//") else {
        return Err(CdpPolicyError::InvalidAuthority("missing //host".to_string()));
    };
    let authority = after_slashes
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if authority.is_empty() {
        return Err(CdpPolicyError::InvalidAuthority("empty host".to_string()));
    }
    if authority.contains('@') {
        return Err(CdpPolicyError::InvalidAuthority(
            "userinfo (@) is not permitted in browser bridge URLs".to_string(),
        ));
    }
    if authority.contains('\\') {
        return Err(CdpPolicyError::InvalidAuthority(
            "backslash is not permitted in URL authority".to_string(),
        ));
    }

    let host_lower = extract_validated_host(authority)?;
    if !is_host_allowed(&host_lower, policy) {
        return Err(CdpPolicyError::HostNotAllowed(host_lower));
    }

    Ok(format!("{scheme_lower}://{after_slashes}"))
}

fn extract_validated_host(authority: &str) -> Result<String, CdpPolicyError> {
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = rest.split_once(']') else {
            return Err(CdpPolicyError::InvalidAuthority(
                "unclosed IPv6 bracket".to_string(),
            ));
        };
        if ipv6.is_empty() {
            return Err(CdpPolicyError::InvalidAuthority(
                "empty IPv6 host".to_string(),
            ));
        }
        match tail {
            "" => {}
            port_part => {
                let valid = port_part.strip_prefix(':').is_some_and(is_valid_port);
                if !valid {
                    return Err(CdpPolicyError::InvalidAuthority(
                        "invalid port after IPv6 host".to_string(),
                    ));
                }
            }
        }
        return Ok(format!("[{}]", ipv6.to_ascii_lowercase()));
    }

    let (host, port_opt) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if host.is_empty() {
        return Err(CdpPolicyError::InvalidAuthority("empty host".to_string()));
    }
    if let Some(port) = port_opt {
        if !is_valid_port(port) {
            return Err(CdpPolicyError::InvalidAuthority(format!(
                "invalid port \"{port}\""
            )));
        }
    }
    Ok(host.to_ascii_lowercase())
}

fn is_host_allowed(host_lower: &str, policy: &BrowserCdpPolicy) -> bool {
    if !policy.localhost_only {
        return true;
    }
    if matches!(host_lower, "localhost" | "127.0.0.1" | "[::1]") {
        return true;
    }
    policy
        .allowed_hosts
        .iter()
        .any(|allowed| allowed.trim().eq_ignore_ascii_case(host_lower))
}

/// Explicit allowlist of CDP methods the in-process bridge may invoke.
/// Sensitive domains (`Network.getCookies`, `Storage.*`, `Fetch.*`, `Browser.*`, `Target.*`)
/// are always denied.
pub fn validate_cdp_method(method: &str) -> Result<(), CdpPolicyError> {
    match method {
        "Runtime.enable"
        | "Runtime.evaluate"
        | "Network.enable"
        | "Page.navigate"
        | "Page.captureScreenshot"
        | "Page.getFrameTree"
        | "DOM.getDocument" => Ok(()),
        other => Err(CdpPolicyError::BlockedCdpMethod(other.to_string())),
    }
}

/// Resolve and validate a screenshot output path so writes stay inside controlled
/// `.png` destinations (`default_dir` or the OS temp directory) with no path traversal.
pub fn resolve_screenshot_path(
    requested: Option<&str>,
    default_dir: &Path,
    default_filename: &str,
) -> Result<PathBuf, CdpPolicyError> {
    let raw = match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => r,
        None => return Ok(default_dir.join(default_filename)),
    };

    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(CdpPolicyError::InvalidScreenshotPath(
            "path contains control characters".to_string(),
        ));
    }

    let candidate = PathBuf::from(raw);
    if candidate.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(CdpPolicyError::InvalidScreenshotPath(
            "parent directory traversal (..) is not allowed".to_string(),
        ));
    }

    let ext_ok = candidate
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    if !ext_ok {
        return Err(CdpPolicyError::InvalidScreenshotPath(
            "output file must have a .png extension".to_string(),
        ));
    }

    let resolved = if candidate.is_absolute() {
        candidate
    } else {
        default_dir.join(candidate)
    };

    let temp_root = std::env::temp_dir();
    let allowed_roots = [default_dir, temp_root.as_path()];
    let within_allowed = allowed_roots
        .iter()
        .any(|root| path_is_within_root(&resolved, root));
    if !within_allowed {
        return Err(CdpPolicyError::InvalidScreenshotPath(format!(
            "output path must be inside {} or {}",
            default_dir.display(),
            temp_root.display()
        )));
    }

    Ok(resolved)
}

fn path_is_within_root(candidate: &Path, root: &Path) -> bool {
    let norm_root = normalize_for_prefix_check(root);
    let norm_candidate = normalize_for_prefix_check(candidate);
    if norm_candidate.is_empty() || norm_root.is_empty() {
        return false;
    }
    norm_candidate == norm_root
        || norm_candidate
            .strip_prefix(&norm_root)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn normalize_for_prefix_check(path: &Path) -> String {
    let canonical_or_raw = path
        .canonicalize()
        .or_else(|_| {
            path.parent()
                .and_then(|p| p.canonicalize().ok())
                .and_then(|parent| path.file_name().map(|name| parent.join(name)))
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no parent"))
        })
        .unwrap_or_else(|_| path.to_path_buf());
    let raw = canonical_or_raw.to_string_lossy().replace('\\', "/");
    let stripped = raw.strip_prefix("//?/").unwrap_or(&raw);
    let trimmed = stripped.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
#[path = "cdp_policy_tests.rs"]
mod tests;
