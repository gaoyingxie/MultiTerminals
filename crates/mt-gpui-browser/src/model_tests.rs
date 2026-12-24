use super::*;

#[test]
fn normalizes_bare_localhost_and_public_hosts() {
    assert_eq!(normalize_user_url("localhost:3000"), Ok("http://localhost:3000".to_string()));
    assert_eq!(
        normalize_user_url("127.0.0.1:5173/dashboard"),
        Ok("http://127.0.0.1:5173/dashboard".to_string())
    );
    assert_eq!(
        normalize_user_url("[::1]:8080/health"),
        Ok("http://[::1]:8080/health".to_string())
    );
    assert_eq!(normalize_user_url("localhost"), Ok("http://localhost".to_string()));
    assert_eq!(
        normalize_user_url("example.com/docs"),
        Ok("https://example.com/docs".to_string())
    );
    assert_eq!(
        normalize_user_url("https://example.com:8443"),
        Ok("https://example.com:8443".to_string())
    );
}

#[test]
fn normalization_still_rejects_disallowed_schemes() {
    for bad in [
        "file:///C:/secret.txt",
        "edge://settings",
        "chrome://version",
        "javascript:alert(1)",
        "data:text/html,hello",
        "vbscript:msgbox(1)",
    ] {
        assert!(normalize_user_url(bad).is_err(), "must reject {bad}");
    }
}

#[test]
fn history_stack_supports_back_forward_and_truncates_forward_on_new_nav() {
    let mut state = BrowserState::new(BrowserTheme::Dark);
    assert!(!state.can_go_back());
    assert!(!state.can_go_forward());

    assert_eq!(state.navigate_input("localhost:3000"), Ok("http://localhost:3000".to_string()));
    assert_eq!(
        state.navigate_input("localhost:3000/page2"),
        Ok("http://localhost:3000/page2".to_string())
    );
    assert_eq!(
        state.navigate_input("localhost:3000/page3"),
        Ok("http://localhost:3000/page3".to_string())
    );
    assert!(state.can_go_back());
    assert!(!state.can_go_forward());

    assert_eq!(state.go_back().as_deref(), Some("http://localhost:3000/page2"));
    assert!(state.can_go_back());
    assert!(state.can_go_forward());

    assert_eq!(state.go_forward().as_deref(), Some("http://localhost:3000/page3"));
    assert!(!state.can_go_forward());

    assert_eq!(state.go_back().as_deref(), Some("http://localhost:3000/page2"));
    assert_eq!(state.navigate_input("localhost:5173"), Ok("http://localhost:5173".to_string()));
    assert!(!state.can_go_forward());
    assert_eq!(state.go_back().as_deref(), Some("http://localhost:3000/page2"));
}

#[test]
fn invalid_input_preserves_current_url_and_records_error() {
    let mut state = BrowserState::new(BrowserTheme::Dark);
    let _ = state.navigate_input("localhost:3000");
    assert!(state.navigate_input("javascript:alert(1)").is_err());
    assert_eq!(state.current_url(), Some("http://localhost:3000"));
    assert!(state.url_error().is_some());
}

#[test]
fn console_ring_buffer_enforces_cap_and_tracks_unread_errors() {
    let mut state = BrowserState::new(BrowserTheme::Dark);
    for i in 0..(MAX_CONSOLE_ENTRIES + 25) {
        let level = if i % 10 == 0 { ConsoleLevel::Error } else { ConsoleLevel::Log };
        state.push_console(level, format!("msg {i}"), None, None);
    }
    assert_eq!(state.console_entries().len(), MAX_CONSOLE_ENTRIES);
    assert_eq!(state.console_entries().front().map(|e| e.text.as_str()), Some("msg 25"));
    assert!(state.unread_errors() > 0);
    assert_eq!(state.total_errors(), 20);

    state.toggle_console();
    assert!(state.console_open());
    assert_eq!(state.unread_errors(), 0);
    state.push_console(ConsoleLevel::Error, "while open".to_string(), None, None);
    assert_eq!(state.unread_errors(), 0);

    state.toggle_console();
    assert!(!state.console_open());
    state.push_console(ConsoleLevel::Error, "after close".to_string(), None, None);
    assert_eq!(state.unread_errors(), 1);

    state.clear_console();
    assert!(state.console_entries().is_empty());
    assert_eq!(state.unread_errors(), 0);
    assert_eq!(state.total_errors(), 0);
}

#[test]
fn http_error_ring_buffer_and_incremental_since_cursors_work() {
    let mut state = BrowserState::new(BrowserTheme::Dark);
    state.push_console(ConsoleLevel::Log, "boot".into(), None, None);
    state.push_console(ConsoleLevel::Error, "old err".into(), None, None);
    state.push_http_error(
        "http://localhost:3000/old".into(),
        404,
        "Not Found".into(),
        Some("XHR".into()),
        None,
    );

    let c_cursor = state.last_console_id();
    let h_cursor = state.last_http_error_id();

    state.push_console(ConsoleLevel::Warn, "warn".into(), None, None);
    state.push_console(ConsoleLevel::Error, "new err".into(), Some("app.js".into()), Some(9));
    state.push_http_error(
        "http://localhost:3000/api/boom".into(),
        500,
        "Internal Server Error".into(),
        Some("Fetch".into()),
        None,
    );

    let new_console = state.console_errors_since(c_cursor);
    assert_eq!(new_console.len(), 1);
    assert_eq!(new_console[0].text, "new err");

    let new_http = state.http_errors_since(h_cursor);
    assert_eq!(new_http.len(), 1);
    assert_eq!(new_http[0].status, 500);
    assert_eq!(new_http[0].url, "http://localhost:3000/api/boom");

    for i in 0..(MAX_HTTP_ERRORS + 10) {
        state.push_http_error(
            format!("http://localhost:3000/{i}"),
            502,
            "Bad Gateway".into(),
            None,
            None,
        );
    }
    assert_eq!(state.http_errors().len(), MAX_HTTP_ERRORS);
}

