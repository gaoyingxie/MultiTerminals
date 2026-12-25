//! GPUI preview window: one reusable window entity around a single
//! `gpui-webview` WebView, with a native GPUI error fallback.
//!
//! Windows WebView2 is a native child HWND that paints above GPUI content in
//! the same window. To eliminate overlay clipping/Z-order problems (Plan B),
//! the preview lives in its own top-level window and the GPUI toolbar is laid
//! out above the WebView's bounds; the preview window contains no GPUI
//! popovers/menus/dialogs that could overlap the native child.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    div, px, size, AnyElement, AnyWindowHandle, App, Bounds, ClickEvent, Context, Entity,
    FontWeight, Global, IntoElement, Render, Subscription, WeakEntity, Window, WindowBounds, WindowOptions,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::Sizable;
use gpui_webview::WebView;
use mt_core::chat_visuals::{visuals_root, VISUAL_PROTOCOL_SCHEME};
use mt_gpui_theme::gpui_compat::{
    open_root_window, title_bar_chrome, titlebar_window_options, TitlebarWindowSpec,
};
use mt_gpui_theme::{GraphiteTheme, DARK, LIGHT, MONO_FONT_FAMILY};

use crate::model::{
    generate_token, parse_ipc_message, theme_script, IpcEvent, PreviewContent, PreviewUpdateKind,
    VisualPreviewRequest, VisualPreviewState, VisualTheme,
};
use crate::protocol;

/// Global single-instance host state for the preview window.
#[derive(Default)]
struct PreviewHost {
    window: Option<AnyWindowHandle>,
    view: Option<WeakEntity<VisualPreviewView>>,
    opening: bool,
    open_id: u64,
    pending: Option<(VisualPreviewRequest, VisualTheme)>,
}

impl Global for PreviewHost {}

/// The content view of the dedicated preview window.
pub struct VisualPreviewView {
    root: PathBuf,
    state: VisualPreviewState,
    webview: Option<Entity<WebView>>,
    ipc_queue: Rc<RefCell<Vec<String>>>,
    webview_error: Option<String>,
    runtime_error: Option<String>,
    window_visible: bool,
    _visibility_subscription: Option<Subscription>,
}

/// Open the single preview window, or update/replace its document in place.
///
/// `theme` is authoritative for this call (it also overrides
/// `request.theme`). If the window already exists and is alive, a different
/// visual navigates the existing WebView (no second window / no leaked
/// WebView2 process), the same visual reuses it (theme pushed live), and an
/// invalid/missing visual replaces the page with a native error view.
pub fn open_or_update(cx: &mut App, request: VisualPreviewRequest, theme: VisualTheme) {
    if update_existing(cx, &request, theme) {
        return;
    }

    let host = cx.default_global::<PreviewHost>();
    if host.opening {
        host.pending = Some((request, theme));
        return;
    }
    host.window = None;
    host.view = None;
    host.opening = true;
    host.open_id = host.open_id.wrapping_add(1);
    let open_id = host.open_id;
    host.pending = None;

    let root = visuals_root();
    let build_root = root.clone();
    let task = open_root_window(preview_window_options(cx), cx, move |window, cx| {
        cx.new(|cx| VisualPreviewView::new(window, cx, build_root, request, theme))
    });
    cx.spawn(async move |cx| {
        match task.await {
            Ok((handle, view)) => {
                cx.update(|cx| {
                    let host = cx.default_global::<PreviewHost>();
                    if host.open_id != open_id {
                        // Closed/replaced while this open was in flight.
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                        return;
                    }
                    host.opening = false;
                    host.window = Some(handle);
                    host.view = Some(view.downgrade());
                    if let Some((pending_request, pending_theme)) = host.pending.take() {
                        let _ = handle.update(cx, |_, window, cx| {
                            view.update(cx, |view, cx| {
                                view.apply_request(
                                    window,
                                    cx,
                                    pending_request,
                                    pending_theme,
                                );
                            });
                        });
                    }
                });
            }
            Err(error) => {
                eprintln!("[mt-gpui-visual] failed to open preview window: {error:#}");
                cx.update(|cx| {
                    let host = cx.default_global::<PreviewHost>();
                    if host.open_id == open_id {
                        host.opening = false;
                        host.window = None;
                        host.view = None;
                        host.pending = None;
                    }
                });
            }
        }
    })
    .detach();
}

