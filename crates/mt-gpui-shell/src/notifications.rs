//! Notification policy, channel/sound decisions and per-key dedupe.
//!
//! The gate logic is a faithful Rust port of `src/renderer/notify-policy.ts`:
//! four gates in order (master switch, per-kind switch, already on screen,
//! per-key cooldown), with the one upgrade exception — a `done` immediately
//! corrected to `needs-input` is one moment described twice, not a second burst.
//!
//! `src/renderer/notifications.ts` then makes two decisions after admission:
//! which OS channels carry the notice (`desktop` / `flashWindow`) and which tone
//! plays (`system` rides the toast, `mute` plays nothing, the three named tones
//! map to the embedded WAV assets). Both are pure functions here so the GPUI
//! shell can call them without a window or an audio device.
//!
//! The WAV bytes are not duplicated: [`Sound::wav`] includes the existing
//! `mt-gpui-app/assets/sounds/*.wav` files by relative path. When the app crate
//! is wired to this crate, its own `sound.rs` can be replaced by this module's
//! mapping without adding a second copy of the assets.

use std::collections::HashMap;
use std::fmt;

use mt_core::types::{NotificationSettings, NotificationSound};
use serde::{Deserialize, Serialize};

/// How long one session must stay quiet after it has once interrupted you.
/// Five seconds, the same window Orca uses. Keyed per attention key.
pub const NOTIFY_COOLDOWN_MS: f64 = 5000.0;

/// The two things worth interrupting a person for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotifyKind {
    Done,
    NeedsInput,
}

impl NotifyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NotifyKind::Done => "done",
            NotifyKind::NeedsInput => "needs-input",
        }
    }
}

/// Why an interruption was dropped. `admit_notice` returning `None` means go
/// ahead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotifyDrop {
    Off,
    KindOff,
    OnScreen,
    Cooldown,
}

impl NotifyDrop {
    pub fn as_str(self) -> &'static str {
        match self {
            NotifyDrop::Off => "off",
            NotifyDrop::KindOff => "kind-off",
            NotifyDrop::OnScreen => "on-screen",
            NotifyDrop::Cooldown => "cooldown",
        }
    }
}

/// Everything `admit_notice` reads.
#[derive(Debug, Clone, PartialEq)]
pub struct NotifyDecision {
    pub settings: NotificationSettings,
    pub kind: NotifyKind,
    /// Is this tab/bot on screen in front of the reader? The caller passes the
    /// answer (`active tab AND window in front AND not minimised`); it is not
    /// recomputed here.
    pub on_screen: bool,
    /// When this key last interrupted the reader, or `None` if never.
    pub last_at: Option<f64>,
    /// What that interruption was about. Only the upgrade exception reads it.
    pub last_kind: Option<NotifyKind>,
    /// Current clock in milliseconds.
    pub now: f64,
}

/// `None` when the notice should be delivered, otherwise the gate that closed.
pub fn admit_notice(decision: &NotifyDecision) -> Option<NotifyDrop> {
    let NotifyDecision {
        settings,
        kind,
        on_screen,
        last_at,
        last_kind,
        now,
    } = decision;
    // 1. master switch
    if !settings.enabled {
        return Some(NotifyDrop::Off);
    }
    // 2. the switch for this kind of news
    if *kind == NotifyKind::Done && !settings.task_complete {
        return Some(NotifyDrop::KindOff);
    }
    if *kind == NotifyKind::NeedsInput && !settings.needs_input {
        return Some(NotifyDrop::KindOff);
    }
    // 3. you are looking at it already. Before the cooldown on purpose: staring at
    // the tab is an answer, not a burst, and a later gate must not describe it as
    // one.
    if *on_screen {
        return Some(NotifyDrop::OnScreen);
    }
    // 4. it already told you a moment ago. `abs` rather than `now - last_at`: a
    // clock that stepped backwards must not silence a key until the wall clock
    // catches up.
    if let Some(last_at) = last_at {
        if (now - last_at).abs() < NOTIFY_COOLDOWN_MS {
            // The one upgrade: "it finished" followed by "it is waiting on you"
            // is one moment described twice, and the second description is true.
            if *kind == NotifyKind::NeedsInput && *last_kind == Some(NotifyKind::Done) {
                return None;
            }
            return Some(NotifyDrop::Cooldown);
        }
    }
    None
}

