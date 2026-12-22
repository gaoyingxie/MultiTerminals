//! Shared Graphite chrome helpers for the chat surface built on `mt-gpui-ui`.

use gpui::prelude::*;
use gpui::{div, px, relative, AnyElement, ClickEvent, Context, FontWeight, Hsla, SharedString, Window};
use gpui_component::tooltip::Tooltip;
use gpui_component::{Icon, IconName, Sizable};
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};
use mt_gpui_ui::{
    bot_fallback_initials, h_stack, parse_avatar, resolve_avatar, tone_palette, v_stack,
    AvatarCircle, ResolvedAvatar, Tone,
};

use super::{ChatPersona, ChatView, ChatViewEvent, ComposerPickerKind};
use crate::model::quote::stamp_now;
use crate::model::reply::{ChatReplyRef, ChatReplyRole};
use crate::model::types::SubagentStatus;

/// Idle colour, hover colour and hover background of an icon button.
#[derive(Clone, Copy)]
pub(crate) struct IconColors(pub Hsla, pub Hsla, pub Hsla);

/// Quiet text span at a given font size and colour.
pub(crate) fn label(size: f32, color: Hsla, text: impl Into<SharedString>) -> gpui::Div {
    div().text_size(px(size)).text_color(color).child(text.into())
}

/// Small semibold section/caption label.
pub(crate) fn heading_label(size: f32, color: Hsla, text: impl Into<SharedString>) -> gpui::Div {
    label(size, color, text).font_weight(FontWeight::SEMIBOLD)
}

/// Monospace surface card used for tool output, JSON payloads and step logs.
pub(crate) fn mono_box(theme: &GraphiteTheme, text: impl Into<SharedString>) -> AnyElement {
    div()
        .p(px(6.))
        .rounded(px(theme.metrics.radius))
        .border_1()
        .border_color(theme.rule.to_hsla())
        .bg(theme.surface.to_hsla())
        .font_family(SharedString::from(MONO_FONT_FAMILY))
        .text_size(px(theme.type_scale.micro))
        .text_color(theme.fg_dim.to_hsla())
        .whitespace_normal()
        .child(text.into())
        .into_any_element()
}

pub(crate) fn subagent_tone(status: SubagentStatus) -> Tone {
    match status {
        SubagentStatus::Running => Tone::Accent,
        SubagentStatus::Failed => Tone::Danger,
        SubagentStatus::Done => Tone::Ok,
    }
}

pub(crate) fn run_status_color(theme: &GraphiteTheme, has_error: bool, is_active: bool) -> Hsla {
    if has_error {
        theme.danger.to_hsla()
    } else if is_active {
        theme.accent.to_hsla()
    } else {
        theme.fg_dim.to_hsla()
    }
}

pub(crate) fn format_reply_source(reply: &ChatReplyRef) -> String {
    let role = if reply.role == ChatReplyRole::User { "Your message" } else { "Assistant reply" };
    match reply.at.map(stamp_now).filter(|w| !w.is_empty()) {
        Some(when) => format!("{role} · {when}"),
        None => role.to_string(),
    }
}

pub(crate) fn persona_accent(color: &str) -> Hsla {
    let hex = match color {
        "amber" => 0xe5a039,
        "green" => 0x3fb97a,
        "purple" => 0x9b72f2,
        "rose" => 0xe56582,
        "teal" => 0x2fb8b0,
        _ => 0x4f8ff7,
    };
    mt_gpui_theme::Color::hex(hex).to_hsla()
}

/// Render a bot/chat persona avatar using `mt_gpui_ui::AvatarCircle` + shared cache.
pub(crate) fn render_persona_avatar(
    theme: &GraphiteTheme,
    persona: &ChatPersona,
    size: f32,
) -> AnyElement {
    let accent = persona_accent(&persona.accent_color);
    let raw = persona.avatar.trim();
    let resolved = if !raw.is_empty() && parse_avatar(raw).is_some() {
        resolve_avatar(None, &persona.name, Some(raw), None)
    } else if !raw.is_empty() && raw.chars().count() <= 4 {
        ResolvedAvatar {
            kind: "emoji",
            mascot_id: None,
            data_url: None,
            emoji: Some(raw.to_string()),
            fallback: bot_fallback_initials(&persona.name, Some(raw)),
        }
    } else {
        let fallback = persona.name.chars().filter(|c| !c.is_whitespace()).take(2).collect();
        ResolvedAvatar { kind: "initials", mascot_id: None, data_url: None, emoji: None, fallback }
    };
    AvatarCircle::new(*theme, resolved, accent, size).into_any_element()
}

/// A borderless square icon button with a tooltip (row actions, header toggles).
pub(crate) fn row_icon_button(
    id: impl Into<SharedString>,
    icon: Icon,
    tooltip: &'static str,
    IconColors(color, hover_color, hover_bg): IconColors,
    cx: &mut Context<ChatView>,
    handler: impl Fn(&mut ChatView, &ClickEvent, &mut Window, &mut Context<ChatView>) + 'static,
) -> AnyElement {
    div()
        .id(id.into())
        .flex_none().flex().items_center().justify_center()
        .size(px(22.)).rounded(px(5.)).cursor_pointer()
        .text_color(color)
        .hover(move |s| s.bg(hover_bg).text_color(hover_color))
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
        .child(icon.with_size(px(13.)))
        .on_click(cx.listener(handler))
        .into_any_element()
}

