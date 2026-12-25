//! Shared Graphite chrome helpers for the chat surface built on `mt-gpui-ui`.

use gpui::prelude::*;
use gpui::{div, px, relative, AnyElement, ClickEvent, Context, ElementId, FontWeight, Hsla, SharedString, Window};
use gpui_component::tooltip::Tooltip;
use gpui_component::{Icon, IconName, Sizable};
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};
use mt_gpui_ui::{
    h_stack, parse_avatar, resolve_avatar, tone_palette, v_stack, AvatarCircle, ButtonKind,
    IconButton, ParsedAvatar, ResolvedAvatar, Tone, EllipsisLine,
};

use super::{ChatPersona, ChatView, ChatViewEvent, ComposerPickerKind};
use crate::model::quote::stamp_now;
use crate::model::reply::{ChatReplyRef, ChatReplyRole};
use crate::model::types::SubagentStatus;

/// The two icon sizes the chat surface uses: 12px inline, 14px in controls.
pub(crate) const ICON_SM: f32 = 12.0;
pub(crate) const ICON_MD: f32 = 14.0;

/// Quiet text span at a given font size and colour.
pub(crate) fn label(size: f32, color: Hsla, text: impl Into<SharedString>) -> gpui::Div {
    div().text_size(px(size)).text_color(color).child(text.into())
}

/// Shared collapsible header used by reasoning cards, tool runs and tools.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fold_header(
    id: ElementId,
    open: bool,
    title: Option<(String, Hsla)>,
    summary: String,
    summary_color: Hsla,
    meta: Option<(String, Hsla)>,
    theme: &GraphiteTheme,
    zoom: f32,
) -> gpui::Stateful<gpui::Div> {
    let (hover_bg, faint) = (theme.row_hover.to_hsla(), theme.fg_faint.to_hsla());
    let summary_size = if title.is_some() { theme.type_scale.micro } else { theme.type_scale.small };
    let mut header = h_stack(6.0 * zoom)
        .id(id).w_full().min_w_0().px(px(6.0 * zoom)).py(px(4.0 * zoom)).rounded(px(5.))
        .cursor_pointer().hover(move |s| s.bg(hover_bg))
        .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).with_size(px(12.)).text_color(faint));
    if let Some((title, color)) = title {
        header = header.child(label(theme.type_scale.small, color, title).flex_none().font_weight(FontWeight::MEDIUM));
    }
    header = header.child(div().flex_1().min_w_0().child(EllipsisLine::new(summary, summary_size, summary_color)));
    if let Some((meta, color)) = meta.filter(|(text, _)| !text.is_empty()) {
        header = header.child(label(theme.type_scale.micro, color, meta).flex_none());
    }
    header
}

/// Quiet monospace readout for counts, token budgets and rates.
pub(crate) fn mono_readout(theme: &GraphiteTheme, text: impl Into<SharedString>) -> gpui::Div {
    div()
        .font_family(SharedString::from(MONO_FONT_FAMILY))
        .text_size(px(theme.type_scale.small))
        .text_color(theme.fg_faint.to_hsla())
        .child(text.into())
}

/// Section/caption label: hierarchy comes from size and colour, not weight.
pub(crate) fn heading_label(size: f32, color: Hsla, text: impl Into<SharedString>) -> gpui::Div {
    label(size, color, text).font_weight(FontWeight::MEDIUM)
}