/// Push a live dark/light theme change to the open preview window.
///
/// No-op when no preview is open; the next [`open_or_update`] carries the
/// theme it is called with.
pub fn set_theme(cx: &mut App, theme: VisualTheme) {
    let Some((handle, view)) = existing(cx) else {
        return;
    };
    let _ = handle.update(cx, |_, window, cx| {
        view.update(cx, |view, cx| view.update_theme(window, cx, theme));
    });
}

/// Reload the current visual with a fresh per-document token.
pub fn reload(cx: &mut App) {
    let Some((handle, view)) = existing(cx) else {
        return;
    };
    let _ = handle.update(cx, |_, window, cx| {
        view.update(cx, |view, cx| view.reload(window, cx));
    });
}

/// Close the preview window, dropping its WebView before the parent window.
pub fn close(cx: &mut App) {
    let existing = existing(cx);
    if let Some((handle, view)) = existing {
        let _ = handle.update(cx, |_, window, cx| {
            view.update(cx, |view, _| view.release_webview());
            window.remove_window();
        });
    }
    let host = cx.default_global::<PreviewHost>();
    host.window = None;
    host.view = None;
    host.opening = false;
    host.open_id = host.open_id.wrapping_add(1);
    host.pending = None;
}

/// Whether the single preview window is currently open.
pub fn is_open(cx: &App) -> bool {
    let Some(host) = cx.try_global::<PreviewHost>() else {
        return false;
    };
    let Some(handle) = host.window else {
        return false;
    };
    if !cx.windows().contains(&handle) {
        return false;
    }
    host.view
        .as_ref()
        .map(|weak| weak.upgrade().is_some())
        .unwrap_or(false)
}

fn existing(cx: &mut App) -> Option<(AnyWindowHandle, Entity<VisualPreviewView>)> {
    let host = cx.try_global::<PreviewHost>()?;
    let handle = host.window?;
    let view = host.view.as_ref()?.upgrade()?;
    Some((handle, view))
}

fn update_existing(cx: &mut App, request: &VisualPreviewRequest, theme: VisualTheme) -> bool {
    let Some((handle, view)) = existing(cx) else {
        return false;
    };
    let applied = handle.update(cx, |_, window, cx| {
        view.update(cx, |view, cx| {
            view.apply_request(window, cx, request.clone(), theme);
            window.activate_window();
        });
    });
    if applied.is_ok() {
        return true;
    }
    let host = cx.default_global::<PreviewHost>();
    host.window = None;
    host.view = None;
    false
}

fn preview_window_options(cx: &mut App) -> WindowOptions {
    titlebar_window_options(
        TitlebarWindowSpec::new("Visual Preview")
            .bounds(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1040.), px(760.)),
                cx,
            )))
            .min_size(size(px(520.), px(360.))),
    )
}

/// Format a quiet toolbar subtitle for user-facing display.
///
/// Internal `_inline/<hash>.html` staging paths and runtime readiness/height
/// debug metrics (`ready - 705px`) are intentionally hidden.
pub(crate) fn format_toolbar_subtitle(content: Option<&PreviewContent>) -> Option<String> {
    let PreviewContent::Document(document) = content? else {
        return None;
    };
    let scope = document.scope.trim();
    let file = document.file.trim();
    if document.inline || scope == "_inline" || file.is_empty() {
        return None;
    }
    if scope.is_empty() {
        Some(file.to_string())
    } else {
        Some(format!("{scope}/{file}"))
    }
}

