//! Live GPUI STA transport bridging background HTTP worker threads onto the
//! GPUI foreground thread without ever blocking the STA message loop.

use std::sync::mpsc::{self, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::App;

use crate::cdp_protocol::{
    ActionEffects, BrowserLogsSnapshot, BrowserStatusSnapshot, CdpTransport, ConsoleLogRecord,
    EffectsCursor, HttpErrorRecord,
};
use crate::host::{existing_window_and_view, open_or_focus, preferred_theme};
use crate::model::{BrowserFallback, BrowserState};

/// Callback that enqueues a [`GpuiBrowserTask`] onto the GPUI STA event pump
/// (wired to a `flume::unbounded` channel in `mt-gpui-app`).
pub type StaSubmitFn = Arc<dyn Fn(GpuiBrowserTask) -> Result<(), String> + Send + Sync + 'static>;

/// One non-blocking browser command executed on the GPUI STA foreground thread.
pub enum GpuiBrowserTask {
    Status {
        reply: SyncSender<BrowserStatusSnapshot>,
    },
    OpenOrNavigate {
        url: Option<String>,
        wait_ms: u64,
        reply: SyncSender<Result<BrowserStatusSnapshot, String>>,
    },
    CallCdp {
        method: String,
        params_json: String,
        reply: SyncSender<Result<String, String>>,
    },
    RecentLogs {
        limit: usize,
        errors_only: bool,
        reply: SyncSender<BrowserLogsSnapshot>,
    },
    EffectsCursor {
        reply: SyncSender<EffectsCursor>,
    },
    CollectEffects {
        cursor: EffectsCursor,
        settle_ms: u64,
        reply: SyncSender<ActionEffects>,
    },
}

/// Production [`CdpTransport`] backed by the GPUI STA pump and WebView2 COM APIs.
pub struct GpuiCdpTransport {
    submit: StaSubmitFn,
    default_timeout: Duration,
}

impl GpuiCdpTransport {
    pub fn new(submit: StaSubmitFn) -> Self {
        Self {
            submit,
            default_timeout: Duration::from_secs(5),
        }
    }

    fn send_and_wait<T>(&self, task: GpuiBrowserTask, rx: mpsc::Receiver<T>, timeout: Duration) -> Result<T, String> {
        (self.submit)(task)?;
        rx.recv_timeout(timeout)
            .map_err(|_| format!("Browser STA command timed out after {} ms.", timeout.as_millis()))
    }
}

impl CdpTransport for GpuiCdpTransport {
    fn status(&self) -> BrowserStatusSnapshot {
        let (tx, rx) = mpsc::sync_channel(1);
        self.send_and_wait(GpuiBrowserTask::Status { reply: tx }, rx, self.default_timeout)
            .unwrap_or_default()
    }

    fn open_or_navigate(
        &self,
        url: Option<&str>,
        wait_ms: u64,
        timeout: Duration,
    ) -> Result<BrowserStatusSnapshot, String> {
        let (tx, rx) = mpsc::sync_channel(1);
        let task = GpuiBrowserTask::OpenOrNavigate {
            url: url.map(ToString::to_string),
            wait_ms,
            reply: tx,
        };
        self.send_and_wait(task, rx, timeout)?
    }

    fn call_cdp(&self, method: &str, params_json: &str, timeout: Duration) -> Result<String, String> {
        let (tx, rx) = mpsc::sync_channel(1);
        let task = GpuiBrowserTask::CallCdp {
            method: method.to_string(),
            params_json: params_json.to_string(),
            reply: tx,
        };
        self.send_and_wait(task, rx, timeout)?
    }

    fn recent_logs(&self, limit: usize, errors_only: bool) -> BrowserLogsSnapshot {
        let (tx, rx) = mpsc::sync_channel(1);
        let task = GpuiBrowserTask::RecentLogs {
            limit,
            errors_only,
            reply: tx,
        };
        self.send_and_wait(task, rx, self.default_timeout)
            .unwrap_or_default()
    }

    fn effects_cursor(&self) -> EffectsCursor {
        let (tx, rx) = mpsc::sync_channel(1);
        self.send_and_wait(GpuiBrowserTask::EffectsCursor { reply: tx }, rx, self.default_timeout)
            .unwrap_or_default()
    }

    fn collect_effects(
        &self,
        cursor: EffectsCursor,
        settle_ms: u64,
        timeout: Duration,
    ) -> ActionEffects {
        let (tx, rx) = mpsc::sync_channel(1);
        let task = GpuiBrowserTask::CollectEffects {
            cursor,
            settle_ms,
            reply: tx,
        };
        self.send_and_wait(task, rx, timeout).unwrap_or_default()
    }
}

/// Execute one queued [`GpuiBrowserTask`] on the GPUI STA foreground thread.
/// Never blocks the STA thread: async waits and CDP completions run via GPUI
/// timers or COM completion callbacks.
pub fn execute_sta_task(task: GpuiBrowserTask, cx: &mut App) {
    match task {
        GpuiBrowserTask::Status { reply } => {
            let _ = reply.send(snapshot_status(cx));
        }
        GpuiBrowserTask::RecentLogs {
            limit,
            errors_only,
            reply,
        } => {
            let _ = reply.send(snapshot_logs(limit, errors_only, cx));
        }
        GpuiBrowserTask::EffectsCursor { reply } => {
            drain_existing_events(cx);
            let _ = reply.send(read_effects_cursor(cx));
        }
        GpuiBrowserTask::CollectEffects {
            cursor,
            settle_ms,
            reply,
        } => {
            if settle_ms == 0 {
                drain_existing_events(cx);
                let _ = reply.send(build_effects(cursor, cx));
            } else {
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(settle_ms))
                        .await;
                    cx.update(|cx| {
                        drain_existing_events(cx);
                        let _ = reply.send(build_effects(cursor, cx));
                    });
                })
                .detach();
            }
        }
        GpuiBrowserTask::OpenOrNavigate {
            url,
            wait_ms,
            reply,
        } => {
            let theme = preferred_theme(cx);
            open_or_focus(url.clone(), theme, cx);
            // Hard internal budget stays below the default command_timeout (8s) even
            // when the caller explicitly passes `wait_ms == 0`.
            let budget_ms = if wait_ms == 0 { 3_000 } else { wait_ms.clamp(100, 5_000) };
            let deadline = Instant::now() + Duration::from_millis(budget_ms);
            cx.spawn(async move |cx| {
                loop {
                    let done = cx.update(|cx| {
                        drain_existing_events(cx);
                        let status = snapshot_status(cx);
                        if let Some(fb) = &status.fallback {
                            let _ = reply.send(Err(format!("Browser WebView2 is unavailable: {fb}")));
                            return true;
                        }
                        if !status.open {
                            if Instant::now() >= deadline {
                                let _ = reply.send(Err(
                                    "Browser window did not open (window creation failed or timed out).".to_string(),
                                ));
                                return true;
                            }
                            return false;
                        }
                        // Window is open. For `open` without a URL, `status.open` alone suffices
                        // (the start card intentionally has no WebView attached yet).
                        let ready = if url.is_none() {
                            true
                        } else {
                            status.webview_ready
                                && !status.loading
                                && status.navigation_dispatched
                                && status.committed_url.is_some()
                        };
                        if ready {
                            let _ = reply.send(Ok(status));
                            return true;
                        }
                        if wait_ms == 0 {
                            // Explicit no-wait: allowed only when the navigation request
                            // has actually been handed to WebView2 (`load_url` called).
                            if url.is_none() || status.navigation_dispatched {
                                let _ = reply.send(Ok(status));
                                return true;
                            }
                            if Instant::now() >= deadline {
                                let _ = reply.send(Err(
                                    "Browser window is open but navigation request was not dispatched to WebView2 in time.".to_string(),
                                ));
                                return true;
                            }
                            return false;
                        }
                        if Instant::now() >= deadline {
                            let _ = reply.send(Err(format!(
                                "Navigation timed out after {wait_ms} ms: page is still loading (loading={}) or not ready.",
                                status.loading
                            )));
                            return true;
                        }
                        false
                    });
                    if done {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(50))
                        .await;
                }
            })
            .detach();
        }
        GpuiBrowserTask::CallCdp {
            method,
            params_json,
            reply,
        } => {
            let Some((handle, view)) = existing_window_and_view(cx) else {
                let _ = reply.send(Err("Browser window is not open.".to_string()));
                return;
            };
            let dispatched = handle.update(cx, |_, _window, cx| {
                view.read(cx).call_cdp_async(&method, &params_json, reply.clone());
            });
            if dispatched.is_err() {
                let _ = reply.send(Err("Browser window closed during CDP dispatch.".to_string()));
            }
        }
    }
}

