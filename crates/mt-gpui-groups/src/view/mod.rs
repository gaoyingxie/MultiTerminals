//! `GroupsView`: GPUI surface for the Bot Groups plugin.
//!
//! Built on [`mt_gpui_ui`] Graphite primitives and split into focused submodules:
//! - [`actions`] — background backend jobs, turn poller and input syncing
//! - [`sidebar`] — standalone collapsible sidebar + Bots-embedded sidebar section
//! - [`chat_area`] — group header, reply cards, timeline and `@mention` composer
//! - [`inspector`] — Members & Routing settings + GROUP.md / artifacts drawer
//! - [`modals`] — New Group & Delete confirmation dialogs via [`mt_gpui_ui::ModalShell`]

mod actions;
mod chat_area;
mod inspector;
mod modals;
mod sidebar;
#[cfg(test)]
mod view_tests;

use std::collections::HashMap;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, App, ClickEvent, Context, Div, Entity, EventEmitter, FontWeight, Hsla,
    IntoElement, Render, SharedString, Subscription, Window,
};
use mt_gpui_chat::markdown::MarkdownDoc;
use mt_gpui_chat::view::markdown_view;
use mt_gpui_chat::view::visual::VisualDirective;
use mt_gpui_theme::gpui_compat::{
    new_input_state, new_textarea_state, svg_icon, Icon, InputEvent, InputState, TextAreaSpec,
    TextareaState,
};
use mt_gpui_theme::{Color, GraphiteTheme};
use mt_gpui_ui::{
    AvatarCircle, Button, Callout, EmptyState, SegmentedControl, SegmentedOption, Tone,
};
use mt_plugin_bots::types::{BotAccentColor, BotRecord};
use mt_plugin_groups::groups::BotGroupReplyMode;

use crate::avatar::{GroupFace, ResolvedGroupAvatar};
use crate::backend::GroupsBackend;
use crate::state::{GroupDotState, GroupsUiState};

pub use sidebar::{render_groups_sidebar_section, GroupsSidebarRenderOpts};

pub(super) const TIMELINE_MAX_WIDTH: f32 = 820.0;
pub(super) const ICON_USERS: &str = "icons/users.svg";
pub(super) const ICON_PLUS: &str = "icons/plus.svg";
pub(super) const ICON_MESSAGE: &str = "icons/message-square.svg";
pub(super) const ICON_CIRCLE_ALERT: &str = "icons/circle-alert.svg";
pub(super) const ICON_TRASH: &str = "icons/trash.svg";
pub(super) const ICON_FILE_TEXT: &str = "icons/file-text.svg";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupsViewEvent {
    GroupSelected { group_id: String },
    CreateGroupRequested,
}

