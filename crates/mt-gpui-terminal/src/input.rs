//! Key and paste encoding for the PTY.
//!
//! Pure semantics live here so they can be unit-tested without GPUI; the
//! `Keystroke` bridge at the bottom is the only GPUI-aware part. Mappings follow
//! xterm / `src/renderer/term.ts`:
//!
//! - Ctrl+A..Z -> 0x01..0x1A, Alt prefixes ESC;
//! - arrows/Home/End use `ESC O x` in DECCKM (application cursor mode) and
//!   `ESC [ x` otherwise;
//! - Shift+Enter emits `ESC CR` (the newline chord agent CLIs read);
//! - bracketed paste wraps the payload in `ESC [ 200 ~ ... ESC [ 201 ~`.

use alacritty_terminal::term::TermMode;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyModifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub meta: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    /// F1..=F12.
    F(u8),
}

/// Terminal modes that affect how keys are encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputModes {
    pub application_cursor: bool,
    pub bracketed_paste: bool,
    pub application_keypad: bool,
    /// Shift+Enter sends `ESC CR` (agent newline). Plain shells can turn this off
    /// to keep Shift+Enter == Enter, mirroring `term.ts`'s agent-tab rule.
    pub shift_enter_newline: bool,
}

impl Default for InputModes {
    fn default() -> Self {
        Self {
            application_cursor: false,
            bracketed_paste: false,
            application_keypad: false,
            shift_enter_newline: true,
        }
    }
}

impl InputModes {
    pub fn from_term_mode(mode: TermMode) -> Self {
        Self {
            application_cursor: mode.contains(TermMode::APP_CURSOR),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            application_keypad: mode.contains(TermMode::APP_KEYPAD),
            shift_enter_newline: true,
        }
    }
}

/// xterm modifier parameter: 1 + Shift(1) + Alt(2) + Ctrl(4).
fn modifier_param(mods: KeyModifiers) -> u8 {
    let mut param = 1;
    if mods.shift {
        param += 1;
    }
    if mods.alt {
        param += 2;
    }
    if mods.control {
        param += 4;
    }
    param
}

fn ctrl_byte(ch: char) -> Option<u8> {
    let upper = ch.to_ascii_uppercase();
    match upper {
        'A'..='Z' => Some((upper as u8) - b'A' + 1),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' => Some(0x1e),
        '_' => Some(0x1f),
        '@' | ' ' => Some(0x00),
        _ => None,
    }
}