/// What kind of thing an attention key names. Plugin keys carry a prefix
/// (`bot:<id>`, `item:<id>`) and terminal tabs carry their session id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttentionScope {
    Session,
    Bot,
    Item,
}

/// An opaque dedupe key plus the click's return address.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AttentionKey {
    pub scope: AttentionScope,
    pub id: String,
}

impl AttentionKey {
    pub fn session(id: impl Into<String>) -> Self {
        Self {
            scope: AttentionScope::Session,
            id: id.into(),
        }
    }

    pub fn bot(id: impl Into<String>) -> Self {
        Self {
            scope: AttentionScope::Bot,
            id: id.into(),
        }
    }

    pub fn item(id: impl Into<String>) -> Self {
        Self {
            scope: AttentionScope::Item,
            id: id.into(),
        }
    }

    /// Parse the renderer/plugin convention: `bot:<id>`, `item:<id>`, anything
    /// else is a terminal session id.
    pub fn parse(raw: &str) -> Self {
        if let Some(id) = raw.strip_prefix("bot:") {
            Self::bot(id)
        } else if let Some(id) = raw.strip_prefix("item:") {
            Self::item(id)
        } else {
            Self::session(raw)
        }
    }

    /// The wire key passed to the OS layer and used as the dedupe key.
    pub fn wire_key(&self) -> String {
        match self.scope {
            AttentionScope::Session => self.id.clone(),
            AttentionScope::Bot => format!("bot:{}", self.id),
            AttentionScope::Item => format!("item:{}", self.id),
        }
    }
}

impl fmt::Display for AttentionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.wire_key())
    }
}

impl From<&str> for AttentionKey {
    fn from(raw: &str) -> Self {
        Self::parse(raw)
    }
}

/// One of the three bundled tone assets. `system` and `mute` deliberately have
/// no bundled file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sound {
    Ding,
    Bong,
    TwoTone,
}

impl Sound {
    pub const ALL: [Sound; 3] = [Sound::Ding, Sound::Bong, Sound::TwoTone];

    /// The persisted settings name (`NotificationSound` uses the same names).
    pub fn name(self) -> &'static str {
        match self {
            Sound::Ding => "ding",
            Sound::Bong => "bong",
            Sound::TwoTone => "two-tone",
        }
    }

    /// The file name inside `assets/sounds/`.
    pub fn asset_name(self) -> &'static str {
        match self {
            Sound::Ding => "ding.wav",
            Sound::Bong => "bong.wav",
            Sound::TwoTone => "two-tone.wav",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "ding" => Some(Sound::Ding),
            "bong" => Some(Sound::Bong),
            "two-tone" => Some(Sound::TwoTone),
            _ => None,
        }
    }

    /// The bundled tone for a persisted sound choice, if it has one.
    pub fn from_notification_sound(sound: NotificationSound) -> Option<Self> {
        match sound {
            NotificationSound::Ding => Some(Sound::Ding),
            NotificationSound::Bong => Some(Sound::Bong),
            NotificationSound::TwoTone => Some(Sound::TwoTone),
            NotificationSound::System | NotificationSound::Mute => None,
        }
    }

    /// The embedded WAV bytes. References the app crate's existing assets rather
    /// than duplicating the files.
    pub fn wav(self) -> &'static [u8] {
        match self {
            Sound::Ding => include_bytes!("../../mt-gpui-app/assets/sounds/ding.wav"),
            Sound::Bong => include_bytes!("../../mt-gpui-app/assets/sounds/bong.wav"),
            Sound::TwoTone => include_bytes!("../../mt-gpui-app/assets/sounds/two-tone.wav"),
        }
    }
}

/// Convert the settings' 0–100 percentage to the player's 0–1 gain.
///
/// A non-finite value must never reach an audio backend as `NaN` (which some
/// players treat as "loud"); it maps to silence here. Settings are clamped by
/// `Settings::normalized()` before they get here, but the pure helper stays
/// total on its own.
pub fn volume_scale(volume: f64) -> f32 {
    if !volume.is_finite() {
        return 0.0;
    }
    (volume / 100.0).clamp(0.0, 1.0) as f32
}

/// What the audio side should do for one notice.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoundPlan {
    /// Bundled tone to play, if the chosen sound is one.
    pub tone: Option<Sound>,
    /// Ask the OS to play its own sound on the toast (`system` only).
    pub system_sound: bool,
    /// Gain in 0–1; only meaningful when `tone` is `Some`.
    pub volume: f32,
}