pub(super) fn svg(path: &'static str, size: f32, color: Hsla) -> Icon { svg_icon(path, size, color) }

pub(super) fn muted_text(size: f32, color: Color, text: impl Into<SharedString>) -> Div {
    div().text_size(px(size)).text_color(color.to_hsla()).child(text.into())
}

pub(super) fn accent_color(theme: &GraphiteTheme, accent: Option<BotAccentColor>) -> Hsla {
    let Some(accent) = accent else { return theme.accent.to_hsla(); };
    let (dark_hex, light_hex) = match accent {
        BotAccentColor::Blue => (0x8cb0f4, 0x2f5fd0),
        BotAccentColor::Amber => (0xdfb462, 0x96660f),
        BotAccentColor::Green => (0x72c97a, 0x2a7a38),
        BotAccentColor::Purple => (0xbca0f5, 0x6b46c1),
        BotAccentColor::Rose => (0xea788c, 0xb8324f),
        BotAccentColor::Teal => (0x63c4d0, 0x1d7682),
    };
    Color::hex(if theme.scheme.is_dark() { dark_hex } else { light_hex }).to_hsla()
}

pub(super) fn accent_for_bot(theme: &GraphiteTheme, bot: Option<&BotRecord>) -> Hsla {
    accent_color(theme, bot.map(|b| b.accent_color))
}

pub(super) fn accent_for_bot_id(theme: &GraphiteTheme, bots: &[BotRecord], bot_id: &str) -> Hsla {
    accent_for_bot(theme, bots.iter().find(|b| b.id == bot_id))
}

pub(super) fn avatar_el(theme: &GraphiteTheme, avatar: &ResolvedGroupAvatar, accent: Hsla, size: f32) -> AvatarCircle {
    AvatarCircle::new(*theme, avatar.clone(), accent, size)
}

pub(super) fn group_avatar_stack(
    theme: &GraphiteTheme,
    faces: &[GroupFace],
    bots: &[BotRecord],
    size: f32,
    fallback: &str,
) -> AnyElement {
    if faces.is_empty() {
        return div()
            .flex_none().flex().items_center().justify_center()
            .size(px(size)).rounded(px(theme.metrics.radius))
            .border_1().border_color(theme.rule_strong.to_hsla()).bg(theme.canvas.to_hsla())
            .text_size(px((size * 0.34).max(9.0))).font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.fg_faint.to_hsla())
            .child(SharedString::from(initials(fallback)))
            .into_any_element();
    }
    let scale = size / 28.0;
    let spots: &[(f32, f32, f32)] = match faces.len() {
        1 => &[(4., 4., 20.)],
        2 => &[(11., 0., 17.), (0., 10., 18.)],
        _ => &[(14., 0., 14.), (0., 3., 15.), (5., 15., 13.)],
    };
    let mut stack = div().flex_none().relative().size(px(size));
    for (idx, face) in faces.iter().enumerate() {
        let (x, y, slot) = spots[idx.min(spots.len() - 1)];
        let accent = if face.more_count.is_some() { theme.accent.to_hsla() } else { accent_for_bot_id(theme, bots, &face.key) };
        let d = slot * scale;
        stack = stack.child(
            div()
                .absolute().left(px(x * scale)).top(px(y * scale)).size(px(d)).rounded(px(d / 2.0))
                .when(idx > 0, |el| el.border_1().border_color(theme.surface.to_hsla()))
                .child(avatar_el(theme, &face.avatar, accent, d)),
        );
    }
    stack.into_any_element()
}

pub(super) fn identity_tag(theme: &GraphiteTheme, text: impl Into<SharedString>) -> Div {
    div()
        .flex_none().px(px(5.)).py(px(1.)).rounded(px(3.))
        .border_1().border_color(theme.rule.to_hsla()).bg(theme.canvas.to_hsla())
        .text_size(px(theme.type_scale.micro)).font_weight(FontWeight::MEDIUM)
        .line_height(gpui::relative(1.0)).whitespace_nowrap().text_color(theme.fg_faint.to_hsla())
        .child(text.into())
}

pub(super) fn checkbox_box(theme: &GraphiteTheme, checked: bool) -> Div {
    div()
        .flex_none().flex().items_center().justify_center().size(px(15.)).rounded(px(3.)).border_1()
        .border_color(if checked { theme.accent } else { theme.divider }.to_hsla())
        .bg(if checked { theme.accent_wash.to_hsla() } else { gpui::transparent_black() })
        .when(checked, |d| d.child(svg("icons/check.svg", 10., theme.accent.to_hsla())))
}

pub(super) fn notify_preview_parts(summary: &str) -> Option<(&'static str, &str)> {
    summary.strip_prefix("Will reply:").map(|rest| ("Will reply:", rest.trim_start()))
}

pub(super) fn composer_hint(reason: Option<&'static str>) -> (&'static str, bool) {
    match reason {
        None | Some("Type a message to send.") => ("Enter to send · Shift+Enter for a new line", false),
        Some(blocker) => (blocker, true),
    }
}

pub(super) fn reply_mode_segment_label(mode: BotGroupReplyMode) -> &'static str {
    match mode {
        BotGroupReplyMode::Bot => "Single",
        BotGroupReplyMode::All => "All bots",
        BotGroupReplyMode::Mentions => "@Mentions",
    }
}

pub(super) fn reply_mode_options() -> Vec<SegmentedOption<BotGroupReplyMode>> {
    [BotGroupReplyMode::Bot, BotGroupReplyMode::All, BotGroupReplyMode::Mentions]
        .into_iter()
        .map(|mode| SegmentedOption::new(mode, reply_mode_segment_label(mode)))
        .collect()
}

pub(super) fn reply_mode_segmented(
    theme: GraphiteTheme,
    id_prefix: impl Into<SharedString>,
    selected: BotGroupReplyMode,
    cx: &Context<GroupsView>,
    on_select: impl Fn(&mut GroupsView, BotGroupReplyMode, &mut Window, &mut Context<GroupsView>) + 'static,
) -> SegmentedControl<BotGroupReplyMode> {
    let weak = cx.entity().downgrade();
    SegmentedControl::new(theme, id_prefix, reply_mode_options(), selected).on_select(move |mode, w, cx| {
        if let Some(view) = weak.upgrade() {
            view.update(cx, |this, cx| on_select(this, mode, w, cx));
        }
    })
}

