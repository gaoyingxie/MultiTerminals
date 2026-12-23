use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use super::*;
use crate::cdp_scripts::{extract_eval_result, resolve_selector_or_ref};

fn temp_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "mt-browser-policy-{tag}-{}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[test]
fn url_policy_allows_only_loopback_by_default_and_blocks_bypasses() {
    let policy = BrowserCdpPolicy::default();
    for ok in [
        "http://localhost",
        "http://localhost:3000/app?x=1#top",
        "https://LOCALHOST:8443/login",
        "http://127.0.0.1:5173",
        "http://[::1]:8080/health",
    ] {
        assert!(validate_cdp_url(ok, &policy).is_ok(), "should allow {ok}");
    }

    for bad in [
        "https://example.com",
        "http://192.168.1.10:3000",
        "http://0.0.0.0:3000",
        "http://127.0.0.2:3000",
        "http://localhost.evil.com:3000",
        "http://localhost@evil.com/path",
        "http://localhost:3000\\@evil.com",
        "file:///C:/Windows/win.ini",
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "edge://settings",
        "chrome://version",
        "about:blank",
        "ws://localhost:3000/ws",
        "localhost:3000",
        "http://localhost:0",
        "http://localhost:99999",
    ] {
        assert!(validate_cdp_url(bad, &policy).is_err(), "must reject {bad}");
    }

    let mut custom = BrowserCdpPolicy::default();
    custom.allowed_hosts.push("staging.internal".to_string());
    assert!(validate_cdp_url("https://staging.internal/app", &custom).is_ok());
    assert_eq!(
        validate_cdp_url("https://other.internal/app", &custom),
        Err(CdpPolicyError::HostNotAllowed("other.internal".to_string()))
    );
}

#[test]
fn cdp_method_and_screenshot_path_guards_are_fail_closed() {
    assert!(validate_cdp_method("Runtime.evaluate").is_ok());
    assert!(validate_cdp_method("Page.captureScreenshot").is_ok());
    for sensitive in [
        "Network.getCookies",
        "Network.getAllCookies",
        "Storage.getCookies",
        "Fetch.enable",
        "Browser.close",
        "Target.createTarget",
        "Page.setDownloadBehavior",
    ] {
        assert!(
            validate_cdp_method(sensitive).is_err(),
            "must block sensitive CDP method {sensitive}"
        );
    }

    let root = temp_test_dir("shots");
    assert!(resolve_screenshot_path(None, &root, "shot.png").is_ok());
    assert!(resolve_screenshot_path(Some("sub.png"), &root, "shot.png").is_ok());
    assert!(resolve_screenshot_path(Some("../escape.png"), &root, "shot.png").is_err());
    assert!(resolve_screenshot_path(Some("bad.exe"), &root, "shot.png").is_err());
    assert!(resolve_screenshot_path(Some("C:\\Windows\\System32\\x.png"), &root, "shot.png").is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn selector_ref_and_eval_result_helpers_handle_refs_and_exceptions() {
    assert_eq!(resolve_selector_or_ref("e12"), "[data-mt-ref=\"e12\"]");
    assert_eq!(resolve_selector_or_ref("@e3"), "[data-mt-ref=\"e3\"]");
    assert_eq!(resolve_selector_or_ref("#submit-btn"), "#submit-btn");
    assert_eq!(resolve_selector_or_ref("email"), "email");

    assert_eq!(
        extract_eval_result(r#"{"result":{"type":"number","value":42}}"#),
        Ok(json!(42))
    );
    let err = extract_eval_result(
        r#"{"exceptionDetails":{"text":"Uncaught","exception":{"description":"ReferenceError: x is not defined"}}}"#,
    )
    .unwrap_err();
    assert!(err.contains("ReferenceError"));
}
