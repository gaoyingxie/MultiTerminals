//! Settings panel rendering: section nav, data-driven grouped cards and setting rows.

use std::sync::atomic::{AtomicU8, Ordering};

use mt_core::types::{DefaultSurface, NotificationSound};
use mt_gpui_shell::shortcuts::{ShellAction, Shortcut, BINDINGS};
use mt_gpui_shell::update::UpdatePhase;
use mt_gpui_shell::window::{platform_capabilities, platform_name};
use mt_gpui_ui::{h_stack, v_stack, Button, Callout, Hairline, KbdPill, Tone};

use crate::menu_ui;
use crate::settings::{AppTheme, SettingsState, FONT_SIZE_STEP, VOLUME_STEP};
use crate::updates;

use super::super::plugin_surface::PluginSurface;
use super::*;

pub(crate) const SETTINGS_PANEL_W: f32 = 420.0;
const SETTINGS_NAV_W: f32 = 152.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsSection { Appearance, Terminal, Notifications, Plugins, Shortcuts, Updates, About }

struct SectionMeta {
    section: SettingsSection,
    key: &'static str,
    label: &'static str,
    subtitle: &'static str,
    icon: IconName,
}

const SECTION_META: [SectionMeta; 7] = [
    SectionMeta { section: SettingsSection::Appearance, key: "appearance", label: "Appearance", subtitle: "Theme, layout and text size", icon: IconName::Palette },
    SectionMeta { section: SettingsSection::Terminal, key: "terminal", label: "Terminal", subtitle: "Shell and scrollback", icon: IconName::SquareTerminal },
    SectionMeta { section: SettingsSection::Notifications, key: "notifications", label: "Notifications", subtitle: "Alerts, delivery and sound", icon: IconName::Bell },
    SectionMeta { section: SettingsSection::Plugins, key: "plugins", label: "Plugins", subtitle: "Built-in surfaces", icon: IconName::Puzzle },
    SectionMeta { section: SettingsSection::Shortcuts, key: "shortcuts", label: "Shortcuts", subtitle: "Keyboard bindings", icon: IconName::Keyboard },
    SectionMeta { section: SettingsSection::Updates, key: "updates", label: "Updates", subtitle: "Version and update checks", icon: IconName::RefreshCw },
    SectionMeta { section: SettingsSection::About, key: "about", label: "About", subtitle: "Build, platform and diagnostics", icon: IconName::Info },
];

impl SettingsSection {
    const ALL: [Self; 7] = [Self::Appearance, Self::Terminal, Self::Notifications, Self::Plugins, Self::Shortcuts, Self::Updates, Self::About];
    fn index(self) -> u8 { self as u8 }
    fn from_index(i: u8) -> Self { Self::ALL.get(i as usize).copied().unwrap_or(Self::Appearance) }
    fn meta(self) -> &'static SectionMeta { &SECTION_META[self.index() as usize] }
}

static SETTINGS_SECTION: AtomicU8 = AtomicU8::new(0);
fn settings_section() -> SettingsSection { SettingsSection::from_index(SETTINGS_SECTION.load(Ordering::Relaxed)) }
fn set_settings_section(s: SettingsSection) { SETTINGS_SECTION.store(s.index(), Ordering::Relaxed); }

struct BoolSpec {
    title: &'static str,
    subtitle: Option<&'static str>,
    id: &'static str,
    read: fn(&SettingsState) -> bool,
    toggle: fn(&mut SettingsState),
}

const ALERT_SWITCHES: [BoolSpec; 3] = [
    BoolSpec { title: "Enabled", subtitle: Some("Sound and attention when work finishes"), id: "settings-notifications-enabled", read: |s| s.notifications.enabled, toggle: |s| s.toggle_sound() },
    BoolSpec { title: "Task complete", subtitle: None, id: "settings-notifications-task-complete", read: |s| s.notifications.task_complete, toggle: |s| s.notifications.task_complete = !s.notifications.task_complete },
    BoolSpec { title: "Needs input", subtitle: None, id: "settings-notifications-needs-input", read: |s| s.notifications.needs_input, toggle: |s| s.notifications.needs_input = !s.notifications.needs_input },
];