/// Encode a key press into the bytes written to the PTY.
///
/// Returns `None` when the chord is not a terminal key we know how to send.
pub fn encode_key(key: Key, mods: KeyModifiers, modes: InputModes) -> Option<Vec<u8>> {
    match key {
        Key::Char(ch) => {
            if mods.control {
                let byte = ctrl_byte(ch)?;
                let mut out = Vec::with_capacity(2);
                if mods.alt {
                    out.push(0x1b);
                }
                out.push(byte);
                return Some(out);
            }
            if mods.meta {
                return None;
            }
            let mut out = Vec::with_capacity(4);
            if mods.alt {
                out.push(0x1b);
            }
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            Some(out)
        }

        Key::Enter => {
            let bytes: &[u8] = if mods.alt || (mods.shift && modes.shift_enter_newline) {
                b"\x1b\r"
            } else if mods.control {
                b"\n"
            } else {
                b"\r"
            };
            Some(bytes.to_vec())
        }

        Key::Tab => {
            if mods.shift {
                Some(b"\x1b[Z".to_vec())
            } else if mods.alt {
                Some(b"\x1b\t".to_vec())
            } else {
                Some(b"\t".to_vec())
            }
        }

        Key::Backspace => {
            let byte = if mods.control { 0x08 } else { 0x7f };
            let mut out = Vec::with_capacity(2);
            if mods.alt {
                out.push(0x1b);
            }
            out.push(byte);
            Some(out)
        }

        Key::Escape => Some(vec![0x1b]),

        Key::Up | Key::Down | Key::Left | Key::Right | Key::Home | Key::End => {
            let final_byte = match key {
                Key::Up => 'A',
                Key::Down => 'B',
                Key::Right => 'C',
                Key::Left => 'D',
                Key::Home => 'H',
                Key::End => 'F',
                _ => unreachable!(),
            };
            let param = modifier_param(mods);
            let seq = if param > 1 {
                format!("\x1b[1;{param}{final_byte}")
            } else if modes.application_cursor {
                format!("\x1bO{final_byte}")
            } else {
                format!("\x1b[{final_byte}")
            };
            Some(seq.into_bytes())
        }

        Key::PageUp | Key::PageDown | Key::Insert | Key::Delete => {
            let number = match key {
                Key::Insert => 2,
                Key::Delete => 3,
                Key::PageUp => 5,
                Key::PageDown => 6,
                _ => unreachable!(),
            };
            let param = modifier_param(mods);
            let seq = if param > 1 {
                format!("\x1b[{number};{param}~")
            } else {
                format!("\x1b[{number}~")
            };
            Some(seq.into_bytes())
        }

        Key::F(n) if (1..=12).contains(&n) => {
            let param = modifier_param(mods);
            let seq = match n {
                1..=4 => {
                    let final_byte = match n {
                        1 => 'P',
                        2 => 'Q',
                        3 => 'R',
                        4 => 'S',
                        _ => unreachable!(),
                    };
                    if param > 1 {
                        format!("\x1b[1;{param}{final_byte}")
                    } else {
                        format!("\x1bO{final_byte}")
                    }
                }
                5..=12 => {
                    let number = match n {
                        5 => 15,
                        6 => 17,
                        7 => 18,
                        8 => 19,
                        9 => 20,
                        10 => 21,
                        11 => 23,
                        12 => 24,
                        _ => unreachable!(),
                    };
                    if param > 1 {
                        format!("\x1b[{number};{param}~")
                    } else {
                        format!("\x1b[{number}~")
                    }
                }
                _ => unreachable!(),
            };
            Some(seq.into_bytes())
        }

        Key::F(_) => None,
    }
}

