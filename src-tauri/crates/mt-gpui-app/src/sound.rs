//! Notification sounds for the GPUI shell.
//!
//! The three sounds are the WAV counterparts of the renderer's
//! `sounds/{ding,bong,two-tone}.mp3`: 44.1 kHz / 16-bit / mono PCM, each under
//! 300 ms and a few tens of KB. They are compiled in with `include_bytes!` and
//! played through Win32 `PlaySoundW(SND_MEMORY | SND_ASYNC | SND_NODEFAULT)` so
//! the crate needs no audio decoding dependency.
//!
//! `SND_MEMORY | SND_ASYNC` requires the buffer to outlive playback; the
//! `&'static [u8]` slices from `include_bytes!` are static, so that holds.
//! Every failure path is silent: a disabled/muted setting, a headless run, a
//! non-Windows build or a failing `PlaySoundW` all skip playback without
//! panicking or falling back to the system beep (`SND_NODEFAULT`).

pub use mt_gpui_shell::notifications::Sound;

/// The sound switches the shell keeps in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoundConfig {
    /// Master notification-sound switch.
    pub enabled: bool,
    /// Temporary mute (e.g. while the user is presenting); wins over `enabled`.
    pub muted: bool,
}

impl Default for SoundConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            muted: false,
        }
    }
}

impl SoundConfig {
    /// Both switches must allow playback.
    pub fn should_play(&self) -> bool {
        self.enabled && !self.muted
    }
}

/// What happened to one playback request. Callers only use this for status
/// text; none of the variants is an error the UI has to handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayOutcome {
    Played,
    /// Disabled, muted, or running headless.
    Skipped,
    /// `PlaySoundW` failed (or the platform has no PlaySoundW).
    Unavailable,
}

impl PlayOutcome {
    pub fn label(self) -> &'static str {
        match self {
            PlayOutcome::Played => "played",
            PlayOutcome::Skipped => "skipped",
            PlayOutcome::Unavailable => "unavailable",
        }
    }
}

fn headless() -> bool { mt_gpui_shell::window::is_headless() }
/// Play `sound` if the configuration allows it. Never panics and never falls
/// back to the default system beep.
pub fn play(sound: Sound, config: &SoundConfig) -> PlayOutcome {
    if !config.should_play() || headless() {
        return PlayOutcome::Skipped;
    }
    play_bytes(sound.wav())
}


/// Play a shell-selected bundled tone using `mt_gpui_shell::notifications::Sound::wav()`,
/// scaling the 16-bit PCM samples by `volume` (0.0..=1.0).
pub fn play_notice(
    sound: mt_gpui_shell::notifications::Sound,
    volume: f32,
    config: &SoundConfig,
) -> PlayOutcome {
    if !volume.is_finite() || volume <= 0.0 {
        return PlayOutcome::Skipped;
    }
    if !config.should_play() || headless() {
        return PlayOutcome::Skipped;
    }
    let gain = volume.clamp(0.0, 1.0);
    if gain >= 0.999 {
        return play_bytes(sound.wav());
    }
    match scale_wav_pcm(sound.wav(), gain) {
        Some(scaled) => play_owned_bytes(scaled),
        None => play_bytes(sound.wav()),
    }
}

/// Scale every 16-bit signed PCM sample inside a RIFF/WAVE buffer by `volume`
/// (clamped to `0.0..=1.0`), leaving the header intact. Returns `None` if the
/// input is not a valid 16-bit PCM WAV.
pub fn scale_wav_pcm(wav: &[u8], volume: f32) -> Option<Vec<u8>> {
    let info = inspect_wav(wav)?;
    if info.bits_per_sample != 16 || !volume.is_finite() {
        return None;
    }
    let gain = volume.clamp(0.0, 1.0);
    let mut out = wav.to_vec();
    let mut pos = 12usize;
    while pos + 8 <= out.len() {
        let id = &out[pos..pos + 4];
        let size = u32::from_le_bytes(out[pos + 4..pos + 8].try_into().ok()?) as usize;
        let data_start = pos + 8;
        let data_end = data_start.saturating_add(size).min(out.len());
        if id == b"data" {
            let mut cursor = data_start;
            while cursor + 2 <= data_end {
                let sample = i16::from_le_bytes([out[cursor], out[cursor + 1]]);
                let scaled = (sample as f32 * gain)
                    .round()
                    .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
                let bytes = scaled.to_le_bytes();
                out[cursor] = bytes[0];
                out[cursor + 1] = bytes[1];
                cursor += 2;
            }
            return Some(out);
        }
        let step = 8usize.saturating_add(size).saturating_add(size & 1);
        pos = pos.checked_add(step)?;
    }
    None
}

/// Ask Windows for its own notification sound when the `system` tone is chosen
/// and no toast is carrying it.
pub fn play_system_default() -> PlayOutcome {
    if headless() {
        return PlayOutcome::Skipped;
    }
    system_beep()
}