#[test]
fn browser_shortcuts_and_address_sync_focus_guard_behave_as_expected() {
    assert!(!should_sync_address_bar(true, false));
    assert!(should_sync_address_bar(false, false));
    assert!(should_sync_address_bar(true, true));

    assert_eq!(classify_browser_shortcut("escape", false, false, false, true), Some(BrowserShortcut::ExitDesignMode));
    assert_eq!(classify_browser_shortcut("escape", false, false, false, false), None);
    assert_eq!(classify_browser_shortcut("l", true, false, false, false), Some(BrowserShortcut::FocusAddressBar));
    assert_eq!(classify_browser_shortcut("L", true, false, false, false), Some(BrowserShortcut::FocusAddressBar));
    assert_eq!(classify_browser_shortcut("l", true, false, true, false), None);
    assert_eq!(classify_browser_shortcut("f5", false, false, false, false), Some(BrowserShortcut::Reload));
    assert_eq!(classify_browser_shortcut("r", true, false, false, false), Some(BrowserShortcut::Reload));
    assert_eq!(classify_browser_shortcut("left", false, true, false, false), Some(BrowserShortcut::GoBack));
    assert_eq!(classify_browser_shortcut("ArrowLeft", false, true, false, false), Some(BrowserShortcut::GoBack));
    assert_eq!(classify_browser_shortcut("right", false, true, false, false), Some(BrowserShortcut::GoForward));
    assert_eq!(classify_browser_shortcut("ArrowRight", false, true, false, false), Some(BrowserShortcut::GoForward));
    assert_eq!(classify_browser_shortcut("w", true, false, false, false), Some(BrowserShortcut::CloseWindow));
    assert_eq!(classify_browser_shortcut("w", false, false, false, false), None);
}


#[test]
fn attach_state_coalesces_newer_urls_without_duplicate_builds() {
    let mut attach = AttachState::default();
    assert_eq!(attach.request("http://localhost:3000"), AttachRequest::Schedule);
    assert_eq!(attach.request("http://localhost:3000/first"), AttachRequest::Queued);
    assert_eq!(attach.begin().as_deref(), Some("http://localhost:3000/first"));
    assert!(attach.is_attaching());

    // Re-entrant navigation during the in-flight build must not start another build,
    // and the latest target URL must be retained for post-build navigation.
    assert_eq!(attach.begin(), None);
    assert_eq!(attach.request("http://localhost:3000/second"), AttachRequest::Queued);
    assert_eq!(attach.request("http://localhost:3000/latest"), AttachRequest::Queued);
    assert_eq!(attach.finish().as_deref(), Some("http://localhost:3000/latest"));
    assert!(!attach.is_attaching());

    assert_eq!(attach.request("http://localhost:3000/next"), AttachRequest::Schedule);
    assert_eq!(attach.begin().as_deref(), Some("http://localhost:3000/next"));
    assert_eq!(attach.finish(), None);
}

#[test]
fn attach_state_recovers_after_failure_or_cancellation() {
    let mut attach = AttachState::default();
    assert_eq!(attach.request("http://localhost:3000"), AttachRequest::Schedule);
    assert_eq!(attach.begin().as_deref(), Some("http://localhost:3000"));
    assert!(attach.is_attaching());

    // A failed build aborts the in-flight state instead of hanging in Attaching.
    attach.abort();
    assert!(!attach.is_attaching());
    assert_eq!(attach.begin(), None);

    // Retry is allowed, and cancellation during an in-flight build resets cleanly.
    assert_eq!(attach.request("http://localhost:3000/retry"), AttachRequest::Schedule);
    assert_eq!(attach.begin().as_deref(), Some("http://localhost:3000/retry"));
    assert_eq!(attach.request("http://localhost:3000/queued"), AttachRequest::Queued);
    attach.abort();
    assert!(!attach.is_attaching());
    assert_eq!(attach.begin(), None);
    assert_eq!(attach.request("http://localhost:3000/retry-2"), AttachRequest::Schedule);
    assert_eq!(attach.begin().as_deref(), Some("http://localhost:3000/retry-2"));
}


#[test]
fn failed_fallback_is_cleared_by_retry_navigation() {
    let mut state = BrowserState::new(BrowserTheme::Dark);
    let _ = state.navigate_input("localhost:3000");
    state.set_runtime_unavailable("WebView2 unavailable".into());
    assert!(state.fallback().is_some());
    assert!(!state.is_loading());
    assert_eq!(state.navigate_input("localhost:3000"), Ok("http://localhost:3000".to_string()));
    assert!(state.fallback().is_none());
    assert!(state.is_loading());
}
