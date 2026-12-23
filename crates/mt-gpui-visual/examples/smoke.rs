//! Headless smoke example: exercises request preparation, protocol serving,
//! CSP, IPC shim injection, IPC parsing, theme script and state transitions
//! against a temp visuals root without opening a GPUI window or WebView.
//!
//! Run with: `cargo run -p mt-gpui-visual --example smoke`

use std::fs;

use http::StatusCode;
use mt_core::chat_visuals::VISUAL_CSP;
use mt_gpui_visual::{
    generate_token, parse_ipc_message, theme_script, IpcEvent, VisualPreviewRequest,
    VisualPreviewState, VisualTheme,
};
use mt_gpui_visual::protocol::handle_protocol_request_in;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "mt-gpui-visual-smoke-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("smoke"))?;
    fs::write(
        root.join("smoke/chart.html"),
        "<!doctype html><html><head><title>smoke</title></head><body><h1>smoke</h1></body></html>",
    )?;

    let theme = VisualTheme::Dark;
    let mut state = VisualPreviewState::new();
    let request = VisualPreviewRequest::new("smoke", "chart.html", "Smoke chart");
    let token = generate_token();
    let update = state.open_or_update(&request, theme, &token, &root);
    let document = state.document().ok_or("prepared document missing")?;
    let document_file = document.file.clone();
    let document_url = document.url.clone();
    assert!(document_url.contains("/v/smoke/chart.html?theme=dark&token="));

    let request = http::Request::builder()
        .method("GET")
        .uri(document_url)
        .body(Vec::new())?;
    let response = handle_protocol_request_in(&root, request);
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("content-security-policy")
            .and_then(|value| value.to_str().ok()),
        Some(VISUAL_CSP)
    );
    let html = String::from_utf8_lossy(&response.body()[..]).to_string();
    assert!(html.contains("data-mt-visual-ipc-bridge"));
    assert!(html.contains("window.ipc.postMessage"));
    assert!(html.contains("data-mt-visual-bridge"));

    let ready = format!(
        "{{\"type\":\"mt-visual-ready\",\"token\":\"{token}\",\"height\":120}}"
    );
    assert_eq!(
        parse_ipc_message(&ready, &token),
        IpcEvent::Ready {
            height: Some(120.0)
        }
    );
    assert!(theme_script(VisualTheme::Light).contains("__mtSetTheme"));

    let reloaded = state.reload(&generate_token(), &root);
    assert!(reloaded.is_some());
    assert!(state.close());

    let _ = fs::remove_dir_all(&root);
    println!(
        "[mt-gpui-visual smoke] ok: {} (update kind {:?}, {} bytes served)",
        document_file,
        update.kind,
        html.len()
    );
    Ok(())
}
