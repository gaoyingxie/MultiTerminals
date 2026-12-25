//! Design Mode interaction, nonce-verified IPC handling, and CDP screenshot
//! capture + fallback dispatch for [`crate::BrowserView`].

use gpui::Context;

use crate::capture::{
    build_cdp_capture_params, compute_cdp_clip, crop_fullpage_png_proportional,
    validate_and_cap_png,
};
use crate::design_mode::{
    build_attachment_name, build_disable_script, build_enable_script,
    build_set_overlay_visible_script, format_element_markdown, parse_design_ipc_message,
    BrowserElementPick, DesignIpcMessage, PickedElement,
};
use crate::host::dispatch_element_pick;
use crate::view::BrowserView;

impl BrowserView {
    pub(crate) fn can_use_design_mode(&self) -> bool {
        self.webview.is_some()
            && self.state.current_url().is_some()
            && self.state.fallback().is_none()
    }

    pub(crate) fn toggle_design_mode(&mut self, cx: &mut Context<Self>) {
        if self.state.design_mode() {
            self.exit_design_mode(cx);
            return;
        }
        if !self.can_use_design_mode() {
            return;
        }
        let nonce = self.state.enable_design_mode();
        let script = build_enable_script(&nonce);
        self.eval_script(&script, cx);
        cx.notify();
    }

    pub(crate) fn exit_design_mode(&mut self, cx: &mut Context<Self>) {
        let was_active = self.state.design_mode();
        self.state.disable_design_mode();
        self.pending_capture = None;
        if was_active {
            self.eval_script(build_disable_script(), cx);
            cx.notify();
        }
    }

    /// Re-inject Design Mode with a fresh nonce after a page finishes loading or
    /// reloading so the toolbar active state and in-page overlay stay in sync.
    pub(crate) fn reinject_design_mode_if_active(&mut self, cx: &mut Context<Self>) {
        if !self.can_use_design_mode() {
            self.state.disable_design_mode();
            self.pending_capture = None;
            return;
        }
        if let Some(nonce) = self.state.refresh_design_nonce() {
            self.pending_capture = None;
            let script = build_enable_script(&nonce);
            self.eval_script(&script, cx);
        }
    }

    pub(crate) fn set_design_feedback(
        &mut self,
        ok: bool,
        message: String,
        cx: &mut Context<Self>,
    ) {
        self.state.set_design_feedback(ok, message);
        cx.notify();
    }

    pub(crate) fn dismiss_design_feedback(&mut self, cx: &mut Context<Self>) {
        self.state.clear_design_feedback();
        cx.notify();
    }

    pub(crate) fn handle_ipc_message(&mut self, raw: &str, cx: &mut Context<Self>) -> bool {
        // Pick messages are only honored while Design Mode is actively enabled;
        // `enable_design_mode` mints the nonce and `disable_design_mode` clears both.
        if !self.state.design_mode() {
            return false;
        }
        let expected = self.state.design_nonce();
        let Ok(msg) = parse_design_ipc_message(raw, expected) else {
            // Silently reject forged, stale, malformed, or oversized IPC messages.
            return false;
        };

        match msg {
            DesignIpcMessage::Exited => {
                self.state.disable_design_mode();
                self.pending_capture = None;
                true
            }
            DesignIpcMessage::Picked(mut element) => {
                if !self.state.design_mode() {
                    return false;
                }
                if element.url.is_empty() {
                    if let Some(url) = self.state.current_url() {
                        element.url = url.to_string();
                    }
                }
                self.begin_element_capture(element, cx);
                true
            }
        }
    }

    fn begin_element_capture(&mut self, element: PickedElement, cx: &mut Context<Self>) {
        self.next_capture_id = self.next_capture_id.wrapping_add(1);
        let request_id = self.next_capture_id;
        let clip = compute_cdp_clip(&element.rect);
        let clip_params = clip.as_ref().map(|c| build_cdp_capture_params(Some(c)));
        let full_params = build_cdp_capture_params(None);

        self.pending_capture = Some((request_id, element));
        self.state.set_design_feedback(true, "Capturing element screenshot…");

        #[cfg(target_os = "windows")]
        if let Some(hooks) = &self.win_hooks {
            hooks.capture_screenshot(request_id, clip_params, full_params, self.events.clone());
            return;
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = (clip_params, full_params);
            self.handle_screenshot_failed(
                request_id,
                "WebView2 screenshot capture is only available on Windows.".to_string(),
                cx,
            );
        }
        let _ = cx;
    }

    pub(crate) fn handle_screenshot_captured(
        &mut self,
        request_id: u64,
        png_bytes: Vec<u8>,
        is_full_page: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((pending_id, element)) = self.pending_capture.take() else {
            return false;
        };
        if pending_id != request_id {
            self.pending_capture = Some((pending_id, element));
            return false;
        }

        if self.state.design_mode() {
            self.eval_script(build_set_overlay_visible_script(true), cx);
        }

        let (final_png, capture_note) = if is_full_page {
            match crop_fullpage_png_proportional(&png_bytes, &element.rect) {
                Ok(cropped) => (cropped, Some("Cropped via full-page fallback.".to_string())),
                Err(err) => (
                    Vec::new(),
                    Some(format!("Screenshot crop fallback failed: {err}")),
                ),
            }
        } else {
            match validate_and_cap_png(png_bytes) {
                Ok(valid) => (valid, None),
                Err(err) => (
                    Vec::new(),
                    Some(format!("Clipped screenshot validation failed: {err}")),
                ),
            }
        };

        self.emit_element_pick(element, final_png, capture_note, cx);
        true
    }

    pub(crate) fn handle_screenshot_failed(
        &mut self,
        request_id: u64,
        error: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((pending_id, element)) = self.pending_capture.take() else {
            return false;
        };
        if pending_id != request_id {
            self.pending_capture = Some((pending_id, element));
            return false;
        }

        if self.state.design_mode() {
            self.eval_script(build_set_overlay_visible_script(true), cx);
        }

        self.emit_element_pick(
            element,
            Vec::new(),
            Some(format!("Screenshot unavailable ({error}); sent metadata only.")),
            cx,
        );
        true
    }

    fn emit_element_pick(
        &mut self,
        element: PickedElement,
        png_bytes: Vec<u8>,
        capture_note: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let tag = element.tag.clone();
        let attachment_name = build_attachment_name(&element);
        let markdown = format_element_markdown(&element);
        let has_png = !png_bytes.is_empty();

        let pick = BrowserElementPick {
            element,
            markdown,
            png_bytes,
            attachment_name,
            capture_note: capture_note.clone(),
        };

        if dispatch_element_pick(pick, cx) {
            let msg = if has_png {
                format!("Sent <{tag}> screenshot and context to Chat.")
            } else {
                capture_note.unwrap_or_else(|| format!("Sent <{tag}> context to Chat."))
            };
            self.state.set_design_feedback(true, msg);
        } else {
            self.state.set_design_feedback(
                false,
                "No Chat handler connected — open MultiTerminals Chat first.",
            );
        }
    }

    pub(crate) fn eval_script(&self, script: &str, cx: &mut Context<Self>) {
        if let Some(webview) = &self.webview {
            let script = script.to_string();
            webview.update(cx, |wv, _| {
                let _ = wv.raw().evaluate_script(&script);
            });
        }
    }
}
