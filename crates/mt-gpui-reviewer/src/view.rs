//! GPUI Presentation Reviewer view: docked right-hand panel inside the main window
//! or a standalone top-level window with native toolbar above WebView2.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, ClickEvent, Context, Entity, FontWeight, IntoElement, MouseButton, Render,
    Subscription, Window,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::Sizable;
use gpui_webview::WebView;
use mt_gpui_theme::gpui_compat::title_bar_chrome;
use mt_gpui_theme::{GraphiteTheme, DARK, LIGHT, MONO_FONT_FAMILY};
use mt_host::lock::LockOrRecover;
use serde_json::json;

use crate::host::{
    dispatch_close_docked, dispatch_dock, dispatch_host_request, dispatch_open_picker,
    dispatch_pop_out,
};
use crate::model::{
    document_changed_script, document_error_script, generate_token, parse_ipc_message,
    resolve_script, HostRpcRequest, OpenDecision, ParsedIpc, RetiredTokenRegistry, ReviewerMode,
    ReviewerState, ReviewerTheme,
};
use crate::protocol::{
    handle_protocol_request, is_allowed_reviewer_url, SharedProtocolState, REVIEWER_PROTOCOL_SCHEME,
};
use crate::watcher::{read_validated_document, stat_file, FileStamp, ReloadStampTracker};

const WATCH_POLL_MS: u64 = 500;
const WRITE_SETTLE_MS: u64 = 280;
const RETRY_DELAY_MS: u64 = 200;
const MAX_READ_RETRIES: usize = 2;
const TEARDOWN_SAVE_GRACE_MS: u64 = 450;

/// Content view of the Presentation Reviewer (docked panel or standalone window).
pub struct ReviewerView {
    mode: ReviewerMode,
    state: ReviewerState,
    protocol: SharedProtocolState,
    webview: Option<Entity<WebView>>,
    webview_visible: bool,
    ipc_tx: flume::Sender<String>,
    webview_error: Option<String>,
    watch_gen: u64,
    reload_tracker: Arc<Mutex<ReloadStampTracker>>,
    retired_tokens: RetiredTokenRegistry,
    release_gen: u64,
    _visibility_subscription: Option<Subscription>,
}

impl ReviewerView {
    /// Construct a docked reviewer view embedded inside MultiTerminals' main window.
    pub fn new_docked(
        window: &mut Window,
        cx: &mut Context<Self>,
        path: PathBuf,
        theme: ReviewerTheme,
    ) -> Self {
        Self::new_with_mode(ReviewerMode::Docked, window, cx, path, theme)
    }

    pub(crate) fn new_standalone(
        window: &mut Window,
        cx: &mut Context<Self>,
        path: PathBuf,
        theme: ReviewerTheme,
    ) -> Self {
        Self::new_with_mode(ReviewerMode::Standalone, window, cx, path, theme)
    }

    fn new_with_mode(
        mode: ReviewerMode,
        window: &mut Window,
        cx: &mut Context<Self>,
        path: PathBuf,
        theme: ReviewerTheme,
    ) -> Self {
        let token = generate_token();
        let state = ReviewerState::new(path, theme, token.clone());
        let protocol = SharedProtocolState::new(token, theme, 1, Arc::from(&[][..]));
        let (ipc_tx, ipc_rx) = flume::unbounded::<String>();

        let mut view = Self {
            mode,
            state,
            protocol,
            webview: None,
            webview_visible: mode != ReviewerMode::Standalone || window.is_visible(),
            ipc_tx,
            webview_error: None,
            watch_gen: 0,
            reload_tracker: Arc::new(Mutex::new(ReloadStampTracker::default())),
            retired_tokens: RetiredTokenRegistry::default(),
            release_gen: 0,
            _visibility_subscription: None,
        };

        if mode == ReviewerMode::Standalone {
            // Flush saves and drop WebView before window teardown so WebView2 never races HWND destruction.
            let weak = cx.weak_entity();
            window.on_window_should_close(cx, move |_window, cx| {
                if let Some(entity) = weak.upgrade() {
                    entity.update(cx, |this, cx| {
                        this.flush_editor_saves(cx);
                        this.release_webview();
                    });
                }
                true
            });
            view._visibility_subscription = Some(cx.observe_window_visibility(window, |this, visibility, _window, cx| {
                this.set_webview_visible(visibility.is_visible(), cx);
            }));
            view.update_window_title(window);
        }

        Self::start_ipc_pump(ipc_rx, cx);
        view.load_initial_document(window, cx);
        view
    }

