use std::collections::HashSet;

use super::*;

fn sample_pick_json(nonce: &str) -> String {
    serde_json::json!({
        "channel": "mt-design-mode",
        "nonce": nonce,
        "type": "pick",
        "url": "http://localhost:5173/dashboard",
        "selector": "main > button.primary:nth-of-type(1)",
        "tag": "BUTTON",
        "id": "submit-btn",
        "classes": ["primary", "rounded"],
        "rect": {
            "x": 120.5,
            "y": 48.0,
            "width": 140.0,
            "height": 36.0,
            "dpr": 2.0,
            "viewportWidth": 1280.0,
            "viewportHeight": 720.0
        },
        "styles": {
            "display": "inline-flex",
            "color": "rgb(255, 255, 255)",
            "background-color": "rgb(37, 99, 235)",
            "font-size": "14px",
            "untrusted-key": "should-be-dropped"
        },
        "text": "  Save   changes\n\tnow  ",
        "reactSource": {
            "fileName": "src/components/SaveBar.tsx",
            "lineNumber": 42,
            "columnNumber": 11,
            "componentName": "SaveBar"
        }
    })
    .to_string()
}

#[test]
fn generate_nonce_produces_unique_16_byte_lowercase_hex() {
    let mut seen = HashSet::new();
    for _ in 0..128 {
        let nonce = generate_design_nonce();
        assert_eq!(nonce.len(), DESIGN_NONCE_HEX_LEN);
        assert!(nonce
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert!(seen.insert(nonce), "duplicate design_nonce generated");
    }
}

#[test]
fn parse_accepts_valid_pick_and_exit_messages() {
    let nonce = generate_design_nonce();
    let pick_raw = sample_pick_json(&nonce);
    let parsed = parse_design_ipc_message(&pick_raw, Some(&nonce)).unwrap();
    let DesignIpcMessage::Picked(el) = parsed else {
        panic!("expected Picked message");
    };
    assert_eq!(el.tag, "button");
    assert_eq!(el.url, "http://localhost:5173/dashboard");
    assert_eq!(el.selector, "main > button.primary:nth-of-type(1)");
    assert_eq!(el.id.as_deref(), Some("submit-btn"));
    assert_eq!(el.classes, vec!["primary", "rounded"]);
    assert_eq!(el.text.as_deref(), Some("Save changes now"));
    assert!(!el.styles.iter().any(|(k, _)| k == "untrusted-key"));
    assert!(el.styles.iter().any(|(k, v)| k == "font-size" && v == "14px"));
    assert_eq!(
        el.react_source,
        Some(ReactDebugSource {
            file_name: "src/components/SaveBar.tsx".to_string(),
            line_number: Some(42),
            column_number: Some(11),
            component_name: Some("SaveBar".to_string()),
        })
    );

    let exit_raw = serde_json::json!({
        "channel": "mt-design-mode",
        "nonce": nonce,
        "type": "exit"
    })
    .to_string();
    assert_eq!(
        parse_design_ipc_message(&exit_raw, Some(&nonce)),
        Ok(DesignIpcMessage::Exited)
    );
}

#[test]
fn parse_rejects_inactive_forged_wrong_channel_and_oversized_payloads() {
    let nonce = generate_design_nonce();
    let other_nonce = generate_design_nonce();
    let valid = sample_pick_json(&nonce);

    // Inactive mode rejects everything.
    assert_eq!(
        parse_design_ipc_message(&valid, None),
        Err(DesignIpcError::Inactive)
    );

    // Wrong nonce rejected.
    let forged = sample_pick_json(&other_nonce);
    assert_eq!(
        parse_design_ipc_message(&forged, Some(&nonce)),
        Err(DesignIpcError::InvalidNonce)
    );

    // Short / missing nonce rejected.
    let short_nonce = serde_json::json!({
        "channel": "mt-design-mode",
        "nonce": "deadbeef",
        "type": "exit"
    })
    .to_string();
    assert_eq!(
        parse_design_ipc_message(&short_nonce, Some(&nonce)),
        Err(DesignIpcError::InvalidNonce)
    );

    // Wrong channel rejected even with matching nonce.
    let wrong_channel = serde_json::json!({
        "channel": "evil-page",
        "nonce": nonce,
        "type": "exit"
    })
    .to_string();
    assert_eq!(
        parse_design_ipc_message(&wrong_channel, Some(&nonce)),
        Err(DesignIpcError::InvalidNonce)
    );

    // Oversized payload rejected before JSON parsing.
    let huge = "a".repeat(MAX_IPC_PAYLOAD_BYTES + 1);
    assert_eq!(
        parse_design_ipc_message(&huge, Some(&nonce)),
        Err(DesignIpcError::PayloadTooLarge {
            size: MAX_IPC_PAYLOAD_BYTES + 1,
            limit: MAX_IPC_PAYLOAD_BYTES
        })
    );

    // Invalid JSON rejected.
    assert_eq!(
        parse_design_ipc_message("{not-json", Some(&nonce)),
        Err(DesignIpcError::InvalidJson)
    );

    // Invalid rect rejected.
    let bad_rect = serde_json::json!({
        "channel": "mt-design-mode",
        "nonce": nonce,
        "type": "pick",
        "selector": "div",
        "tag": "div",
        "rect": {
            "x": 0.0,
            "y": 0.0,
            "width": -10.0,
            "height": 20.0,
            "dpr": 1.0,
            "viewportWidth": 800.0,
            "viewportHeight": 600.0
        }
    })
    .to_string();
    assert!(matches!(
        parse_design_ipc_message(&bad_rect, Some(&nonce)),
        Err(DesignIpcError::InvalidPayload(_))
    ));
}

#[test]
fn markdown_formatting_escapes_backticks_and_truncates_long_text() {
    let nonce = generate_design_nonce();
    let long_text = format!("`code` and ``double`` {}", "x".repeat(MAX_TEXT_CHARS + 100));
    let raw = serde_json::json!({
        "channel": "mt-design-mode",
        "nonce": nonce,
        "type": "pick",
        "url": "http://localhost:3000/items?q=`weird`",
        "selector": "div[data-k=\"`a`\"]",
        "tag": "DIV",
        "rect": {
            "x": 10.0,
            "y": 20.0,
            "width": 300.4,
            "height": 48.6,
            "dpr": 1.5,
            "viewportWidth": 1000.0,
            "viewportHeight": 800.0
        },
        "styles": {
            "display": "flex",
            "color": "#fff"
        },
        "text": long_text,
        "reactSource": {
            "fileName": "src/App.tsx",
            "lineNumber": 99,
            "componentName": "Header"
        }
    })
    .to_string();

    let DesignIpcMessage::Picked(el) = parse_design_ipc_message(&raw, Some(&nonce)).unwrap() else {
        panic!("expected picked element");
    };
    let text = el.text.as_deref().unwrap();
    assert_eq!(text.chars().count(), MAX_TEXT_CHARS);
    assert!(text.ends_with('…'));

    let md = format_element_markdown(&el);
    assert!(md.contains("### Browser Element (`<div>`, 300×49px)"));
    assert!(md.contains("- **URL**: `` http://localhost:3000/items?q=`weird` ``"));
    assert!(md.contains("- **Selector**: ``div[data-k=\"`a`\"]``"));
    assert!(md.contains("- **Source**: `Header` (`src/App.tsx:99`)"));
    assert!(md.contains("- **Styles**: `display: flex; color: #fff`"));
    assert!(md.contains("- **Text**: ``` `code` and ``double`` "));
    assert_eq!(build_attachment_name(&el), "browser-div-300x49.png");
}

#[test]
fn enable_script_embeds_nonce_and_uses_closed_shadow_dom() {
    let nonce = "0123456789abcdef0123456789abcdef";
    let script = build_enable_script(nonce);
    assert!(script.contains(nonce));
    assert!(script.contains("attachShadow({ mode: 'closed' })"));
    assert!(script.contains("__reactFiber$"));
    assert!(script.contains("ev.key === 'Escape'"));
    assert!(script.contains("tip.offsetWidth"));
    assert!(!script.contains("innerWidth - 220"));
    assert!(script.contains("getRootNode"));
    assert!(script.contains("chain.join(' >> ')"));
    assert!(script.contains("inShadowDom: isInShadowDom(el)"));
}

#[test]
fn enable_script_binds_same_origin_iframes_with_teardown_and_is_trusted_gating() {
    let script = build_enable_script("0123456789abcdef0123456789abcdef");

    // 1. Same-origin iframe window listeners + cross-origin try/catch + cleanup.
    assert!(script.contains("function attachToWindow(win)"));
    assert!(script.contains("win.addEventListener(LISTENERS[i][0], LISTENERS[i][1], true)"));
    assert!(script.contains("w.removeEventListener(LISTENERS[j][0], LISTENERS[j][1], true)"));
    assert!(script.contains("win.document"));
    assert!(script.contains("frameEl.contentWindow"));
    assert!(script.contains("catch (_e)"));
    assert!(script.contains("new MutationObserver("));
    assert!(script.contains("observer.observe(doc"));
    assert!(script.contains("observer.disconnect()"));
    assert!(script.contains("frameEl.addEventListener('load'"));
    assert!(script.contains("item.el.removeEventListener('load'"));

    // 2. Selector generation and consumer round-trip through iframe boundaries.
    assert!(script.contains("frameChain.join(' >>> ') + ' >>> ' + localChain"));
    assert!(script.contains("function querySelectorByChain("));
    assert!(script.contains("String(selector).split(' >>> ')"));

    // 3. Anti-forgery: native references captured and click requires Event.isTrusted.
    assert!(script.contains("var postMessageNative ="));
    assert!(script.contains("ipcHost.postMessage.bind(ipcHost)"));
    assert!(script.contains("var jsonStringify = JSON.stringify;"));
    assert!(script.contains("if (!ev || ev.isTrusted !== true)"));
    assert!(script.contains("ev.isTrusted === true"));

    // Pointerdown also confirms trusted gestures only.
    assert!(script.contains("function onPointerDown(ev)"));
}

#[test]
fn design_mode_nonce_requires_active_state_and_disable_clears_it() {
    use crate::model::{BrowserState, BrowserTheme};
    let mut state = BrowserState::new(BrowserTheme::Dark);
    let nonce = state.enable_design_mode();
    let raw = sample_pick_json(&nonce);
    assert!(state.design_mode());
    assert!(parse_design_ipc_message(&raw, state.design_nonce()).is_ok());
    // Disabling design mode clears both active flag and nonce -> IPC parser returns Inactive.
    state.disable_design_mode();
    assert!(!state.design_mode());
    assert_eq!(state.design_nonce(), None);
    assert_eq!(
        parse_design_ipc_message(&raw, state.design_nonce()),
        Err(DesignIpcError::Inactive)
    );
}


#[test]
fn browser_state_rotates_nonce_and_resets_design_mode_on_crash_or_exit() {
    use crate::model::{BrowserState, BrowserTheme};

    let mut state = BrowserState::new(BrowserTheme::Dark);
    assert!(!state.design_mode());
    assert!(state.design_nonce().is_none());

    let n1 = state.enable_design_mode();
    assert!(state.design_mode());
    assert_eq!(state.design_nonce(), Some(n1.as_str()));

    // Reload/navigation rotates nonce; stale nonce must now be rejected.
    let n2 = state.refresh_design_nonce().unwrap();
    assert_ne!(n1, n2);
    assert_eq!(state.design_nonce(), Some(n2.as_str()));
    assert_eq!(
        parse_design_ipc_message(&sample_pick_json(&n1), state.design_nonce()),
        Err(DesignIpcError::InvalidNonce)
    );
    assert!(parse_design_ipc_message(&sample_pick_json(&n2), state.design_nonce()).is_ok());

    // Process crash resets design mode cleanly.
    state.set_process_crashed("renderer exited".to_string());
    assert!(!state.design_mode());
    assert!(state.design_nonce().is_none());
    assert!(state.refresh_design_nonce().is_none());
}

#[test]
fn markdown_annotates_shadow_dom_and_filters_core_styles_to_48_chars() {
    let nonce = generate_design_nonce();
    let long_color = format!("rgb({})", "255, ".repeat(20));
    let raw = serde_json::json!({
        "channel": "mt-design-mode",
        "nonce": nonce,
        "type": "pick",
        "url": "http://localhost:5173/wc",
        "selector": "my-card >> div.header > button",
        "inShadowDom": true,
        "tag": "button",
        "rect": {
            "x": 10.0, "y": 10.0, "width": 80.0, "height": 28.0,
            "dpr": 1.0, "viewportWidth": 1280.0, "viewportHeight": 720.0
        },
        "styles": {
            "display": "inline-flex",
            "position": "relative",
            "color": long_color,
            "background-color": "rgb(15, 23, 42)",
            "font-family": "\"Inter\", -apple-system, BlinkMacSystemFont, sans-serif",
            "font-size": "13px",
            "font-weight": "600",
            "padding": "6px 12px",
            "border": "1px solid rgb(51, 65, 85)"
        }
    })
    .to_string();

    let DesignIpcMessage::Picked(el) = parse_design_ipc_message(&raw, Some(&nonce)).unwrap() else {
        panic!("expected picked element");
    };
    assert!(el.in_shadow_dom);
    let md = format_element_markdown(&el);
    assert!(md.contains("- **Selector**: `my-card >> div.header > button` (inside shadow DOM)"));
    assert!(md.contains("display: inline-flex"));
    assert!(md.contains("background-color: rgb(15, 23, 42)"));
    assert!(md.contains("font-size: 13px"));
    assert!(md.contains("font-weight: 600"));
    assert!(!md.contains("font-family"));
    assert!(!md.contains("position:"));
    assert!(!md.contains("padding:"));
    assert!(!md.contains("border:"));

    let styles_line = md.lines().find(|l| l.starts_with("- **Styles**:")).unwrap();
    let color_part = styles_line.split("color: ").nth(1).unwrap().split(';').next().unwrap();
    assert!(color_part.chars().count() <= MAX_MARKDOWN_STYLE_VALUE_CHARS);
    assert!(color_part.ends_with('…'));

    // Non-core styles only -> Styles line omitted cleanly.
    let mut only_extra = el.clone();
    only_extra.in_shadow_dom = false;
    only_extra.styles = vec![("padding".to_string(), "8px".to_string())];
    let md2 = format_element_markdown(&only_extra);
    assert!(!md2.contains("(inside shadow DOM)"));
    assert!(!md2.contains("- **Styles**:"));
}