/// Disabled square icon indicator matching [`row_icon_button`].
pub(crate) fn disabled_icon_button(
    id: impl Into<SharedString>,
    icon: Icon,
    tooltip: &'static str,
    color: Hsla,
) -> AnyElement {
    div()
        .id(id.into())
        .flex_none().flex().items_center().justify_center()
        .size(px(22.)).rounded(px(5.)).opacity(0.45)
        .text_color(color)
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
        .child(icon.with_size(px(13.)))
        .into_any_element()
}

/// Compact bordered chip button used by the find bar and inline run cards.
#[allow(clippy::too_many_arguments)]
pub(crate) fn chip_button(
    id: impl Into<SharedString>,
    icon: Option<IconName>,
    label_text: Option<SharedString>,
    tooltip: &'static str,
    active: bool,
    theme: &GraphiteTheme,
    cx: &mut Context<ChatView>,
    handler: impl Fn(&mut ChatView, &ClickEvent, &mut Window, &mut Context<ChatView>) + 'static,
) -> AnyElement {
    let p = tone_palette(theme, if active { Tone::Accent } else { Tone::Neutral });
    let hover_bg = theme.row_hover.to_hsla();
    let mut chip = h_stack(4.)
        .id(id.into())
        .flex_none().h(px(20.)).px(px(5.)).rounded(px(4.))
        .border_1().border_color(p.border)
        .text_size(px(theme.type_scale.micro)).text_color(p.fg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx));
    if active {
        chip = chip.bg(p.bg);
    }
    if let Some(icon_name) = icon {
        chip = chip.child(Icon::new(icon_name).with_size(px(12.)).text_color(p.fg));
    }
    if let Some(text) = label_text {
        chip = chip.child(text);
    }
    chip.on_click(cx.listener(handler)).into_any_element()
}

/// Quiet composer footer picker: label + chevron.
pub(crate) fn composer_picker_chip(
    id: &'static str,
    text: String,
    theme: GraphiteTheme,
    kind: ComposerPickerKind,
    cx: &mut Context<ChatView>,
) -> AnyElement {
    let (hover_bg, fg) = (theme.row_hover.to_hsla(), theme.fg.to_hsla());
    let tooltip = match kind {
        ComposerPickerKind::Model => "Model",
        ComposerPickerKind::Thinking => "Thinking",
        ComposerPickerKind::Effort => "Reasoning effort",
        ComposerPickerKind::Permission => "Permissions",
    };
    h_stack(4.)
        .id(SharedString::from(id))
        .flex_none().h(px(22.)).px(px(6.)).rounded(px(5.)).cursor_pointer()
        .text_size(px(theme.type_scale.micro)).text_color(theme.fg_dim.to_hsla())
        .hover(move |s| s.bg(hover_bg).text_color(fg))
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
        .child(SharedString::from(text))
        .child(Icon::new(IconName::ChevronDown).with_size(px(10.)).text_color(theme.fg_faint.to_hsla()))
        .on_click(cx.listener(move |_this, event: &ClickEvent, window, cx| {
            let pos = event.mouse_position().unwrap_or_else(|| window.mouse_position());
            cx.emit(ChatViewEvent::OpenPicker {
                kind,
                x: pos.x.as_f32().round() as i32,
                y: pos.y.as_f32().round() as i32,
            });
        }))
        .into_any_element()
}

/// Inline vertical quoted-reply preview shared by timeline rows and the composer.
pub(crate) fn reply_quote_column(
    theme: &GraphiteTheme,
    reply: &ChatReplyRef,
    text_color: Hsla,
    gap: f32,
) -> gpui::Div {
    v_stack(gap)
        .flex_1()
        .min_w_0()
        .child(label(theme.type_scale.small, text_color, reply.text.clone()))
        .child(label(theme.type_scale.micro, theme.fg_faint.to_hsla(), format_reply_source(reply)))
}

pub(crate) fn quote_preview(text: &str, max_lines: usize, max_chars: usize) -> String {
    let joined = text.lines().take(max_lines).collect::<Vec<_>>().join("\n");
    let count = joined.chars().count();
    let cut = text.lines().count() > max_lines || count > max_chars;
    let out = if count > max_chars { joined.chars().take(max_chars).collect::<String>() } else { joined };
    if cut { format!("{}…", out.trim_end()) } else { out }
}

/// Read-only quote card shared by the composer stack and sent user bubbles.
pub(crate) fn quote_card(theme: &GraphiteTheme, source: &str, text: &str, zoom: f32, trailing: Option<AnyElement>) -> AnyElement {
    let mut head = h_stack(4.0 * zoom)
        .child(Icon::empty().path("icons/quote.svg").with_size(px(11.0 * zoom)).text_color(theme.accent.to_hsla()))
        .child(label(theme.type_scale.micro, theme.fg_faint.to_hsla(), source.to_string()).flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap());
    if let Some(trailing) = trailing { head = head.child(trailing); }
    let column = v_stack(3.0 * zoom).flex_1().min_w_0().px(px(8.0 * zoom)).py(px(5.0 * zoom))
        .child(head)
        .child(label(theme.type_scale.small, theme.fg_dim.to_hsla(), quote_preview(text, 3, 260)).line_height(relative(1.4)));
    div().flex().flex_row().w_full().min_w_0().items_stretch()
        .rounded(px(8.0 * zoom)).border_1().border_color(theme.rule.to_hsla())
        .bg(theme.canvas.to_hsla()).overflow_hidden()
        .child(div().flex_none().w(px(2.5 * zoom)).bg(theme.accent.to_hsla())).child(column)
        .into_any_element()
}