/// Normalise line endings (CRLF / LF -> CR) and wrap in bracketed-paste markers
/// when the child enabled DEC mode 2004.
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    let mut normalized = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            // Inside bracketed paste an embedded ESC could close `ESC[201~` early or
            // emit arbitrary CSI sequences; never forward one inside the wrapper.
            '\x1b' if bracketed => {}
            '\r' => {
                normalized.push('\r');
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
            }
            '\n' => normalized.push('\r'),
            other => normalized.push(other),
        }
    }
    if bracketed {
        let mut out = Vec::with_capacity(normalized.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(normalized.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        normalized.into_bytes()
    }
}

/// Convert a GPUI keystroke into the pure key/modifier pair.
///
/// Control/Alt chords use the printed ASCII key (`key`), so layout-dependent
/// `key_char` values cannot swallow Ctrl+C. Plain typing prefers `key_char`
/// (e.g. IME/layout characters, shifted punctuation).
pub fn keystroke_to_key(
    keystroke: &gpui::Keystroke,
    prefer_character_input: bool,
) -> Option<(Key, KeyModifiers)> {
    let m = keystroke.modifiers;
    let mods = KeyModifiers {
        shift: m.shift,
        control: m.control,
        alt: m.alt,
        meta: m.platform,
    };

    let key = keystroke.key.as_str();
    let named = match key {
        "enter" | "return" => Some(Key::Enter),
        "tab" => Some(Key::Tab),
        "backspace" => Some(Key::Backspace),
        "escape" | "esc" => Some(Key::Escape),
        "up" => Some(Key::Up),
        "down" => Some(Key::Down),
        "left" => Some(Key::Left),
        "right" => Some(Key::Right),
        "home" => Some(Key::Home),
        "end" => Some(Key::End),
        "pageup" | "page_up" => Some(Key::PageUp),
        "pagedown" | "page_down" => Some(Key::PageDown),
        "insert" => Some(Key::Insert),
        "delete" => Some(Key::Delete),
        "f1" => Some(Key::F(1)),
        "f2" => Some(Key::F(2)),
        "f3" => Some(Key::F(3)),
        "f4" => Some(Key::F(4)),
        "f5" => Some(Key::F(5)),
        "f6" => Some(Key::F(6)),
        "f7" => Some(Key::F(7)),
        "f8" => Some(Key::F(8)),
        "f9" => Some(Key::F(9)),
        "f10" => Some(Key::F(10)),
        "f11" => Some(Key::F(11)),
        "f12" => Some(Key::F(12)),
        _ => None,
    };
    if let Some(k) = named {
        return Some((k, mods));
    }

    // AltGr on Windows arrives as Ctrl+Alt with prefer_character_input set (and a
    // printable key_char). Prefer the character over a Ctrl chord.
    if prefer_character_input {
        if let Some(ch) = keystroke.key_char.as_deref().and_then(|s| s.chars().next()) {
            return Some((
                Key::Char(ch),
                KeyModifiers {
                    control: false,
                    alt: false,
                    meta: false,
                    shift: false,
                },
            ));
        }
    }

    let mut key_chars = key.chars();
    if let (Some(c), None) = (key_chars.next(), key_chars.next()) {
        if c.is_ascii() {
            if mods.control || mods.alt || mods.meta {
                return Some((Key::Char(c.to_ascii_lowercase()), mods));
            }
            if let Some(ch) = keystroke.key_char.as_deref().and_then(|s| s.chars().next()) {
                return Some((Key::Char(ch), mods));
            }
            let ch = if mods.shift && c.is_ascii_lowercase() {
                c.to_ascii_uppercase()
            } else {
                c
            };
            return Some((Key::Char(ch), mods));
        }
    }

    // Non-ASCII layout characters / IME commits may only be present in key_char.
    if let Some(ch) = keystroke.key_char.as_deref().and_then(|s| s.chars().next()) {
        return Some((Key::Char(ch), mods));
    }
    None
}
// ---------------------------------------------------------------------------
// Mouse reporting and focus reporting (DECSET 1000/1002/1003/1006/1005/1004)
// ---------------------------------------------------------------------------

/// Mouse/scroll reporting mode derived from the terminal's DEC private modes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseMode {
    /// 1000: report button presses/releases.
    pub clicks: bool,
    /// 1002: report drag motion while a button is held.
    pub drag: bool,
    /// 1003: report all motion.
    pub motion: bool,
    /// 1006: SGR extended coordinates (`CSI < b ; x ; y M/m`).
    pub sgr: bool,
    /// 1005: UTF-8 coordinates.
    pub utf8: bool,
    /// 1004: report focus in/out (`CSI I` / `CSI O`).
    pub focus: bool,
    /// 1007: alternate scroll (wheel sends arrows in the alternate screen).
    pub alternate_scroll: bool,
}

impl MouseMode {
    pub fn from_term_mode(mode: TermMode) -> Self {
        Self {
            clicks: mode.contains(TermMode::MOUSE_REPORT_CLICK),
            drag: mode.contains(TermMode::MOUSE_DRAG),
            motion: mode.contains(TermMode::MOUSE_MOTION),
            sgr: mode.contains(TermMode::SGR_MOUSE),
            utf8: mode.contains(TermMode::UTF8_MOUSE),
            focus: mode.contains(TermMode::FOCUS_IN_OUT),
            alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
        }
    }