fn drain_existing_events(cx: &mut App) {
    if let Some((handle, view)) = existing_window_and_view(cx) {
        let _ = handle.update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.poll_events(window, cx));
        });
    }
}

fn snapshot_status(cx: &mut App) -> BrowserStatusSnapshot {
    let Some((_, view)) = existing_window_and_view(cx) else {
        return BrowserStatusSnapshot::default();
    };
    let bv = view.read(cx);
    status_from_state(bv.state(), true, bv.webview_ready())
}

fn status_from_state(state: &BrowserState, open: bool, webview_ready: bool) -> BrowserStatusSnapshot {
    // `url` in the bridge snapshot always reflects the committed WebView document,
    // never the optimistic address-bar input, so policy checks cannot be fooled.
    let committed = state.committed_url().map(ToString::to_string);
    BrowserStatusSnapshot {
        open,
        webview_ready,
        url: committed.clone(),
        committed_url: committed,
        navigation_dispatched: state.navigation_dispatched(),
        title: state.title().to_string(),
        loading: state.is_loading(),
        fallback: state.fallback().map(describe_fallback),
        unread_errors: state.unread_errors(),
        console_error_count: state.total_errors(),
        http_error_count: state.http_errors().len(),
    }
}

fn describe_fallback(fallback: &BrowserFallback) -> String {
    match fallback {
        BrowserFallback::RuntimeUnavailable(msg) => format!("runtime_unavailable: {msg}"),
        BrowserFallback::ProcessCrashed(msg) => format!("process_crashed: {msg}"),
    }
}

