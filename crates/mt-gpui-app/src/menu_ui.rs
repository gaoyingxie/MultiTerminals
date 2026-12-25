//! Popup menu keyboard/mouse state and slider specs for the GPUI shell.
//!
//! `mt-gpui-shell::menu` owns the row data; this module owns the interaction
//! state that the old `menu.ts` kept inside the DOM: one active row per level,
//! the chain of open flyouts, arrow/Home/End/Enter/Esc navigation, and the
//! draggable sliders (font size, chat width, scrollback, volume). Everything here is pure so
//! the navigation rules are unit-testable without a window.

use mt_core::types::NotificationSound;
use mt_gpui_shell::menu::MenuItem;

use crate::settings::{
    chat_width_from_slider, chat_width_to_slider, SettingsState, CHAT_WIDTH_FULL,
    CHAT_WIDTH_MIN, CHAT_WIDTH_STEP, FONT_SIZE_MAX, FONT_SIZE_MIN, FONT_SIZE_STEP, SCROLLBACK_MAX,
    VOLUME_STEP,
};

pub const SCROLLBACK_MENU_ID: &str = "settings.scrollback";

/// Key names after `menu_ui::key_from_name` normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKey {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Enter,
    Escape,
    Tab,
    Other,
}

pub fn key_from_name(raw: &str) -> MenuKey {
    match raw.to_ascii_lowercase().as_str() {
        "up" | "arrowup" | "arrow_up" => MenuKey::Up,
        "down" | "arrowdown" | "arrow_down" => MenuKey::Down,
        "left" | "arrowleft" | "arrow_left" => MenuKey::Left,
        "right" | "arrowright" | "arrow_right" => MenuKey::Right,
        "home" => MenuKey::Home,
        "end" => MenuKey::End,
        "enter" | "return" | " " | "space" => MenuKey::Enter,
        "escape" | "esc" => MenuKey::Escape,
        "tab" => MenuKey::Tab,
        _ => MenuKey::Other,
    }
}

/// What a key or click asks the shell to do.
#[derive(Debug, Clone, PartialEq)]
pub enum MenuOutcome {
    /// Handled by the menu but nothing observable (navigation, submenu open).
    Handled,
    /// Close the whole menu.
    Close,
    /// Closed one flyout only (`ArrowLeft`/`Escape` on a nested level).
    CloseSubmenu,
    /// Run the row with this stable id (the caller closes the menu).
    Pick { id: String, action: Option<mt_gpui_shell::shortcuts::ShellAction> },
    /// A slider moved to this position; live-apply without closing the menu.
    Adjust { id: String, value: f64 },
}

/// Slider geometry attached to the read-out rows by stable id.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SliderSpec {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub kind: SliderKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliderKind {
    FontPx,
    ChatWidth,
    Percent,
    Lines,
}

impl SliderSpec {
    /// Snap to the step grid and clamp into range, rounded to two decimals so a
    /// dragged value is stable through persistence and comparisons.
    pub fn snap(&self, raw: f64) -> f64 {
        if !raw.is_finite() {
            return self.min;
        }
        let steps = ((raw - self.min) / self.step).round();
        let value = (self.min + steps * self.step).clamp(self.min, self.max);
        (value * 100.0).round() / 100.0
    }

    pub fn format(&self, value: f64) -> String {
        match self.kind {
            SliderKind::FontPx => format!("{} px", format_num(value)),
            SliderKind::Percent => format!("{}%", format_num(value)),
            SliderKind::Lines => format!("{} lines", format_num(value)),
            SliderKind::ChatWidth => {
                if value >= CHAT_WIDTH_FULL {
                    "Wide".to_string()
                } else {
                    format!("{} px", format_num(value))
                }
            }
        }
    }

    /// Fraction of the track filled (0..=1) for the paint step.
    pub fn fraction(&self, value: f64) -> f32 {
        let span = self.max - self.min;
        if span <= 0.0 {
            0.0
        } else {
            ((value.clamp(self.min, self.max) - self.min) / span).clamp(0.0, 1.0) as f32
        }
    }

    /// The value a pointer at `t` (0..=1 along the track) asks for.
    pub fn value_at(&self, t: f32) -> f64 {
        let t = f64::from(t.clamp(0.0, 1.0));
        self.snap(self.min + t * (self.max - self.min))
    }
}