const DELIVERY_SWITCHES: [BoolSpec; 2] = [
    BoolSpec { title: "Desktop toast", subtitle: None, id: "settings-notifications-desktop", read: |s| s.notifications.desktop, toggle: |s| s.notifications.desktop = !s.notifications.desktop },
    BoolSpec { title: "Flash window", subtitle: None, id: "settings-notifications-flash", read: |s| s.notifications.flash_window, toggle: |s| s.notifications.flash_window = !s.notifications.flash_window },
];

const SHORTCUT_GROUPS: &[(&str, &[(&str, ShellAction)])] = &[
    ("Sessions & tabs", &[
        ("New terminal", ShellAction::NewTerminal), ("New chat", ShellAction::NewChat),
        ("Close tab", ShellAction::CloseTab), ("Split right", ShellAction::SplitRight),
        ("Split down", ShellAction::SplitDown), ("Next tab", ShellAction::NextTab),
        ("Previous tab", ShellAction::PrevTab),
    ]),
    ("View & editing", &[
        ("Toggle sidebar", ShellAction::ToggleSidebar), ("Open browser", ShellAction::OpenBrowser),
        ("Review presentation", ShellAction::OpenPptxReviewer),
        ("Settings", ShellAction::OpenSettings),
        ("Zoom in", ShellAction::ZoomIn), ("Zoom out", ShellAction::ZoomOut),
        ("Reset zoom", ShellAction::ZoomReset), ("Find in chat", ShellAction::Find),
        ("Copy selection", ShellAction::CopySelection), ("Paste", ShellAction::Paste),
        ("Dismiss overlay", ShellAction::DismissOverlay),
    ]),
];

fn settings_stepper(
    theme: &GraphiteTheme,
    dec_id: &'static str,
    inc_id: &'static str,
    value: impl Into<SharedString>,
    cx: &mut Context<AppView>,
    on_dec: impl Fn(&mut AppView, &mut Context<AppView>) + 'static,
    on_inc: impl Fn(&mut AppView, &mut Context<AppView>) + 'static,
) -> AnyElement {
    h_stack(4.)
        .child(icon_button(theme, dec_id, IconName::Minus, "Decrease", cx, on_dec))
        .child(div().min_w(px(58.)).px(px(4.)).flex().items_center().justify_center().text_size(px(theme.type_scale.small)).text_color(theme.fg.to_hsla()).child(value.into()))
        .child(icon_button(theme, inc_id, IconName::Plus, "Increase", cx, on_inc))
        .into_any_element()
}

fn settings_switch(
    theme: &GraphiteTheme,
    id: &'static str,
    on: bool,
    cx: &mut Context<AppView>,
    handler: impl Fn(&mut AppView, &ClickEvent, &mut Window, &mut Context<AppView>) + 'static,
) -> AnyElement {
    let knob = if on { on_accent(theme) } else { theme.fg_faint.to_hsla() };
    div()
        .id(id).flex_none().w(px(32.)).h(px(18.)).p(px(2.)).rounded_full().cursor_pointer()
        .when(on, |el| el.bg(theme.accent.to_hsla()))
        .when(!on, |el| el.bg(theme.row_active.to_hsla()).border_1().border_color(theme.rule_strong.to_hsla()))
        .on_click(cx.listener(handler))
        .child(div().w(px(14.)).h(px(14.)).rounded_full().bg(knob).when(on, |el| el.ml(px(14.))))
        .into_any_element()
}

fn settings_block(theme: &GraphiteTheme, title: &str, subtitle: Option<&str>, control: Option<AnyElement>, extras: Vec<AnyElement>) -> AnyElement {
    let text = v_stack(2.).flex_1().min_w_0()
        .child(div().text_size(px(theme.type_scale.base_lg)).text_color(theme.fg.to_hsla()).child(title.to_string()))
        .when_some(subtitle, |el, s| el.child(div().text_size(px(theme.type_scale.small)).text_color(theme.fg_faint.to_hsla()).child(s.to_string())));
    let head = h_stack(12.).justify_between().child(text).when_some(control, |el, c| el.child(h_stack(6.).flex_none().child(c)));
    v_stack(6.).py(px(8.)).child(head).children(extras).into_any_element()
}

fn settings_row(theme: &GraphiteTheme, title: &str, subtitle: Option<&str>, control: AnyElement) -> AnyElement {
    settings_block(theme, title, subtitle, Some(control), Vec::new())
}

