//! Standalone browser view wrapping a single `gpui-webview` instance with
//! isolated profile persistence, event pumping, and deterministic teardown.

use std::sync::{Arc, Mutex};
use std::sync::mpsc::SyncSender;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{div, AnyElement, ClipboardItem, Context, Entity, Focusable, IntoElement, KeyDownEvent, Render, Subscription, Window};
use gpui_webview::WebView;
use mt_gpui_theme::gpui_compat::{new_input_state, InputEvent, InputState};
use mt_gpui_theme::{GraphiteTheme, DARK, LIGHT};
use mt_host::lock::LockOrRecover;

use crate::design_mode::PickedElement;
use crate::host::clear_host_global;
use crate::model::{
    classify_browser_shortcut, should_sync_address_bar_state, AttachRequest, AttachState,
    BrowserShortcut, BrowserState, BrowserTheme, ConsoleLevel, DEFAULT_TITLE,
};
use crate::panels;
use crate::policy;
use crate::toolbar;
#[cfg(target_os = "windows")]
use crate::webview_win::WindowsHooks;

/// Events pushed from wry / WebView2 callbacks onto the UI event pump queue.
#[derive(Debug, Clone)]
pub(crate) enum BackendEvent {
    PageStarted(String),
    PageFinished(String),
    TitleChanged(String),
    NavigateInPlace(String),
    Console {
        level: ConsoleLevel,
        text: String,
        source: Option<String>,
        line: Option<u32>,
    },
    HttpError {
        url: String,
        status: u16,
        status_text: String,
        resource_type: Option<String>,
        error_text: Option<String>,
    },
    ProcessFailed(String),
    IpcMessage(String),
    ScreenshotCaptured {
        request_id: u64,
        png_bytes: Vec<u8>,
        is_full_page: bool,
    },
    ScreenshotFailed {
        request_id: u64,
        error: String,
    },
    BrowserShortcut(BrowserShortcut),
}

/// Root view of the standalone local browser window.
pub struct BrowserView {
    pub(crate) state: BrowserState,
    address_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
    pub(crate) events: Arc<Mutex<Vec<BackendEvent>>>,
    pub(crate) webview: Option<Entity<WebView>>,
    attach: AttachState,
    web_context: Option<wry::WebContext>,
    #[cfg(target_os = "windows")]
    pub(crate) win_hooks: Option<WindowsHooks>,
    pub(crate) pending_capture: Option<(u64, PickedElement)>,
    pub(crate) next_capture_id: u64,
    window_visible: bool,
}

fn wry_theme(theme: BrowserTheme) -> wry::Theme {
    if theme == BrowserTheme::Dark { wry::Theme::Dark } else { wry::Theme::Light }
}
fn webview_builder<'a>(web_context: &'a mut wry::WebContext, events: &Arc<Mutex<Vec<BackendEvent>>>, url: &str) -> wry::WebViewBuilder<'a> {
    let (el, et, en, ei) = (events.clone(), events.clone(), events.clone(), events.clone());
    wry::WebViewBuilder::new_with_web_context(web_context)
        .with_devtools(true)
        .with_navigation_handler(|t| policy::is_allowed_navigation_url(&t))
        .with_new_window_req_handler(move |target, _| {
            if policy::is_allowed_navigation_url(&target) { en.lock_or_recover().push(BackendEvent::NavigateInPlace(target)); }
            wry::NewWindowResponse::Deny
        })
        .with_document_title_changed_handler(move |title| et.lock_or_recover().push(BackendEvent::TitleChanged(title)))
        .with_on_page_load_handler(move |event, loaded| {
            let msg = match event { wry::PageLoadEvent::Started => BackendEvent::PageStarted(loaded), wry::PageLoadEvent::Finished => BackendEvent::PageFinished(loaded) };
            el.lock_or_recover().push(msg);
        })
        .with_ipc_handler(move |req: wry::http::Request<String>| ei.lock_or_recover().push(BackendEvent::IpcMessage(req.body().clone())))
        .with_url(url)
}
#[cfg(target_os = "windows")]
fn build_webview_win(profile_dir: &std::path::Path, raw: wry::raw_window_handle::RawWindowHandle, events: &Arc<Mutex<Vec<BackendEvent>>>, url: &str) -> Result<(wry::WebView, wry::WebContext), String> {
    let mut web_context = wry::WebContext::new(Some(profile_dir.to_path_buf()));
    let builder = webview_builder(&mut web_context, events, url);
    // SAFETY: copied from the live GPUI window on this UI thread.
    let parent = unsafe { wry::raw_window_handle::WindowHandle::borrow_raw(raw) };
    let built = builder.build_as_child(&parent);
    built.map(|webview| (webview, web_context)).map_err(|e| format!("WebView2 is unavailable or failed to initialize: {e}"))
}