fn format_num(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

pub fn slider_spec(id: &str) -> Option<SliderSpec> {
    match id {
        "settings.font-size" => Some(SliderSpec {
            min: FONT_SIZE_MIN,
            max: FONT_SIZE_MAX,
            step: FONT_SIZE_STEP,
            kind: SliderKind::FontPx,
        }),
        "settings.chat-width" => Some(SliderSpec {
            min: CHAT_WIDTH_MIN,
            max: CHAT_WIDTH_FULL,
            step: CHAT_WIDTH_STEP,
            kind: SliderKind::ChatWidth,
        }),
        "notify.volume" => Some(SliderSpec {
            min: 0.0,
            max: 100.0,
            step: VOLUME_STEP,
            kind: SliderKind::Percent,
        }),
        SCROLLBACK_MENU_ID => Some(SliderSpec {
            min: 500.0,
            max: f64::from(SCROLLBACK_MAX),
            step: 500.0,
            kind: SliderKind::Lines,
        }),
        _ => None,
    }
}

pub fn slider_value(id: &str, settings: &SettingsState) -> Option<f64> {
    match id {
        "settings.font-size" => Some(settings.font_size),
        "settings.chat-width" => Some(chat_width_to_slider(settings.chat_width)),
        "notify.volume" => Some(settings.notifications.volume),
        SCROLLBACK_MENU_ID => Some(f64::from(settings.scrollback)),
        _ => None,
    }
}

/// Apply a slider position to the live settings state (no persistence here;
/// the drag release persists it).
pub fn apply_slider_value(settings: &mut SettingsState, id: &str, value: f64) {
    match id {
        "settings.font-size" => settings.set_font_size(value),
        "settings.chat-width" => settings.set_chat_width(chat_width_from_slider(value)),
        "notify.volume" => settings.set_volume(value),
        SCROLLBACK_MENU_ID => settings.set_scrollback(value.max(0.0).round() as u32),
        _ => {}
    }
}

/// The keyboard state of one open menu: one active row per open level and the
/// rows that opened each submenu.
/// Old 0.9.9 menu flyout geometry: a second level sits beside the parent panel,
/// top-aligned with the row that opened it (minus the panel padding overlap).
pub const MENU_EDGE: f32 = 6.0;
pub const MENU_OVERLAP: f32 = 4.0;
pub const MENU_ROW_EXTENT: f32 = 28.0;
pub const MENU_SEPARATOR_EXTENT: f32 = 9.0;
pub const MENU_PANEL_PAD: f32 = 6.0;

/// Context-menu width fits long labels plus shortcut hints and its host clamp.
pub const CONTEXT_MENU_WIDTH: f32 = 310.0;

pub fn clamp_menu_x(px0: f32, viewport_w: f32) -> f32 {
    px0.clamp(MENU_EDGE, (viewport_w - CONTEXT_MENU_WIDTH - MENU_EDGE).max(MENU_EDGE))
}

pub fn flyout_origin(
    parent: (f32, f32),
    panel_w: f32,
    parent_items: &[MenuItem],
    open_row: usize,
    est_h: f32,
    viewport_w: f32,
    viewport_h: f32,
) -> (f32, f32) {
    let separators = parent_items
        .iter()
        .take(open_row)
        .skip(1)
        .filter(|item| item.group_start)
        .count() as f32;
    let row_y = parent.1
        + MENU_PANEL_PAD
        + open_row as f32 * MENU_ROW_EXTENT
        + separators * MENU_SEPARATOR_EXTENT;
    let y = (row_y - MENU_OVERLAP).clamp(
        MENU_EDGE,
        (viewport_h - est_h - MENU_EDGE).max(MENU_EDGE),
    );
    let beside = parent.0 + panel_w - MENU_OVERLAP;
    let mirrored = parent.0 - panel_w + MENU_OVERLAP;
    let x = if beside + panel_w <= viewport_w - MENU_EDGE {
        beside
    } else if mirrored >= MENU_EDGE {
        mirrored
    } else {
        (viewport_w - panel_w - MENU_EDGE).max(MENU_EDGE)
    };
    (x, y)
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MenuNav {
    /// `open_rows[i]` is the row index in level `i` whose submenu is level `i+1`.
    pub open_rows: Vec<usize>,
    /// Active row index in every open level (`len == open_rows.len() + 1`).
    pub active: Vec<usize>,
}

impl MenuNav {
    pub fn new(root: &[MenuItem]) -> Self {
        let active = first_pickable(root).unwrap_or(0);
        Self {
            open_rows: Vec::new(),
            active: vec![active],
        }
    }

    pub fn depth(&self) -> usize {
        self.open_rows.len()
    }

    pub fn deepest_active(&self) -> usize {
        self.active.last().copied().unwrap_or(0)
    }

    /// Walk the menu tree along `open_rows` to the deepest open level.
    pub fn deepest_items<'a>(&self, root: &'a [MenuItem]) -> Option<&'a [MenuItem]> {
        let mut items = root;
        for index in &self.open_rows {
            let item = items.get(*index)?;
            if item.submenu.is_empty() {
                return None;
            }
            items = &item.submenu;
        }
        Some(items)
    }

    /// Items for every open level, outermost first.
    pub fn levels<'a>(&self, root: &'a [MenuItem]) -> Vec<&'a [MenuItem]> {
        let mut out = vec![root];
        let mut items = root;
        for index in &self.open_rows {
            let Some(item) = items.get(*index) else {
                break;
            };
            if item.submenu.is_empty() {
                break;
            }
            items = &item.submenu;
            out.push(items);
        }
        out
    }

    /// Keep `active` sized to the open levels and pointing at a pickable row.
    pub fn repair(&mut self, root: &[MenuItem]) {
        // Drop any open row that no longer has a submenu.
        loop {
            let Some(items) = self.deepest_items(root) else {
                self.open_rows.pop();
                continue;
            };
            let _ = items;
            break;
        }
        let levels = self.levels(root);
        let len = levels.len();
        self.open_rows.truncate(len.saturating_sub(1));
        self.active.truncate(len);
        while self.active.len() < len {
            self.active.push(0);
        }
        for depth in 0..len {
            let items = levels[depth];
            let current = self.active[depth];
            let pickable = items
                .get(current)
                .map(|item| !item.info)
                .unwrap_or(false);
            if !pickable {
                self.active[depth] = first_pickable(items).unwrap_or(0);
            }
        }
    }
}

