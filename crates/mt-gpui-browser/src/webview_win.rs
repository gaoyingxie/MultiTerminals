//! Windows WebView2 COM hooks: lightweight CDP console/exception capture and
//! `ProcessFailed` crash notifications with deterministic token cleanup.

use std::sync::{Arc, Mutex};
use std::sync::mpsc::SyncSender;

use gpui_webview::WebView;
use mt_host::lock::LockOrRecover;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2Controller, ICoreWebView2DevToolsProtocolEventReceiver,
    COREWEBVIEW2_KEY_EVENT_KIND, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN,
    COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN, COREWEBVIEW2_PHYSICAL_KEY_STATUS,
    COREWEBVIEW2_PROCESS_FAILED_KIND, COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
};
use webview2_com::{
    take_pwstr, AcceleratorKeyPressedEventHandler, CallDevToolsProtocolMethodCompletedHandler,
    DevToolsProtocolEventReceivedEventHandler, ProcessFailedEventHandler,
};
use windows_core::{HSTRING, PWSTR};
use wry::WebViewExtWindows;

use crate::capture::decode_cdp_screenshot_png;
use crate::cdp::{
    parse_cdp_console_event, parse_cdp_exception_event, parse_cdp_network_loading_failed,
    parse_cdp_network_response_error, ParsedHttpError,
};
use crate::model::{classify_accelerator_key, modifier_bit_for_virtual_key, ConsoleLevel};
use crate::view::BackendEvent;

type CdpConsoleParser = fn(&str) -> Option<(ConsoleLevel, String, Option<String>, Option<u32>)>;
type CdpNetworkParser = fn(&str) -> Option<ParsedHttpError>;

/// Bit flags for currently pressed modifiers inside WebView2 (`AcceleratorKeyPressed`).
const MOD_CTRL: u8 = 0b001;
const MOD_ALT: u8 = 0b010;
const MOD_SHIFT: u8 = 0b100;

/// Active COM event registrations bound to a single `ICoreWebView2` instance.
/// Must be detached before dropping the owning `gpui_webview::WebView`.
pub(crate) struct WindowsHooks {
    core: ICoreWebView2,
    controller: ICoreWebView2Controller,
    process_failed_token: Option<i64>,
    accelerator_key_token: Option<i64>,
    cdp_receivers: Vec<(ICoreWebView2DevToolsProtocolEventReceiver, i64)>,
}

impl WindowsHooks {
    pub(crate) fn attach(webview: &WebView, events: Arc<Mutex<Vec<BackendEvent>>>) -> Self {
        let core = WebViewExtWindows::webview(webview.raw());
        let controller = WebViewExtWindows::controller(webview.raw());
        let mut hooks = Self {
            core,
            controller,
            process_failed_token: None,
            accelerator_key_token: None,
            cdp_receivers: Vec::new(),
        };
        hooks.subscribe_process_failed(events.clone());
        hooks.subscribe_accelerator_keys(events.clone());
        hooks.subscribe_cdp_console_event("Runtime.consoleAPICalled", parse_cdp_console_event, events.clone());
        hooks.subscribe_cdp_console_event("Runtime.exceptionThrown", parse_cdp_exception_event, events.clone());
        hooks.subscribe_cdp_network_event("Network.responseReceived", parse_cdp_network_response_error, events.clone());
        hooks.subscribe_cdp_network_event("Network.loadingFailed", parse_cdp_network_loading_failed, events);
        hooks.enable_cdp_domains();
        hooks
    }