/// Which tone, if any, and which OS-sound flag a settings record selects.
pub fn sound_plan(settings: &NotificationSettings) -> SoundPlan {
    SoundPlan {
        tone: Sound::from_notification_sound(settings.sound),
        system_sound: settings.sound == NotificationSound::System,
        volume: volume_scale(settings.volume),
    }
}

/// Which OS channels carry one admitted notice. These are separate from the
/// sound because a flash is silent and a toast is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Channels {
    pub show_toast: bool,
    pub flash: bool,
}

pub fn channels(settings: &NotificationSettings) -> Channels {
    Channels {
        show_toast: settings.desktop,
        flash: settings.flash_window,
    }
}

/// The sound choices the settings menu offers, in menu order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoundOption {
    pub sound: NotificationSound,
    pub label: &'static str,
}

pub const SOUND_OPTIONS: [SoundOption; 5] = [
    SoundOption {
        sound: NotificationSound::System,
        label: "Windows default",
    },
    SoundOption {
        sound: NotificationSound::Ding,
        label: "Ding",
    },
    SoundOption {
        sound: NotificationSound::TwoTone,
        label: "Two-tone",
    },
    SoundOption {
        sound: NotificationSound::Bong,
        label: "Bong",
    },
    SoundOption {
        sound: NotificationSound::Mute,
        label: "None",
    },
];

/// One request to tell the reader about a tab, bot thread or bot item.
#[derive(Debug, Clone, PartialEq)]
pub struct NotifyRequest {
    pub kind: NotifyKind,
    pub key: AttentionKey,
    pub title: String,
    pub body: String,
    pub on_screen: bool,
    pub settings: NotificationSettings,
    pub now: f64,
}

/// What the shell should actually do for one admitted notice.
///
/// `key` is the wire key the click reports back, so the shell can focus the tab,
/// bot or item that rang. The OS-specific delivery (toast, flash, PlaySoundW) is
/// the app layer's job; this model only says what is allowed.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    pub key: String,
    pub title: String,
    pub body: String,
    /// `None` only for the settings menu's test notification.
    pub kind: Option<NotifyKind>,
    pub system_sound: bool,
    pub show_toast: bool,
    pub flash: bool,
    pub tone: Option<Sound>,
    pub volume: f32,
}

/// The last interruption for one key: when, and what it was about.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LastNotice {
    pub at: f64,
    pub kind: NotifyKind,
}

/// Per-key cooldown state — the Rust equivalent of `lastNotice` in
/// `src/renderer/notifications.ts`.
///
/// Entries are never pruned: a closed tab reopens under a new id, and an entry
/// that dies with the old id is a few dozen bytes.
#[derive(Debug, Default)]
pub struct NotifyTracker {
    last: HashMap<String, LastNotice>,
}

impl NotifyTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last(&self, key: &str) -> Option<&LastNotice> {
        self.last.get(key)
    }

    /// The decision for `request` against the tracker's remembered state.
    pub fn decide(&self, request: &NotifyRequest) -> Option<NotifyDrop> {
        let wire = request.key.wire_key();
        let last = self.last.get(&wire);
        admit_notice(&NotifyDecision {
            settings: request.settings.clone(),
            kind: request.kind,
            on_screen: request.on_screen,
            last_at: last.map(|last| last.at),
            last_kind: last.map(|last| last.kind),
            now: request.now,
        })
    }

    /// Admit or drop one request. When admitted, records the key's timestamp and
    /// kind and returns the notice the shell should deliver.
    pub fn dispatch(&mut self, request: &NotifyRequest) -> Option<Notice> {
        if self.decide(request).is_some() {
            return None;
        }
        let wire = request.key.wire_key();
        self.last.insert(
            wire.clone(),
            LastNotice {
                at: request.now,
                kind: request.kind,
            },
        );
        let plan = sound_plan(&request.settings);
        let channels = channels(&request.settings);
        Some(Notice {
            key: wire,
            title: request.title.clone(),
            body: request.body.clone(),
            kind: Some(request.kind),
            system_sound: plan.system_sound,
            show_toast: channels.show_toast,
            flash: channels.flash,
            tone: plan.tone,
            volume: plan.volume,
        })
    }

    /// Drop a key's history (e.g. when a tab is explicitly closed); not needed
    /// for normal operation, but keeps the model total for callers that want it.
    pub fn forget(&mut self, key: &AttentionKey) -> Option<LastNotice> {
        self.last.remove(&key.wire_key())
    }

    pub fn clear(&mut self) {
        self.last.clear();
    }
}