pub fn is_pickable(item: &MenuItem) -> bool {
    !item.info
}

pub fn first_pickable(items: &[MenuItem]) -> Option<usize> {
    items.iter().position(is_pickable)
}

pub fn last_pickable(items: &[MenuItem]) -> Option<usize> {
    items.iter().rposition(is_pickable)
}

/// Move the highlight by `dir` rows, wrapping and stepping over info rows.
pub fn step_active(items: &[MenuItem], current: usize, dir: isize) -> Option<usize> {
    let count = items.len();
    if count == 0 {
        return None;
    }
    for walked in 1..=count {
        let at = (current as isize + walked as isize * dir).rem_euclid(count as isize) as usize;
        if items.get(at).map(is_pickable).unwrap_or(false) {
            return Some(at);
        }
    }
    None
}

/// Hover a row in a level: highlight it and open its flyout, or close deeper
/// flyouts when the row has none. Returns true when state changed.
pub fn hover_at(root: &[MenuItem], nav: &mut MenuNav, depth: usize, row: usize) -> bool {
    let before = nav.clone();
    let levels = nav.levels(root);
    if depth >= levels.len() {
        return false;
    }
    let items = levels[depth];
    let Some(item) = items.get(row) else {
        return false;
    };
    if is_pickable(item) {
        nav.active[depth] = row;
    }
    let already_open = nav.open_rows.get(depth) == Some(&row) && nav.depth() > depth;
    if already_open {
        // Moving back onto the row that owns the open flyout keeps the flyout
        // and its selection exactly as they are.
        nav.repair(root);
        return *nav != before;
    }
    nav.open_rows.truncate(depth);
    nav.active.truncate(depth + 1);
    if !item.submenu.is_empty() {
        nav.open_rows.push(row);
        nav.active.push(first_pickable(&item.submenu).unwrap_or(0));
    }
    nav.repair(root);
    *nav != before
}

/// Open the submenu of the active row at `depth` (if any).
pub fn open_submenu(root: &[MenuItem], nav: &mut MenuNav, depth: usize) -> bool {
    let levels = nav.levels(root);
    let Some(items) = levels.get(depth) else {
        return false;
    };
    let Some(&row) = nav.active.get(depth) else {
        return false;
    };
    let Some(item) = items.get(row) else {
        return false;
    };
    if item.submenu.is_empty() {
        return false;
    }
    if nav.open_rows.get(depth) == Some(&row) && nav.depth() > depth {
        return false;
    }
    nav.open_rows.truncate(depth);
    nav.active.truncate(depth + 1);
    nav.open_rows.push(row);
    nav.active.push(first_pickable(&item.submenu).unwrap_or(0));
    nav.repair(root);
    true
}

