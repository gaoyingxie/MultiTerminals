//! Runtime wiring for `mt_gpui_shell::notifications`.
//!
//! The shell crate owns every policy decision (four gates, per-key cooldown,
//! channel switches, sound selection). This module supplies the app-side
//! integration: attention keys for chat tabs, unread tracking that clears when
//! a tab is read, a sink trait with a recording fake for tests, and the real OS
//! sink (embedded WAV tones, taskbar flash, `notify-rust` toast with click
//! activation). Headless runs never make an OS call.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use mt_core::platform::PlatformOps;
use mt_core::types::NotificationSettings;
use mt_gpui_shell::notifications::{
    preview_notice, AttentionKey, NotifyKind, NotifyRequest, NotifyTracker, Notice, Sound as ShellSound,
};

use crate::platform::GpuiPlatform;
use crate::sound::{self, SoundConfig};

/// Application id used for Windows toasts, matching the Tauri identifier so
/// Windows shows this app's name/icon instead of "Windows PowerShell".
pub const TOAST_APP_ID: &str = "com.local.multiterminals";

/// Attention key for a terminal or chat session tab (matches `AttentionKey::session`).
pub fn session_attention_key(tab_id: &str) -> AttentionKey {
    AttentionKey::session(tab_id)
}

/// Wall-clock milliseconds for notification cooldowns.
pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

/// Build the request the shell tracker evaluates for one chat attention edge.
pub fn chat_notice_request(
    tab_id: &str,
    kind: NotifyKind,
    title: impl Into<String>,
    body: impl Into<String>,
    on_screen: bool,
    settings: &NotificationSettings,
    now: f64,
) -> NotifyRequest {
    NotifyRequest {
        kind,
        key: session_attention_key(tab_id),
        title: title.into(),
        body: body.into(),
        on_screen,
        settings: settings.clone(),
        now,
    }
}

/// Tracker plus per-key unread state. Dedupe/cooldown lives in the shell
/// tracker; unread state is the in-app mark that clears when a tab is visited.
#[derive(Debug, Default)]
pub struct AttentionTracker {
    tracker: NotifyTracker,
    unread: BTreeMap<String, NotifyKind>,
}

impl AttentionTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Admit or drop one request through the shell policy.
    pub fn note(&mut self, request: &NotifyRequest) -> Option<Notice> {
        let notice = self.tracker.dispatch(request)?;
        if let Some(kind) = notice.kind {
            self.unread.insert(notice.key.clone(), kind);
        }
        Some(notice)
    }

    pub fn mark_read(&mut self, key: &AttentionKey) {
        self.unread.remove(&key.wire_key());
    }

    pub fn mark_read_wire(&mut self, key: &str) {
        self.unread.remove(key);
    }

    pub fn clear_all(&mut self) {
        self.unread.clear();
    }

    pub fn unread_kind(&self, key: &AttentionKey) -> Option<NotifyKind> {
        self.unread.get(&key.wire_key()).copied()
    }

    pub fn unread_count(&self) -> usize {
        self.unread.len()
    }

    pub fn unread_keys(&self) -> Vec<String> {
        self.unread.keys().cloned().collect()
    }

    pub fn has_unread(&self, key: &AttentionKey) -> bool {
        self.unread.contains_key(&key.wire_key())
    }

    pub fn forget(&mut self, key: &AttentionKey) {
        self.tracker.forget(key);
        self.unread.remove(&key.wire_key());
    }

    pub fn tracker(&self) -> &NotifyTracker {
        &self.tracker
    }

    pub fn tracker_mut(&mut self) -> &mut NotifyTracker {
        &mut self.tracker
    }
}

/// Destination for the channels an admitted notice selected. The real
/// implementation talks to Win32/notify-rust; tests use a recording fake.
pub trait NoticeSink {
    fn play_tone(&mut self, sound: ShellSound, volume: f32);
    fn play_system_sound(&mut self);
    fn flash_window(&mut self);
    fn show_toast(&mut self, key: &str, title: &str, body: &str, system_sound: bool);
}