fn settings_group(theme: &GraphiteTheme, title: &str, rows: Vec<AnyElement>) -> AnyElement {
    let mut body = div().flex().flex_col().px(px(12.));
    for (i, row) in rows.into_iter().enumerate() {
        if i > 0 { body = body.child(Hairline::new(*theme)); }
        body = body.child(row);
    }
    v_stack(6.)
        .child(div().px(px(2.)).text_size(px(theme.type_scale.small)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg_faint.to_hsla()).child(title.to_string()))
        .child(div().flex().flex_col().w_full().rounded(px(theme.metrics.radius_lg)).bg(theme.canvas.to_hsla()).border_1().border_color(theme.rule.to_hsla()).child(body))
        .into_any_element()
}

fn value_text(theme: &GraphiteTheme, text: impl Into<SharedString>, danger: bool) -> AnyElement {
    div().max_w(px(168.)).text_size(px(theme.type_scale.small)).text_color(if danger { theme.danger.to_hsla() } else { theme.fg_dim.to_hsla() }).child(text.into()).into_any_element()
}

fn kbd_chord(theme: &GraphiteTheme, parts: &[String]) -> AnyElement {
    let mut chord = h_stack(3.);
    for (i, part) in parts.iter().enumerate() {
        if i > 0 { chord = chord.child(div().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child("+")); }
        chord = chord.child(KbdPill::new(*theme, part.clone()));
    }
    chord.into_any_element()
}

fn shortcut_parts(s: &Shortcut) -> Vec<String> {
    let mut parts: Vec<String> = [(s.mods.ctrl, "Ctrl"), (s.mods.alt, "Alt"), (s.mods.shift, "Shift"), (s.mods.meta, "Meta")]
        .into_iter().filter_map(|(on, name)| on.then(|| name.to_string())).collect();
    parts.push(s.key.label());
    parts
}

fn shortcut_table() -> Vec<(&'static str, Vec<(&'static str, Vec<Vec<String>>)>)> {
    SHORTCUT_GROUPS.iter().map(|&(title, rows)| {
        let mut out: Vec<_> = rows.iter().filter_map(|&(label, action)| {
            let chords: Vec<_> = BINDINGS.iter().filter(|b| b.action == action).map(|b| shortcut_parts(&b.shortcut)).collect();
            (!chords.is_empty()).then_some((label, chords))
        }).collect();
        if title == "Sessions & tabs" {
            out.push(("Select project", vec![vec!["Ctrl".to_string(), "1–9".to_string()]]));
        }
        (title, out)
    }).collect()
}

impl AppView {
    fn render_switch_group(&self, theme: &GraphiteTheme, title: &str, specs: &[BoolSpec], cx: &mut Context<Self>) -> AnyElement {
        settings_group(theme, title, specs.iter().map(|spec| {
            let toggle = spec.toggle;
            settings_row(theme, spec.title, spec.subtitle, settings_switch(theme, spec.id, (spec.read)(&self.settings), cx, move |this, _, _, cx| this.update_settings(cx, toggle)))
        }).collect())
    }

    fn render_settings_appearance(&self, theme: &GraphiteTheme, cx: &mut Context<Self>) -> AnyElement {
        let theme_items = [AppTheme::Dark, AppTheme::Light].into_iter().map(|c| {
            segmented_choice_chip(theme, format!("settings-theme-{}", c.label().to_lowercase()), c.label(), self.settings.theme == c, cx.listener(move |this, _: &ClickEvent, _, cx| this.set_theme(c, cx)))
        }).collect();
        let surface_items = [DefaultSurface::Chat, DefaultSurface::Tui].into_iter().map(|c| {
            segmented_choice_chip(theme, format!("settings-surface-{}", surface_key(c)), mt_gpui_shell::shell_settings::default_surface_label(c), self.settings.default_surface == c, cx.listener(move |this, _: &ClickEvent, _, cx| this.set_default_surface(c, cx)))
        }).collect();
        let font_stepper = settings_stepper(
            theme, "settings-font-decrease", "settings-font-increase",
            format!("{} px", format_setting_number(self.settings.font_size)), cx,
            |this, cx| this.adjust_font_size(-FONT_SIZE_STEP, cx),
            |this, cx| this.adjust_font_size(FONT_SIZE_STEP, cx),
        );
        let wide = self.settings.chat_width.is_none();
        let chat_width_ctrl = h_stack(8.)
            .when(!wide, |el| el.child(div().id("settings-chat-width-value").text_size(px(theme.type_scale.small)).text_color(theme.fg_dim.to_hsla()).child(self.settings.chat_width_label())))
            .child(segmented_choice_chip(theme, "settings-chat-width-wide", "Wide", wide, cx.listener(|this, _: &ClickEvent, _, cx| this.update_settings(cx, |s| s.set_chat_width(None)))))
            .into_any_element();

        v_stack(16.).children([
            settings_group(theme, "Theme", vec![settings_row(theme, "Theme", Some("Applies to every window, panel and dialog"), segmented_pill_group(theme, theme_items))]),
            settings_group(theme, "Layout", vec![
                settings_row(theme, "Sidebar visible", Some("Projects and workspace groups"), settings_switch(theme, "settings-sidebar-toggle", self.settings.sidebar_visible, cx, |this, _, _, cx| this.toggle_sidebar(cx))),
                settings_row(theme, "Default surface", Some("Where a new session opens"), segmented_pill_group(theme, surface_items)),
            ]),
            settings_group(theme, "Text", vec![
                settings_block(theme, "Font size", Some("Terminal text and chat zoom"), Some(font_stepper), vec![self.slider_control(theme, "panel:settings.font-size", "settings.font-size", cx)]),
                settings_block(theme, "Chat width", Some("850–1600 px, or Wide for the full pane"), Some(chat_width_ctrl), vec![self.slider_control(theme, "panel:settings.chat-width", "settings.chat-width", cx)]),
            ]),
        ]).into_any_element()
    }

