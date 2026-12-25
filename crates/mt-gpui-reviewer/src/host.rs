//! Single-instance GPUI `Global` host lifecycle for the Presentation Reviewer window.

use std::path::PathBuf;

use gpui::{
    px, size, AnyWindowHandle, App, AppContext, Bounds, Global, WeakEntity, WindowBounds,
    WindowOptions,
};
use mt_gpui_theme::gpui_compat::{open_root_window, titlebar_window_options, TitlebarWindowSpec};

use crate::model::{
    CloseDockedCallback, HostRequestHandler, HostRpcRequest, ModeSwitchCallback,
    OpenPickerCallback, ReviewerTheme,
};
use crate::view::ReviewerView;

#[derive(Default)]
struct ReviewerHost {
    window: Option<AnyWindowHandle>,
    view: Option<WeakEntity<ReviewerView>>,
    opening: bool,
    open_id: u64,
    pending_open: Option<(PathBuf, ReviewerTheme)>,
    pending_theme: Option<ReviewerTheme>,
    host_handler: Option<HostRequestHandler>,
    open_picker_handler: Option<OpenPickerCallback>,
    pop_out_handler: Option<ModeSwitchCallback>,
    dock_handler: Option<ModeSwitchCallback>,
    close_docked_handler: Option<CloseDockedCallback>,
}

impl Global for ReviewerHost {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OpenRouting {
    DeliverNow,
    QueuePending,
    StartNewWindow,
}

/// Pure routing decision for an `open_or_focus` request given live-window and
/// in-flight creation state.
fn route_open_request(window_alive: bool, opening: bool) -> OpenRouting {
    if window_alive {
        OpenRouting::DeliverNow
    } else if opening {
        OpenRouting::QueuePending
    } else {
        OpenRouting::StartNewWindow
    }
}

/// Whether the standalone reviewer claims an open request — true both when the
/// window is already alive and while its asynchronous window creation is in
/// flight (`host.opening`), so callers never fall back to mounting a docked panel.
pub(crate) fn is_open_state(window_alive: bool, opening: bool) -> bool {
    window_alive || opening
}

/// Open the Presentation Reviewer window for `path`, or reuse/focus it if already open.
pub fn open_or_focus(path: PathBuf, theme: ReviewerTheme, cx: &mut App) {
    if let Some((handle, view)) = existing(cx) {
        let _ = handle.update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.open_path(path, theme, window, cx));
        });
        return;
    }

    let host = cx.default_global::<ReviewerHost>();
    match route_open_request(false, host.opening) {
        OpenRouting::QueuePending => {
            // Window creation is already running: record the newest target path so
            // the freshly created window loads it instead of dropping the request.
            host.pending_open = Some((path, theme));
            return;
        }
        OpenRouting::DeliverNow => return,
        OpenRouting::StartNewWindow => {}
    }
    host.window = None;
    host.view = None;
    host.opening = true;
    host.open_id = host.open_id.wrapping_add(1);
    let open_id = host.open_id;
    host.pending_open = None;
    host.pending_theme = None;

    let task = open_root_window(reviewer_window_options(cx), cx, move |window, cx| {
        cx.new(|cx| ReviewerView::new_standalone(window, cx, path, theme))
    });
    cx.spawn(async move |cx| match task.await {
        Ok((handle, view)) => {
            cx.update(|cx| {
                let host = cx.default_global::<ReviewerHost>();
                if host.open_id != open_id {
                    let _ = handle.update(cx, |_, window, cx| {
                        view.update(cx, |view, _| view.release_webview());
                        window.remove_window();
                    });
                    return;
                }
                host.opening = false;
                host.window = Some(handle);
                host.view = Some(view.downgrade());
                let pending_open = host.pending_open.take();
                let pending_theme = host.pending_theme.take();
                if pending_open.is_some() || pending_theme.is_some() {
                    let _ = handle.update(cx, |_, window, cx| {
                        view.update(cx, |view, cx| {
                            if let Some((next_path, next_theme)) = pending_open {
                                view.open_path(next_path, next_theme, window, cx);
                            } else if let Some(t) = pending_theme {
                                view.update_theme(t, cx);
                            }
                        });
                    });
                }
            });
        }
        Err(error) => {
            eprintln!("[mt-gpui-reviewer] failed to open reviewer window: {error:#}");
            cx.update(|cx| {
                let host = cx.default_global::<ReviewerHost>();
                if host.open_id == open_id {
                    clear_host_window(host);
                }
            });
        }
    })
    .detach();
}

/// Push a live dark/light theme update to the open reviewer window.
pub fn set_theme(theme: ReviewerTheme, cx: &mut App) {
    if let Some((handle, view)) = existing(cx) {
        let _ = handle.update(cx, |_, _window, cx| {
            view.update(cx, |view, cx| view.update_theme(theme, cx));
        });
        return;
    }
    let host = cx.default_global::<ReviewerHost>();
    if host.opening {
        host.pending_theme = Some(theme);
    }
}

/// Close the reviewer window, flushing pending comment saves and dropping WebView2 first.
pub fn close(cx: &mut App) {
    if let Some((handle, view)) = existing(cx) {
        let _ = handle.update(cx, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.flush_editor_saves(cx);
                view.release_webview();
            });
            window.remove_window();
        });
    }
    let host = cx.default_global::<ReviewerHost>();
    clear_host_window(host);
}