/// Click/Enter on a row at `depth`: info rows and sliders stay open, submenu
/// rows toggle the flyout, plain rows report `Pick`.
pub fn activate_at(root: &[MenuItem], nav: &mut MenuNav, depth: usize, row: usize) -> MenuOutcome {
    let levels = nav.levels(root);
    let Some(items) = levels.get(depth) else {
        return MenuOutcome::Handled;
    };
    let Some(item) = items.get(row) else {
        return MenuOutcome::Handled;
    };
    if item.info {
        return MenuOutcome::Handled;
    }
    if slider_spec(&item.id).is_some() {
        return MenuOutcome::Handled;
    }
    if !item.submenu.is_empty() {
        let open = nav.open_rows.get(depth) == Some(&row) && nav.depth() > depth;
        if open {
            nav.open_rows.truncate(depth);
            nav.active.truncate(depth + 1);
            nav.repair(root);
            return MenuOutcome::CloseSubmenu;
        }
        // Highlight the row before opening so the parent level keeps the right
        // selection when ArrowLeft comes back.
        if depth < nav.active.len() {
            nav.active[depth] = row;
        }
        nav.active.truncate(depth + 1);
        nav.open_rows.truncate(depth);
        nav.open_rows.push(row);
        nav.active.push(first_pickable(&item.submenu).unwrap_or(0));
        nav.repair(root);
        return MenuOutcome::Handled;
    }
    MenuOutcome::Pick {
        id: item.id.clone(),
        action: item.action,
    }
}

/// Handle one key against the deepest open level.
pub fn handle_key(
    root: &[MenuItem],
    settings: &SettingsState,
    nav: &mut MenuNav,
    key: MenuKey,
) -> MenuOutcome {
    nav.repair(root);
    let Some(items) = nav.deepest_items(root) else {
        return MenuOutcome::Close;
    };
    let depth = nav.depth();
    let current = nav.deepest_active();
    if let Some(item) = items.get(current) {
        if let Some(spec) = slider_spec(&item.id) {
            let value = slider_value(&item.id, settings).unwrap_or(spec.min);
            let next = match key {
                MenuKey::Left => Some(spec.snap(value - spec.step)),
                MenuKey::Right => Some(spec.snap(value + spec.step)),
                MenuKey::Home => Some(spec.min),
                MenuKey::End => Some(spec.max),
                _ => None,
            };
            if let Some(value) = next {
                return MenuOutcome::Adjust { id: item.id.clone(), value };
            }
        }
    }
    let set_active = |nav: &mut MenuNav, next: Option<usize>| {
        if let (Some(n), Some(active)) = (next, nav.active.last_mut()) {
            *active = n;
        }
        MenuOutcome::Handled
    };
    match key {
        MenuKey::Down => set_active(nav, step_active(items, current, 1)),
        MenuKey::Up => set_active(nav, step_active(items, current, -1)),
        MenuKey::Home => set_active(nav, first_pickable(items)),
        MenuKey::End => set_active(nav, last_pickable(items)),
        MenuKey::Right => {
            open_submenu(root, nav, depth);
            MenuOutcome::Handled
        }
        MenuKey::Left | MenuKey::Escape if depth > 0 => {
            nav.open_rows.pop();
            nav.active.pop();
            nav.repair(root);
            MenuOutcome::CloseSubmenu
        }
        MenuKey::Left | MenuKey::Other => MenuOutcome::Handled,
        MenuKey::Enter => activate_at(root, nav, depth, current),
        MenuKey::Escape | MenuKey::Tab => MenuOutcome::Close,
    }
}

/// Submenu path (row indices from the root) for the currently open flyout,
/// used by rendering to place flyout panels beside their parent panels.
pub fn open_path(nav: &MenuNav) -> &[usize] {
    &nav.open_rows
}