impl BrowserView {
    pub(crate) fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        initial_url: Option<String>,
        theme: BrowserTheme,
    ) -> Self {
        let address_input = cx.new(|cx| {
            new_input_state(window, cx, "Enter http:// or https:// URL (e.g. localhost:3000)")
        });
        let sub = cx.subscribe_in(
            &address_input,
            window,
            |this: &mut BrowserView, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.state.set_address_input(input.read(cx).value().to_string()),
                InputEvent::PressEnter { .. } => { let raw = input.read(cx).value().to_string(); this.navigate_input(window, cx, &raw); }
                InputEvent::Blur => {
                    this.state.clear_address_input_dirty();
                    this.sync_address_bar(window, cx, true);
                }
                _ => {}
            },
        );
        // Also catch focus-out when focus moves to another GPUI element or the page.
        let focus_out_sub = {
            let focus_handle = address_input.read(cx).focus_handle(cx);
            let weak = cx.weak_entity();
            window.on_focus_out(&focus_handle, cx, move |_event, window, cx| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |this, cx| {
                        this.state.clear_address_input_dirty();
                        this.sync_address_bar(window, cx, true);
                    });
                }
            })
        };
        let visibility_sub = cx.observe_window_visibility(window, |this, visibility, _window, cx| {
            this.window_visible = visibility.is_visible();
            if let Some(webview) = &this.webview {
                webview.update(cx, |wv, _| if visibility.is_visible() { wv.show(); } else { wv.hide(); });
            }
        });

        let mut view = Self {
            state: BrowserState::new(theme),
            address_input,
            _subscriptions: vec![sub, focus_out_sub, visibility_sub],
            window_visible: window.is_visible(),
            events: Arc::new(Mutex::new(Vec::new())),
            webview: None,
            attach: AttachState::default(),
            web_context: None,
            #[cfg(target_os = "windows")]
            win_hooks: None,
            pending_capture: None,
            next_capture_id: 0,
        };

        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_window, cx| {
            if let Some(entity) = weak.upgrade() {
                entity.update(cx, |this, _| this.release_webview());
            }
            clear_host_global(cx);
            true
        });

        if let Some(url) = initial_url {
            view.navigate_input(window, cx, &url);
        } else {
            view.address_input.update(cx, |input, cx| input.focus(window, cx));
        }

        view.update_window_title(window);
        Self::start_event_pump(window, cx);
        view
    }

    pub(crate) fn state(&self) -> &BrowserState { &self.state }
    pub(crate) fn address_input(&self) -> &Entity<InputState> { &self.address_input }
    pub(crate) fn webview_ready(&self) -> bool { self.webview.is_some() && self.state.fallback().is_none() }

    pub(crate) fn call_cdp_async(&self, method: &str, params_json: &str, reply: SyncSender<Result<String, String>>) {
        #[cfg(target_os = "windows")]
        if let Some(hooks) = &self.win_hooks {
            hooks.call_cdp_method(method, params_json, reply);
            return;
        }
        let _ = (method, params_json);
        let _ = reply.send(Err("WebView2 CDP transport is unavailable in the current browser window.".to_string()));
    }

    fn start_event_pump(window: &Window, cx: &mut Context<Self>) {
        let win_handle = window.window_handle();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(100)).await;
            let alive = cx.update(|cx| {
                let Some(view) = this.upgrade() else {
                    return false;
                };
                win_handle
                    .update(cx, |_, window, cx| {
                        view.update(cx, |view, cx| view.poll_events(window, cx));
                    })
                    .is_ok()
            });
            if !alive {
                break;
            }
        })
        .detach();
    }

    pub(crate) fn poll_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let drained: Vec<BackendEvent> = self.events.lock_or_recover().drain(..).collect();
        if drained.is_empty() {
            return;
        }
        let mut changed = false;
        let mut address_changed = false;
        let mut title_changed = false;
        let mut in_place_nav: Option<String> = None;
        let mut crash_reason: Option<String> = None;
        let mut shortcut: Option<BrowserShortcut> = None;

        for event in drained {
            match event {
                BackendEvent::PageStarted(url) => {
                    self.state.set_loading(true);
                    self.state.record_observed_url(&url);
                    address_changed = true;
                    changed = true;
                }
                BackendEvent::PageFinished(url) => {
                    self.state.set_loading(false);
                    self.state.record_observed_url(&url);
                    address_changed = true;
                    changed = true;
                    self.reinject_design_mode_if_active(cx);
                }
                BackendEvent::TitleChanged(title) => {
                    self.state.set_title(&title);
                    title_changed = true;
                    changed = true;
                }
                BackendEvent::NavigateInPlace(url) => in_place_nav = Some(url),
                BackendEvent::Console { level, text, source, line } => {
                    self.state.push_console(level, text, source, line);
                    changed = true;
                }
                BackendEvent::HttpError { url, status, status_text, resource_type, error_text } => {
                    self.state.push_http_error(url, status, status_text, resource_type, error_text);
                    changed = true;
                }
                BackendEvent::ProcessFailed(reason) => crash_reason = Some(reason),
                BackendEvent::IpcMessage(raw) => {
                    if self.handle_ipc_message(&raw, cx) {
                        changed = true;
                    }
                }
                BackendEvent::ScreenshotCaptured {
                    request_id,
                    png_bytes,
                    is_full_page,
                } => {
                    if self.handle_screenshot_captured(request_id, png_bytes, is_full_page, cx) {
                        changed = true;
                    }
                }
                BackendEvent::ScreenshotFailed { request_id, error } => {
                    if self.handle_screenshot_failed(request_id, error, cx) {
                        changed = true;
                    }
                }
                BackendEvent::BrowserShortcut(action) => {
                    if shortcut.is_none() {
                        shortcut = Some(action);
                    }
                }
            }
        }

        if let Some(action) = shortcut {
            self.handle_browser_shortcut(action, window, cx);
            return;
        }

        if let Some(reason) = crash_reason {
            self.release_webview();
            self.state.set_process_crashed(reason);
            cx.notify();
            return;
        }
        if let Some(url) = in_place_nav {
            self.navigate_input(window, cx, &url);
            return;
        }
        if address_changed {
            self.sync_address_bar(window, cx, false);
        }
        if title_changed {
            self.update_window_title(window);
        }
        if changed {
            cx.notify();
        }
    }

    fn attach_webview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(url) = self.attach.begin() else { return; };
        let profile_dir = mt_host::paths::browser_profile_dir();
        if let Err(err) = std::fs::create_dir_all(&profile_dir) {
            return self.fail_attach(format!("Failed to prepare isolated browser profile ({}): {err}", profile_dir.display()), cx);
        }
        let events = self.events.clone();
        #[cfg(target_os = "windows")]
        {
            let parent = match wry::raw_window_handle::HasWindowHandle::window_handle(&*window) {
                Ok(handle) => handle.as_raw(),
                Err(err) => return self.fail_attach(format!("WebView2 is unavailable or failed to initialize: {err}"), cx),
            };
            let win_handle = window.window_handle();
            let weak = cx.weak_entity();
            cx.spawn(async move |_, cx| {
                // wry's wait_with_pump pumps thread messages during WebView2 creation. Building in this
                // foreground poll before any cx.update keeps GPUI's AppCell unborrowed, so nested
                // dispatch cannot double-borrow or deadlock GPUI state.
                let built = build_webview_win(&profile_dir, parent, &events, &url);
                let _ = cx.update(|cx| win_handle.update(cx, |_, window, cx| {
                    let built = built.map(|(wv, ctx)| (WebView::new(wv, window, cx), Some(ctx)));
                    if let Some(view) = weak.upgrade() { view.update(cx, |v, cx| v.finish_attach(cx, &url, built)); }
                }));
            }).detach();
        }
        #[cfg(not(target_os = "windows"))]
        {
            let mut web_context = wry::WebContext::new(Some(profile_dir));
            let built = WebView::build(webview_builder(&mut web_context, &events, &url), window, cx)
                .map(|w| (w, Some(web_context)))
                .map_err(|e| format!("WebView2 is unavailable or failed to initialize: {e}"));
            self.finish_attach(cx, &url, built);
        }
    }
    fn fail_attach(&mut self, error: String, cx: &mut Context<Self>) {
        self.attach.abort(); self.webview = None; self.web_context = None;
        self.state.set_runtime_unavailable(error); cx.notify();
    }
    fn finish_attach(&mut self, cx: &mut Context<Self>, initial_url: &str, built: Result<(WebView, Option<wry::WebContext>), String>) {
        if !self.attach.is_attaching() { drop(built); return; }
        let (webview, context) = match built { Ok(b) => b, Err(e) => return self.fail_attach(e, cx) };
        let _ = webview.set_theme(wry_theme(self.state.theme()));
        #[cfg(target_os = "windows")]
        { self.win_hooks = Some(WindowsHooks::attach(&webview, self.events.clone())); }
        let mut webview = webview;
        if !self.window_visible { webview.hide(); }
        self.webview = Some(cx.new(|_| webview));
        self.web_context = context;
        self.state.clear_fallback();
        self.state.mark_navigation_dispatched();
        if let Some(latest) = self.attach.finish().filter(|u| u != initial_url) {
            if let Some(wv) = &self.webview { wv.update(cx, |wv, _| wv.load_url(&latest)); }
        }
        cx.notify();
    }

    /// Strict teardown order: detach COM tokens -> drop WebView -> drop WebContext.
    pub(crate) fn release_webview(&mut self) {
        #[cfg(target_os = "windows")]
        if let Some(mut hooks) = self.win_hooks.take() {
            hooks.detach();
        }
        drop(self.webview.take());
        drop(self.web_context.take());
        self.attach.abort();
        self.events.lock_or_recover().clear();
        self.pending_capture = None;
        self.state.disable_design_mode();
    }

    fn sync_address_bar(&self, window: &mut Window, cx: &mut Context<Self>, force: bool) {
        let focused = self.address_input.read(cx).focus_handle(cx).is_focused(window);
        if !should_sync_address_bar_state(focused, self.state.address_input_dirty(), force) { return; }
        let value = self.state.address_input().to_string();
        if self.address_input.read(cx).value().as_str() != value.as_str() {
            self.address_input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
    }

    fn update_window_title(&self, window: &mut Window) {
        let title = if self.state.title() == DEFAULT_TITLE { self.state.title().to_string() } else { format!("{} - Local Browser", self.state.title()) };
        window.set_window_title(&title);
    }

    pub(crate) fn navigate_input(&mut self, window: &mut Window, cx: &mut Context<Self>, raw: &str) {
        let Ok(url) = self.state.navigate_input(raw) else {
            cx.notify();
            return;
        };
        self.state.clear_address_input_dirty();
        self.sync_address_bar(window, cx, true);
        self.load_or_attach(window, cx, &url);
        // Return focus away from the address bar to the page so PageFinished and
        // redirect URLs are not blocked by lingering focus (and typing goes to page).
        window.blur(cx);
        if let Some(webview) = &self.webview {
            webview.update(cx, |wv, _| { let _ = wv.focus(); });
        }
    }

    fn load_or_attach(&mut self, window: &mut Window, cx: &mut Context<Self>, url: &str) {
        if let Some(webview) = &self.webview {
            let target = url.to_string();
            webview.update(cx, |wv, _| wv.load_url(&target));
            self.state.mark_navigation_dispatched();
        } else if self.attach.request(url) == AttachRequest::Schedule {
            cx.defer_in(window, |this, window, cx| this.attach_webview(window, cx));
        }
        cx.notify();
    }

    pub(crate) fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(url) = self.state.go_back() else { return };
        self.sync_address_bar(window, cx, true);
        self.load_or_attach(window, cx, &url);
    }

    pub(crate) fn go_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(url) = self.state.go_forward() else { return };
        self.sync_address_bar(window, cx, true);
        self.load_or_attach(window, cx, &url);
    }

    pub(crate) fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(url) = self.state.current_url().map(ToString::to_string) else { return };
        self.state.clear_fallback(); self.state.set_loading(true);
        self.load_or_attach(window, cx, &url);
    }

    pub(crate) fn toggle_console(&mut self, cx: &mut Context<Self>) {
        self.state.toggle_console(); cx.notify();
    }

    pub(crate) fn clear_console(&mut self, cx: &mut Context<Self>) {
        self.state.clear_console(); cx.notify();
    }

    pub(crate) fn dismiss_url_error(&mut self, cx: &mut Context<Self>) {
        self.state.clear_url_error(); cx.notify();
    }

    pub(crate) fn copy_current_url(&self, cx: &mut Context<Self>) {
        if let Some(url) = self.state.current_url() { cx.write_to_clipboard(ClipboardItem::new_string(url.to_string())); }
    }

    pub(crate) fn open_in_system_browser(&self) {
        if let Some(url) = self.state.current_url().filter(|u| policy::is_allowed_navigation_url(u)) { let _ = open::that_detached(url); }
    }

    pub(crate) fn set_theme(&mut self, theme: BrowserTheme, cx: &mut Context<Self>) {
        if !self.state.set_theme(theme) { return; }
        if let Some(webview) = &self.webview { webview.update(cx, |wv, _| { let _ = wv.set_theme(wry_theme(theme)); }); }
        cx.notify();
    }

    pub(crate) fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_webview();
        clear_host_global(cx);
        window.remove_window();
    }

    pub(crate) fn handle_browser_shortcut(&mut self, action: BrowserShortcut, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            BrowserShortcut::ExitDesignMode => self.exit_design_mode(cx),
            BrowserShortcut::FocusAddressBar => self.address_input.update(cx, |i, cx| i.focus(window, cx)),
            BrowserShortcut::Reload => self.reload(window, cx),
            BrowserShortcut::GoBack => self.go_back(window, cx),
            BrowserShortcut::GoForward => self.go_forward(window, cx),
            BrowserShortcut::CloseWindow => self.close_window(window, cx),
        }
    }
}