/// The settings menu's "Send a test notification": bypasses every gate on
/// purpose and always sends the toast and the tone, never the flash.
pub fn preview_notice(settings: &NotificationSettings) -> Notice {
    let plan = sound_plan(settings);
    Notice {
        key: String::new(),
        title: "MultiTerminals".to_string(),
        body: "Notifications are on. This is what they look like.".to_string(),
        kind: None,
        system_sound: plan.system_sound,
        show_toast: true,
        flash: false,
        tone: plan.tone,
        volume: plan.volume,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision() -> NotifyDecision {
        NotifyDecision {
            settings: NotificationSettings::default(),
            kind: NotifyKind::Done,
            on_screen: false,
            last_at: None,
            last_kind: None,
            now: 1_000_000.0,
        }
    }

    fn request() -> NotifyRequest {
        NotifyRequest {
            kind: NotifyKind::Done,
            key: AttentionKey::session("s_1"),
            title: "Claude".into(),
            body: "Finished".into(),
            on_screen: false,
            settings: NotificationSettings::default(),
            now: 1_000_000.0,
        }
    }

    // ------------------------------------------------------------------ switches

    #[test]
    fn shipped_defaults_let_both_kinds_through() {
        assert_eq!(admit_notice(&decision()), None);
        assert_eq!(
            admit_notice(&NotifyDecision {
                kind: NotifyKind::NeedsInput,
                ..decision()
            }),
            None
        );
    }

    #[test]
    fn enabled_false_closes_both_kinds() {
        let settings = NotificationSettings {
            enabled: false,
            ..NotificationSettings::default()
        };
        assert_eq!(
            admit_notice(&NotifyDecision {
                settings: settings.clone(),
                ..decision()
            }),
            Some(NotifyDrop::Off)
        );
        assert_eq!(
            admit_notice(&NotifyDecision {
                settings,
                kind: NotifyKind::NeedsInput,
                ..decision()
            }),
            Some(NotifyDrop::Off)
        );
    }

    #[test]
    fn master_switch_outranks_per_kind_switches() {
        let settings = NotificationSettings {
            enabled: false,
            task_complete: false,
            needs_input: false,
            ..NotificationSettings::default()
        };
        assert_eq!(
            admit_notice(&NotifyDecision {
                settings,
                ..decision()
            }),
            Some(NotifyDrop::Off)
        );
    }

    #[test]
    fn task_complete_false_silences_done_but_not_needs_input() {
        let settings = NotificationSettings {
            task_complete: false,
            ..NotificationSettings::default()
        };
        assert_eq!(
            admit_notice(&NotifyDecision {
                settings: settings.clone(),
                kind: NotifyKind::Done,
                ..decision()
            }),
            Some(NotifyDrop::KindOff)
        );
        assert_eq!(
            admit_notice(&NotifyDecision {
                settings,
                kind: NotifyKind::NeedsInput,
                ..decision()
            }),
            None
        );
    }

    #[test]
    fn needs_input_false_silences_blocked_agent_but_not_done() {
        let settings = NotificationSettings {
            needs_input: false,
            ..NotificationSettings::default()
        };
        assert_eq!(
            admit_notice(&NotifyDecision {
                settings: settings.clone(),
                kind: NotifyKind::NeedsInput,
                ..decision()
            }),
            Some(NotifyDrop::KindOff)
        );
        assert_eq!(
            admit_notice(&NotifyDecision {
                settings,
                kind: NotifyKind::Done,
                ..decision()
            }),
            None
        );
    }

    #[test]
    fn kind_off_outranks_on_screen() {
        let settings = NotificationSettings {
            task_complete: false,
            ..NotificationSettings::default()
        };
        assert_eq!(
            admit_notice(&NotifyDecision {
                settings,
                on_screen: true,
                ..decision()
            }),
            Some(NotifyDrop::KindOff)
        );
    }

    // ------------------------------------------------------------------ attention

    #[test]
    fn the_tab_you_are_looking_at_does_not_get_a_notification() {
        assert_eq!(
            admit_notice(&NotifyDecision {
                on_screen: true,
                ..decision()
            }),
            Some(NotifyDrop::OnScreen)
        );
        assert_eq!(
            admit_notice(&NotifyDecision {
                kind: NotifyKind::NeedsInput,
                on_screen: true,
                ..decision()
            }),
            Some(NotifyDrop::OnScreen)
        );
    }

    #[test]
    fn on_screen_is_reported_before_cooldown() {
        let now = 1_000_000.0;
        assert_eq!(
            admit_notice(&NotifyDecision {
                on_screen: true,
                last_at: Some(now - 10.0),
                now,
                ..decision()
            }),
            Some(NotifyDrop::OnScreen)
        );
    }

    // ------------------------------------------------------------------ cooldown

    #[test]
    fn repeat_inside_the_window_is_dropped() {
        let now = 1_000_000.0;
        assert_eq!(
            admit_notice(&NotifyDecision {
                last_at: Some(now - (NOTIFY_COOLDOWN_MS - 1.0)),
                now,
                ..decision()
            }),
            Some(NotifyDrop::Cooldown)
        );
    }

    #[test]
    fn the_window_is_exclusive_at_its_edge() {
        let now = 1_000_000.0;
        assert_eq!(
            admit_notice(&NotifyDecision {
                last_at: Some(now - NOTIFY_COOLDOWN_MS),
                now,
                ..decision()
            }),
            None
        );
    }

    #[test]
    fn backwards_clock_is_measured_by_distance_not_sign() {
        let now = 1_000_000.0;
        assert_eq!(
            admit_notice(&NotifyDecision {
                last_at: Some(now + 2_000.0),
                now,
                ..decision()
            }),
            Some(NotifyDrop::Cooldown)
        );
        assert_eq!(
            admit_notice(&NotifyDecision {
                last_at: Some(now + 60.0 * 60.0 * 1000.0),
                now,
                ..decision()
            }),
            None
        );
    }

    // ------------------------------------------------------------------ upgrades

    #[test]
    fn needs_input_right_after_done_gets_through_the_cooldown() {
        let now = 1_000_000.0;
        assert_eq!(
            admit_notice(&NotifyDecision {
                kind: NotifyKind::NeedsInput,
                last_at: Some(now - 800.0),
                last_kind: Some(NotifyKind::Done),
                now,
                ..decision()
            }),
            None
        );
    }

    #[test]
    fn upgrade_goes_one_way_and_only_once() {
        let now = 1_000_000.0;
        assert_eq!(
            admit_notice(&NotifyDecision {
                kind: NotifyKind::Done,
                last_at: Some(now - 800.0),
                last_kind: Some(NotifyKind::Done),
                now,
                ..decision()
            }),
            Some(NotifyDrop::Cooldown)
        );
        assert_eq!(
            admit_notice(&NotifyDecision {
                kind: NotifyKind::NeedsInput,
                last_at: Some(now - 800.0),
                last_kind: Some(NotifyKind::NeedsInput),
                now,
                ..decision()
            }),
            Some(NotifyDrop::Cooldown)
        );
        assert_eq!(
            admit_notice(&NotifyDecision {
                kind: NotifyKind::Done,
                last_at: Some(now - 800.0),
                last_kind: Some(NotifyKind::NeedsInput),
                now,
                ..decision()
            }),
            Some(NotifyDrop::Cooldown)
        );
    }

    #[test]
    fn upgrade_respects_switches_and_screen() {
        let now = 1_000_000.0;
        let settings = NotificationSettings {
            needs_input: false,
            ..NotificationSettings::default()
        };
        assert_eq!(
            admit_notice(&NotifyDecision {
                settings,
                kind: NotifyKind::NeedsInput,
                last_at: Some(now - 800.0),
                last_kind: Some(NotifyKind::Done),
                now,
                ..decision()
            }),
            Some(NotifyDrop::KindOff)
        );
        assert_eq!(
            admit_notice(&NotifyDecision {
                kind: NotifyKind::NeedsInput,
                last_at: Some(now - 800.0),
                last_kind: Some(NotifyKind::Done),
                on_screen: true,
                now,
                ..decision()
            }),
            Some(NotifyDrop::OnScreen)
        );
    }

    // ------------------------------------------------------------------ keys

    #[test]
    fn attention_keys_round_trip_the_wire_convention() {
        assert_eq!(AttentionKey::session("s_abc").wire_key(), "s_abc");
        assert_eq!(AttentionKey::bot("b1").wire_key(), "bot:b1");
        assert_eq!(AttentionKey::item("i1").wire_key(), "item:i1");
        assert_eq!(AttentionKey::parse("s_abc"), AttentionKey::session("s_abc"));
        assert_eq!(AttentionKey::parse("bot:b1"), AttentionKey::bot("b1"));
        assert_eq!(AttentionKey::parse("item:i1"), AttentionKey::item("i1"));
        assert_eq!(AttentionKey::from("bot:x"), AttentionKey::bot("x"));
        assert_eq!(AttentionKey::bot("b1").to_string(), "bot:b1");
    }

    #[test]
    fn attention_key_parse_edge_cases() {
        assert_eq!(AttentionKey::parse(""), AttentionKey::session(""));
        assert_eq!(AttentionKey::parse("bot:"), AttentionKey::bot(""));
        assert_eq!(
            AttentionKey::parse("item:a:b"),
            AttentionKey::item("a:b")
        );
    }

    // ------------------------------------------------------------------ sound

    #[test]
    fn sound_names_round_trip_and_unknown_is_none() {
        for sound in Sound::ALL {
            assert_eq!(Sound::from_name(sound.name()), Some(sound));
        }
        assert_eq!(Sound::from_name("airhorn"), None);
        assert_eq!(Sound::from_name("system"), None);
        assert_eq!(Sound::from_name("mute"), None);
    }

    #[test]
    fn notification_sound_maps_to_bundled_tones_only() {
        assert_eq!(Sound::from_notification_sound(NotificationSound::Ding), Some(Sound::Ding));
        assert_eq!(Sound::from_notification_sound(NotificationSound::Bong), Some(Sound::Bong));
        assert_eq!(Sound::from_notification_sound(NotificationSound::TwoTone), Some(Sound::TwoTone));
        assert_eq!(Sound::from_notification_sound(NotificationSound::System), None);
        assert_eq!(Sound::from_notification_sound(NotificationSound::Mute), None);
    }

    #[test]
    fn embedded_wav_assets_are_present_distinct_and_riff() {
        let ding = Sound::Ding.wav();
        let bong = Sound::Bong.wav();
        let two_tone = Sound::TwoTone.wav();
        for sound in Sound::ALL {
            let bytes = sound.wav();
            assert!(bytes.len() > 44, "{} is too small", sound.asset_name());
            assert_eq!(&bytes[0..4], b"RIFF");
            assert_eq!(&bytes[8..12], b"WAVE");
        }
        assert_ne!(ding, bong);
        assert_ne!(bong, two_tone);
        assert_ne!(ding, two_tone);
        assert_eq!(Sound::Ding.asset_name(), "ding.wav");
        assert_eq!(Sound::TwoTone.asset_name(), "two-tone.wav");
    }

    #[test]
    fn volume_scale_clamps_and_rejects_non_finite() {
        assert_eq!(volume_scale(0.0), 0.0);
        assert_eq!(volume_scale(80.0), 0.8);
        assert_eq!(volume_scale(100.0), 1.0);
        assert_eq!(volume_scale(400.0), 1.0);
        assert_eq!(volume_scale(-10.0), 0.0);
        assert_eq!(volume_scale(f64::NAN), 0.0);
        assert_eq!(volume_scale(f64::INFINITY), 0.0);
    }

    #[test]
    fn sound_plan_maps_system_mute_and_named_tones() {
        let mut settings = NotificationSettings::default();
        let plan = sound_plan(&settings);
        assert_eq!(plan.tone, Some(Sound::Ding));
        assert!(!plan.system_sound);
        assert_eq!(plan.volume, 0.8);

        settings.sound = NotificationSound::System;
        let plan = sound_plan(&settings);
        assert_eq!(plan.tone, None);
        assert!(plan.system_sound);

        settings.sound = NotificationSound::Mute;
        let plan = sound_plan(&settings);
        assert_eq!(plan.tone, None);
        assert!(!plan.system_sound);

        settings.sound = NotificationSound::TwoTone;
        settings.volume = 40.0;
        let plan = sound_plan(&settings);
        assert_eq!(plan.tone, Some(Sound::TwoTone));
        assert_eq!(plan.volume, 0.4);
        assert!(!plan.system_sound);
    }

    #[test]
    fn channels_follow_desktop_and_flash_switches() {
        let mut settings = NotificationSettings::default();
        assert_eq!(
            channels(&settings),
            Channels {
                show_toast: true,
                flash: true
            }
        );
        settings.desktop = false;
        settings.flash_window = false;
        assert_eq!(
            channels(&settings),
            Channels {
                show_toast: false,
                flash: false
            }
        );
    }

    #[test]
    fn sound_options_match_the_settings_menu_order() {
        let labels: Vec<&str> = SOUND_OPTIONS.iter().map(|o| o.label).collect();
        assert_eq!(
            labels,
            ["Windows default", "Ding", "Two-tone", "Bong", "None"]
        );
        assert_eq!(SOUND_OPTIONS[0].sound, NotificationSound::System);
        assert_eq!(SOUND_OPTIONS[4].sound, NotificationSound::Mute);
    }

    // ------------------------------------------------------------------ tracker

    #[test]
    fn tracker_delivers_first_notice_and_records_it() {
        let mut tracker = NotifyTracker::new();
        let req = request();
        let notice = tracker.dispatch(&req).expect("first notice admitted");
        assert_eq!(notice.key, "s_1");
        assert_eq!(notice.kind, Some(NotifyKind::Done));
        assert_eq!(notice.title, "Claude");
        assert_eq!(notice.body, "Finished");
        assert!(notice.show_toast);
        assert!(notice.flash);
        assert_eq!(notice.tone, Some(Sound::Ding));
        assert_eq!(notice.volume, 0.8);
        assert!(!notice.system_sound);
        let last = tracker.last("s_1").unwrap();
        assert_eq!(last.at, req.now);
        assert_eq!(last.kind, NotifyKind::Done);
    }

    #[test]
    fn tracker_dedupes_same_key_inside_the_cooldown() {
        let mut tracker = NotifyTracker::new();
        let mut req = request();
        assert!(tracker.dispatch(&req).is_some());
        req.now += 1_000.0;
        assert_eq!(tracker.decide(&req), Some(NotifyDrop::Cooldown));
        assert!(tracker.dispatch(&req).is_none());
        // The recorded timestamp is not overwritten by a dropped notice.
        assert_eq!(tracker.last("s_1").unwrap().at, 1_000_000.0);
        // At the exclusive edge it is delivered again.
        req.now = 1_000_000.0 + NOTIFY_COOLDOWN_MS;
        assert!(tracker.dispatch(&req).is_some());
        assert_eq!(tracker.last("s_1").unwrap().at, req.now);
    }

    #[test]
    fn tracker_treats_session_bot_and_item_keys_independently() {
        let mut tracker = NotifyTracker::new();
        let mut req = request();
        assert!(tracker.dispatch(&req).is_some());
        req.key = AttentionKey::bot("b1");
        req.now += 100.0;
        let bot = tracker.dispatch(&req).expect("bot key has its own cooldown");
        assert_eq!(bot.key, "bot:b1");
        req.key = AttentionKey::item("i1");
        req.now += 100.0;
        let item = tracker.dispatch(&req).expect("item key has its own cooldown");
        assert_eq!(item.key, "item:i1");
    }

    #[test]
    fn tracker_allows_done_to_needs_input_upgrade_and_then_blocks_repeat() {
        let mut tracker = NotifyTracker::new();
        let mut req = request();
        assert!(tracker.dispatch(&req).is_some());
        req.kind = NotifyKind::NeedsInput;
        req.now += 800.0;
        let upgraded = tracker
            .dispatch(&req)
            .expect("needs-input after done overrides the cooldown");
        assert_eq!(upgraded.kind, Some(NotifyKind::NeedsInput));
        assert_eq!(tracker.last("s_1").unwrap().kind, NotifyKind::NeedsInput);
        req.now += 100.0;
        assert_eq!(tracker.decide(&req), Some(NotifyDrop::Cooldown));
    }

    #[test]
    fn tracker_honors_switches_channels_and_sound_in_the_notice() {
        let mut tracker = NotifyTracker::new();
        let mut req = request();
        req.settings.desktop = false;
        req.settings.flash_window = false;
        req.settings.sound = NotificationSound::System;
        let notice = tracker.dispatch(&req).unwrap();
        assert!(!notice.show_toast);
        assert!(!notice.flash);
        assert!(notice.system_sound);
        assert_eq!(notice.tone, None);
    }

    #[test]
    fn tracker_does_not_record_a_dropped_request() {
        let mut tracker = NotifyTracker::new();
        let mut req = request();
        req.settings.enabled = false;
        assert!(tracker.dispatch(&req).is_none());
        assert!(tracker.last("s_1").is_none());
        req.settings.enabled = true;
        assert!(tracker.dispatch(&req).is_some());
    }

    #[test]
    fn tracker_forget_and_clear_reset_history() {
        let mut tracker = NotifyTracker::new();
        let req = request();
        let key = req.key.clone();
        assert!(tracker.dispatch(&req).is_some());
        assert!(tracker.forget(&key).is_some());
        assert!(tracker.last("s_1").is_none());
        assert!(tracker.dispatch(&req).is_some());
        tracker.clear();
        assert!(tracker.last("s_1").is_none());
    }

    #[test]
    fn preview_bypasses_gates_and_forces_toast_without_flash() {
        let mut settings = NotificationSettings {
            enabled: false,
            desktop: false,
            flash_window: true,
            sound: NotificationSound::Bong,
            ..NotificationSettings::default()
        };
        let notice = preview_notice(&settings);
        assert_eq!(notice.title, "MultiTerminals");
        assert_eq!(
            notice.body,
            "Notifications are on. This is what they look like."
        );
        assert_eq!(notice.key, "");
        assert_eq!(notice.kind, None);
        assert!(notice.show_toast);
        assert!(!notice.flash);
        assert_eq!(notice.tone, Some(Sound::Bong));

        settings.sound = NotificationSound::Mute;
        let muted = preview_notice(&settings);
        assert_eq!(muted.tone, None);
        assert!(!muted.system_sound);
    }

    #[test]
    fn drop_and_kind_strings_match_the_typescript_names() {
        assert_eq!(NotifyDrop::Off.as_str(), "off");
        assert_eq!(NotifyDrop::KindOff.as_str(), "kind-off");
        assert_eq!(NotifyDrop::OnScreen.as_str(), "on-screen");
        assert_eq!(NotifyDrop::Cooldown.as_str(), "cooldown");
        assert_eq!(NotifyKind::Done.as_str(), "done");
        assert_eq!(NotifyKind::NeedsInput.as_str(), "needs-input");
    }

    #[test]
    fn serialized_drop_names_match_the_typescript_names() {
        assert_eq!(serde_json::to_string(&NotifyDrop::KindOff).unwrap(), "\"kind-off\"");
        assert_eq!(serde_json::to_string(&NotifyKind::NeedsInput).unwrap(), "\"needs-input\"");
    }
}

#[cfg(test)]
mod notification_parity_tests {
    use super::*;

    #[test]
    fn system_sound_option_rides_os_sound_and_ignores_volume() {
        let settings = NotificationSettings {
            sound: NotificationSound::System,
            volume: 40.0,
            ..NotificationSettings::default()
        };
        let plan = sound_plan(&settings);
        assert!(plan.system_sound);
        assert_eq!(plan.tone, None);
        assert!((plan.volume - 0.4).abs() < 1e-6);
        let labels: Vec<&str> = SOUND_OPTIONS.iter().map(|o| o.label).collect();
        assert_eq!(labels[0], "Windows default");
        assert!(SOUND_OPTIONS.iter().any(|o| o.sound == NotificationSound::System));
    }

    #[test]
    fn volume_and_mute_plans_are_total() {
        let muted = NotificationSettings {
            sound: NotificationSound::Mute,
            volume: 999.0,
            ..NotificationSettings::default()
        };
        let plan = sound_plan(&muted);
        assert_eq!(plan.tone, None);
        assert!(!plan.system_sound);
        assert_eq!(volume_scale(f64::NAN), 0.0);
        assert_eq!(volume_scale(250.0), 1.0);
        assert_eq!(volume_scale(-10.0), 0.0);
        let ding = sound_plan(&NotificationSettings {
            sound: NotificationSound::Ding,
            volume: 80.0,
            ..NotificationSettings::default()
        });
        assert_eq!(ding.tone, Some(Sound::Ding));
        assert!(!ding.system_sound);
    }
}