    /// Event-driven IPC loop: wakes immediately whenever WebView2 posts a message.
    fn start_ipc_pump(ipc_rx: flume::Receiver<String>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Ok(raw) = ipc_rx.recv_async().await {
                let alive = this
                    .update(cx, |view, cx| {
                        view.handle_ipc_raw(&raw, cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn current_path(&self) -> PathBuf {
        self.state.path.clone()
    }

    /// Temporarily hide or restore the WebView2 child HWND used in Docked mode when overlays cover it.
    pub fn set_webview_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.webview_visible == visible {
            return;
        }
        self.webview_visible = visible;
        if let Some(webview) = &self.webview {
            webview.update(cx, |wv, _| {
                if visible {
                    wv.show();
                } else {
                    wv.hide();
                }
            });
        }
    }

    /// Flush any pending 350 ms debounced comment save inside the editor frame and
    /// synchronously persist its localStorage draft before any teardown.
    pub fn flush_editor_saves(&self, cx: &mut Context<Self>) {
        let Some(webview) = &self.webview else {
            return;
        };
        webview.update(cx, |wv, _| {
            let _ = wv.raw().evaluate_script(
                "try { window.__mtReviewerFlushSave && window.__mtReviewerFlushSave(); } catch (_) {}\n\
                 try { window.__mtReviewerPersistDraftSync && window.__mtReviewerPersistDraftSync(); } catch (_) {}",
            );
        });
    }

    /// Flush pending saves, give in-flight IPC a brief grace window, then drop WebView2.
    ///
    /// Comment edits are also written synchronously to `localStorage` on every mutation,
    /// so even an immediate entity drop (e.g. `close_docked_reviewer`) never loses data.
    pub fn flush_and_release(&mut self, cx: &mut Context<Self>) {
        self.flush_editor_saves(cx);
        self.release_gen = self.release_gen.wrapping_add(1);
        let gen = self.release_gen;
        if self.webview.is_none() {
            self.release_webview();
            return;
        }
        // Stop file-watcher reloads while teardown is pending, without killing IPC.
        self.watch_gen = self.watch_gen.wrapping_add(1);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(TEARDOWN_SAVE_GRACE_MS))
                .await;
            let _ = this.update(cx, |view, _| {
                if view.release_gen == gen {
                    view.release_webview();
                }
            });
        })
        .detach();
    }

    pub(crate) fn release_webview(&mut self) {
        self.release_gen = self.release_gen.wrapping_add(1);
        self.watch_gen = self.watch_gen.wrapping_add(1);
        self.retired_tokens.clear();
        drop(self.webview.take());
    }

    fn update_window_title(&self, window: &mut Window) {
        if self.mode != ReviewerMode::Standalone {
            return;
        }
        let name = self.state.file_name();
        window.set_window_title(&format!("{name} - Presentation Reviewer"));
    }

    pub fn open_path(
        &mut self,
        path: PathBuf,
        theme: ReviewerTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.would_replace(&path) {
            // Strict order: flush page A BEFORE `plan_open` swaps `state.token` and
            // `state.path`. Also register A's token as retired so late/pagehide
            // `saveComments` IPCs from A still land in A's own `fileKey` ledger.
            self.flush_editor_saves(cx);
            self.retired_tokens.retire(
                &self.state.token,
                self.state.path.clone(),
                Instant::now(),
            );
            self.release_gen = self.release_gen.wrapping_add(1);
        }
        let decision = self.state.plan_open(&path, theme, generate_token);
        self.update_window_title(window);
        match decision {
            OpenDecision::Reuse { theme_changed } => {
                if theme_changed {
                    self.protocol.update_theme(theme);
                    self.push_theme_script(theme, cx);
                }
                if self.mode == ReviewerMode::Standalone {
                    window.activate_window();
                }
                cx.notify();
            }
            OpenDecision::Replace { .. } => {
                self.load_initial_document(window, cx);
                if self.mode == ReviewerMode::Standalone {
                    window.activate_window();
                }
            }
        }
    }

    pub fn update_theme(&mut self, theme: ReviewerTheme, cx: &mut Context<Self>) {
        if !self.state.set_theme(theme) {
            return;
        }
        self.protocol.update_theme(theme);
        self.push_theme_script(theme, cx);
        cx.notify();
    }

    fn push_theme_script(&self, theme: ReviewerTheme, cx: &mut Context<Self>) {
        let Some(webview) = &self.webview else {
            return;
        };
        let script = theme.update_script();
        webview.update(cx, |wv, _| {
            let _ = wv.raw().evaluate_script(&script);
        });
    }

    /// Read the active presentation off the UI thread and load or navigate the WebView.
    fn load_initial_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watch_gen = self.watch_gen.wrapping_add(1);
        let gen = self.watch_gen;
        let path = self.state.path.clone();
        let token = self.state.token.clone();
        let theme = self.state.theme;
        let url = self.state.editor_url();
        let window_handle = window.window_handle();

        cx.spawn(async move |this, cx| {
            let path_for_read = path.clone();
            let read_result = cx
                .background_executor()
                .spawn(async move { read_validated_document(&path_for_read) })
                .await;

            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |view, cx| {
                    if view.watch_gen != gen {
                        return;
                    }
                    match read_result {
                        Ok((bytes, stamp)) => {
                            view.state.load_error = None;
                            view.state.reload_error = None;
                            view.state.file_len = stamp.len;
                            view.state.modified = stamp.modified;
                            view.reload_tracker.lock_or_recover().record_applied(stamp);
                            view.protocol.update_document(token, theme, view.state.version, bytes);
                            if let Some(webview) = &view.webview {
                                webview.update(cx, |wv, _| wv.load_url(&url));
                            } else {
                                view.attach_webview(window, cx, &url);
                            }
                            view.start_file_watcher(gen, path, stamp, cx);
                        }
                        Err(err) => {
                            view.state.load_error = Some(err);
                            view.release_webview();
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Manual reload triggered from the top toolbar or Retry button.
    pub fn manual_reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.webview.is_none() || self.state.load_error.is_some() || self.webview_error.is_some()
        {
            self.reload_tracker.lock_or_recover().begin_manual_reload();
            self.webview_error = None;
            self.state.load_error = None;
            self.load_initial_document(window, cx);
            return;
        }
        let seq = self.reload_tracker.lock_or_recover().begin_manual_reload();
        let gen = self.watch_gen;
        let path = self.state.path.clone();
        cx.spawn(async move |this, cx| {
            let path_for_read = path.clone();
            let read_result = cx
                .background_executor()
                .spawn(async move { read_validated_document(&path_for_read) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.watch_gen != gen {
                    return;
                }
                match read_result {
                    Ok((bytes, stamp)) => {
                        let should_apply = view
                            .reload_tracker
                            .lock_or_recover()
                            .complete_manual_reload(seq, stamp);
                        if should_apply {
                            view.apply_reloaded_bytes(bytes, stamp, cx);
                        }
                    }
                    Err(err) => {
                        if view.reload_tracker.lock_or_recover().manual_seq() == seq {
                            view.apply_reload_error(err, cx);
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn attach_webview(&mut self, window: &mut Window, cx: &mut Context<Self>, url: &str) {
        let ipc_tx = self.ipc_tx.clone();
        let protocol = self.protocol.clone();
        let builder = wry::WebViewBuilder::new()
            .with_custom_protocol(
                REVIEWER_PROTOCOL_SCHEME.to_string(),
                move |_id, request| handle_protocol_request(&protocol, request),
            )
            .with_ipc_handler(move |request: wry::http::Request<String>| {
                let _ = ipc_tx.send(request.body().clone());
            })
            .with_navigation_handler(|target| is_allowed_reviewer_url(&target))
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_permission_handler(|_| wry::PermissionResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_url(url);

        match WebView::build(builder, window, cx) {
            Ok(mut webview) => {
                if !self.webview_visible {
                    webview.hide();
                }
                self.webview = Some(cx.new(|_| webview));
                self.webview_error = None;
            }
            Err(err) => {
                self.webview = None;
                self.webview_error = Some(format!(
                    "WebView2 is unavailable or failed to initialize: {err}"
                ));
            }
        }
        cx.notify();
    }

    /// Background stat poller (~500 ms) with write-stability debounce and retries for in-place saves.
    fn start_file_watcher(
        &self,
        gen: u64,
        path: PathBuf,
        _initial: FileStamp,
        cx: &mut Context<Self>,
    ) {
        let tracker = self.reload_tracker.clone();
        cx.spawn(async move |this, cx| {
            let mut missing_reported = false;

            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(WATCH_POLL_MS))
                    .await;

                let still_active = this
                    .read_with(cx, |view, _| view.watch_gen == gen)
                    .unwrap_or(false);
                if !still_active {
                    break;
                }

                let stat_path = path.clone();
                let stat = cx
                    .background_executor()
                    .spawn(async move { stat_file(&stat_path) })
                    .await;

                let observed = match stat {
                    Ok(stamp) => {
                        let needs_reload = tracker
                            .lock_or_recover()
                            .needs_watch_reload(stamp, missing_reported);
                        if !needs_reload {
                            continue;
                        }
                        missing_reported = false;
                        stamp
                    }
                    Err(err) => {
                        if !missing_reported {
                            missing_reported = true;
                            let _ = this.update(cx, |view, cx| {
                                if view.watch_gen == gen {
                                    view.apply_reload_error(err, cx);
                                }
                            });
                        }
                        continue;
                    }
                };
                let seq_before = tracker.lock_or_recover().manual_seq();

                let mut settled = observed;
                for _ in 0..3 {
                    cx.background_executor()
                        .timer(Duration::from_millis(WRITE_SETTLE_MS))
                        .await;
                    let check_path = path.clone();
                    let next = cx
                        .background_executor()
                        .spawn(async move { stat_file(&check_path) })
                        .await;
                    match next {
                        Ok(stamp) if stamp == settled => break,
                        Ok(stamp) => settled = stamp,
                        Err(_) => break,
                    }
                }

                let mut attempt_result = Err("Reload failed".to_string());
                for attempt in 0..=MAX_READ_RETRIES {
                    let read_path = path.clone();
                    attempt_result = cx
                        .background_executor()
                        .spawn(async move { read_validated_document(&read_path) })
                        .await;
                    if attempt_result.is_ok() || attempt == MAX_READ_RETRIES {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(RETRY_DELAY_MS))
                        .await;
                }

                let keep_going = this
                    .update(cx, |view, cx| {
                        if view.watch_gen != gen {
                            return false;
                        }
                        // If a manual reload started while this poll was settling/reading,
                        // let it win instead of applying a potentially older read.
                        let seq_unchanged =
                            tracker.lock_or_recover().manual_seq() == seq_before;
                        if !seq_unchanged {
                            return true;
                        }
                        match attempt_result {
                            Ok((bytes, stamp)) => {
                                tracker.lock_or_recover().record_applied(stamp);
                                view.apply_reloaded_bytes(bytes, stamp, cx);
                            }
                            Err(err) => {
                                view.apply_reload_error(err, cx);
                            }
                        }
                        true
                    })
                    .unwrap_or(false);

                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply_reloaded_bytes(
        &mut self,
        bytes: Arc<[u8]>,
        stamp: FileStamp,
        cx: &mut Context<Self>,
    ) {
        let next_version = self.state.record_reload(stamp.len, stamp.modified);
        self.protocol.update_bytes(next_version, bytes);
        if let Some(webview) = &self.webview {
            let script = document_changed_script(next_version);
            webview.update(cx, |wv, _| {
                let _ = wv.raw().evaluate_script(&script);
            });
        }
        cx.notify();
    }

    fn apply_reload_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.state.record_reload_error(message.clone());
        if let Some(webview) = &self.webview {
            let script = document_error_script(&message);
            webview.update(cx, |wv, _| {
                let _ = wv.raw().evaluate_script(&script);
            });
        }
        cx.notify();
    }

    fn handle_ipc_raw(&mut self, raw: &str, cx: &mut Context<Self>) {
        match parse_ipc_message(raw, &self.state.token) {
            ParsedIpc::DropSilent => {
                // Grace path for page A's in-flight `saveComments` arriving after the
                // view switched to file B (token already rotated). Only writes A's ledger.
                if let Some((id, old_path, input)) =
                    self.retired_tokens
                        .parse_save_from_retired(raw, Instant::now())
                {
                    self.dispatch_rpc(
                        id,
                        "saveComments".to_string(),
                        input,
                        old_path,
                        cx,
                    );
                }
            }
            ParsedIpc::Rejected { id, message } => {
                self.send_ipc_reply(&id, false, &json!({ "message": message }), cx);
            }
            ParsedIpc::Valid { id, name, input } => {
                let open_path = self.state.path.clone();
                self.dispatch_rpc(id, name, input, open_path, cx);
            }
        }
    }

    fn dispatch_rpc(
        &mut self,
        id: String,
        name: String,
        input: serde_json::Value,
        open_path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let (reply_tx, reply_rx) = flume::bounded(1);
        let req = HostRpcRequest {
            id: id.clone(),
            name,
            input,
            open_path,
            reply: reply_tx,
        };
        if !dispatch_host_request(req, cx) {
            self.send_ipc_reply(
                &id,
                false,
                &json!({ "message": "Presentation Reviewer host handler is not ready" }),
                cx,
            );
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = reply_rx.recv_async().await;
            let _ = this.update(cx, |view, cx| {
                // Always settle the originating request id. `saveComments` replies must
                // reach page A even when `state.token` already moved on to file B; after
                // navigation `__mtReviewerResolve` safely ignores unknown request ids.
                match result {
                    Ok(Ok(val)) => view.send_ipc_reply(&id, true, &val, cx),
                    Ok(Err(err)) => {
                        view.send_ipc_reply(&id, false, &json!({ "message": err }), cx)
                    }
                    Err(_) => view.send_ipc_reply(
                        &id,
                        false,
                        &json!({ "message": "Host request was cancelled before completion" }),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    fn send_ipc_reply(
        &self,
        id: &str,
        ok: bool,
        payload: &serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        let Some(webview) = &self.webview else {
            return;
        };
        let script = resolve_script(id, ok, payload);
        webview.update(cx, |wv, _| {
            let _ = wv.raw().evaluate_script(&script);
        });
    }

    fn close_surface(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_editor_saves(cx);
        match self.mode {
            ReviewerMode::Standalone => {
                self.release_webview();
                window.remove_window();
            }
            ReviewerMode::Docked => {
                // Docked entity is torn down by `AppView::close_docked_reviewer`; also
                // schedule our own graceful release in case the view stays referenced.
                self.flush_and_release(cx);
                dispatch_close_docked(cx);
            }
        }
    }

    fn theme_palette(&self) -> &'static GraphiteTheme {
        match self.state.theme {
            ReviewerTheme::Dark => &DARK,
            ReviewerTheme::Light => &LIGHT,
        }
    }

    fn render_toolbar(
        &self,
        graph: &'static GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title = self.state.file_name();
        let subtitle = format_parent_dir(&self.state.path);

        let mut label_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .min_w_0()
            .flex_1()
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(graph.fg.to_hsla())
                    .truncate()
                    .child(title),
            );
        if self.mode == ReviewerMode::Standalone {
            if let Some(dir) = subtitle {
                label_row = label_row.child(
                    div()
                        .font_family(MONO_FONT_FAMILY)
                        .text_size(px(11.))
                        .text_color(graph.fg_faint.to_hsla())
                        .truncate()
                        .child(dir),
                );
            }
        }

        let mut actions = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .flex_none()
            // Keep Windows TitleBar drag hit-testing from swallowing toolbar clicks.
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .child(
                Button::new("pptx-reviewer-open")
                    .small()
                    .ghost()
                    .label("Open…")
                    .on_click(cx.listener(|_this, _: &ClickEvent, _window, cx| {
                        dispatch_open_picker(cx);
                    })),
            )
            .child(
                Button::new("pptx-reviewer-reload")
                    .small()
                    .ghost()
                    .label("Reload")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.manual_reload(window, cx);
                    })),
            );

        match self.mode {
            ReviewerMode::Docked => {
                actions = actions
                    .child(
                        Button::new("pptx-reviewer-popout")
                            .small()
                            .ghost()
                            .label("Pop out")
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                let path = this.current_path();
                                this.flush_editor_saves(cx);
                                dispatch_pop_out(path, cx);
                            })),
                    )
                    .child(
                        Button::new("pptx-reviewer-close-docked")
                            .small()
                            .ghost()
                            .label("×")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.close_surface(window, cx);
                            })),
                    );
            }
            ReviewerMode::Standalone => {
                actions = actions.child(
                    Button::new("pptx-reviewer-dock")
                        .small()
                        .ghost()
                        .label("Dock")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            let path = this.current_path();
                            this.flush_editor_saves(cx);
                            this.release_webview();
                            window.remove_window();
                            dispatch_dock(path, cx);
                        })),
                );
            }
        }

        let inner = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .flex_1()
            .min_w_0()
            .gap_2()
            .pr_1()
            .child(label_row)
            .child(actions);

        match self.mode {
            ReviewerMode::Standalone => title_bar_chrome(graph, 38.).child(inner).into_any_element(),
            ReviewerMode::Docked => div()
                .flex()
                .flex_row()
                .items_center()
                .flex_none()
                .h(px(36.))
                .px_3()
                .bg(graph.surface.to_hsla())
                .border_b_1()
                .border_color(graph.rule.to_hsla())
                .child(inner)
                .into_any_element(),
        }
    }

    fn render_error_card(
        &self,
        graph: &'static GraphiteTheme,
        heading: &str,
        detail: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .gap_3()
            .p_6()
            .bg(graph.canvas.to_hsla())
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(graph.fg.to_hsla())
                    .child(heading.to_string()),
            )
            .child(
                div()
                    .max_w(px(560.))
                    .text_size(px(12.))
                    .text_color(graph.fg_dim.to_hsla())
                    .child(detail.to_string()),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("pptx-reviewer-retry")
                            .small()
                            .primary()
                            .label("Retry")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.manual_reload(window, cx);
                            })),
                    )
                    .child(
                        Button::new("pptx-reviewer-close")
                            .small()
                            .ghost()
                            .label("Close")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.close_surface(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

fn format_parent_dir(path: &Path) -> Option<String> {
    let parent = path.parent()?.to_string_lossy().into_owned();
    if parent.is_empty() {
        None
    } else {
        Some(parent)
    }
}

impl Render for ReviewerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let graph = self.theme_palette();

        let body: AnyElement = if let Some(err) = self.webview_error.clone() {
            self.render_error_card(graph, "Presentation Reviewer Unavailable", &err, cx)
        } else if let Some(err) = self.state.load_error.clone() {
            self.render_error_card(graph, "Could Not Open Presentation", &err, cx)
        } else if let Some(webview) = &self.webview {
            if self.webview_visible {
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(webview.clone())
                    .into_any_element()
            } else {
                // Keep the hidden WebView2 layout slot painted in the Graphite canvas color.
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .bg(graph.canvas.to_hsla())
                    .text_size(px(12.))
                    .text_color(graph.fg_faint.to_hsla())
                    .child(self.state.file_name())
                    .into_any_element()
            }
        } else {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .bg(graph.canvas.to_hsla())
                .text_size(px(12.5))
                .text_color(graph.fg_faint.to_hsla())
                .child("Opening presentation…")
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(graph.canvas.to_hsla())
            .child(self.render_toolbar(graph, cx))
            .child(body)
    }
}