impl Render for BrowserView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let graph: &'static GraphiteTheme = match self.state.theme() {
            BrowserTheme::Dark => &DARK,
            BrowserTheme::Light => &LIGHT,
        };

        let mut root = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(graph.canvas.to_hsla())
            .text_color(graph.fg.to_hsla())
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let m = ev.keystroke.modifiers;
                let Some(action) = classify_browser_shortcut(
                    &ev.keystroke.key, m.control || m.platform, m.alt, m.shift, this.state.design_mode(),
                ) else { return; };
                cx.stop_propagation();
                this.handle_browser_shortcut(action, window, cx);
            }))
            .child(toolbar::render_title_bar(self, graph))
            .child(toolbar::render_toolbar(self, graph, cx));

        if let Some(err) = self.state.url_error().map(ToString::to_string) {
            root = root.child(toolbar::render_url_error_banner(graph, err, cx));
        }

        if self.state.design_mode() || self.state.design_feedback().is_some() {
            root = root.child(toolbar::render_design_mode_banner(self, graph, cx));
        }

        if self.state.console_open() {
            root = root.child(panels::render_console_drawer(self, graph, cx));
        }

        let content: AnyElement = if let Some(fallback) = self.state.fallback().cloned() {
            panels::render_fallback_card(
                graph,
                &fallback,
                self.state.current_url().map(ToString::to_string),
                cx,
            )
        } else if let Some(webview) = &self.webview {
            // Only the area below the toolbar/console drawer hosts the native
            // WebView2 child HWND; GPUI owns all chrome above it.
            div().flex_1().min_h_0().relative().child(webview.clone()).into_any_element()
        } else {
            panels::render_start_card(graph, cx)
        };

        root.child(content)
    }
}