    /// Any mouse reporting enabled (the program asked for mouse events).
    pub fn reports_mouse(&self) -> bool {
        self.clicks || self.drag || self.motion
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseEventKind {
    Press,
    Release,
    Move,
    Drag,
}

/// Encode a mouse report for a 0-based cell position. Returns `None` when the
/// current mode does not report that event (e.g. motion with only 1000, or
/// release in normal tracking without a held button).
pub fn encode_mouse_event(
    kind: MouseEventKind,
    button: Option<MouseButton>,
    col0: usize,
    row0: usize,
    mods: KeyModifiers,
    mode: MouseMode,
) -> Option<Vec<u8>> {
    if !mode.reports_mouse() {
        return None;
    }
    match kind {
        MouseEventKind::Move if !mode.motion => return None,
        MouseEventKind::Drag if !(mode.drag || mode.motion) => return None,
        _ => {}
    }
    // xterm cell coordinates are 1-based; clamp to the 223 max of the legacy
    // encoding (SGR has no such limit but xterm still uses the same base).
    let mut x = col0.saturating_add(1).min(223);
    let mut y = row0.saturating_add(1).min(223);
    let mut cb: u32 = match button {
        None => 3, // release / no button
        Some(MouseButton::Left) => 0,
        Some(MouseButton::Middle) => 1,
        Some(MouseButton::Right) => 2,
        Some(MouseButton::WheelUp) => 64,
        Some(MouseButton::WheelDown) => 65,
    };
    // Motion reports add 32; wheel is never a motion.
    if matches!(kind, MouseEventKind::Move | MouseEventKind::Drag) {
        cb += 32;
    }
    if mods.shift {
        cb += 4;
    }
    if mods.alt {
        cb += 8;
    }
    if mods.control {
        cb += 16;
    }
    let is_wheel = matches!(
        button,
        Some(MouseButton::WheelUp) | Some(MouseButton::WheelDown)
    );
    if mode.sgr {
        let final_byte = if kind == MouseEventKind::Release && !is_wheel {
            'm'
        } else {
            'M'
        };
        return Some(format!("\x1b[<{cb};{x};{y}{final_byte}").into_bytes());
    }
    if mode.utf8 {
        let mut out = Vec::with_capacity(8);
        out.extend_from_slice(b"\x1b[M");
        out.push(32 + cb.min(223) as u8);
        push_utf8_coord(&mut out, x);
        push_utf8_coord(&mut out, y);
        x = 0;
        y = 0;
        let _ = (x, y);
        return Some(out);
    }
    // Normal X10 encoding: release reports code 3 (cb already 3 for None).
    if kind == MouseEventKind::Release && !is_wheel {
        cb = (cb & !3) | 3;
    }
    if x > 223 || y > 223 {
        return None;
    }
    Some(vec![
        0x1b,
        b'[',
        b'M',
        (32 + cb) as u8,
        (32 + x) as u8,
        (32 + y) as u8,
    ])
}

fn push_utf8_coord(out: &mut Vec<u8>, coord: usize) {
    let c = 32 + coord;
    if let Some(ch) = char::from_u32(c as u32) {
        let mut buf = [0u8; 4];
        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
    } else {
        out.push(b'?');
    }
}

/// Focus in/out reporting (DECSET 1004): `CSI I` on focus, `CSI O` on blur.
pub fn encode_focus_report(focused: bool, mode: MouseMode) -> Option<Vec<u8>> {
    if !mode.focus {
        return None;
    }
    Some(if focused {
        b"\x1b[I".to_vec()
    } else {
        b"\x1b[O".to_vec()
    })
}

/// Scroll in the alternate screen with alternate-scroll mode: wheel up/down
/// becomes Up/Down arrows (DECCKM-aware), matching xterm.
pub fn encode_alternate_scroll(up: bool, count: usize, modes: InputModes) -> Vec<u8> {
    let key = if up { Key::Up } else { Key::Down };
    let mut out = Vec::new();
    if let Some(bytes) = encode_key(key, KeyModifiers::default(), modes) {
        for _ in 0..count {
            out.extend_from_slice(&bytes);
        }
    }
    out
}


#[cfg(test)]
mod tests {
    use super::*;

    fn key(k: Key) -> Vec<u8> {
        encode_key(k, KeyModifiers::default(), InputModes::default()).unwrap()
    }

    fn with(mods: KeyModifiers, modes: InputModes, k: Key) -> Vec<u8> {
        encode_key(k, mods, modes).unwrap()
    }

    fn ctrl() -> KeyModifiers {
        KeyModifiers {
            control: true,
            ..Default::default()
        }
    }

    fn alt() -> KeyModifiers {
        KeyModifiers {
            alt: true,
            ..Default::default()
        }
    }

    #[test]
    fn ctrl_letters_map_to_control_bytes() {
        assert_eq!(key(Key::Char('a')), b"a".to_vec());
        assert_eq!(with(ctrl(), InputModes::default(), Key::Char('a')), vec![0x01]);
        assert_eq!(with(ctrl(), InputModes::default(), Key::Char('A')), vec![0x01]);
        assert_eq!(with(ctrl(), InputModes::default(), Key::Char('c')), vec![0x03]);
        assert_eq!(with(ctrl(), InputModes::default(), Key::Char('z')), vec![0x1a]);
        assert_eq!(with(ctrl(), InputModes::default(), Key::Char('[')), vec![0x1b]);
    }

    #[test]
    fn alt_prefixes_escape() {
        assert_eq!(with(alt(), InputModes::default(), Key::Char('x')), b"\x1bx".to_vec());
        assert_eq!(
            with(alt(), InputModes::default(), Key::Char('b')),
            b"\x1bb".to_vec()
        );
        assert_eq!(
            with(
                KeyModifiers {
                    control: true,
                    alt: true,
                    ..Default::default()
                },
                InputModes::default(),
                Key::Char('c')
            ),
            vec![0x1b, 0x03]
        );
    }

    #[test]
    fn basic_control_keys() {
        assert_eq!(key(Key::Enter), b"\r".to_vec());
        assert_eq!(key(Key::Tab), b"\t".to_vec());
        assert_eq!(key(Key::Backspace), vec![0x7f]);
        assert_eq!(key(Key::Escape), vec![0x1b]);
        assert_eq!(
            with(
                KeyModifiers {
                    shift: true,
                    ..Default::default()
                },
                InputModes::default(),
                Key::Tab
            ),
            b"\x1b[Z".to_vec()
        );
        assert_eq!(
            with(
                KeyModifiers {
                    control: true,
                    ..Default::default()
                },
                InputModes::default(),
                Key::Backspace
            ),
            vec![0x08]
        );
    }

    #[test]
    fn shift_enter_is_esc_cr() {
        let shift = KeyModifiers {
            shift: true,
            ..Default::default()
        };
        assert_eq!(with(shift, InputModes::default(), Key::Enter), b"\x1b\r".to_vec());
        let modes = InputModes {
            shift_enter_newline: false,
            ..InputModes::default()
        };
        assert_eq!(with(shift, modes, Key::Enter), b"\r".to_vec());
    }

    #[test]
    fn arrows_switch_between_normal_and_application_cursor_mode() {
        assert_eq!(key(Key::Up), b"\x1b[A".to_vec());
        assert_eq!(key(Key::Down), b"\x1b[B".to_vec());
        assert_eq!(key(Key::Right), b"\x1b[C".to_vec());
        assert_eq!(key(Key::Left), b"\x1b[D".to_vec());
        assert_eq!(key(Key::Home), b"\x1b[H".to_vec());
        assert_eq!(key(Key::End), b"\x1b[F".to_vec());

        let app = InputModes {
            application_cursor: true,
            ..Default::default()
        };
        assert_eq!(with(KeyModifiers::default(), app, Key::Up), b"\x1bOA".to_vec());
        assert_eq!(with(KeyModifiers::default(), app, Key::Down), b"\x1bOB".to_vec());
        assert_eq!(with(KeyModifiers::default(), app, Key::Left), b"\x1bOD".to_vec());
        assert_eq!(with(KeyModifiers::default(), app, Key::Right), b"\x1bOC".to_vec());
        assert_eq!(with(KeyModifiers::default(), app, Key::Home), b"\x1bOH".to_vec());
        assert_eq!(with(KeyModifiers::default(), app, Key::End), b"\x1bOF".to_vec());
    }

    #[test]
    fn modified_arrows_use_csi_modifier_param() {
        let ctrl_up = KeyModifiers {
            control: true,
            ..Default::default()
        };
        assert_eq!(with(ctrl_up, InputModes::default(), Key::Up), b"\x1b[1;5A".to_vec());
        let shift_left = KeyModifiers {
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            with(shift_left, InputModes::default(), Key::Left),
            b"\x1b[1;2D".to_vec()
        );
    }

    #[test]
    fn navigation_and_function_keys() {
        assert_eq!(key(Key::PageUp), b"\x1b[5~".to_vec());
        assert_eq!(key(Key::PageDown), b"\x1b[6~".to_vec());
        assert_eq!(key(Key::Insert), b"\x1b[2~".to_vec());
        assert_eq!(key(Key::Delete), b"\x1b[3~".to_vec());

        assert_eq!(key(Key::F(1)), b"\x1bOP".to_vec());
        assert_eq!(key(Key::F(5)), b"\x1b[15~".to_vec());
        assert_eq!(key(Key::F(12)), b"\x1b[24~".to_vec());

        let ctrl = KeyModifiers {
            control: true,
            ..Default::default()
        };
        assert_eq!(with(ctrl, InputModes::default(), Key::F(5)), b"\x1b[15;5~".to_vec());
        assert_eq!(with(ctrl, InputModes::default(), Key::Delete), b"\x1b[3;5~".to_vec());
        assert_eq!(with(ctrl, InputModes::default(), Key::F(1)), b"\x1b[1;5P".to_vec());
    }

    #[test]
    fn bracketed_paste_wraps_payload_and_normalizes_newlines() {
        assert_eq!(encode_paste("echo hi", false), b"echo hi".to_vec());
        assert_eq!(
            encode_paste("echo hi", true),
            b"\x1b[200~echo hi\x1b[201~".to_vec()
        );
        assert_eq!(
            encode_paste("a\nb\r\nc", true),
            b"\x1b[200~a\rb\rc\x1b[201~".to_vec()
        );
        assert_eq!(encode_paste("a\nb", false), b"a\rb".to_vec());
    }

    #[test]
    fn bracketed_paste_strips_embedded_esc_but_non_bracketed_keeps_it() {
        let hostile = "x\x1b[201~\necho PWNED\n\x1b[200~y";
        let out = encode_paste(hostile, true);
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.starts_with("\x1b[200~"), "{text:?}");
        assert!(text.ends_with("\x1b[201~"), "{text:?}");
        assert_eq!(text.matches("\x1b[200~").count(), 1);
        assert_eq!(text.matches("\x1b[201~").count(), 1);
        assert_eq!(text.bytes().filter(|&b| b == 0x1b).count(), 2);

        // Raw (non-bracketed) paste keeps legacy control forwarding untouched.
        assert_eq!(encode_paste("a\x1bb", false), b"a\x1bb".to_vec());
    }

    #[test]
    fn unicode_char_is_encoded_as_utf8() {
        assert_eq!(key(Key::Char('你')), "你".as_bytes().to_vec());
        assert_eq!(key(Key::Char('😀')), "😀".as_bytes().to_vec());
    }

    #[test]
    fn input_modes_track_decckm_and_bracketed_paste() {
        let modes = InputModes::from_term_mode(
            TermMode::APP_CURSOR | TermMode::BRACKETED_PASTE | TermMode::APP_KEYPAD,
        );
        assert!(modes.application_cursor);
        assert!(modes.bracketed_paste);
        assert!(modes.application_keypad);
        assert!(modes.shift_enter_newline);

        let plain = InputModes::from_term_mode(TermMode::empty());
        assert!(!plain.application_cursor);
        assert!(!plain.bracketed_paste);
    }

    fn mouse_mode(sgr: bool) -> MouseMode {
        MouseMode {
            clicks: true,
            sgr,
            ..Default::default()
        }
    }

    #[test]
    fn sgr_mouse_press_release_and_modifiers() {
        let modes = mouse_mode(true);
        let no_mods = KeyModifiers::default();
        assert_eq!(
            encode_mouse_event(
                MouseEventKind::Press,
                Some(MouseButton::Left),
                0,
                0,
                no_mods,
                modes
            ),
            Some(b"\x1b[<0;1;1M".to_vec())
        );
        assert_eq!(
            encode_mouse_event(
                MouseEventKind::Release,
                Some(MouseButton::Left),
                9,
                4,
                no_mods,
                modes
            ),
            Some(b"\x1b[<0;10;5m".to_vec())
        );
        let ctrl_shift = KeyModifiers {
            control: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            encode_mouse_event(
                MouseEventKind::Press,
                Some(MouseButton::Right),
                2,
                3,
                ctrl_shift,
                modes
            ),
            Some(b"\x1b[<22;3;4M".to_vec())
        );
        // Wheel events report button 64/65 with uppercase M.
        assert_eq!(
            encode_mouse_event(
                MouseEventKind::Press,
                Some(MouseButton::WheelUp),
                0,
                0,
                no_mods,
                modes
            ),
            Some(b"\x1b[<64;1;1M".to_vec())
        );
        assert_eq!(
            encode_mouse_event(
                MouseEventKind::Press,
                Some(MouseButton::WheelDown),
                0,
                0,
                no_mods,
                modes
            ),
            Some(b"\x1b[<65;1;1M".to_vec())
        );
    }

    #[test]
    fn normal_mouse_uses_x10_bytes_and_ignores_motion() {
        let modes = mouse_mode(false);
        let no_mods = KeyModifiers::default();
        assert_eq!(
            encode_mouse_event(
                MouseEventKind::Press,
                Some(MouseButton::Left),
                0,
                0,
                no_mods,
                modes
            ),
            Some(vec![0x1b, b'[', b'M', 32, 33, 33])
        );
        // Release in normal mode is reported as button 3.
        assert_eq!(
            encode_mouse_event(
                MouseEventKind::Release,
                Some(MouseButton::Left),
                4,
                2,
                no_mods,
                modes
            ),
            Some(vec![0x1b, b'[', b'M', 35, 32 + 5, 32 + 3])
        );
        assert_eq!(
            encode_mouse_event(
                MouseEventKind::Move,
                None,
                0,
                0,
                no_mods,
                modes
            ),
            None
        );
        // No report at all without any mouse mode.
        assert_eq!(
            encode_mouse_event(
                MouseEventKind::Press,
                Some(MouseButton::Left),
                0,
                0,
                no_mods,
                MouseMode::default()
            ),
            None
        );
    }

    #[test]
    fn mouse_motion_and_drag_follow_the_enabled_mode() {
        let no_mods = KeyModifiers::default();
        let drag_only = MouseMode {
            drag: true,
            sgr: true,
            ..Default::default()
        };
        assert!(encode_mouse_event(
            MouseEventKind::Drag,
            Some(MouseButton::Left),
            1,
            1,
            no_mods,
            drag_only
        )
        .is_some());
        assert!(encode_mouse_event(
            MouseEventKind::Move,
            None,
            1,
            1,
            no_mods,
            drag_only
        )
        .is_none());
        let all_motion = MouseMode {
            motion: true,
            sgr: true,
            ..Default::default()
        };
        // Motion without a button reports button code 3 + 32 (35).
        assert_eq!(
            encode_mouse_event(
                MouseEventKind::Move,
                None,
                0,
                0,
                no_mods,
                all_motion
            ),
            Some(b"\x1b[<35;1;1M".to_vec())
        );
    }

    #[test]
    fn focus_reporting_requires_mode_1004() {
        let off = MouseMode::default();
        assert_eq!(encode_focus_report(true, off), None);
        let on = MouseMode {
            focus: true,
            ..Default::default()
        };
        assert_eq!(encode_focus_report(true, on), Some(b"\x1b[I".to_vec()));
        assert_eq!(encode_focus_report(false, on), Some(b"\x1b[O".to_vec()));
    }

    #[test]
    fn alternate_scroll_uses_decckm_aware_arrows() {
        let normal = InputModes::default();
        assert_eq!(encode_alternate_scroll(true, 2, normal), b"\x1b[A\x1b[A".to_vec());
        let app = InputModes {
            application_cursor: true,
            ..Default::default()
        };
        assert_eq!(encode_alternate_scroll(false, 1, app), b"\x1bOB".to_vec());
    }

    #[test]
    fn mouse_mode_reads_term_mode_flags() {
        let mode = TermMode::MOUSE_REPORT_CLICK
            | TermMode::MOUSE_DRAG
            | TermMode::SGR_MOUSE
            | TermMode::FOCUS_IN_OUT
            | TermMode::ALTERNATE_SCROLL;
        let parsed = MouseMode::from_term_mode(mode);
        assert!(parsed.clicks && parsed.drag && parsed.sgr && parsed.focus && parsed.alternate_scroll);
        assert!(!parsed.motion && !parsed.utf8);
        assert!(parsed.reports_mouse());
        assert!(!MouseMode::from_term_mode(TermMode::empty()).reports_mouse());
    }

    #[test]
    fn ctrl_w_and_ctrl_d_encode_shell_control_bytes() {
        assert_eq!(with(ctrl(), InputModes::default(), Key::Char('w')), vec![0x17]);
        assert_eq!(with(ctrl(), InputModes::default(), Key::Char('d')), vec![0x04]);
    }
}