fn snapshot_logs(limit: usize, errors_only: bool, cx: &mut App) -> BrowserLogsSnapshot {
    let Some((_, view)) = existing_window_and_view(cx) else {
        return BrowserLogsSnapshot::default();
    };
    let bv = view.read(cx);
    let state = bv.state();
    let console: Vec<ConsoleLogRecord> = state
        .console_entries()
        .iter()
        .rev()
        .filter(|e| !errors_only || e.level.is_error())
        .take(limit)
        .map(ConsoleLogRecord::from_entry)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let http_errors: Vec<HttpErrorRecord> = state
        .http_errors()
        .iter()
        .rev()
        .take(limit)
        .map(HttpErrorRecord::from_entry)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    BrowserLogsSnapshot {
        open: true,
        url: state.committed_url().map(ToString::to_string),
        console,
        http_errors,
    }
}

fn read_effects_cursor(cx: &mut App) -> EffectsCursor {
    let Some((_, view)) = existing_window_and_view(cx) else {
        return EffectsCursor::default();
    };
    let state = view.read(cx).state();
    EffectsCursor {
        last_console_id: state.last_console_id(),
        last_http_error_id: state.last_http_error_id(),
    }
}

fn build_effects(cursor: EffectsCursor, cx: &mut App) -> ActionEffects {
    let Some((_, view)) = existing_window_and_view(cx) else {
        return ActionEffects::default();
    };
    let state = view.read(cx).state();
    let console_delta = state.console_errors_since(cursor.last_console_id);
    let http_delta = state.http_errors_since(cursor.last_http_error_id);
    ActionEffects::from_delta(
        state.committed_url().map(ToString::to_string),
        state.title().to_string(),
        state.is_loading(),
        &console_delta,
        &http_delta,
    )
}