#[cfg(windows)]
fn system_beep() -> PlayOutcome {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};

    // "SystemAsterisk" as a NUL-terminated UTF-16 alias (PlaySoundW with SND_ALIAS).
    const SYSTEM_ASTERISK: [u16; 15] = [
        83, 121, 115, 116, 101, 109, 65, 115, 116, 101, 114, 105, 115, 107, 0,
    ];
    let ok = unsafe {
        PlaySoundW(
            SYSTEM_ASTERISK.as_ptr(),
            std::ptr::null_mut(),
            SND_ALIAS | SND_ASYNC | SND_NODEFAULT,
        )
    };
    if ok != 0 {
        PlayOutcome::Played
    } else {
        PlayOutcome::Unavailable
    }
}

#[cfg(not(windows))]
fn system_beep() -> PlayOutcome {
    PlayOutcome::Unavailable
}
#[cfg(windows)]
fn play_bytes(wav: &'static [u8]) -> PlayOutcome {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

    // `PlaySoundW` takes `PCWSTR`; with `SND_MEMORY` the pointer is really the
    // in-memory WAV image. The static slice keeps that address valid for the
    // whole async playback.
    let ok = unsafe {
        PlaySoundW(
            wav.as_ptr() as *const u16,
            std::ptr::null_mut(),
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
    };
    if ok != 0 {
        PlayOutcome::Played
    } else {
        PlayOutcome::Unavailable
    }
}

#[cfg(windows)]
fn play_owned_bytes(wav: Vec<u8>) -> PlayOutcome {
    use std::sync::{Mutex, OnceLock};
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

    static ACTIVE_WAV: OnceLock<Mutex<Option<Vec<u8>>>> = OnceLock::new();
    let slot = ACTIVE_WAV.get_or_init(|| Mutex::new(None));
    use mt_core::lock::LockOrRecover as _;
    let mut guard = slot.lock_or_recover();
    // Stop any in-flight SND_ASYNC playback before replacing the owned buffer
    // so PlaySoundW never reads freed memory.
    unsafe {
        PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
    }
    *guard = Some(wav);
    let ptr = guard.as_ref().map(|buf| buf.as_ptr() as *const u16).unwrap_or(std::ptr::null());
    let ok = unsafe {
        PlaySoundW(
            ptr,
            std::ptr::null_mut(),
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
    };
    if ok != 0 {
        PlayOutcome::Played
    } else {
        PlayOutcome::Unavailable
    }
}

#[cfg(not(windows))]
fn play_owned_bytes(_wav: Vec<u8>) -> PlayOutcome {
    PlayOutcome::Unavailable
}

#[cfg(not(windows))]
fn play_bytes(_wav: &'static [u8]) -> PlayOutcome {
    PlayOutcome::Unavailable
}

/// Minimal RIFF/PCM description used by the unit tests (and by anything that
/// wants to validate an embedded asset before playing it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavInfo {
    pub channels: u16,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub data_len: u32,
    pub duration_ms: u32,
}

/// Parse the canonical 44-byte RIFF/WAVE header the embedded assets use.
/// Returns `None` for anything that is not a little-endian PCM WAV.
pub fn inspect_wav(bytes: &[u8]) -> Option<WavInfo> {
    if bytes.len() < 44 {
        return None;
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    if &bytes[12..16] != b"fmt " {
        return None;
    }
    let riff_size = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    if riff_size as usize + 8 > bytes.len() {
        return None;
    }
    let fmt_size = u32::from_le_bytes(bytes[16..20].try_into().ok()?);
    if fmt_size != 16 {
        return None;
    }
    let format_tag = u16::from_le_bytes(bytes[20..22].try_into().ok()?);
    if format_tag != 1 {
        return None;
    }
    let channels = u16::from_le_bytes(bytes[22..24].try_into().ok()?);
    let sample_rate = u32::from_le_bytes(bytes[24..28].try_into().ok()?);
    let byte_rate = u32::from_le_bytes(bytes[28..32].try_into().ok()?);
    let block_align = u16::from_le_bytes(bytes[32..34].try_into().ok()?);
    let bits_per_sample = u16::from_le_bytes(bytes[34..36].try_into().ok()?);
    if &bytes[36..40] != b"data" {
        return None;
    }
    let data_len = u32::from_le_bytes(bytes[40..44].try_into().ok()?);
    if 44 + data_len as usize > bytes.len() {
        return None;
    }
    if channels == 0 || bits_per_sample == 0 || bits_per_sample % 8 != 0 {
        return None;
    }
    let expected_align = channels * (bits_per_sample / 8);
    if block_align != expected_align || byte_rate != sample_rate * expected_align as u32 {
        return None;
    }
    let frame_bytes = block_align as u64;
    let frames = data_len as u64 / frame_bytes;
    let duration_ms = (frames * 1000 / sample_rate as u64) as u32;
    Some(WavInfo {
        channels,
        sample_rate,
        bits_per_sample,
        data_len,
        duration_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_embedded_wavs_are_44k_16bit_mono_pcm() {
        for sound in Sound::ALL {
            let bytes = sound.wav();
            let info = inspect_wav(bytes)
                .unwrap_or_else(|| panic!("{} is not a valid PCM WAV", sound.name()));
            assert_eq!(info.channels, 1, "{}", sound.name());
            assert_eq!(info.sample_rate, 44_100, "{}", sound.name());
            assert_eq!(info.bits_per_sample, 16, "{}", sound.name());
            // The header's RIFF size must cover the entire file, and the data
            // chunk must be exactly header + payload with no trailing slack.
            let riff_size = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
            assert_eq!(riff_size as usize + 8, bytes.len(), "{}", sound.name());
            assert_eq!(info.data_len as usize + 44, bytes.len(), "{}", sound.name());
            assert_eq!(info.data_len % 2, 0, "16-bit mono frames are 2 bytes");
        }
    }

    #[test]
    fn every_sound_is_short_enough_and_non_empty() {
        for sound in Sound::ALL {
            let info = inspect_wav(sound.wav()).unwrap();
            assert!(info.duration_ms > 0, "{} is empty", sound.name());
            assert!(
                info.duration_ms < 300,
                "{} lasts {} ms (must stay under 300 ms)",
                sound.name(),
                info.duration_ms
            );
            assert!(
                sound.wav().len() < 32 * 1024,
                "{} is too large to inline: {} bytes",
                sound.name(),
                sound.wav().len()
            );
        }
    }

    #[test]
    fn wav_assets_are_distinct_and_names_round_trip() {
        let ding = Sound::Ding.wav();
        let bong = Sound::Bong.wav();
        let two_tone = Sound::TwoTone.wav();
        assert_ne!(ding, bong);
        assert_ne!(bong, two_tone);
        assert_ne!(ding, two_tone);
        for sound in Sound::ALL {
            assert_eq!(Sound::from_name(sound.name()), Some(sound));
        }
        assert_eq!(Sound::from_name("airhorn"), None);
    }

    #[test]
    fn inspect_wav_rejects_truncated_and_non_wav_bytes() {
        assert_eq!(inspect_wav(b""), None);
        assert_eq!(inspect_wav(b"not a wav file at all"), None);
        let ding = Sound::Ding.wav();
        assert_eq!(inspect_wav(&ding[..40]), None);
        assert_eq!(inspect_wav(&ding[..ding.len() - 1]), None);
        let mut corrupted = ding.to_vec();
        corrupted[8..12].copy_from_slice(b"AVI ");
        assert_eq!(inspect_wav(&corrupted), None);
    }

    #[test]
    fn disabled_or_muted_config_skips_playback() {
        let off = SoundConfig {
            enabled: false,
            muted: false,
        };
        let muted = SoundConfig {
            enabled: true,
            muted: true,
        };
        assert!(!off.should_play());
        assert!(!muted.should_play());
        assert_eq!(play(Sound::Ding, &off), PlayOutcome::Skipped);
        assert_eq!(play(Sound::Bong, &muted), PlayOutcome::Skipped);
        assert_eq!(PlayOutcome::Skipped.label(), "skipped");
    }

    #[test]
    fn play_notice_respects_volume_gate_and_config() {
        use mt_gpui_shell::notifications::Sound as ShellSound;
        let off = SoundConfig {
            enabled: false,
            muted: false,
        };
        let on = SoundConfig::default();
        assert_eq!(play_notice(ShellSound::Ding, 0.8, &off), PlayOutcome::Skipped);
        assert_eq!(play_notice(ShellSound::Ding, 0.0, &on), PlayOutcome::Skipped);
        assert_eq!(play_notice(ShellSound::Ding, f32::NAN, &on), PlayOutcome::Skipped);
        assert_eq!(play_notice(ShellSound::TwoTone, -0.5, &on), PlayOutcome::Skipped);
    }

    #[test]
    fn default_config_is_enabled_and_unmuted() {
        let cfg = SoundConfig::default();
        assert!(cfg.enabled);
        assert!(!cfg.muted);
        assert!(cfg.should_play());
    }

    #[test]
    fn scale_wav_pcm_scales_samples_and_keeps_header() {
        // P1-16 regression: notification volume slider actually scales 16-bit PCM.
        let raw = Sound::Ding.wav();
        let scaled = scale_wav_pcm(raw, 0.25).expect("valid 16-bit PCM wav");
        assert_eq!(scaled.len(), raw.len());
        assert_eq!(&scaled[0..44], &raw[0..44], "RIFF header unchanged");
        let mut peak_raw = 0i32;
        let mut peak_scaled = 0i32;
        let mut pos = 44;
        while pos + 2 <= raw.len() {
            let r = i16::from_le_bytes([raw[pos], raw[pos + 1]]) as i32;
            let s = i16::from_le_bytes([scaled[pos], scaled[pos + 1]]) as i32;
            peak_raw = peak_raw.max(r.abs());
            peak_scaled = peak_scaled.max(s.abs());
            pos += 2;
        }
        assert!(peak_raw > 1000, "ding.wav has non-trivial signal");
        let ratio = peak_scaled as f32 / peak_raw as f32;
        assert!(
            (ratio - 0.25).abs() < 0.02,
            "expected ~0.25 amplitude ratio, got {ratio} ({peak_scaled}/{peak_raw})"
        );
        let zeroed = scale_wav_pcm(raw, 0.0).expect("zero scale");
        assert!(zeroed[44..].iter().all(|&b| b == 0));
    }
}