    fn render_settings_terminal(&self, theme: &GraphiteTheme, cx: &mut Context<Self>) -> AnyElement {
        let mut shells = vec![segmented_choice_chip(theme, "settings-shell-default", "System default", self.settings.shell.is_none(), cx.listener(|this, _: &ClickEvent, _, cx| this.update_settings(cx, |s| s.shell = None)))];
        for (i, sh) in self.shells.iter().enumerate() {
            let path = sh.path.clone();
            shells.push(segmented_choice_chip(theme, format!("settings-shell-{i}"), sh.label.clone(), self.settings.shell.as_deref() == Some(sh.path.as_str()), cx.listener(move |this, _: &ClickEvent, _, cx| {
                let p = path.clone();
                this.update_settings(cx, |s| s.shell = Some(p));
            })));
        }
        let scrollback = settings_stepper(
            theme, "settings-scrollback-decrease", "settings-scrollback-increase",
            format!("{} lines", self.settings.scrollback), cx,
            |this, cx| this.update_settings(cx, |s| s.set_scrollback(s.scrollback.saturating_sub(1000).max(500))),
            |this, cx| this.update_settings(cx, |s| s.set_scrollback(s.scrollback.saturating_add(1000))),
        );
        v_stack(16.).children([
            settings_group(theme, "Shell", vec![settings_block(theme, "Default shell", Some("Used by every new terminal"), None, vec![wrapping_pill_group(theme, shells)])]),
            settings_group(theme, "Scrollback", vec![settings_row(theme, "Scrollback", Some("Lines kept above the terminal viewport"), scrollback)]),
        ]).into_any_element()
    }

    fn render_settings_notifications(&self, theme: &GraphiteTheme, cx: &mut Context<Self>) -> AnyElement {
        let sounds: Vec<AnyElement> = menu_ui::sound_choices().into_iter().filter(|(s, _, _)| *s != NotificationSound::Mute).map(|(sound, label, id)| {
            segmented_choice_chip(theme, id, label, self.settings.notifications.sound == sound, cx.listener(move |this, _: &ClickEvent, _, cx| this.update_settings(cx, |s| s.set_notification_sound(sound))))
        }).collect();
        let volume = settings_stepper(
            theme, "settings-volume-decrease", "settings-volume-increase",
            format!("{}%", format_setting_number(self.settings.notifications.volume)), cx,
            |this, cx| this.adjust_volume(-VOLUME_STEP, cx),
            |this, cx| this.adjust_volume(VOLUME_STEP, cx),
        );
        v_stack(16.).children([
            self.render_switch_group(theme, "Alerts", &ALERT_SWITCHES, cx),
            self.render_switch_group(theme, "Delivery", &DELIVERY_SWITCHES, cx),
            settings_group(theme, "Sound", vec![
                settings_block(theme, "Sound", None, None, vec![wrapping_pill_group(theme, sounds)]),
                settings_block(theme, "Volume", None, Some(volume), vec![self.slider_control(theme, "panel:notify.volume", "notify.volume", cx)]),
                settings_row(theme, "Mute", None, settings_switch(theme, "settings-mute-toggle", self.settings.notifications.sound == NotificationSound::Mute, cx, |this, _, _, cx| this.toggle_mute(cx))),
                settings_row(theme, "Test", Some("Play the selected sound once"), Button::new(*theme, "settings-play-sound", "Play test sound").ghost().sm().on_click(cx.listener(|this, _, _, cx| this.play_test_sound(cx))).into_any_element()),
            ]),
        ]).into_any_element()
    }