/// Execute exactly the channels a shell `Notice` asked for.
pub fn deliver(notice: &Notice, sink: &mut dyn NoticeSink) {
    if let Some(tone) = notice.tone {
        sink.play_tone(tone, notice.volume);
    } else if notice.system_sound && !notice.show_toast {
        // `system` rides the toast when a toast is shown (requested in its XML);
        // with desktop toasts off it still plays the OS sound by itself.
        sink.play_system_sound();
    }
    if notice.flash {
        sink.flash_window();
    }
    if notice.show_toast {
        sink.show_toast(&notice.key, &notice.title, &notice.body, notice.system_sound);
    }
}

/// The settings menu's "Play test sound": bypasses gates, forces the toast and
/// tone, never flashes (see `preview_notice`).
pub fn deliver_preview(settings: &NotificationSettings, sink: &mut dyn NoticeSink) {
    deliver(&preview_notice(settings), sink);
}

/// Real OS sink. Skips every OS call in headless mode; OS failures go to the
/// status line through the app bridge and never block the UI.
pub struct OsNoticeSink {
    pub platform: Arc<GpuiPlatform>,
    pub headless: bool,
    pub window_focused: bool,
    pub sound_config: SoundConfig,
    pub sender: flume::Sender<crate::app::AppMessage>,
}

impl OsNoticeSink {
    fn report(&self, error: String) {
        let _ = self.sender.send(crate::app::AppMessage::Status(error));
    }
}

impl NoticeSink for OsNoticeSink {
    fn play_tone(&mut self, tone: ShellSound, volume: f32) {
        if self.headless {
            return;
        }
        let config = self.sound_config;
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let outcome = sound::play_notice(tone, volume, &config);
            if outcome == sound::PlayOutcome::Unavailable {
                let _ = sender.send(crate::app::AppMessage::Status(
                    "Notification sound unavailable".to_string(),
                ));
            }
        });
    }

    fn play_system_sound(&mut self) {
        if self.headless {
            return;
        }
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            if sound::play_system_default() == sound::PlayOutcome::Unavailable {
                let _ = sender.send(crate::app::AppMessage::Status(
                    "System notification sound unavailable".to_string(),
                ));
            }
        });
    }

    fn flash_window(&mut self) {
        // A focused window already shows the active tab; flashing it would nag
        // the reader about a surface they can see (matches Tauri/tao behavior).
        if self.headless || self.window_focused {
            return;
        }
        if let Err(error) = self.platform.flash_window() {
            self.report(format!("Window flash failed: {error}"));
        }
    }

    fn show_toast(&mut self, key: &str, title: &str, body: &str, system_sound: bool) {
        if self.headless {
            return;
        }
        let sender = self.sender.clone();
        let key = key.to_string();
        show_desktop_toast(
            TOAST_APP_ID.to_string(),
            title.to_string(),
            body.to_string(),
            system_sound,
            move || {
                let _ = sender.send(crate::app::AppMessage::NoticeActivated(key.clone()));
            },
        );
    }
}

/// Show a Windows toast and wait for a click on a background thread. `on_activate`
/// fires on click/action (not dismissal/expiry), letting the shell restore the
/// window and focus the tab named by `key`.
#[cfg(windows)]
pub fn show_desktop_toast<F>(
    app_id: String,
    title: String,
    body: String,
    system_sound: bool,
    on_activate: F,
) where
    F: FnOnce() + Send + 'static,
{
    std::thread::spawn(move || {
        let mut toast = notify_rust::Notification::new();
        toast.summary(&title).body(&body).app_id(&app_id);
        if system_sound {
            toast.sound_name("Default");
        }
        let handle = match toast.show() {
            Ok(handle) => handle,
            Err(error) => {
                mt_core::log::log(
                    "notify",
                    "could not show a desktop notification",
                    Some(&error.to_string()),
                );
                return;
            }
        };
        let mut on_activate = Some(on_activate);
        let _ = handle.wait_for_response(move |response: &notify_rust::NotificationResponse| {
            let acted = matches!(
                response,
                notify_rust::NotificationResponse::Default
                    | notify_rust::NotificationResponse::Action(_)
            );
            if acted {
                if let Some(callback) = on_activate.take() {
                    callback();
                }
            }
        });
    });
}

