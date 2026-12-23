//! Single-instance GPUI `Global` host lifecycle for the standalone browser window.

use gpui::{px, size, AnyWindowHandle, App, AppContext, Bounds, Entity, Global, WeakEntity, WindowBounds, WindowOptions};
use mt_gpui_theme::gpui_compat::{open_root_window, titlebar_window_options, TitlebarWindowSpec};

use crate::design_mode::{BrowserElementPick, PickCallback};
use crate::model::BrowserTheme;
use crate::view::BrowserView;

#[derive(Default)]
struct BrowserHost {
    window: Option<AnyWindowHandle>,
    view: Option<WeakEntity<BrowserView>>,
    opening: bool,
    open_id: u64,
    pending_url: Option<String>,
    pending_theme: Option<BrowserTheme>,
    pick_handler: Option<PickCallback>,
    last_theme: Option<BrowserTheme>,
}

impl Global for BrowserHost {}

/// Open the single browser window, or focus and optionally navigate it if already open.
pub fn open_or_focus(initial_url: Option<String>, theme: BrowserTheme, cx: &mut App) {
    cx.default_global::<BrowserHost>().last_theme = Some(theme);
    if focus_existing(initial_url.clone(), theme, cx) {
        return;
    }

    let host = cx.default_global::<BrowserHost>();
    if host.opening {
        if initial_url.is_some() {
            host.pending_url = initial_url;
        }
        host.pending_theme = Some(theme);
        return;
    }
    host.window = None;
    host.view = None;
    host.opening = true;
    host.open_id = host.open_id.wrapping_add(1);
    let open_id = host.open_id;
    host.pending_url = None;
    host.pending_theme = None;

    let task = open_root_window(browser_window_options(cx), cx, move |window, cx| {
        cx.new(|cx| BrowserView::new(window, cx, initial_url, theme))
    });
    cx.spawn(async move |cx| match task.await {
        Ok((handle, view)) => {
            cx.update(|cx| {
                let host = cx.default_global::<BrowserHost>();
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
                let pending_url = host.pending_url.take();
                let pending_theme = host.pending_theme.take();
                if pending_url.is_some() || pending_theme.is_some() {
                    let _ = handle.update(cx, |_, window, cx| {
                        view.update(cx, |view, cx| {
                            if let Some(t) = pending_theme {
                                view.set_theme(t, cx);
                            }
                            if let Some(url) = pending_url {
                                view.navigate_input(window, cx, &url);
                            }
                            window.activate_window();
                        });
                    });
                }
            });
        }
        Err(error) => {
            eprintln!("[mt-gpui-browser] failed to open browser window: {error:#}");
            cx.update(|cx| {
                let host = cx.default_global::<BrowserHost>();
                if host.open_id == open_id {
                    clear_host_global(cx);
                }
            });
        }
    })
    .detach();
}

/// Close the browser window, detaching COM hooks and dropping WebView2 before window teardown.
pub fn close(cx: &mut App) {
    if let Some((handle, view)) = existing(cx) {
        let _ = handle.update(cx, |_, window, cx| {
            view.update(cx, |view, _| view.release_webview());
            window.remove_window();
        });
    }
    clear_host_global(cx);
}

/// Whether the single browser window is currently open.
pub fn is_open(cx: &App) -> bool {
    let Some(host) = cx.try_global::<BrowserHost>() else {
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
        .is_some_and(|weak| weak.upgrade().is_some())
}

/// Mirror a dark/light theme change onto the open browser window.
pub fn sync_theme(theme: BrowserTheme, cx: &mut App) {
    cx.default_global::<BrowserHost>().last_theme = Some(theme);
    let Some((handle, view)) = existing(cx) else {
        return;
    };
    let _ = handle.update(cx, |_, _window, cx| {
        view.update(cx, |view, cx| view.set_theme(theme, cx));
    });
}

/// Register the host callback invoked when Design Mode picks an element.
pub fn set_element_pick_handler(handler: PickCallback, cx: &mut App) {
    let host = cx.default_global::<BrowserHost>();
    host.pick_handler = Some(handler);
}

/// Push a host-side delivery status banner (for example, "No active Chat") back
/// to the open browser window's Design Mode bar.
pub fn notify_pick_feedback(ok: bool, message: impl Into<String>, cx: &mut App) {
    let message = message.into();
    let Some((handle, view)) = existing(cx) else {
        return;
    };
    let _ = handle.update(cx, |_, _window, cx| {
        view.update(cx, |view, cx| view.set_design_feedback(ok, message, cx));
    });
}

pub(crate) fn dispatch_element_pick(pick: BrowserElementPick, cx: &mut App) -> bool {
    let handler = cx
        .try_global::<BrowserHost>()
        .and_then(|host| host.pick_handler.clone());
    let Some(handler) = handler else {
        return false;
    };
    handler(pick);
    true
}

pub(crate) fn clear_host_global(cx: &mut App) {
    let host = cx.default_global::<BrowserHost>();
    host.window = None;
    host.view = None;
    host.opening = false;
    host.open_id = host.open_id.wrapping_add(1);
    host.pending_url = None;
    host.pending_theme = None;
}

fn existing(cx: &mut App) -> Option<(AnyWindowHandle, Entity<BrowserView>)> {
    let host = cx.try_global::<BrowserHost>()?;
    let handle = host.window?;
    let view = host.view.as_ref()?.upgrade()?;
    Some((handle, view))
}

pub(crate) fn existing_window_and_view(cx: &mut App) -> Option<(AnyWindowHandle, Entity<BrowserView>)> {
    let (handle, view) = existing(cx)?;
    if !cx.windows().contains(&handle) {
        clear_host_global(cx);
        return None;
    }
    Some((handle, view))
}

pub(crate) fn preferred_theme(cx: &App) -> BrowserTheme {
    cx.try_global::<BrowserHost>()
        .and_then(|host| host.last_theme)
        .unwrap_or(BrowserTheme::Dark)
}

fn focus_existing(initial_url: Option<String>, theme: BrowserTheme, cx: &mut App) -> bool {
    let Some((handle, view)) = existing(cx) else {
        return false;
    };
    let applied = handle.update(cx, |_, window, cx| {
        view.update(cx, |view, cx| {
            view.set_theme(theme, cx);
            if let Some(url) = initial_url {
                view.navigate_input(window, cx, &url);
            }
            window.activate_window();
        });
    });
    if applied.is_ok() {
        return true;
    }
    clear_host_global(cx);
    false
}

fn browser_window_options(cx: &mut App) -> WindowOptions {
    titlebar_window_options(
        TitlebarWindowSpec::new("Local Browser")
            .bounds(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1160.), px(780.)),
                cx,
            )))
            .min_size(size(px(560.), px(400.))),
    )
}