    fn render_settings_plugins(&self, theme: &GraphiteTheme, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = [
            ("Bots", Some("Automation runs and bot threads"), "settings-plugin-bots", self.settings.plugins.bots, PluginSurface::Bots),
            (if self.settings.plugins.bots { "Groups" } else { "Groups (requires Bots)" }, Some("Changes apply immediately and persist"), "settings-plugin-groups", self.settings.plugins.bots && self.settings.plugins.groups, PluginSurface::Groups),
            ("Workflows", None, "settings-plugin-workflows", self.settings.plugins.workflows, PluginSurface::Workflows),
        ].into_iter().map(|(t, sub, id, on, surface)| {
            settings_row(theme, t, sub, settings_switch(theme, id, on, cx, move |this, _, w, cx| this.toggle_plugin(surface, w, cx)))
        }).collect();
        rows.push(settings_row(
            theme,
            "Presentation Reviewer",
            Some("Review .pptx decks side-by-side and send comments to agents"),
            settings_switch(
                theme,
                "settings-plugin-pptx-reviewer",
                self.settings.plugins.pptx_reviewer,
                cx,
                |this, _, _, cx| this.toggle_pptx_reviewer(cx),
            ),
        ));
        v_stack(16.).child(settings_group(theme, "Built-in surfaces", rows)).into_any_element()
    }

    fn render_settings_shortcuts(&self, theme: &GraphiteTheme) -> AnyElement {
        v_stack(16.).children(shortcut_table().into_iter().map(|(title, rows)| {
            settings_group(theme, title, rows.into_iter().map(|(label, chords)| {
                settings_row(theme, label, None, v_stack(4.).items_end().children(chords.iter().map(|c| kbd_chord(theme, c))).into_any_element())
            }).collect())
        })).into_any_element()
    }

    fn render_settings_updates(&self, theme: &GraphiteTheme, cx: &mut Context<Self>) -> AnyElement {
        let is_err = matches!(self.update_phase, UpdatePhase::Failed { .. });
        let version = updates::version_label();
        let mut groups = vec![settings_group(theme, "Version", vec![
            div().id("settings-version").child(settings_row(theme, "Version", Some(version.as_str()), Button::new(*theme, "settings-check-updates", "Check for updates").ghost().sm().on_click(cx.listener(|this, _, _, cx| this.request_update_check(cx))).into_any_element())).into_any_element(),
            div().id("settings-update-status").child(settings_row(theme, "Status", None, value_text(theme, updates::phase_status_line(&self.update_phase), is_err))).into_any_element(),
        ])];

        if let Some(prompt) = updates::prompt_for(&self.update_phase) {
            let mut card = v_stack(8.).py(px(10.))
                .child(div().text_size(px(theme.type_scale.small)).font_weight(FontWeight::SEMIBOLD).text_color(if prompt.is_error { theme.danger.to_hsla() } else { theme.fg.to_hsla() }).child(prompt.title.clone()))
                .child(div().text_size(px(theme.type_scale.small)).text_color(theme.fg_dim.to_hsla()).child(prompt.note.clone()));
            if !prompt.notes.trim().is_empty() {
                card = card.child(div().id("settings-update-notes").max_h(px(140.)).overflow_y_scroll().p(px(8.)).rounded(px(theme.metrics.radius)).bg(theme.surface.to_hsla()).border_1().border_color(theme.rule.to_hsla()).text_size(px(theme.type_scale.micro)).text_color(theme.fg_dim.to_hsla()).child(prompt.notes.clone()));
            }
            if prompt.is_error && updates::is_not_installed_error(&prompt.note) {
                card = card.child(Callout::new(*theme, Tone::Warn, "Not installed: update from npm instead of replacing this build."));
            }
            let confirm_text = prompt.confirm_label.clone().unwrap_or_else(|| "OK".to_string());
            let mut actions: Vec<AnyElement> = Vec::new();
            if prompt.busy {
                card = card.child(Callout::new(*theme, Tone::Neutral, "Checking for updates"));
            } else if prompt.is_error {
                if updates::retry_command(&self.update_phase).is_some() {
                    actions.push(Button::new(*theme, "settings-update-retry", "Retry").primary().sm().on_click(cx.listener(|this, _, _, cx| this.retry_update(cx))).into_any_element());
                }
                actions.push(Button::new(*theme, "settings-update-dismiss", confirm_text).ghost().sm().on_click(cx.listener(|this, _, _, cx| this.dismiss_update(cx))).into_any_element());
            } else {
                actions.push(Button::new(*theme, "settings-update-confirm", confirm_text).primary().sm().on_click(cx.listener(|this, _, _, cx| this.confirm_update(cx))).into_any_element());
            }
            if !actions.is_empty() { card = card.child(h_stack(6.).children(actions)); }
            groups.push(settings_group(theme, "Update", vec![card.into_any_element()]));
        }

        let data_path = self.workspace.path.display().to_string();
        groups.push(settings_group(theme, "Data", vec![settings_row(theme, "Data folder", Some(data_path.as_str()), Button::new(*theme, "settings-open-data", "Open data folder").ghost().sm().on_click(cx.listener(|this, _, _, cx| this.open_data_dir(cx))).into_any_element())]));
        v_stack(16.).children(groups).into_any_element()
    }