/// Sound option rows in menu order, shared with tests so the gear menu
/// picks from the same set (including Windows default).
pub fn sound_choices() -> [(NotificationSound, &'static str, &'static str); 5] {
    [
        (NotificationSound::System, "Windows default", "settings-sound-system"),
        (NotificationSound::Ding, "Ding", "settings-sound-ding"),
        (NotificationSound::TwoTone, "Two-tone", "settings-sound-two-tone"),
        (NotificationSound::Bong, "Bong", "settings-sound-bong"),
        (NotificationSound::Mute, "None", "settings-sound-mute"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::types::Settings as CoreSettings;
    use mt_gpui_shell::menu::settings_menu;

    fn menu() -> Vec<MenuItem> {
        let _ = CoreSettings::default();
        settings_menu(&CoreSettings::default(), "1.0.0")
    }

    #[test]
    fn key_names_cover_arrows_home_end_enter_escape_tab() {
        assert_eq!(key_from_name("up"), MenuKey::Up);
        assert_eq!(key_from_name("ArrowDown"), MenuKey::Down);
        assert_eq!(key_from_name("left"), MenuKey::Left);
        assert_eq!(key_from_name("right"), MenuKey::Right);
        assert_eq!(key_from_name("Home"), MenuKey::Home);
        assert_eq!(key_from_name("end"), MenuKey::End);
        assert_eq!(key_from_name("enter"), MenuKey::Enter);
        assert_eq!(key_from_name("Escape"), MenuKey::Escape);
        assert_eq!(key_from_name("tab"), MenuKey::Tab);
        assert_eq!(key_from_name("x"), MenuKey::Other);
    }

    #[test]
    fn down_and_up_wrap_and_skip_info_rows() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        assert_eq!(nav.deepest_active(), 0);
        // Walk down to the version info row (last) and ensure it is skipped.
        let pickable = items.iter().rposition(|i| !i.info).unwrap();
        for _ in 0..pickable {
            assert_eq!(
                handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Down),
                MenuOutcome::Handled
            );
        }
        assert_eq!(nav.deepest_active(), pickable);
        handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Down);
        assert_eq!(nav.deepest_active(), 0, "wraps past info row");
        handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Up);
        assert_eq!(nav.deepest_active(), pickable);
    }

    #[test]
    fn home_and_end_land_on_first_and_last_pickable_rows() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::End);
        assert!(!items[nav.deepest_active()].info);
        handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Home);
        assert_eq!(nav.deepest_active(), 0);
    }

    #[test]
    fn right_opens_theme_submenu_and_left_closes_it() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        assert!(items[0].id == "settings.theme");
        handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Right);
        assert_eq!(nav.depth(), 1);
        assert_eq!(nav.open_rows, vec![0]);
        assert_eq!(nav.deepest_active(), 0);
        let outcome = handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Left);
        assert_eq!(outcome, MenuOutcome::CloseSubmenu);
        assert_eq!(nav.depth(), 0);
        assert_eq!(nav.deepest_active(), 0);
    }

    #[test]
    fn left_on_root_is_handled_without_closing() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        assert_eq!(
            handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Left),
            MenuOutcome::Handled
        );
    }

    #[test]
    fn enter_picks_a_theme_and_reports_its_id() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Right);
        handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Down);
        let outcome = handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Enter);
        match outcome {
            MenuOutcome::Pick { id, .. } => assert_eq!(id, "settings.theme-light"),
            other => panic!("expected pick, got {other:?}"),
        }
    }

    #[test]
    fn enter_on_submenu_row_opens_flyout_instead_of_picking() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        let outcome = handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Enter);
        assert_eq!(outcome, MenuOutcome::Handled);
        assert_eq!(nav.depth(), 1);
    }

    #[test]
    fn escape_closes_one_level_then_whole_menu() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Right);
        assert_eq!(
            handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Escape),
            MenuOutcome::CloseSubmenu
        );
        assert_eq!(
            handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Escape),
            MenuOutcome::Close
        );
    }

    #[test]
    fn tab_closes_the_menu() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        assert_eq!(
            handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Tab),
            MenuOutcome::Close
        );
    }

    #[test]
    fn arrow_keys_nudge_font_size_slider_by_half_step() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        // Font size is the third row.
        nav.active[0] = 2;
        assert_eq!(items[2].id, "settings.font-size");
        let settings = SettingsState::default();
        let right = handle_key(&items, &settings, &mut nav, MenuKey::Right);
        assert_eq!(
            right,
            MenuOutcome::Adjust {
                id: "settings.font-size".into(),
                value: 15.0
            }
        );
        let left = handle_key(&items, &settings, &mut nav, MenuKey::Left);
        assert_eq!(
            left,
            MenuOutcome::Adjust {
                id: "settings.font-size".into(),
                value: 14.0
            }
        );
    }

    #[test]
    fn home_end_on_slider_jump_to_range_ends() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        nav.active[0] = 3; // chat width
        assert_eq!(items[3].id, "settings.chat-width");
        let settings = SettingsState::default();
        assert_eq!(
            handle_key(&items, &settings, &mut nav, MenuKey::Home),
            MenuOutcome::Adjust {
                id: "settings.chat-width".into(),
                value: CHAT_WIDTH_MIN
            }
        );
        assert_eq!(
            handle_key(&items, &settings, &mut nav, MenuKey::End),
            MenuOutcome::Adjust {
                id: "settings.chat-width".into(),
                value: CHAT_WIDTH_FULL
            }
        );
    }

    #[test]
    fn chat_width_slider_clamps_top_to_wide_step() {
        let spec = slider_spec("settings.chat-width").unwrap();
        assert_eq!(spec.format(CHAT_WIDTH_FULL), "Wide");
        assert_eq!(spec.format(1600.0), "1600 px");
        assert_eq!(spec.snap(1624.0), CHAT_WIDTH_FULL);
        assert_eq!(spec.snap(9000.0), CHAT_WIDTH_FULL);
        assert_eq!(spec.value_at(1.0), CHAT_WIDTH_FULL);
        assert_eq!(spec.value_at(0.0), CHAT_WIDTH_MIN);
        assert_eq!(spec.fraction(CHAT_WIDTH_FULL), 1.0);
    }

    #[test]
    fn volume_slider_snaps_to_five_percent_steps_and_formats() {
        let spec = slider_spec("notify.volume").unwrap();
        assert_eq!(spec.snap(83.0), 85.0);
        assert_eq!(spec.snap(-3.0), 0.0);
        assert_eq!(spec.snap(120.0), 100.0);
        assert_eq!(spec.format(80.0), "80%");
        assert_eq!(spec.fraction(50.0), 0.5);
    }

    #[test]
    fn scrollback_slider_snaps_and_formats_lines() {
        let spec = slider_spec(SCROLLBACK_MENU_ID).unwrap();
        assert_eq!(spec.snap(10_000.0), 10_000.0);
        assert_eq!(spec.snap(12_400.0), 12_500.0);
        assert_eq!(spec.format(10_000.0), "10000 lines");
        assert_eq!(spec.value_at(0.0), 500.0);
        assert_eq!(spec.value_at(1.0), f64::from(SCROLLBACK_MAX));
    }

    #[test]
    fn font_slider_clamps_to_ten_and_twenty() {
        let spec = slider_spec("settings.font-size").unwrap();
        assert_eq!(spec.snap(9.0), 10.0);
        assert_eq!(spec.snap(25.0), 20.0);
        assert_eq!(spec.snap(14.26), 14.5);
        assert_eq!(spec.format(14.5), "14.5 px");
    }

    #[test]
    fn apply_slider_value_updates_settings_for_each_control() {
        let mut settings = SettingsState::default();
        apply_slider_value(&mut settings, "settings.font-size", 16.0);
        assert_eq!(settings.font_size, 16.0);
        apply_slider_value(&mut settings, "notify.volume", 35.0);
        assert_eq!(settings.notifications.volume, 35.0);
        apply_slider_value(&mut settings, "settings.chat-width", 1000.0);
        assert_eq!(settings.chat_width, Some(1000.0));
        apply_slider_value(&mut settings, "settings.chat-width", CHAT_WIDTH_FULL);
        assert_eq!(settings.chat_width, None);
        apply_slider_value(&mut settings, SCROLLBACK_MENU_ID, 15_000.0);
        assert_eq!(settings.scrollback, 15_000);
    }

    #[test]
    fn slider_rows_stay_open_on_enter() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        nav.active[0] = 2;
        assert_eq!(
            handle_key(&items, &SettingsState::default(), &mut nav, MenuKey::Enter),
            MenuOutcome::Handled
        );
    }

    #[test]
    fn hover_opens_flyout_for_submenu_and_closes_it_on_plain_row() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        assert!(hover_at(&items, &mut nav, 0, 0));
        assert_eq!(nav.depth(), 1);
        assert_eq!(nav.open_rows, vec![0]);
        // Hovering a plain row (font size) closes the flyout again.
        assert!(hover_at(&items, &mut nav, 0, 2));
        assert_eq!(nav.depth(), 0);
        assert_eq!(nav.deepest_active(), 2);
    }

    #[test]
    fn hover_flyout_keeps_its_own_selection() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        hover_at(&items, &mut nav, 0, 0);
        hover_at(&items, &mut nav, 1, 1);
        assert_eq!(nav.depth(), 1);
        assert_eq!(nav.deepest_active(), 1);
        // Hovering the same parent row again must not reset the flyout row.
        hover_at(&items, &mut nav, 0, 0);
        assert_eq!(nav.deepest_active(), 1);
    }

    #[test]
    fn activate_on_submenu_toggles_and_plain_row_picks() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        assert_eq!(activate_at(&items, &mut nav, 0, 0), MenuOutcome::Handled);
        assert_eq!(nav.depth(), 1);
        assert_eq!(
            activate_at(&items, &mut nav, 0, 0),
            MenuOutcome::CloseSubmenu
        );
        assert_eq!(nav.depth(), 0);
        match activate_at(&items, &mut nav, 0, 6) {
            MenuOutcome::Pick { id, action } => {
                assert_eq!(id, "settings.check-updates");
                assert!(action.is_some());
            }
            other => panic!("expected pick, got {other:?}"),
        }
    }

    #[test]
    fn info_and_slider_rows_ignore_clicks() {
        let items = menu();
        let mut nav = MenuNav::new(&items);
        let info = items.iter().position(|i| i.info).unwrap();
        assert_eq!(activate_at(&items, &mut nav, 0, info), MenuOutcome::Handled);
        assert_eq!(activate_at(&items, &mut nav, 0, 2), MenuOutcome::Handled);
    }

    #[test]
    fn sound_choices_include_windows_default_and_match_shell_menu() {
        let choices = sound_choices();
        assert_eq!(choices[0].0, NotificationSound::System);
        assert_eq!(choices[0].1, "Windows default");
        let labels: Vec<&str> = choices.iter().map(|(_, label, _)| *label).collect();
        assert_eq!(
            labels,
            ["Windows default", "Ding", "Two-tone", "Bong", "None"]
        );
    }

    #[test]
    fn repair_recovers_from_stale_open_rows() {
        let items = menu();
        let mut nav = MenuNav {
            open_rows: vec![999],
            active: vec![0],
        };
        nav.repair(&items);
        assert_eq!(nav.depth(), 0);
        assert_eq!(nav.active.len(), 1);
    }

    #[test]
    fn flyout_origin_aligns_to_parent_row_and_flips_at_edges() {
        let items = menu();
        let (x, y) = flyout_origin((10.0, 100.0), 264.0, &items, 1, 200.0, 1000.0, 800.0);
        assert_eq!(x, 10.0 + 264.0 - 4.0);
        assert_eq!(y, 100.0 + 6.0 + 28.0 - 4.0);
        let (mirrored, _) = flyout_origin((700.0, 100.0), 264.0, &items, 1, 200.0, 1000.0, 800.0);
        assert_eq!(mirrored, 700.0 - 264.0 + 4.0);
        let (_, clamped_y) = flyout_origin((10.0, 700.0), 264.0, &items, 5, 300.0, 1000.0, 800.0);
        assert!(clamped_y <= 800.0 - 300.0 - 6.0);
        assert!(clamped_y >= 6.0);
    }

    #[test]
    fn context_menu_width_fits_long_labels_and_clamps_inside_viewport() {
        assert_eq!(CONTEXT_MENU_WIDTH, 310.0);
        assert!(CONTEXT_MENU_WIDTH >= 300.0, "widened from 240 for long action labels + hints");
        let viewport_w = 900.0;
        assert_eq!(clamp_menu_x(10.0, viewport_w), 10.0);
        let edge_x = clamp_menu_x(viewport_w - 5.0, viewport_w);
        assert_eq!(edge_x, viewport_w - CONTEXT_MENU_WIDTH - MENU_EDGE);
        assert!(edge_x + CONTEXT_MENU_WIDTH <= viewport_w - MENU_EDGE);
        assert_eq!(clamp_menu_x(120.0, 200.0), MENU_EDGE);
        let items = menu();
        let (fx, _) = flyout_origin(
            (viewport_w - 320.0, 100.0),
            CONTEXT_MENU_WIDTH,
            &items,
            1,
            200.0,
            viewport_w,
            800.0,
        );
        assert!(fx >= MENU_EDGE && fx + CONTEXT_MENU_WIDTH <= viewport_w - MENU_EDGE);
    }
}