/// Monospace surface card used for tool output, JSON payloads and step logs.
pub(crate) fn mono_box(theme: &GraphiteTheme, text: impl Into<SharedString>) -> AnyElement {
    div()
        .p(px(8.))
        .rounded(px(theme.metrics.radius))
        .border_1()
        .border_color(theme.rule.to_hsla())
        .bg(theme.surface.to_hsla())
        .font_family(SharedString::from(MONO_FONT_FAMILY))
        .text_size(px(theme.type_scale.small))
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

/// Render a bot/chat persona avatar using `mt_gpui_ui::AvatarCircle` + shared cache.
///
/// Personas stay on the single Graphite accent; emoji avatars fall back to initials.
pub(crate) fn render_persona_avatar(
    theme: &GraphiteTheme,
    persona: &ChatPersona,
    size: f32,
) -> AnyElement {
    let raw = persona.avatar.trim();
    let resolved = match parse_avatar(raw) {
        Some(ParsedAvatar::Emoji(_)) | None => ResolvedAvatar {
            kind: "initials",
            mascot_id: None,
            data_url: None,
            emoji: None,
            fallback: persona.name.chars().filter(|c| !c.is_whitespace()).take(2).collect(),
        },
        Some(_) => resolve_avatar(None, &persona.name, Some(raw), None),
    };
    AvatarCircle::new(*theme, resolved, theme.accent.to_hsla(), size).into_any_element()
}

/// Square icon action with a tooltip: `mt_gpui_ui::IconButton` in the chat
/// surface, with the click handler still receiving `&mut ChatView`.
pub(crate) fn icon_button(
    theme: GraphiteTheme,
    id: impl Into<ElementId>,
    icon: Icon,
    tooltip: &'static str,
    active: bool,
    cx: &mut Context<ChatView>,
    handler: impl Fn(&mut ChatView, &ClickEvent, &mut Window, &mut Context<ChatView>) + 'static,
) -> AnyElement {
    let weak = cx.entity().downgrade();
    IconButton::new(theme, id, icon.with_size(px(ICON_SM)))
        // Active toggles take the quiet Secondary fill; the solid Primary
        // off-white block is reserved for page-level primary actions.
        .kind(if active { ButtonKind::Secondary } else { ButtonKind::Ghost })
        .size(22.0)
        .tooltip(tooltip)
        .on_click(move |event, window, cx| {
            let _ = weak.update(cx, |this, cx| handler(this, event, window, cx));
        })
        .into_any_element()
}

/// Disabled twin of [`icon_button`] for an action that is not available yet.
pub(crate) fn disabled_icon_button(
    theme: GraphiteTheme,
    id: impl Into<ElementId>,
    icon: Icon,
    tooltip: &'static str,
) -> AnyElement {
    IconButton::new(theme, id, icon.with_size(px(ICON_SM)))
        .size(22.0)
        .tooltip(tooltip)
        .disabled(true)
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
        .flex_none().h(px(20.)).px(px(4.)).rounded(px(theme.metrics.radius))
        .border_1().border_color(p.border)
        .text_size(px(theme.type_scale.small)).text_color(p.fg)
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
        .flex_none().h(px(22.)).px(px(8.)).rounded(px(theme.metrics.radius)).cursor_pointer()
        .text_size(px(theme.type_scale.small)).text_color(theme.fg_dim.to_hsla())
        .hover(move |s| s.bg(hover_bg).text_color(fg))
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
        .child(SharedString::from(text))
        .child(Icon::new(IconName::ChevronDown).with_size(px(ICON_SM)).text_color(theme.fg_faint.to_hsla()))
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
        .child(label(theme.type_scale.small, theme.fg_faint.to_hsla(), format_reply_source(reply)))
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
        .child(Icon::empty().path("icons/quote.svg").with_size(px(ICON_SM * zoom)).text_color(theme.fg_dim.to_hsla()))
        .child(label(theme.type_scale.small, theme.fg_faint.to_hsla(), source.to_string()).flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap());
    if let Some(trailing) = trailing { head = head.child(trailing); }
    let column = v_stack(4.0 * zoom).flex_1().min_w_0().px(px(8.0 * zoom)).py(px(4.0 * zoom))
        .child(head)
        .child(label(theme.type_scale.small, theme.fg_dim.to_hsla(), quote_preview(text, 3, 260)).line_height(relative(1.4)));
    div().flex().flex_row().w_full().min_w_0().items_stretch()
        .rounded(px(theme.metrics.radius)).border_1().border_color(theme.rule.to_hsla())
        .bg(theme.canvas.to_hsla()).overflow_hidden()
        .child(div().flex_none().w(px(2.0 * zoom)).bg(theme.accent.to_hsla())).child(column)
        .into_any_element()
}