    fn render_settings_about(&self, theme: &GraphiteTheme) -> AnyElement {
        let caps = platform_capabilities();
        let mut groups = vec![
            settings_group(theme, "Application", vec![
                settings_row(theme, "MultiTerminals", Some("GPUI desktop shell"), value_text(theme, updates::version_label(), false)),
                settings_row(theme, "State file", Some("Everything this app persists"), value_text(theme, self.workspace.path.display().to_string(), false)),
            ]),
            div().id("settings-platform-info").child(settings_group(theme, "Platform", [
                ("System", platform_name()),
                ("Window flash", capability_label(caps.window_flash)),
                ("Bundled sounds", capability_label(caps.bundled_sounds)),
                ("Desktop toast", capability_label(cfg!(windows))),
            ].into_iter().map(|(k, v)| settings_row(theme, k, None, value_text(theme, v, false))).collect())).into_any_element(),
        ];
        let mut diag = Vec::new();
        if let Some(p) = &self.workspace.problem { diag.push(settings_row(theme, "Problem", None, value_text(theme, p.clone(), true))); }
        if let Some(k) = &self.workspace.kept_as { diag.push(settings_row(theme, "Kept as", None, value_text(theme, k.display().to_string(), false))); }
        if !diag.is_empty() { groups.push(settings_group(theme, "Diagnostics", diag)); }
        v_stack(16.).children(groups).into_any_element()
    }

