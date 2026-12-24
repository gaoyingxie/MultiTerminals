//! Keyboard shortcuts used by the desktop shell and a parser/matcher for them.
//!
//! The bindings mirror the 0.9.9 renderer's `setupShortcuts` (Ctrl+T, Ctrl+B,
//! Ctrl+Shift+W, Ctrl+Shift+D, Alt+Shift+D, Ctrl+Tab / Ctrl+Shift+Tab,
//! Ctrl+PageUp / Ctrl+PageDown, Ctrl+1..9, Escape) plus the terminal's
//! Ctrl+Shift+C copy, chat's Ctrl+F find, and the standard GPUI shell commands
//! (settings, zoom, new chat) the app will bind. Windows is the primary target;
//! `Mod` is accepted by the parser as an alias for `Ctrl`.
//!
//! Matching is exact on modifiers so a chord such as `Ctrl+Shift+D` never also
//! fires `Ctrl+D` or `Ctrl+T` when extra modifiers are held.

use std::fmt;

/// Modifier keys held for a shortcut. `ctrl` is the platform "Mod" on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

impl Modifiers {
    pub const NONE: Self = Self {
        ctrl: false,
        alt: false,
        shift: false,
        meta: false,
    };
    pub const CTRL: Self = Self {
        ctrl: true,
        ..Self::NONE
    };
    pub const SHIFT: Self = Self {
        shift: true,
        ..Self::NONE
    };
    pub const ALT: Self = Self {
        alt: true,
        ..Self::NONE
    };
    pub const CTRL_SHIFT: Self = Self {
        ctrl: true,
        shift: true,
        ..Self::NONE
    };
    pub const ALT_SHIFT: Self = Self {
        alt: true,
        shift: true,
        ..Self::NONE
    };

    pub fn is_empty(self) -> bool {
        self == Self::NONE
    }
}

impl Default for Modifiers {
    fn default() -> Self {
        Self::NONE
    }
}

/// The key half of a shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Key {
    Letter(char),
    Digit(u8),
    Tab,
    PageUp,
    PageDown,
    Escape,
    Enter,
    Equal,
    Minus,
    Comma,
}

impl Key {
    pub fn label(self) -> String {
        match self {
            Key::Letter(letter) => letter.to_string(),
            Key::Digit(digit) => digit.to_string(),
            Key::Tab => "Tab".to_string(),
            Key::PageUp => "PageUp".to_string(),
            Key::PageDown => "PageDown".to_string(),
            Key::Escape => "Escape".to_string(),
            Key::Enter => "Enter".to_string(),
            Key::Equal => "=".to_string(),
            Key::Minus => "-".to_string(),
            Key::Comma => ",".to_string(),
        }
    }
}

/// A modifier set plus a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Shortcut {
    pub mods: Modifiers,
    pub key: Key,
}

impl Shortcut {
    pub const fn new(mods: Modifiers, key: Key) -> Self {
        Self { mods, key }
    }


    /// Exact match: every modifier must equal the shortcut's.
    pub fn matches(&self, pressed: Modifiers, key: Key) -> bool {
        self.mods == pressed && self.key == key
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<String> = Vec::new();
        if self.mods.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.mods.alt {
            parts.push("Alt".to_string());
        }
        if self.mods.shift {
            parts.push("Shift".to_string());
        }
        if self.mods.meta {
            parts.push("Meta".to_string());
        }
        parts.push(self.key.label());
        f.write_str(&parts.join("+"))
    }
}


/// A layout-independent key event: modifiers plus the logical key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub mods: Modifiers,
    pub key: Key,
}

impl KeyEvent {
    pub fn new(mods: Modifiers, key: Key) -> Self {
        Self { mods, key }
    }
}

/// Commands the desktop shell can dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellAction {
    NewTerminal,
    NewChat,
    CloseTab,
    SplitRight,
    SplitDown,
    NextTab,
    PrevTab,
    SelectProject(u8),
    ToggleSidebar,
    OpenBrowser,
    OpenPptxReviewer,
    ToggleTheme,
    OpenSettings,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Find,
    CopySelection,
    Paste,
    DismissOverlay,
    CheckForUpdates,
    Exit,
}