pub(super) fn dot_color(theme: &GraphiteTheme, state: GroupDotState) -> Color {
    match state {
        GroupDotState::Running => theme.accent,
        GroupDotState::Stopped => theme.warn,
        GroupDotState::Active => theme.ok,
        GroupDotState::Paused => theme.fg_faint,
    }
}

pub(super) fn char_index_for_byte(text: &str, byte: usize) -> usize {
    let mut b = byte.min(text.len());
    while b > 0 && !text.is_char_boundary(b) { b -= 1; }
    text[..b].chars().count()
}

pub(super) fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().filter(|w| !w.is_empty()).collect();
    match words.as_slice() {
        [] => "#".to_string(),
        [only] => only.chars().take(2).collect::<String>().to_uppercase(),
        [a, b, ..] => format!("{}{}", a.chars().next().unwrap_or('#'), b.chars().next().unwrap_or('#')).to_uppercase(),
    }
}

/// The GPUI entity. Hosts embed it directly and supply a [`GroupsBackend`].
pub struct GroupsView {
    pub(super) state: GroupsUiState,
    pub(super) backend: GroupsBackend,
    pub(super) theme: GraphiteTheme,
    pub(super) composer_input: Entity<TextareaState>,
    pub(super) new_name_input: Entity<InputState>,
    pub(super) rename_input: Entity<InputState>,
    pub(super) charter_input: Entity<TextareaState>,
    pub(super) artifact_input: Entity<TextareaState>,
    pub(super) new_artifact_input: Entity<InputState>,
    markdown: HashMap<String, MarkdownDoc>,
    embed_in_bots_sidebar: bool,
    sidebar_collapsed: bool,
    pub(super) standalone_sidebar_collapsed: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<GroupsViewEvent> for GroupsView {}

impl GroupsView {
    pub fn new(backend: GroupsBackend, theme: GraphiteTheme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mode = backend.mode();
        let composer_input = cx.new(|cx| {
            new_textarea_state(
                window, cx,
                TextAreaSpec::new("Message the group… Type @ to mention a bot (Enter to send, Shift+Enter for new line)")
                    .submit_on_enter(true).auto_grow(1, 6),
            )
        });
        let new_name_input = cx.new(|cx| new_input_state(window, cx, "e.g. Release Review Crew"));
        let rename_input = cx.new(|cx| new_input_state(window, cx, "Group name"));
        let charter_input = cx.new(|cx| {
            new_textarea_state(window, cx, TextAreaSpec::new("Shared GROUP.md charter visible to every bot in this group…").auto_grow(6, 24))
        });
        let artifact_input = cx.new(|cx| new_textarea_state(window, cx, TextAreaSpec::new("Artifact contents…").auto_grow(6, 24)));
        let new_artifact_input = cx.new(|cx| new_input_state(window, cx, "e.g. notes/plan.md"));

        let subscriptions = vec![
            cx.subscribe_in(&composer_input, window, |this, input, event: &InputEvent, w, cx| match event {
                InputEvent::Change => {
                    let value = input.read(cx).value().to_string();
                    let cursor = char_index_for_byte(&value, input.read(cx).cursor());
                    if let Some(gid) = this.state.selected_group_id.clone() {
                        let prev = (this.state.composer_can_send(&gid), this.state.draft_preview(&gid), this.state.mention.clone());
                        this.state.set_draft(&gid, value, cursor);
                        let next = (this.state.composer_can_send(&gid), this.state.draft_preview(&gid), this.state.mention.clone());
                        if prev != next { cx.notify(); }
                    }
                }
                InputEvent::PressEnter { shift, .. } if !*shift => {
                    if this.state.mention.is_open() { this.accept_mention(w, cx); } else { this.send_active_group(w, cx); }
                }
                _ => {}
            }),
            cx.subscribe_in(&new_name_input, window, |this, input, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.state.new_group.name = input.read(cx).value().to_string();
                    this.state.new_group.error = None;
                    cx.notify();
                }
            }),
            cx.subscribe_in(&rename_input, window, |this, input, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    if let Some(r) = this.state.rename.as_mut() { r.value = input.read(cx).value().to_string(); r.error = None; }
                    cx.notify();
                }
            }),
            cx.subscribe_in(&charter_input, window, |this, input, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    if let Some(gid) = this.state.selected_group_id.clone() {
                        let f = this.state.ensure_files_state(&gid);
                        f.charter_draft = input.read(cx).value().to_string();
                        f.charter_saved_notice = false;
                        cx.notify();
                    }
                }
            }),
            cx.subscribe_in(&artifact_input, window, |this, input, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    if let Some(gid) = this.state.selected_group_id.clone() {
                        let f = this.state.ensure_files_state(&gid);
                        f.file_draft = input.read(cx).value().to_string();
                        f.file_saved_notice = false;
                        cx.notify();
                    }
                }
            }),
            cx.subscribe_in(&new_artifact_input, window, |this, input, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    if let Some(gid) = this.state.selected_group_id.clone() {
                        let f = this.state.ensure_files_state(&gid);
                        f.new_file_path = input.read(cx).value().to_string();
                        f.new_file_error = None;
                        cx.notify();
                    }
                }
            }),
        ];

        let mut view = Self {
            state: GroupsUiState::new(mode),
            backend, theme, composer_input, new_name_input, rename_input,
            charter_input, artifact_input, new_artifact_input,
            markdown: HashMap::new(),
            embed_in_bots_sidebar: false,
            sidebar_collapsed: false,
            standalone_sidebar_collapsed: false,
            _subscriptions: subscriptions,
        };
        view.refresh_all(window, cx);
        view.start_turn_poller(cx);
        view
    }

    pub fn state(&self) -> &GroupsUiState { &self.state }
    pub fn backend(&self) -> &GroupsBackend { &self.backend }
    pub fn theme(&self) -> &GraphiteTheme { &self.theme }
    pub fn composer_input(&self) -> &Entity<TextareaState> { &self.composer_input }
    pub fn embeds_in_bots_sidebar(&self) -> bool { self.embed_in_bots_sidebar }
    pub fn sidebar_collapsed(&self) -> bool { self.sidebar_collapsed }
    pub fn close_any_modal(&mut self) -> bool { self.state.close_any_modal() }

    pub fn set_embed_in_bots_sidebar(&mut self, embedded: bool, cx: &mut Context<Self>) {
        if self.embed_in_bots_sidebar != embedded { self.embed_in_bots_sidebar = embedded; cx.notify(); }
    }

    pub fn set_sidebar_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        if self.sidebar_collapsed != collapsed { self.sidebar_collapsed = collapsed; cx.notify(); }
    }

    pub fn render_sidebar_section(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.render_sidebar_section_active(true, cx)
    }

    pub fn render_sidebar_section_active(&mut self, active_surface: bool, cx: &mut Context<Self>) -> AnyElement {
        self.render_sidebar_section_inner(self.sidebar_collapsed, active_surface, cx)
    }

    pub fn set_theme(&mut self, theme: GraphiteTheme, cx: &mut Context<Self>) {
        self.theme = theme;
        for doc in self.markdown.values_mut() { doc.set_scheme(theme.scheme); }
        cx.notify();
    }

    pub(super) fn render_markdown(&mut self, key: &str, text: &str, theme: &GraphiteTheme) -> AnyElement {
        let doc = self.markdown.entry(key.to_string()).or_insert_with(|| MarkdownDoc::with_scheme(theme.scheme));
        doc.set_scheme(theme.scheme);
        doc.set_source(text);
        let cb = Rc::new(|_: &VisualDirective, _: &mut Window, _: &mut App| {});
        markdown_view::render_blocks(doc.blocks(), theme, &format!("group-md-{key}"), cb)
    }
}