    /// Route browser shortcuts pressed while WebView2 holds native keyboard focus
    /// (Ctrl+L, Ctrl+R/F5, Alt+Left/Right, Ctrl+W) back to `BrowserView` via the
    /// shared `events` queue, marking them handled so the page never sees them.
    fn subscribe_accelerator_keys(&mut self, events: Arc<Mutex<Vec<BackendEvent>>>) {
        let modifiers = Arc::new(Mutex::new(0u8));
        let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_ctrl, args| {
            let Some(args) = args else { return Ok(()); };
            let mut kind = COREWEBVIEW2_KEY_EVENT_KIND(0);
            let mut vk: u32 = 0;
            let mut is_menu_key_down = false;
            unsafe {
                if args.KeyEventKind(&mut kind).is_err() || args.VirtualKey(&mut vk).is_err() {
                    return Ok(());
                }
                let mut status = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
                if args.PhysicalKeyStatus(&mut status).is_ok() {
                    is_menu_key_down = status.IsMenuKeyDown.as_bool();
                }
            }

            let is_down = kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                || kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN;
            let is_key_up = !is_down;
            let mod_bit = modifier_bit_for_virtual_key(vk);
            if mod_bit != 0 {
                let mut guard = modifiers.lock_or_recover();
                if is_down {
                    *guard |= mod_bit;
                } else if is_key_up {
                    *guard &= !mod_bit;
                }
            }

            if !is_down {
                return Ok(());
            }

            let guard = modifiers.lock_or_recover();
            let ctrl = (*guard & MOD_CTRL) != 0;
            // Alt is down for SYSTEM_KEY_* events or when WebView2 reports IsMenuKeyDown.
            let alt = (*guard & MOD_ALT) != 0 || is_menu_key_down || kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN;
            let shift = (*guard & MOD_SHIFT) != 0;
            drop(guard);

            if let Some(action) = classify_accelerator_key(vk, ctrl, alt, shift) {
                events.lock_or_recover().push(BackendEvent::BrowserShortcut(action));
                let _ = unsafe { args.SetHandled(true) };
            }
            Ok(())
        }));
        let mut token: i64 = 0;
        if unsafe { self.controller.add_AcceleratorKeyPressed(&handler, &mut token) }.is_ok() {
            self.accelerator_key_token = Some(token);
        }
    }

    fn subscribe_process_failed(&mut self, events: Arc<Mutex<Vec<BackendEvent>>>) {
        let handler = ProcessFailedEventHandler::create(Box::new(move |_wv, args| {
            let reason = args
                .and_then(|a| {
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND(0);
                    unsafe { a.ProcessFailedKind(&mut kind).ok()? };
                    Some(describe_process_failed_kind(kind))
                })
                .unwrap_or_else(|| "WebView2 renderer process exited unexpectedly.".to_string());
            events.lock_or_recover().push(BackendEvent::ProcessFailed(reason));
            Ok(())
        }));
        let mut token: i64 = 0;
        if unsafe { self.core.add_ProcessFailed(&handler, &mut token) }.is_ok() {
            self.process_failed_token = Some(token);
        }
    }

    fn subscribe_cdp_console_event(
        &mut self,
        event_name: &str,
        parser: CdpConsoleParser,
        events: Arc<Mutex<Vec<BackendEvent>>>,
    ) {
        let name = HSTRING::from(event_name);
        let Ok(receiver) = (unsafe { self.core.GetDevToolsProtocolEventReceiver(&name) }) else {
            return;
        };
        let handler =
            DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_wv, args| {
                if let Some(args) = args {
                    let mut raw = PWSTR::null();
                    if unsafe { args.ParameterObjectAsJson(&mut raw) }.is_ok() {
                        let json = take_pwstr(raw);
                        if let Some((level, text, source, line)) = parser(&json) {
                            events
                                .lock_or_recover()
                                .push(BackendEvent::Console { level, text, source, line });
                        }
                    }
                }
                Ok(())
            }));
        let mut token: i64 = 0;
        if unsafe { receiver.add_DevToolsProtocolEventReceived(&handler, &mut token) }.is_ok() {
            self.cdp_receivers.push((receiver, token));
        }
    }

    fn subscribe_cdp_network_event(
        &mut self,
        event_name: &str,
        parser: CdpNetworkParser,
        events: Arc<Mutex<Vec<BackendEvent>>>,
    ) {
        let name = HSTRING::from(event_name);
        let Ok(receiver) = (unsafe { self.core.GetDevToolsProtocolEventReceiver(&name) }) else {
            return;
        };
        let handler =
            DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_wv, args| {
                if let Some(args) = args {
                    let mut raw = PWSTR::null();
                    if unsafe { args.ParameterObjectAsJson(&mut raw) }.is_ok() {
                        let json = take_pwstr(raw);
                        if let Some(err) = parser(&json) {
                            events.lock_or_recover().push(BackendEvent::HttpError {
                                url: err.url,
                                status: err.status,
                                status_text: err.status_text,
                                resource_type: err.resource_type,
                                error_text: err.error_text,
                            });
                        }
                    }
                }
                Ok(())
            }));
        let mut token: i64 = 0;
        if unsafe { receiver.add_DevToolsProtocolEventReceived(&handler, &mut token) }.is_ok() {
            self.cdp_receivers.push((receiver, token));
        }
    }

    fn enable_cdp_domains(&self) {
        let params = HSTRING::from("{}");
        for domain_method in ["Runtime.enable", "Network.enable"] {
            let method = HSTRING::from(domain_method);
            let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_hr, _res| Ok(())));
            let _ = unsafe { self.core.CallDevToolsProtocolMethod(&method, &params, &done) };
        }
    }

    /// Asynchronously invoke an allowlisted CDP method on the WebView2 STA thread
    /// and deliver the raw JSON response on `reply`. Never blocks the STA thread.
    pub(crate) fn call_cdp_method(
        &self,
        method_name: &str,
        params_json: &str,
        reply: SyncSender<Result<String, String>>,
    ) {
        let method = HSTRING::from(method_name);
        let params = HSTRING::from(params_json);
        let label = method_name.to_string();
        let reply_done = reply.clone();
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, res| {
            let outcome = match hr {
                Ok(()) => Ok(res),
                Err(err) => Err(format!("CDP {label} failed: {err}")),
            };
            let _ = reply_done.send(outcome);
            Ok(())
        }));
        if let Err(err) = unsafe { self.core.CallDevToolsProtocolMethod(&method, &params, &done) } {
            let _ = reply.send(Err(format!("CDP {method_name} dispatch failed: {err}")));
        }
    }

    /// Asynchronously capture a clipped element PNG via CDP `Page.captureScreenshot`,
    /// automatically falling back to a full-page viewport PNG if the clipped capture
    /// is rejected or fails. Never blocks the UI thread.
    pub(crate) fn capture_screenshot(
        &self,
        request_id: u64,
        clip_params_json: Option<String>,
        full_params_json: String,
        events: Arc<Mutex<Vec<BackendEvent>>>,
    ) {
        let Some(clip_json) = clip_params_json else {
            Self::capture_full_page(&self.core, request_id, full_params_json, events);
            return;
        };
        let core_fallback = self.core.clone();
        let events_done = events.clone();
        let method = HSTRING::from("Page.captureScreenshot");
        let params = HSTRING::from(clip_json);
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, res| {
            if hr.is_ok() {
                if let Ok(png_bytes) = decode_cdp_screenshot_png(&res) {
                    events_done.lock_or_recover().push(BackendEvent::ScreenshotCaptured {
                        request_id,
                        png_bytes,
                        is_full_page: false,
                    });
                    return Ok(());
                }
            }
            Self::capture_full_page(&core_fallback, request_id, full_params_json, events_done);
            Ok(())
        }));
        if let Err(err) = unsafe { self.core.CallDevToolsProtocolMethod(&method, &params, &done) } {
            events.lock_or_recover().push(BackendEvent::ScreenshotFailed {
                request_id,
                error: format!("CDP Page.captureScreenshot dispatch failed: {err}"),
            });
        }
    }

    fn capture_full_page(
        core: &ICoreWebView2,
        request_id: u64,
        full_params_json: String,
        events: Arc<Mutex<Vec<BackendEvent>>>,
    ) {
        let method = HSTRING::from("Page.captureScreenshot");
        let params = HSTRING::from(full_params_json);
        let events_done = events.clone();
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, res| {
            match hr {
                Ok(()) => match decode_cdp_screenshot_png(&res) {
                    Ok(png_bytes) => {
                        events_done.lock_or_recover().push(BackendEvent::ScreenshotCaptured {
                            request_id,
                            png_bytes,
                            is_full_page: true,
                        });
                    }
                    Err(error) => {
                        events_done
                            .lock_or_recover()
                            .push(BackendEvent::ScreenshotFailed { request_id, error });
                    }
                },
                Err(err) => {
                    events_done.lock_or_recover().push(BackendEvent::ScreenshotFailed {
                        request_id,
                        error: format!("CDP full-page screenshot failed: {err}"),
                    });
                }
            }
            Ok(())
        }));
        if let Err(err) = unsafe { core.CallDevToolsProtocolMethod(&method, &params, &done) } {
            events.lock_or_recover().push(BackendEvent::ScreenshotFailed {
                request_id,
                error: format!("CDP full-page screenshot dispatch failed: {err}"),
            });
        }
    }

    /// Unregister all COM event tokens before the parent WebView is dropped.
    pub(crate) fn detach(&mut self) {
        if let Some(token) = self.accelerator_key_token.take() {
            let _ = unsafe { self.controller.remove_AcceleratorKeyPressed(token) };
        }
        for (receiver, token) in self.cdp_receivers.drain(..) {
            let _ = unsafe { receiver.remove_DevToolsProtocolEventReceived(token) };
        }
        if let Some(token) = self.process_failed_token.take() {
            let _ = unsafe { self.core.remove_ProcessFailed(token) };
        }
    }
}

impl Drop for WindowsHooks {
    fn drop(&mut self) {
        self.detach();
    }
}

fn describe_process_failed_kind(kind: COREWEBVIEW2_PROCESS_FAILED_KIND) -> String {
    if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
        "WebView2 browser process exited unexpectedly.".to_string()
    } else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
        "WebView2 page renderer process crashed.".to_string()
    } else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE {
        "WebView2 page renderer became unresponsive.".to_string()
    } else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED {
        "WebView2 GPU process exited unexpectedly.".to_string()
    } else {
        format!("WebView2 process failure (kind={}).", kind.0)
    }
}