    pub(in crate::app) fn render_settings(&self, theme: &GraphiteTheme, as_overlay: bool, cx: &mut Context<Self>) -> AnyElement {
        let section = settings_section();
        let meta = section.meta();
        let (hover_bg, active_bg) = (theme.row_hover.to_hsla(), theme.row_active.to_hsla());

        let nav = v_stack(4.)
            .w(px(SETTINGS_NAV_W)).flex_none().p(px(12.)).border_r_1().border_color(theme.rule.to_hsla())
            .children(SECTION_META.iter().map(|item| {
                let candidate = item.section;
                let active = candidate == section;
                h_stack(8.)
                    .id(SharedString::from(format!("settings-nav-{}", item.key)))
                    .h(px(28.)).px(px(8.)).rounded(px(theme.metrics.radius)).cursor_pointer()
                    .when(active, |el| el.bg(active_bg).text_color(theme.fg.to_hsla()).font_weight(FontWeight::MEDIUM))
                    .when(!active, |el| el.text_color(theme.fg_dim.to_hsla()).hover(move |s| s.bg(hover_bg)))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| { set_settings_section(candidate); cx.notify(); }))
                    .child(Icon::new(item.icon).with_size(px(14.)))
                    .child(div().flex_1().min_w_0().text_ellipsis().child(item.label))
            }));

        let header = h_stack(8.)
            .justify_between().px(px(16.)).py(px(12.)).border_b_1().border_color(theme.rule.to_hsla())
            .child(
                v_stack(2.).flex_1().min_w_0()
                    .child(div().text_size(px(theme.type_scale.dialog)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg.to_hsla()).child(meta.label))
                    .child(div().text_size(px(theme.type_scale.small)).text_color(theme.fg_faint.to_hsla()).child(meta.subtitle)),
            )
            .child(icon_button(theme, "settings-close", IconName::X, "Close settings", cx, |this, cx| {
                this.settings_open = false;
                cx.notify();
            }));

        let content = match section {
            SettingsSection::Appearance => self.render_settings_appearance(theme, cx),
            SettingsSection::Terminal => self.render_settings_terminal(theme, cx),
            SettingsSection::Notifications => self.render_settings_notifications(theme, cx),
            SettingsSection::Plugins => self.render_settings_plugins(theme, cx),
            SettingsSection::Shortcuts => self.render_settings_shortcuts(theme),
            SettingsSection::Updates => self.render_settings_updates(theme, cx),
            SettingsSection::About => self.render_settings_about(theme),
        };

        let mut panel = div()
            .id("settings-panel")
            .w(px(SETTINGS_PANEL_W)).h_full().flex_none().flex().flex_row()
            .bg(theme.surface.to_hsla()).border_l_1()
            .border_color(if as_overlay { theme.rule_strong.to_hsla() } else { theme.rule.to_hsla() })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(nav)
            .child(
                div().flex_1().min_w_0().flex().flex_col().child(header).child(
                    div().id("settings-content").flex_1().min_h_0().overflow_y_scroll().px(px(16.)).py(px(16.)).child(content),
                ),
            );

        if as_overlay {
            panel = panel.shadow(theme.shadow.to_box_shadows());
            div()
                .id("settings-overlay")
                .absolute().top(px(theme.metrics.bar_h)).left(px(0.)).right(px(0.)).bottom(px(0.))
                .flex().flex_row().justify_end().bg(theme.scrim.to_hsla()).occlude()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| { this.settings_open = false; cx.notify(); }))
                .child(panel)
                .into_any_element()
        } else {
            panel.into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_sections_round_trip_through_their_index() {
        for section in SettingsSection::ALL {
            assert_eq!(SettingsSection::from_index(section.index()), section);
            assert!(!section.meta().key.is_empty());
            assert!(!section.meta().label.is_empty());
            assert!(!section.meta().subtitle.is_empty());
        }
        assert_eq!(SettingsSection::from_index(200), SettingsSection::Appearance);
    }

    #[test]
    fn the_selected_section_is_view_state_only() {
        let previous = settings_section();
        set_settings_section(SettingsSection::Updates);
        assert_eq!(settings_section(), SettingsSection::Updates);
        set_settings_section(previous);
        assert_eq!(settings_section(), previous);
    }

    #[test]
    fn shortcut_parts_list_modifiers_before_the_key() {
        let chord = Shortcut::new(mt_gpui_shell::shortcuts::Modifiers::CTRL_SHIFT, mt_gpui_shell::shortcuts::Key::Letter('D'));
        assert_eq!(shortcut_parts(&chord), vec!["Ctrl", "Shift", "D"]);
        let escape = Shortcut::new(mt_gpui_shell::shortcuts::Modifiers::NONE, mt_gpui_shell::shortcuts::Key::Escape);
        assert_eq!(shortcut_parts(&escape), vec!["Escape"]);
    }

    #[test]
    fn shortcut_table_lists_the_bindings_and_collapses_project_digits() {
        let table = shortcut_table();
        let labels: Vec<&str> = table.iter().flat_map(|(_, rows)| rows.iter().map(|(label, _)| *label)).collect();
        for expected in ["New terminal", "Split down", "Settings", "Copy selection", "Select project"] {
            assert!(labels.contains(&expected), "missing {expected}");
        }
        for (_, rows) in &table {
            for (label, chords) in rows {
                assert!(!chords.is_empty(), "{label} has no chord");
            }
        }
        let project = table.iter().flat_map(|(_, rows)| rows.iter()).find(|(l, _)| *l == "Select project").expect("project row");
        assert_eq!(project.1, vec![vec!["Ctrl".to_string(), "1–9".to_string()]]);
        let next = table.iter().flat_map(|(_, rows)| rows.iter()).find(|(l, _)| *l == "Next tab").expect("next tab row");
        assert_eq!(next.1.len(), 2);
    }
}