fn status_banner(
    theme: GraphiteTheme,
    tone: Tone,
    icon_path: &'static str,
    icon_color: Color,
    message: String,
    dismiss_id: &'static str,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div().flex_none().px(px(16.)).pt(px(8.)).child(
        Callout::new(theme, tone, message)
            .icon(svg(icon_path, 13., icon_color.to_hsla()))
            .action(Button::new(theme, dismiss_id, "Dismiss").ghost().xs().on_click(on_dismiss)),
    )
}

impl Render for GroupsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let window_w = window.viewport_size().width.as_f32();
        let narrow = window_w.is_finite() && window_w > 0.0 && window_w < 1180.0;
        let sidebar = (!self.embed_in_bots_sidebar).then(|| self.render_sidebar(window_w, cx));
        let selected_group = self.state.selected_group().cloned();

        let mut main = div().flex_1().min_w_0().h_full().flex().flex_col();
        if let Some(group) = &selected_group {
            main = main.child(self.render_header(group, cx));
            if let Some(err) = self.state.status_error.clone() {
                main = main.child(status_banner(
                    theme, Tone::Danger, ICON_CIRCLE_ALERT, theme.danger, err, "dismiss-error",
                    cx.listener(|this, _: &ClickEvent, _, cx| { this.state.clear_error(); cx.notify(); }),
                ));
            }
            if let Some(notice) = self.state.notice.clone() {
                main = main.child(status_banner(
                    theme, Tone::Accent, ICON_MESSAGE, theme.accent, notice, "dismiss-notice",
                    cx.listener(|this, _: &ClickEvent, _, cx| { this.state.notice = None; cx.notify(); }),
                ));
            }
            let timeline = self.render_timeline(group, cx);
            let composer = self.render_composer(cx);
            main = main.child(timeline).child(composer);
        } else {
            main = main.child(
                div().flex_1().flex().items_center().justify_center().p(px(24.)).child(
                    EmptyState::new(theme, "No group selected", "Create a group to chat with multiple bots in one shared timeline.")
                        .icon(svg(ICON_USERS, 20., theme.fg_faint.to_hsla()))
                        .action(
                            Button::new(theme, "groups-empty-new", "New Group").primary().sm()
                                .icon(svg(ICON_PLUS, 12., theme.accent.to_hsla()))
                                .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.open_new_group(w, cx))),
                        ),
                ),
            );
        }

        let right = selected_group.as_ref().and_then(|group| {
            let gid = group.id.clone();
            let (settings_open, files_open) = (self.state.settings_open, self.state.files_state(&gid).is_some_and(|f| f.open));
            (settings_open || files_open).then(|| {
                // Members & Routing and Files & Charter are mutually exclusive:
                // exactly one body is rendered, never both stacked.
                let body = if settings_open { self.render_settings_panel(group, cx) } else { self.render_files_panel(&gid, cx) };
                div()
                    .id("groups-right-panel").flex_none().w(px(360.)).h_full().flex().flex_col().overflow_y_scroll()
                    .bg(theme.canvas.to_hsla()).border_l_1().border_color(theme.rule.to_hsla())
                    .child(body)
                    .into_any_element()
            })
        });

        let mut root = div().relative().size_full().flex().flex_row().bg(theme.canvas.to_hsla()).text_color(theme.fg.to_hsla());
        if let Some(sb) = sidebar { root = root.child(sb); }
        root = root.child(main);
        if let Some(right) = right {
            root = if narrow {
                root.child(
                    div()
                        .id("groups-right-overlay-scrim")
                        .absolute().top(px(0.)).left(px(0.)).size_full().flex().flex_row().justify_end()
                        .bg(theme.scrim.to_hsla())
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(gid) = this.state.selected_group_id.clone() { this.state.close_right_panels(&gid); }
                            cx.notify();
                        }))
                        .child(
                            div().id("groups-right-overlay-shell").h_full()
                                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.stop_propagation()))
                                .child(right),
                        ),
                )
            } else {
                root.child(right)
            };
        }

        if self.state.new_group.open {
            root = root.child(self.render_new_group_modal(cx));
        } else if let Some(group) = &selected_group {
            if self.state.delete_confirm_id.as_deref() == Some(group.id.as_str()) {
                root = root.child(self.render_delete_modal(group, cx));
            }
        }

        root.capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, w, cx| {
            let key = event.keystroke.key.as_str();
            if this.state.new_group.open || this.state.delete_confirm_id.is_some() {
                if key == "escape" && this.state.close_any_modal() { cx.stop_propagation(); cx.notify(); }
                return;
            }
            if this.state.mention.is_open() {
                match key {
                    "escape" => { this.state.close_mention(); cx.stop_propagation(); cx.notify(); }
                    "tab" => { this.accept_mention(w, cx); cx.stop_propagation(); }
                    "up" | "down" => {
                        this.state.move_mention_selection(if key == "down" { 1 } else { -1 });
                        cx.stop_propagation();
                        cx.notify();
                    }
                    _ => {}
                }
            }
        }))
    }
}