/// No native toast path is wired outside Windows; the app ships on Windows.
#[cfg(not(windows))]
pub fn show_desktop_toast<F>(
    _app_id: String,
    _title: String,
    _body: String,
    _system_sound: bool,
    _on_activate: F,
) where
    F: FnOnce() + Send + 'static,
{
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::types::NotificationSound;

    #[derive(Debug, Default, PartialEq)]
    struct RecordingSink {
        tones: Vec<(ShellSound, f32)>,
        system_sounds: usize,
        flashes: usize,
        toasts: Vec<(String, String, String, bool)>,
    }

    impl NoticeSink for RecordingSink {
        fn play_tone(&mut self, sound: ShellSound, volume: f32) {
            self.tones.push((sound, volume));
        }
        fn play_system_sound(&mut self) {
            self.system_sounds += 1;
        }
        fn flash_window(&mut self) {
            self.flashes += 1;
        }
        fn show_toast(&mut self, key: &str, title: &str, body: &str, system_sound: bool) {
            self.toasts
                .push((key.to_string(), title.to_string(), body.to_string(), system_sound));
        }
    }

    fn request(kind: NotifyKind, tab: &str, now: f64) -> NotifyRequest {
        chat_notice_request(
            tab,
            kind,
            "Chat 1",
            "Finished a turn",
            false,
            &NotificationSettings::default(),
            now,
        )
    }

    #[test]
    fn session_key_uses_bare_session_wire_key() {
        let key = session_attention_key("gpui_1");
        assert_eq!(key.wire_key(), "gpui_1");
        assert_eq!(key, AttentionKey::parse("gpui_1"));
    }

    #[test]
    fn off_screen_done_is_admitted_and_marks_unread() {
        let mut attention = AttentionTracker::new();
        let notice = attention
            .note(&request(NotifyKind::Done, "gpui_1", 1_000.0))
            .expect("off-screen completion is admitted");
        assert_eq!(notice.key, "gpui_1");
        assert_eq!(notice.tone, Some(ShellSound::Ding));
        assert_eq!(attention.unread_count(), 1);
        assert_eq!(
            attention.unread_kind(&session_attention_key("gpui_1")),
            Some(NotifyKind::Done)
        );
    }

    #[test]
    fn on_screen_request_is_dropped_and_leaves_no_unread() {
        let mut attention = AttentionTracker::new();
        let mut req = request(NotifyKind::NeedsInput, "gpui_1", 1_000.0);
        req.on_screen = true;
        assert!(attention.note(&req).is_none());
        assert_eq!(attention.unread_count(), 0);
        assert!(attention.tracker().last("gpui_1").is_none());
    }

    #[test]
    fn disabled_notifications_are_dropped_before_unread() {
        let mut attention = AttentionTracker::new();
        let mut req = request(NotifyKind::Done, "gpui_1", 1_000.0);
        req.settings.enabled = false;
        assert!(attention.note(&req).is_none());
        assert_eq!(attention.unread_count(), 0);
    }

    #[test]
    fn duplicate_within_cooldown_is_deduped() {
        let mut attention = AttentionTracker::new();
        assert!(attention.note(&request(NotifyKind::Done, "gpui_1", 1_000.0)).is_some());
        assert!(attention.note(&request(NotifyKind::Done, "gpui_1", 2_000.0)).is_none());
        assert!(attention
            .note(&request(NotifyKind::Done, "gpui_1", 6_000.0))
            .is_some());
    }

    #[test]
    fn done_then_needs_input_upgrades_within_cooldown() {
        let mut attention = AttentionTracker::new();
        assert!(attention.note(&request(NotifyKind::Done, "gpui_1", 1_000.0)).is_some());
        let upgraded = attention
            .note(&request(NotifyKind::NeedsInput, "gpui_1", 1_500.0))
            .expect("needs-input upgrade is admitted");
        assert_eq!(upgraded.kind, Some(NotifyKind::NeedsInput));
        assert_eq!(
            attention.unread_kind(&session_attention_key("gpui_1")),
            Some(NotifyKind::NeedsInput)
        );
    }

    #[test]
    fn mark_read_clears_unread_but_not_cooldown_history() {
        let mut attention = AttentionTracker::new();
        let key = session_attention_key("gpui_1");
        assert!(attention.note(&request(NotifyKind::Done, "gpui_1", 1_000.0)).is_some());
        attention.mark_read(&key);
        assert_eq!(attention.unread_count(), 0);
        assert!(!attention.has_unread(&key));
        // Tracker still remembers the interruption, so a rapid repeat is dropped.
        assert!(attention.note(&request(NotifyKind::Done, "gpui_1", 1_100.0)).is_none());
    }

    #[test]
    fn tabs_have_independent_unread_and_dedupe() {
        let mut attention = AttentionTracker::new();
        assert!(attention.note(&request(NotifyKind::Done, "gpui_1", 1_000.0)).is_some());
        assert!(attention.note(&request(NotifyKind::Done, "gpui_2", 1_000.0)).is_some());
        assert_eq!(attention.unread_count(), 2);
        attention.mark_read(&session_attention_key("gpui_1"));
        assert_eq!(attention.unread_keys(), vec!["gpui_2".to_string()]);
        attention.forget(&session_attention_key("gpui_2"));
        assert_eq!(attention.unread_count(), 0);
    }

    #[test]
    fn deliver_runs_tone_flash_and_toast_for_defaults() {
        let mut attention = AttentionTracker::new();
        let notice = attention
            .note(&request(NotifyKind::Done, "gpui_1", 1_000.0))
            .unwrap();
        let mut sink = RecordingSink::default();
        deliver(&notice, &mut sink);
        assert_eq!(sink.tones, vec![(ShellSound::Ding, 0.8)]);
        assert_eq!(sink.flashes, 1);
        assert_eq!(sink.toasts.len(), 1);
        assert_eq!(sink.toasts[0].0, "gpui_1");
        assert_eq!(sink.toasts[0].1, "Chat 1");
        assert!(!sink.toasts[0].3);
        assert_eq!(sink.system_sounds, 0);
    }

    #[test]
    fn deliver_respects_desktop_and_flash_switches() {
        let mut attention = AttentionTracker::new();
        let mut req = request(NotifyKind::Done, "gpui_1", 1_000.0);
        req.settings.desktop = false;
        req.settings.flash_window = false;
        let notice = attention.note(&req).unwrap();
        let mut sink = RecordingSink::default();
        deliver(&notice, &mut sink);
        assert_eq!(sink.toasts.len(), 0);
        assert_eq!(sink.flashes, 0);
        assert_eq!(sink.tones.len(), 1);
    }

    #[test]
    fn deliver_system_sound_rides_the_toast() {
        let mut attention = AttentionTracker::new();
        let mut req = request(NotifyKind::Done, "gpui_1", 1_000.0);
        req.settings.sound = NotificationSound::System;
        let notice = attention.note(&req).unwrap();
        let mut sink = RecordingSink::default();
        deliver(&notice, &mut sink);
        assert!(sink.tones.is_empty());
        assert_eq!(sink.system_sounds, 0);
        assert_eq!(sink.toasts.len(), 1);
        assert!(sink.toasts[0].3);
    }

    #[test]
    fn deliver_system_sound_plays_directly_without_a_toast() {
        let mut attention = AttentionTracker::new();
        let mut req = request(NotifyKind::Done, "gpui_1", 1_000.0);
        req.settings.sound = NotificationSound::System;
        req.settings.desktop = false;
        let notice = attention.note(&req).unwrap();
        let mut sink = RecordingSink::default();
        deliver(&notice, &mut sink);
        assert_eq!(sink.system_sounds, 1);
        assert!(sink.toasts.is_empty());
    }

    #[test]
    fn deliver_muted_sound_plays_nothing_but_keeps_toast() {
        let mut attention = AttentionTracker::new();
        let mut req = request(NotifyKind::Done, "gpui_1", 1_000.0);
        req.settings.sound = NotificationSound::Mute;
        let notice = attention.note(&req).unwrap();
        let mut sink = RecordingSink::default();
        deliver(&notice, &mut sink);
        assert!(sink.tones.is_empty());
        assert_eq!(sink.toasts.len(), 1);
        assert_eq!(sink.flashes, 1);
    }

    #[test]
    fn deliver_uses_selected_tone_and_volume() {
        let mut attention = AttentionTracker::new();
        let mut req = request(NotifyKind::Done, "gpui_1", 1_000.0);
        req.settings.sound = NotificationSound::TwoTone;
        req.settings.volume = 35.0;
        let notice = attention.note(&req).unwrap();
        let mut sink = RecordingSink::default();
        deliver(&notice, &mut sink);
        assert_eq!(sink.tones, vec![(ShellSound::TwoTone, 0.35)]);
    }

    #[test]
    fn headless_os_sink_is_silent_and_reports_nothing() {
        let (tx, rx) = flume::unbounded();
        let platform = Arc::new(GpuiPlatform::with_headless(true));
        let mut sink = OsNoticeSink {
            platform,
            headless: true,
            window_focused: false,
            sound_config: SoundConfig::default(),
            sender: tx,
        };
        sink.play_tone(ShellSound::Ding, 0.8);
        sink.play_system_sound();
        sink.flash_window();
        sink.show_toast("session:gpui_1", "Chat", "Finished", false);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn preview_forces_toast_tone_and_no_flash() {
        let settings = NotificationSettings {
            enabled: false,
            desktop: false,
            flash_window: true,
            sound: NotificationSound::Bong,
            ..NotificationSettings::default()
        };
        let mut sink = RecordingSink::default();
        deliver_preview(&settings, &mut sink);
        assert_eq!(sink.tones, vec![(ShellSound::Bong, 0.8)]);
        assert_eq!(sink.toasts.len(), 1);
        assert_eq!(sink.toasts[0].0, "");
        assert_eq!(sink.toasts[0].1, "MultiTerminals");
        assert_eq!(sink.flashes, 0);
    }

    #[test]
    fn session_attention_key_matches_shell_attention_key_session() {
        // Both builders name the same terminal/chat session and must produce an
        // identical key so shell dedupe, unread tracking, and toast activation
        // cannot silently diverge.
        let from_app = session_attention_key("gpui_1");
        let from_shell = AttentionKey::session("gpui_1");
        assert_eq!(from_app, from_shell);
        assert_eq!(from_app.wire_key(), from_shell.wire_key());
    }

    #[test]
    fn upgrade_only_goes_one_way_and_respects_switches_and_screen() {
        let mut attention = AttentionTracker::new();
        assert!(attention
            .note(&request(NotifyKind::NeedsInput, "gpui_1", 1_000.0))
            .is_some());
        // Done after NeedsInput inside cooldown is dropped and keeps NeedsInput unread.
        assert!(attention
            .note(&request(NotifyKind::Done, "gpui_1", 1_500.0))
            .is_none());
        assert_eq!(
            attention.unread_kind(&session_attention_key("gpui_1")),
            Some(NotifyKind::NeedsInput)
        );
        // Second NeedsInput inside cooldown is also dropped.
        assert!(attention
            .note(&request(NotifyKind::NeedsInput, "gpui_1", 1_600.0))
            .is_none());

        // Done -> NeedsInput upgrade still respects needs_input=false and on_screen=true.
        assert!(attention
            .note(&request(NotifyKind::Done, "gpui_2", 1_000.0))
            .is_some());
        let mut muted_needs_input = request(NotifyKind::NeedsInput, "gpui_2", 1_500.0);
        muted_needs_input.settings.needs_input = false;
        assert!(attention.note(&muted_needs_input).is_none());
        let mut on_screen_upgrade = request(NotifyKind::NeedsInput, "gpui_2", 1_600.0);
        on_screen_upgrade.on_screen = true;
        assert!(attention.note(&on_screen_upgrade).is_none());
        assert_eq!(
            attention.unread_kind(&session_attention_key("gpui_2")),
            Some(NotifyKind::Done)
        );
    }
}