/// Whether the single Presentation Reviewer window is currently open or is
/// asynchronously being opened (pop-out in progress).
pub fn is_open(cx: &App) -> bool {
    let window_alive = existing(cx).is_some();
    let opening = cx
        .try_global::<ReviewerHost>()
        .is_some_and(|host| host.opening);
    is_open_state(window_alive, opening)
}

/// Path of the currently open presentation, if the reviewer window is alive.
pub fn current_document_path(cx: &App) -> Option<PathBuf> {
    let (_, view) = existing(cx)?;
    Some(view.read(cx).current_path())
}

/// Register the app-level handler that services editor RPC requests (`resolveFile`,
/// `loadComments`, `saveComments`, `listTargets`, `sendReview`).
pub fn set_host_handler(handler: HostRequestHandler, cx: &mut App) {
    cx.default_global::<ReviewerHost>().host_handler = Some(handler);
}

/// Register the callback invoked when the user clicks "Open…" in the reviewer toolbar.
pub fn set_open_picker_handler(handler: OpenPickerCallback, cx: &mut App) {
    cx.default_global::<ReviewerHost>().open_picker_handler = Some(handler);
}

/// Register the callback invoked when the user clicks "Pop out" in the docked panel.
pub fn set_pop_out_handler(handler: ModeSwitchCallback, cx: &mut App) {
    cx.default_global::<ReviewerHost>().pop_out_handler = Some(handler);
}

/// Register the callback invoked when the user clicks "Dock" in the standalone window.
pub fn set_dock_handler(handler: ModeSwitchCallback, cx: &mut App) {
    cx.default_global::<ReviewerHost>().dock_handler = Some(handler);
}

/// Register the callback invoked when the user clicks Close in the docked panel.
pub fn set_close_docked_handler(handler: CloseDockedCallback, cx: &mut App) {
    cx.default_global::<ReviewerHost>().close_docked_handler = Some(handler);
}

pub(crate) fn dispatch_host_request(req: HostRpcRequest, cx: &App) -> bool {
    let Some(handler) = cx
        .try_global::<ReviewerHost>()
        .and_then(|host| host.host_handler.clone())
    else {
        return false;
    };
    handler(req);
    true
}

pub(crate) fn dispatch_open_picker(cx: &App) {
    if let Some(handler) = cx
        .try_global::<ReviewerHost>()
        .and_then(|host| host.open_picker_handler.clone())
    {
        handler();
    }
}

pub(crate) fn dispatch_pop_out(path: PathBuf, cx: &App) {
    if let Some(handler) = cx
        .try_global::<ReviewerHost>()
        .and_then(|host| host.pop_out_handler.clone())
    {
        handler(path);
    }
}

pub(crate) fn dispatch_dock(path: PathBuf, cx: &App) {
    if let Some(handler) = cx
        .try_global::<ReviewerHost>()
        .and_then(|host| host.dock_handler.clone())
    {
        handler(path);
    }
}

pub(crate) fn dispatch_close_docked(cx: &App) {
    if let Some(handler) = cx
        .try_global::<ReviewerHost>()
        .and_then(|host| host.close_docked_handler.clone())
    {
        handler();
    }
}

fn existing(cx: &App) -> Option<(AnyWindowHandle, gpui::Entity<ReviewerView>)> {
    let host = cx.try_global::<ReviewerHost>()?;
    let handle = host.window?;
    if !cx.windows().contains(&handle) {
        return None;
    }
    let view = host.view.as_ref()?.upgrade()?;
    Some((handle, view))
}

fn clear_host_window(host: &mut ReviewerHost) {
    host.window = None;
    host.view = None;
    host.opening = false;
    host.open_id = host.open_id.wrapping_add(1);
    host.pending_open = None;
    host.pending_theme = None;
}

fn reviewer_window_options(cx: &mut App) -> WindowOptions {
    titlebar_window_options(
        TitlebarWindowSpec::new("Presentation Reviewer")
            .bounds(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1240.), px(820.)),
                cx,
            )))
            .min_size(size(px(760.), px(520.))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pop_out_opening_state_claims_open_requests_and_routes_latest_path() {
        let theme = ReviewerTheme::Dark;
        // Initially nothing open.
        assert!(!is_open_state(false, false));
        assert_eq!(route_open_request(false, false), OpenRouting::StartNewWindow);

        // Pop out clicked: window not yet created (`window_alive == false`), `opening == true`.
        assert!(is_open_state(false, true));
        assert_eq!(route_open_request(false, true), OpenRouting::QueuePending);

        // Simulate pending_open replacement: A then B before window finishes -> latest wins.
        let mut pending_open: Option<(PathBuf, ReviewerTheme)> = None;
        if route_open_request(false, true) == OpenRouting::QueuePending {
            pending_open = Some((PathBuf::from(r"D:\decks\a.pptx"), theme));
        }
        if route_open_request(false, true) == OpenRouting::QueuePending {
            pending_open = Some((PathBuf::from(r"D:\decks\b.pptx"), theme));
        }
        assert_eq!(
            pending_open.take(),
            Some((PathBuf::from(r"D:\decks\b.pptx"), theme))
        );

        // Once creation finishes, is_open stays true and further opens deliver to the window.
        assert!(is_open_state(true, false));
        assert_eq!(route_open_request(true, false), OpenRouting::DeliverNow);
    }
}