impl VisualPreviewView {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        root: PathBuf,
        request: VisualPreviewRequest,
        theme: VisualTheme,
    ) -> Self {
        let ipc_queue: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let mut state = VisualPreviewState::new();
        let _ = state.open_or_update(&request, theme, &generate_token(), &root);
        let mut view = Self {
            root,
            state,
            webview: None,
            ipc_queue,
            webview_error: None,
            runtime_error: None,
            window_visible: window.is_visible(),
            _visibility_subscription: None,
        };

        // Drop the native WebView before the parent window is destroyed so
        // WebView2 does not race parent teardown (best effort; forced process
        // exit can still log `Chrome_WidgetWin_0 ... 1412`).
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_window, cx| {
            if let Some(view) = weak.upgrade() {
                view.update(cx, |view, _| view.release_webview());
            }
            true
        });
        view._visibility_subscription = Some(cx.observe_window_visibility(window, |this, visibility, _window, cx| {
            this.window_visible = visibility.is_visible();
            if let Some(webview) = &this.webview {
                webview.update(cx, |wv, _| if visibility.is_visible() { wv.show(); } else { wv.hide(); });
            }
        }));

        if let Some(document) = view.state.document() {
            let url = document.url.clone();
            view.attach_webview(window, cx, &url);
        }
        view.update_window_title(window);
        Self::start_ipc_pump(cx);
        view
    }

    fn start_ipc_pump(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            let alive = this.update(cx, |view, cx| view.poll_ipc(cx)).is_ok();
            if !alive {
                break;
            }
        })
        .detach();
    }

    fn attach_webview(&mut self, window: &mut Window, cx: &mut Context<Self>, url: &str) {
        let ipc_queue = self.ipc_queue.clone();
        let root = self.root.clone();
        let builder = wry::WebViewBuilder::new()
            .with_custom_protocol(
                VISUAL_PROTOCOL_SCHEME.to_string(),
                move |_id, request| protocol::handle_protocol_request_in(&root, request),
            )
            .with_ipc_handler(move |request: wry::http::Request<String>| {
                ipc_queue.borrow_mut().push(request.body().clone());
            })
            .with_navigation_handler(|url| protocol::is_allowed_visual_url(&url))
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_permission_handler(|_| wry::PermissionResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_url(url);

        match WebView::build(builder, window, cx) {
            Ok(mut webview) => {
                if !self.window_visible { webview.hide(); }
                self.webview = Some(cx.new(|_| webview));
                self.webview_error = None;
                self.runtime_error = None;
            }
            Err(error) => {
                self.webview = None;
                self.webview_error = Some(format!(
                    "WebView2 is unavailable or failed to start: {error}"
                ));
            }
        }
        cx.notify();
    }

    fn release_webview(&mut self) {
        drop(self.webview.take());
        self.runtime_error = None;
        self.ipc_queue.borrow_mut().clear();
    }

    fn update_window_title(&self, window: &mut Window) {
        let title = self.state.title().unwrap_or("Visual Preview");
        window.set_window_title(&format!("{title} - Visual Preview"));
    }

    fn apply_theme_script(&self, cx: &mut Context<Self>, theme: VisualTheme) {
        let Some(webview) = &self.webview else {
            return;
        };
        let script = theme_script(theme);
        webview.update(cx, |webview, _| {
            let _ = webview.raw().evaluate_script(&script);
        });
    }

    fn apply_request(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        request: VisualPreviewRequest,
        theme: VisualTheme,
    ) {
        let update = self
            .state
            .open_or_update(&request, theme, &generate_token(), &self.root);
        self.update_window_title(window);
        match update.content {
            PreviewContent::Document(document) => match update.kind {
                PreviewUpdateKind::Opened
                | PreviewUpdateKind::Replaced
                | PreviewUpdateKind::Reloaded => {
                    self.runtime_error = None;
                    self.ipc_queue.borrow_mut().clear();
                    if let Some(webview) = &self.webview {
                        let url = document.url.clone();
                        webview.update(cx, |webview, _| {
                            webview.load_url(&url);
                        });
                    } else {
                        self.attach_webview(window, cx, &document.url);
                    }
                }
                PreviewUpdateKind::ThemeUpdated => {
                    self.apply_theme_script(cx, document.theme);
                }
                PreviewUpdateKind::Reused | PreviewUpdateKind::Failed => {}
            },
            PreviewContent::Error(_) => {
                self.release_webview();
                self.webview_error = None;
            }
        }
        cx.notify();
    }

    fn update_theme(&mut self, _window: &mut Window, cx: &mut Context<Self>, theme: VisualTheme) {
        if !self.state.set_theme(theme) {
            return;
        }
        if let Some(PreviewContent::Document(document)) = self.state.content() {
            let theme = document.theme;
            self.apply_theme_script(cx, theme);
        }
        cx.notify();
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(update) = self.state.reload(&generate_token(), &self.root) else {
            return;
        };
        self.update_window_title(window);
        match update.content {
            PreviewContent::Document(document) => {
                self.runtime_error = None;
                self.ipc_queue.borrow_mut().clear();
                if let Some(webview) = &self.webview {
                    let url = document.url.clone();
                    webview.update(cx, |webview, _| {
                        webview.load_url(&url);
                    });
                } else {
                    self.attach_webview(window, cx, &document.url);
                }
            }
            PreviewContent::Error(_) => {
                self.release_webview();
                self.webview_error = None;
            }
        }
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        self.release_webview();
        window.remove_window();
    }

    fn poll_ipc(&mut self, cx: &mut Context<Self>) -> bool {
        let messages: Vec<String> = self.ipc_queue.borrow_mut().drain(..).collect();
        if messages.is_empty() {
            return true;
        }
        let expected_token = self
            .state
            .document()
            .map(|document| document.token.clone())
            .unwrap_or_default();
        let mut changed = false;
        for raw in messages {
            match parse_ipc_message(&raw, &expected_token) {
                IpcEvent::Ready { .. } => {
                    let theme = self.state.theme();
                    self.apply_theme_script(cx, theme);
                    changed = true;
                }
                IpcEvent::Height(_) => {}
                IpcEvent::RuntimeError(message) => {
                    if self.runtime_error.as_deref() != Some(message.as_str()) {
                        self.runtime_error = Some(message);
                        changed = true;
                    }
                }
                IpcEvent::Ignored => {}
            }
        }
        if changed {
            cx.notify();
        }
        true
    }

    fn render_toolbar(&self, graph: &'static GraphiteTheme, cx: &mut Context<Self>) -> AnyElement {
        let title = self.state.title().unwrap_or("Visual Preview").to_string();
        let subtitle = format_toolbar_subtitle(self.state.content());
        let mut label_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(graph.fg.to_hsla())
                    .truncate()
                    .child(title),
            );
        if let Some(subtitle) = subtitle {
            label_row = label_row.child(
                div()
                    .font_family(MONO_FONT_FAMILY)
                    .text_size(px(11.))
                    .text_color(graph.fg_faint.to_hsla())
                    .truncate()
                    .child(subtitle),
            );
        }
        title_bar_chrome(graph, 38.)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .pr_1()
                    .child(label_row)
                    .child(
                        Button::new("visual-preview-reload")
                            .small()
                            .ghost()
                            .label("Reload")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.reload(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_runtime_error(
        &self,
        graph: &'static GraphiteTheme,
        message: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .bg(graph.danger.with_alpha(0.14).to_hsla())
            .border_b_1()
            .border_color(graph.danger.with_alpha(0.4).to_hsla())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(11.5))
                    .text_color(graph.danger.to_hsla())
                    .child(format!("Script error: {message}")),
            )
            .child(
                Button::new("visual-preview-dismiss-error")
                    .small()
                    .ghost()
                    .label("Dismiss")
                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                        this.runtime_error = None;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn render_error_card(
        &self,
        graph: &'static GraphiteTheme,
        heading: &str,
        title: &str,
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
                    .text_size(px(12.))
                    .text_color(graph.fg_dim.to_hsla())
                    .child(title.to_string()),
            )
            .child(
                div()
                    .max_w(px(560.))
                    .text_size(px(11.5))
                    .text_color(graph.fg_faint.to_hsla())
                    .child(detail.to_string()),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(
                        Button::new("visual-preview-retry")
                            .small()
                            .label("Retry")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.reload(window, cx);
                            })),
                    )
                    .child(
                        Button::new("visual-preview-error-close")
                            .small()
                            .ghost()
                            .label("Close")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.close(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

impl Render for VisualPreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let graph: &'static GraphiteTheme = match self.state.theme() {
            VisualTheme::Dark => &DARK,
            VisualTheme::Light => &LIGHT,
        };
        let toolbar = self.render_toolbar(graph, cx);
        let mut root = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(graph.canvas.to_hsla())
            .text_color(graph.fg.to_hsla())
            .child(toolbar);

        if let Some(message) = self.runtime_error.clone() {
            let bar = self.render_runtime_error(graph, message, cx);
            root = root.child(bar);
        }

        let content: AnyElement = match self.state.content().cloned() {
            Some(PreviewContent::Document(document)) => {
                if let Some(webview_error) = self.webview_error.clone() {
                    self.render_error_card(
                        graph,
                        "Visual preview unavailable",
                        &document.title,
                        &webview_error,
                        cx,
                    )
                } else if let Some(webview) = &self.webview {
                    // Only the area below the toolbar/error bar hosts the
                    // native child HWND; GPUI owns everything above it.
                    div()
                        .flex_1()
                        .min_h_0()
                        .relative()
                        .child(webview.clone())
                        .into_any_element()
                } else {
                    self.render_error_card(
                        graph,
                        "Visual preview unavailable",
                        &document.title,
                        "WebView is not initialized.",
                        cx,
                    )
                }
            }
            Some(PreviewContent::Error(error)) => self.render_error_card(
                graph,
                "Visual preview failed",
                &error.title,
                &error.message,
                cx,
            ),
            None => div()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .text_color(graph.fg_faint.to_hsla())
                .child("No visual loaded")
                .into_any_element(),
        };

        root.child(content)
    }
}