impl ShellAction {
    pub fn label(self) -> &'static str {
        match self {
            ShellAction::NewTerminal => "New Terminal",
            ShellAction::NewChat => "New Chat",
            ShellAction::CloseTab => "Close Tab",
            ShellAction::SplitRight => "Split Right",
            ShellAction::SplitDown => "Split Down",
            ShellAction::NextTab => "Next Tab",
            ShellAction::PrevTab => "Previous Tab",
            ShellAction::SelectProject(_) => "Select Project",
            ShellAction::ToggleSidebar => "Toggle Sidebar",
            ShellAction::OpenBrowser => "Open Browser",
            ShellAction::OpenPptxReviewer => "Review Presentation…",
            ShellAction::ToggleTheme => "Toggle Theme",
            ShellAction::OpenSettings => "Settings",
            ShellAction::ZoomIn => "Zoom In",
            ShellAction::ZoomOut => "Zoom Out",
            ShellAction::ZoomReset => "Reset Zoom",
            ShellAction::Find => "Find",
            ShellAction::CopySelection => "Copy",
            ShellAction::Paste => "Paste",
            ShellAction::DismissOverlay => "Dismiss Overlay",
            ShellAction::CheckForUpdates => "Check for Updates",
            ShellAction::Exit => "Exit",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    pub shortcut: Shortcut,
    pub action: ShellAction,
}

const fn b(mods: Modifiers, key: Key, action: ShellAction) -> Binding {
    Binding { shortcut: Shortcut { mods, key }, action }
}

// Kept in one table so the menu hints and lookups all agree.
pub const BINDINGS: &[Binding] = &[
    b(Modifiers::CTRL, Key::Letter('T'), ShellAction::NewTerminal),
    b(Modifiers::CTRL_SHIFT, Key::Letter('T'), ShellAction::NewChat),
    b(Modifiers::CTRL_SHIFT, Key::Letter('W'), ShellAction::CloseTab),
    b(Modifiers::CTRL_SHIFT, Key::Letter('D'), ShellAction::SplitRight),
    b(Modifiers::ALT_SHIFT, Key::Letter('D'), ShellAction::SplitDown),
    b(Modifiers::CTRL, Key::Tab, ShellAction::NextTab),
    b(Modifiers::CTRL_SHIFT, Key::Tab, ShellAction::PrevTab),
    b(Modifiers::CTRL, Key::PageDown, ShellAction::NextTab),
    b(Modifiers::CTRL, Key::PageUp, ShellAction::PrevTab),
    b(Modifiers::CTRL, Key::Letter('B'), ShellAction::ToggleSidebar),
    b(Modifiers::CTRL_SHIFT, Key::Letter('B'), ShellAction::OpenBrowser),
    b(Modifiers::CTRL_SHIFT, Key::Letter('O'), ShellAction::OpenPptxReviewer),
    b(Modifiers::CTRL, Key::Comma, ShellAction::OpenSettings),
    b(Modifiers::CTRL, Key::Equal, ShellAction::ZoomIn),
    b(Modifiers::CTRL, Key::Minus, ShellAction::ZoomOut),
    b(Modifiers::CTRL, Key::Digit(0), ShellAction::ZoomReset),
    b(Modifiers::CTRL, Key::Letter('F'), ShellAction::Find),
    b(Modifiers::CTRL_SHIFT, Key::Letter('C'), ShellAction::CopySelection),
    b(Modifiers::CTRL, Key::Letter('V'), ShellAction::Paste),
    b(Modifiers::NONE, Key::Escape, ShellAction::DismissOverlay),
    b(Modifiers::CTRL, Key::Digit(1), ShellAction::SelectProject(1)),
    b(Modifiers::CTRL, Key::Digit(2), ShellAction::SelectProject(2)),
    b(Modifiers::CTRL, Key::Digit(3), ShellAction::SelectProject(3)),
    b(Modifiers::CTRL, Key::Digit(4), ShellAction::SelectProject(4)),
    b(Modifiers::CTRL, Key::Digit(5), ShellAction::SelectProject(5)),
    b(Modifiers::CTRL, Key::Digit(6), ShellAction::SelectProject(6)),
    b(Modifiers::CTRL, Key::Digit(7), ShellAction::SelectProject(7)),
    b(Modifiers::CTRL, Key::Digit(8), ShellAction::SelectProject(8)),
    b(Modifiers::CTRL, Key::Digit(9), ShellAction::SelectProject(9)),
];

/// Resolve a key event against the binding table. Exact modifiers required.
pub fn resolve(event: &KeyEvent) -> Option<ShellAction> {
    BINDINGS
        .iter()
        .find(|binding| binding.shortcut.matches(event.mods, event.key))
        .map(|binding| binding.action)
}


/// The first (primary) shortcut bound to `action`, if any.
pub fn shortcut_for(action: ShellAction) -> Option<Shortcut> {
    BINDINGS
        .iter()
        .find(|binding| binding.action == action)
        .map(|binding| binding.shortcut)
}

/// The display text for an action's primary shortcut (`Ctrl+Shift+W`).
pub fn hint_for(action: ShellAction) -> Option<String> {
    shortcut_for(action).map(|shortcut| shortcut.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;


    #[test]
    fn display_uses_the_hint_order() {
        assert_eq!(
            Shortcut::new(Modifiers::CTRL_SHIFT, Key::Letter('D')).to_string(),
            "Ctrl+Shift+D"
        );
        assert_eq!(
            Shortcut::new(Modifiers::ALT_SHIFT, Key::Letter('D')).to_string(),
            "Alt+Shift+D"
        );
        assert_eq!(
            Shortcut::new(Modifiers::CTRL, Key::Comma).to_string(),
            "Ctrl+,"
        );
        assert_eq!(
            Shortcut::new(Modifiers::CTRL, Key::Equal).to_string(),
            "Ctrl+="
        );
        assert_eq!(
            Shortcut::new(Modifiers::CTRL, Key::Minus).to_string(),
            "Ctrl+-"
        );
    }


    #[test]
    fn binding_table_has_no_duplicate_shortcuts() {
        let mut seen = HashSet::new();
        for binding in BINDINGS {
            assert!(
                seen.insert(binding.shortcut),
                "duplicate shortcut {}",
                binding.shortcut
            );
        }
    }

    #[test]
    fn binding_table_has_no_invalid_modifier_less_letters() {
        for binding in BINDINGS {
            if matches!(binding.shortcut.key, Key::Letter(_) | Key::Digit(_)) {
                assert!(
                    !binding.shortcut.mods.is_empty(),
                    "typing key {} would be swallowed",
                    binding.shortcut
                );
            }
        }
    }

    #[test]
    fn digit_shortcuts_select_projects_one_through_nine() {
        for digit in 1..=9u8 {
            let event = KeyEvent::new(Modifiers::CTRL, Key::Digit(digit));
            assert_eq!(resolve(&event), Some(ShellAction::SelectProject(digit)));
        }
    }

    #[test]
    fn extra_modifiers_prevent_a_partial_match() {
        // Ctrl+D is end-of-input in a shell, not Split right.
        let ctrl_d = KeyEvent::new(Modifiers::CTRL, Key::Letter('D'));
        assert_eq!(resolve(&ctrl_d), None);
        // Ctrl+Shift+T is New chat, not New terminal.
        let ctrl_shift_t = KeyEvent::new(Modifiers::CTRL_SHIFT, Key::Letter('T'));
        assert_eq!(resolve(&ctrl_shift_t), Some(ShellAction::NewChat));
        // Ctrl+Alt+T must not fire New terminal.
        let ctrl_alt_t = KeyEvent::new(
            Modifiers {
                ctrl: true,
                alt: true,
                ..Modifiers::NONE
            },
            Key::Letter('T'),
        );
        assert_eq!(resolve(&ctrl_alt_t), None);
    }

    #[test]
    fn unbound_keys_return_none() {
        assert_eq!(
            resolve(&KeyEvent::new(Modifiers::NONE, Key::Letter('A'))),
            None
        );
        assert_eq!(
            resolve(&KeyEvent::new(Modifiers::CTRL, Key::Letter('Q'))),
            None
        );
    }

    #[test]
    fn shortcut_for_returns_the_primary_binding() {
        assert_eq!(
            hint_for(ShellAction::NextTab).as_deref(),
            Some("Ctrl+Tab")
        );
        assert_eq!(
            hint_for(ShellAction::SplitDown).as_deref(),
            Some("Alt+Shift+D")
        );
        assert_eq!(
            hint_for(ShellAction::SelectProject(3)).as_deref(),
            Some("Ctrl+3")
        );
        assert_eq!(shortcut_for(ShellAction::Exit), None);
        assert_eq!(hint_for(ShellAction::Exit), None);
    }

    #[test]
    fn action_labels_are_english() {
        assert_eq!(ShellAction::NewTerminal.label(), "New Terminal");
        assert_eq!(ShellAction::CloseTab.label(), "Close Tab");
        assert_eq!(ShellAction::ToggleSidebar.label(), "Toggle Sidebar");
        assert_eq!(ShellAction::OpenSettings.label(), "Settings");
        assert_eq!(ShellAction::ZoomReset.label(), "Reset Zoom");
    }

    #[test]
    fn matches_uses_exact_modifiers() {
        let shortcut = Shortcut::new(Modifiers::CTRL_SHIFT, Key::Letter('W'));
        assert!(shortcut.matches(Modifiers::CTRL_SHIFT, Key::Letter('W')));
        assert!(!shortcut.matches(Modifiers::CTRL, Key::Letter('W')));
        assert!(!shortcut.matches(Modifiers::CTRL_SHIFT, Key::Letter('T')));
    }
}

#[cfg(test)]
mod shortcut_parity_tests {
    use super::*;

    fn press(mods: Modifiers, key: Key) -> Option<ShellAction> {
        resolve(&KeyEvent::new(mods, key))
    }

    #[test]
    fn old_renderer_shortcuts_resolve() {
        assert_eq!(press(Modifiers::CTRL, Key::Letter('T')), Some(ShellAction::NewTerminal));
        assert_eq!(press(Modifiers::CTRL_SHIFT, Key::Letter('W')), Some(ShellAction::CloseTab));
        assert_eq!(press(Modifiers::CTRL_SHIFT, Key::Letter('D')), Some(ShellAction::SplitRight));
        assert_eq!(press(Modifiers::ALT_SHIFT, Key::Letter('D')), Some(ShellAction::SplitDown));
        assert_eq!(press(Modifiers::CTRL, Key::Tab), Some(ShellAction::NextTab));
        assert_eq!(press(Modifiers::CTRL_SHIFT, Key::Tab), Some(ShellAction::PrevTab));
        assert_eq!(press(Modifiers::CTRL, Key::PageDown), Some(ShellAction::NextTab));
        assert_eq!(press(Modifiers::CTRL, Key::PageUp), Some(ShellAction::PrevTab));
        assert_eq!(press(Modifiers::CTRL, Key::Letter('B')), Some(ShellAction::ToggleSidebar));
        assert_eq!(press(Modifiers::CTRL, Key::Digit(1)), Some(ShellAction::SelectProject(1)));
        assert_eq!(press(Modifiers::CTRL, Key::Digit(9)), Some(ShellAction::SelectProject(9)));
        assert_eq!(press(Modifiers::CTRL_SHIFT, Key::Letter('C')), Some(ShellAction::CopySelection));
    }


    #[test]
    fn shift_and_plain_variants_do_not_cross_fire() {
        assert_eq!(press(Modifiers::CTRL, Key::Letter('W')), None);
        assert_eq!(press(Modifiers::CTRL, Key::Letter('D')), None);
        assert_eq!(press(Modifiers::CTRL_SHIFT, Key::Letter('T')), Some(ShellAction::NewChat));
        assert_eq!(press(Modifiers::CTRL, Key::Equal), Some(ShellAction::ZoomIn));
        assert_eq!(press(Modifiers::CTRL, Key::Minus), Some(ShellAction::ZoomOut));
        assert_eq!(press(Modifiers::CTRL, Key::Digit(0)), Some(ShellAction::ZoomReset));
        assert_eq!(press(Modifiers::CTRL, Key::Comma), Some(ShellAction::OpenSettings));
    }

    #[test]
    fn shifted_sidebar_and_alt_split_boundaries_do_not_cross_fire() {
        // Ctrl+Shift+B opens the local browser and must not toggle the sidebar.
        assert_eq!(press(Modifiers::CTRL_SHIFT, Key::Letter('B')), Some(ShellAction::OpenBrowser));
        assert_eq!(press(Modifiers::CTRL_SHIFT, Key::Letter('O')), Some(ShellAction::OpenPptxReviewer));
        // Alt+D without Shift is a shell word-delete, not SplitDown.
        assert_eq!(press(Modifiers::ALT, Key::Letter('D')), None);
        // Ctrl+Alt+Shift+D must not fire either SplitRight or SplitDown.
        let ctrl_alt_shift = Modifiers {
            ctrl: true,
            alt: true,
            shift: true,
            meta: false,
        };
        assert_eq!(press(ctrl_alt_shift, Key::Letter('D')), None);
        // Shifted digits / page keys must not match plain Ctrl bindings.
        assert_eq!(press(Modifiers::CTRL_SHIFT, Key::Digit(1)), None);
        assert_eq!(press(Modifiers::CTRL_SHIFT, Key::PageUp), None);
        assert_eq!(press(Modifiers::CTRL_SHIFT, Key::PageDown), None);
    }

}