#[cfg(test)]
mod tests {
    use super::format_toolbar_subtitle;
    use crate::model::{
        PreviewContent, PreviewDocument, PreviewErrorView, VisualTheme,
    };

    fn sample_doc(scope: &str, file: &str, inline: bool) -> PreviewContent {
        PreviewContent::Document(PreviewDocument {
            scope: scope.to_string(),
            file: file.to_string(),
            title: "Dashboard".to_string(),
            base_url: "mtvisual://localhost/".to_string(),
            theme: VisualTheme::Dark,
            token: "tok".to_string(),
            url: "mtvisual://localhost/x".to_string(),
            inline,
            generation: 1,
        })
    }

    #[test]
    fn toolbar_subtitle_hides_inline_staging_and_debug_metrics() {
        assert_eq!(
            format_toolbar_subtitle(Some(&sample_doc("_inline", "255c714d50738d5b.html", true))),
            None
        );
        assert_eq!(
            format_toolbar_subtitle(Some(&sample_doc("custom", "tmp.html", true))),
            None
        );
        assert_eq!(
            format_toolbar_subtitle(Some(&sample_doc("reports", "latency.html", false))),
            Some("reports/latency.html".to_string())
        );
        assert_eq!(
            format_toolbar_subtitle(Some(&sample_doc("", "index.html", false))),
            Some("index.html".to_string())
        );
        assert_eq!(
            format_toolbar_subtitle(Some(&PreviewContent::Error(PreviewErrorView {
                title: "Err".to_string(),
                message: "bad".to_string(),
                theme: VisualTheme::Dark,
                generation: 2,
            }))),
            None
        );
        assert_eq!(format_toolbar_subtitle(None), None);
    }
}
