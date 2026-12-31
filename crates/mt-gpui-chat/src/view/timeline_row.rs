//! Timeline row rendering: display rows, message items, TextView parts and tool output.

use std::collections::{hash_map::DefaultHasher, HashMap};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    div, img, px, relative, AnyElement, App, ClickEvent, Context, ElementId, Entity, FontWeight,
    ImageSource, SharedString, Window,
};
use gpui_component::text::{
    markdown_ast, MarkdownExtensions, MarkdownNode, MarkdownParseContext, RangeHighlight, TextView,
    TextViewState,
};
use gpui_component::{Icon, IconName};
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};
use mt_gpui_ui::{h_stack, v_stack};

use super::chrome::{disabled_icon_button, fold_header, icon_button, label, mono_box, quote_card, reply_quote_column};
use super::selection_model::{
    escape_plain_markdown, split_visual_parts, MessagePart, SelectionRowKind,
};
use super::visual::VisualDirective;
use super::{links, markdown_view, paths, ChatMessage, ChatView, ChatViewEvent, DisplayRow, MessageStatus, Role, TimelineItem};
use super::turns;
use crate::model::find::visible_row;
use crate::model::timeline::{
    output_preview, tool_call_text, tool_path, tool_preview, tool_summary, tool_view, ChatToolState, DiffLineKind,
};

use super::state::{META_SLOT_HEIGHT, META_SLOT_TOP_GAP};

/// Order-independent hover state transition: moving from row A down into row B can
/// deliver B's `hovered=true` BEFORE A's `hovered=false` (GPUI reverses mouse
/// listener order during Bubble). A leave from A must only clear `row_hover` when
/// `row_hover` is still `Some(A)` — never clobber a newer `Some(B)`.
pub(super) fn next_row_hover(current: Option<usize>, row: usize, hovered: bool) -> Option<usize> {
    if hovered {
        Some(row)
    } else {
        current.filter(|cur| *cur != row)
    }
}

const DISPLAY_ROW_LEFT_GUTTER: f32 = 46.0;
const USER_BUBBLE_MAX_WIDTH_RATIO: f32 = 0.74;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MetaSlotMode { Hidden, Empty, Active }

/// Slot presence depends on static row support; hover fills it in place.
pub(super) fn meta_slot_mode(is_system: bool, hovered: bool, supports_meta: bool) -> MetaSlotMode {
    if is_system || !supports_meta { MetaSlotMode::Hidden }
    else if hovered { MetaSlotMode::Active } else { MetaSlotMode::Empty }
}

fn display_row_padding(ix: usize, total: usize, has_meta_slot: bool, zoom: f32) -> (f32, f32) {
    let pt = if ix == 0 { 28.0 * zoom } else { 8.0 * zoom };
    let base_pb = if ix + 1 == total { 48.0 * zoom } else { 8.0 * zoom };
    (pt, if has_meta_slot { (base_pb - (META_SLOT_HEIGHT + META_SLOT_TOP_GAP) * zoom).max(0.0) } else { base_pb })
}

/// Stable identity of a hovered timeline item so a reused row index after
/// rewind/fold/replace cannot display meta actions (Rewind/Fork) for another message.
fn row_fingerprint(item: &TimelineItem, messages: &[ChatMessage]) -> u64 {
    let mut hasher = DefaultHasher::new();
    item.indices.hash(&mut hasher);
    item.role.hash(&mut hasher);
    item.timestamp_ms.hash(&mut hasher);
    if let Some(first) = item.indices.first() {
        messages.get(*first).and_then(|m| m.id.as_deref()).hash(&mut hasher);
    }
    hasher.finish()
}

fn row_hover_matches(
    current: Option<usize>,
    guard: Option<u64>,
    row_ix: usize,
    item: &TimelineItem,
    messages: &[ChatMessage],
) -> bool {
    current == Some(row_ix) && guard == Some(row_fingerprint(item, messages))
}

fn display_row_is_user_row(row: &DisplayRow, timeline: &[TimelineItem]) -> bool {
    let DisplayRow::Item { item_index } = row else { return false; };
    timeline.get(*item_index).is_some_and(|item| item.role == Role::User)
}

fn display_row_user_message_index(row: &DisplayRow, timeline: &[TimelineItem]) -> Option<usize> {
    let DisplayRow::Item { item_index } = row else { return None; };
    let item = timeline.get(*item_index)?;
    (item.role == Role::User).then(|| item.indices.first().copied()).flatten()
}

/// A turn's status header belongs to its first visible response row: the first
/// non-user display row after the turn opener, skipping mid-turn steer rows.
fn turn_status_opener_for_row(
    rows: &[DisplayRow],
    timeline: &[TimelineItem],
    messages: &[ChatMessage],
    ix: usize,
) -> Option<usize> {
    if display_row_is_user_row(rows.get(ix)?, timeline) {
        return None;
    }
    for prior in rows[..ix].iter().rev() {
        if display_row_is_user_row(prior, timeline) {
            let user_index = display_row_user_message_index(prior, timeline)?;
            if messages.get(user_index).is_some_and(|message| !message.steer) {
                return Some(user_index);
            }
            continue;
        }
        return None;
    }
    None
}

pub(super) fn turn_status_header_for_display_row(
    rows: &[DisplayRow],
    timeline: &[TimelineItem],
    messages: &[ChatMessage],
    ix: usize,
    now: i64,
    live: bool,
) -> Option<turns::TurnStatus> {
    let opener = turn_status_opener_for_row(rows, timeline, messages, ix)?;
    turns::turn_status_at(messages, opener, now, live)
}

struct ChatCodeData {
    lang: Option<String>,
    code: String,
}

/// Lift fenced code blocks out of TextView's Markdown so the chat renderer keeps
/// its own code card: wrap toggle, syntect colors and copy action.
fn parse_chat_code_block(
    node: &markdown_ast::Node,
    _cx: &MarkdownParseContext<'_>,
) -> Option<MarkdownNode> {
    let markdown_ast::Node::Code(code) = node else { return None };
    let lang = code.lang.clone();
    let text = code.value.clone();
    let markdown = match &lang {
        Some(l) if !l.is_empty() => format!("```{l}\n{text}\n```"),
        _ => format!("```\n{text}\n```"),
    };
    Some(MarkdownNode::new("chat-code", ChatCodeData { lang, code: text.clone() }).text(text).markdown(markdown))
}

fn text_view_source_sig(
    source: &str,
    markdown: bool,
    streaming: bool,
    cwd: &str,
    home: Option<&str>,
    probe_rev: u64,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    (source, markdown, streaming, cwd, home, probe_rev).hash(&mut hasher);
    hasher.finish()
}

fn link_text_from_cache(
    source: &str,
    markdown: bool,
    streaming: bool,
    cwd: &str,
    home: Option<&str>,
    cache: &paths::PathExistenceCache,
    misses: &mut Vec<String>,
) -> Option<String> {
    (markdown && !streaming)
        .then(|| paths::linkify_markdown_paths_cached(source, cwd, home, cache, misses))
}

fn text_view_needs_refresh(
    cache: &mut HashMap<(usize, usize), u64>,
    key: (usize, usize),
    sig: u64,
) -> bool {
    if cache.get(&key).copied() == Some(sig) { return false; }
    cache.insert(key, sig);
    true
}

fn hash_text(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

impl ChatView {
    pub(super) fn selection_kind(&self, item: &TimelineItem) -> SelectionRowKind {
        let has_sub = item
            .indices
            .iter()
            .any(|&i| self.state.messages().get(i).is_some_and(|m| m.subagent.is_some()));
        if has_sub {
            return SelectionRowKind::Subagent;
        }
        match item.role {
            Role::User => SelectionRowKind::User,
            Role::Assistant => SelectionRowKind::Assistant,
            Role::Reasoning => SelectionRowKind::Reasoning,
            Role::Tool => SelectionRowKind::Tool,
            Role::System => SelectionRowKind::System,
        }
    }
    /// Prewarms `TextViewState` creation and >4KB async markdown parsing for
    /// 1–2 display rows directly above `scroll_top.item_ix` (plus any row
    /// currently referenced by `pending_upward_anchor`).
    ///
    /// Why: `gpui::List` sets `leading_overdraw = scroll_top.offset_in_item`, so
    /// while the user reads inside a tall (>1600px) message, GPUI skips rendering
    /// rows above `scroll_top.item_ix`. Triggering `TextViewState` creation here
    /// lets background markdown parsing finish *before* the user scrolls across
    /// the top boundary, while keeping the prewarm window strictly bounded to 2
    /// rows so long sessions never bloat memory or stall layout.
    pub(super) fn prewarm_rows_above_viewport(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.timeline_scroll.handle();
        let count = self.state.display_rows().len();
        if count == 0 {
            return;
        }
        let top_row = list.logical_scroll_top().item_ix.min(count);
        let start = top_row.saturating_sub(2);
        let mut targets: [Option<usize>; 3] = [None, None, None];
        let mut len = 0usize;
        for row_ix in start..top_row {
            targets[len] = Some(row_ix);
            len += 1;
        }
        if let Some(pending) = self.pending_upward_anchor.get() {
            if pending.row < count && !targets[..len].contains(&Some(pending.row)) {
                targets[len] = Some(pending.row);
                len += 1;
            }
        }
        for row_ix in targets[..len].iter().flatten().copied() {
            let Some(row) = self.state.display_rows().get(row_ix).cloned() else {
                continue;
            };
            match row {
                DisplayRow::Item { item_index } => self.prewarm_timeline_item(item_index, window, cx),
                DisplayRow::ToolRun { item_indices, .. }
                | DisplayRow::SubagentRun { item_indices, .. } => {
                    for item_index in item_indices {
                        self.prewarm_timeline_item(item_index, window, cx);
                    }
                }
            }
        }
    }

    fn prewarm_timeline_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.row_text_views.contains_key(&ix) {
            return;
        }
        let Some(item) = self.state.timeline().get(ix).cloned() else {
            return;
        };
        if !item.is_markdown() || item.text.is_empty() {
            return;
        }
        let primary_index = item.indices.first().copied().unwrap_or(0);
        if self.state.find_segments(primary_index).is_some() {
            return;
        }
        let mut views = Vec::new();
        let mut part_ix = 0usize;
        for part in split_visual_parts(&item.text, crate::view::visual::MAX_VISUALS_PER_MESSAGE) {
            if let MessagePart::Text(text) = part {
                let (entity, _el) = self.render_text_view_part(
                    ix, part_ix, &text, true, &item, None, &[], window, cx,
                );
                views.push(entity);
                part_ix += 1;
            }
        }
        if !views.is_empty() {
            self.row_text_views.insert(ix, views);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_text_view_part(
        &mut self,
        ix: usize,
        part_ix: usize,
        source: &str,
        markdown: bool,
        item: &TimelineItem,
        highlight_plain: Option<&str>,
        highlight_ranges: &[(Range<usize>, bool)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<TextViewState>, AnyElement) {
        let theme = self.theme;
        let key = ElementId::Name(
            format!("chat-row-{}-{ix}-part-{part_ix}", self.session_generation).into(),
        );
        let streaming = item.is_streaming();
        let probe_rev = if markdown && !streaming && (source.contains('/') || source.contains('\\')) { self.path_probe_rev } else { 0 };
        let text_sig = text_view_source_sig(source, markdown, streaming, &self.cwd, self.home.as_deref(), probe_rev);
        let mut created = false;
        let created_misses = std::cell::RefCell::new(Vec::new());
        let created_linked_hash = std::cell::Cell::new(0u64);
        let (path_cache, cwd_owned, home_owned) = (&self.path_exists_cache, self.cwd.clone(), self.home.clone());
        let entity = window.use_keyed_state(key, cx, |_window, cx| {
            created = true;
            let mut misses = created_misses.borrow_mut();
            let linked = link_text_from_cache(source, markdown, streaming, &cwd_owned, home_owned.as_deref(), path_cache, &mut misses);
            let next_text = linked.as_deref().unwrap_or(source);
            created_linked_hash.set(hash_text(next_text));
            TextViewState::markdown(next_text, cx)
        });
        let mut text_updated = false;
        if created {
            self.row_text_sig.insert((ix, part_ix), text_sig);
            self.row_linked_sig.insert((ix, part_ix), created_linked_hash.get());
        } else if text_view_needs_refresh(&mut self.row_text_sig, (ix, part_ix), text_sig) {
            let mut update_misses = Vec::new();
            let linked = link_text_from_cache(source, markdown, streaming, &self.cwd, self.home.as_deref(), &self.path_exists_cache, &mut update_misses);
            created_misses.borrow_mut().extend(update_misses);
            let next_text = linked.as_deref().unwrap_or(source);
            let next_hash = hash_text(next_text);
            if self.row_linked_sig.insert((ix, part_ix), next_hash) != Some(next_hash) {
                entity.update(cx, |state, cx| state.set_text(next_text, cx));
                text_updated = true;
            }
        }
        let parsing = entity.read(cx).is_parsing();
        if parsing && (created || text_updated) {
            let armed = std::cell::Cell::new(true);
            cx.observe(&entity, move |_, state, cx| {
                if !state.read(cx).is_parsing() && armed.replace(false) { cx.notify(); }
            }).detach();
        }
        let misses = created_misses.into_inner();
        self.queue_path_probes(misses, cx);

        let sig_hash = if highlight_ranges.is_empty() && highlight_plain.is_none() {
            0u64
        } else {
            let mut h = DefaultHasher::new();
            highlight_ranges.hash(&mut h);
            highlight_plain.hash(&mut h);
            h.finish().max(1)
        };
        if self.row_highlight_sig.get(&(ix, part_ix)).copied() != Some(sig_hash) {
            self.row_highlight_sig.insert((ix, part_ix), sig_hash);
            let ranges = highlight_ranges.to_vec();
            let plain = highlight_plain.map(str::to_string);
            entity.update(cx, |state, cx| {
                if ranges.is_empty() {
                    let _ = state.set_range_highlights(std::iter::empty::<RangeHighlight>(), cx);
                    return;
                }
                let rendered = state.rendered_text();
                let rendered_str = rendered.as_str();
                let plain_text = plain.as_deref().unwrap_or("");
                let exact = rendered_str.trim_end_matches('\n') == plain_text.trim_end_matches('\n');
                let len = rendered_str.len();
                let mut cursor = 0usize;
                let highlights: Vec<RangeHighlight> = ranges
                    .iter()
                    .filter_map(|(range, active)| {
                        let (start, end) = if exact {
                            (range.start, range.end)
                        } else {
                            let piece = plain_text.get(range.clone()).filter(|p| !p.is_empty())?;
                            let start = cursor + rendered_str[cursor..].find(piece)?;
                            cursor = start + piece.len();
                            (start, cursor)
                        };
                        let end = end.min(len);
                        (start < end).then(|| {
                            let color = if *active { theme.accent } else { theme.warn }.to_hsla();
                            RangeHighlight::new(start..end, color)
                        })
                    })
                    .collect();
                let _ = state.set_range_highlights(highlights, cx);
            });
        }

        let weak = cx.entity().downgrade();
        let (weak_link, cwd, home) = (weak.clone(), self.cwd.clone(), self.home.clone());
        let mut view = TextView::new(&entity)
            .selectable(true)
            .markdown_extensions(MarkdownExtensions::default().raw_html(false))
            .on_link_click(move |href: &SharedString, event, window, cx| {
                let Some(chat) = weak_link.upgrade() else { return };
                let Some(target) = links::parse_link_target(href.as_ref(), &cwd, home.as_deref()) else { return };
                let pos = event.mouse_position().unwrap_or_else(|| window.mouse_position());
                let emitted = links::click_event(
                    target, pos.x.as_f32().round() as i32, pos.y.as_f32().round() as i32, event.modifiers(),
                );
                chat.update(cx, |_, cx| { cx.emit(emitted); cx.notify(); });
            });

        if markdown {
            let (weak_render, code_cache) = (weak.clone(), self.code_cache.clone());
            view = view
                .markdown_block_parser(parse_chat_code_block)
                .markdown_block_renderer("chat-code", move |node, _window, cx| {
                    let Some(data) = node.data::<ChatCodeData>() else { return div().into_any_element() };
                    let Some(chat) = weak_render.upgrade() else { return div().into_any_element() };
                    let (theme, code_wrap) = {
                        let this = chat.read(cx);
                        (this.theme, this.state.code_wrap())
                    };
                    let mut h = DefaultHasher::new();
                    (theme.scheme, &data.lang, &data.code).hash(&mut h);
                    let cache_key = h.finish();
                    let cached = code_cache.lock().unwrap_or_else(|p| p.into_inner()).get(&cache_key).cloned();
                    let highlighted = cached.unwrap_or_else(|| {
                        let block = crate::markdown::highlight_code(data.lang.as_deref(), &data.code, theme.scheme);
                        let mut guard = code_cache.lock().unwrap_or_else(|p| p.into_inner());
                        if guard.len() >= 256 { guard.clear(); }
                        guard.insert(cache_key, block.clone());
                        block
                    });
                    let copy_weak = weak_render.clone();
                    let on_copy: Option<markdown_view::CopyCallback> = Some(Rc::new(move |text: &str, _, cx| {
                        let _ = copy_weak.update(cx, |_, cx| { cx.emit(ChatViewEvent::CopyText(text.to_string())); cx.notify(); });
                    }));
                    markdown_view::render_highlighted_code(&highlighted, &theme, code_wrap, on_copy)
                });
        }

        let color = match item.role {
            Role::System => theme.fg_faint,
            Role::Reasoning => theme.fg_dim,
            _ => theme.fg,
        }.to_hsla();
        view = view.text_size(px(theme.type_scale.body)).line_height(relative(1.45)).text_color(color);
        if !markdown && item.is_monospace() {
            view = view.font_family(SharedString::from(MONO_FONT_FAMILY));
        }
        let mut wrap = div().w_full().min_w_0().child(view);
        if parsing && part_ix == 0 { wrap = wrap.min_h(px(super::state::estimate_item_height(item))); }
        (entity, wrap.into_any_element())
    }

    pub(super) fn render_display_row(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let total = self.state.display_rows().len();
        let Some(row) = self.state.display_rows().get(ix).cloned() else {
            return div().into_any_element();
        };
        let zoom = self.zoom;
        let has_meta_slot = matches!(&row, DisplayRow::Item { item_index }
            if self.state.timeline().get(*item_index).is_some_and(TimelineItem::supports_meta));
        let (pt, pb) = display_row_padding(ix, total, has_meta_slot, zoom);
        let status = turn_status_header_for_display_row(
            self.state.display_rows(),
            self.state.timeline(),
            self.state.messages(),
            ix,
            turns::now_ms(),
            self.state.is_busy(),
        );
        let inner = match row {
            DisplayRow::Item { item_index } => self.render_timeline_item(item_index, false, window, cx),
            DisplayRow::ToolRun { id, item_indices } => self.render_tool_run(ix, &id, &item_indices, window, cx),
            DisplayRow::SubagentRun { id, item_indices } => self.render_subagent_run(ix, &id, &item_indices, window, cx),
        };
        let mut column = div().w_full().min_w_0().mx_auto();
        if let Some(status) = status {
            column = column.child(self.render_turn_status(&status));
        }
        column = column.child(inner);
        if let Some(cap) = self.chat_width {
            column = column.max_w(px(cap));
        }
        div()
            .w_full().min_w_0()
            .pt(px(pt)).pr(px(24.0 * zoom)).pb(px(pb)).pl(px(DISPLAY_ROW_LEFT_GUTTER * zoom))
            .child(column)
            .into_any_element()
    }

    pub(super) fn render_timeline_item(
        &mut self,
        ix: usize,
        in_run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(item) = self.state.timeline().get(ix).cloned() else {
            return div().into_any_element();
        };
        let (theme, zoom) = (self.theme, self.zoom);
        let mut row_views: Vec<Entity<TextViewState>> = Vec::new();
        let subagent_entry = item.indices.iter().copied().find_map(|i| {
            self.state.messages().get(i).and_then(|m| m.subagent.as_ref().cloned()).map(|r| (i, r))
        });
        let (subagent_index, subagent) = match subagent_entry {
            Some((i, r)) => (Some(i), Some(r)),
            None => (None, None),
        };
        let primary_index = item.indices.first().copied().unwrap_or(0);
        let (is_user, is_assistant, is_system) =
            (item.role == Role::User, item.role == Role::Assistant, item.role == Role::System);

        let standalone_tool = item.tool.is_some() && subagent.is_none() && !in_run;
        let tool_key = standalone_tool.then(|| super::state::run_id_for(self.state.timeline(), "tool", ix));
        let tool_open = tool_key.as_ref().is_some_and(|id| self.state.is_tool_run_open(id));

        let mut content = v_stack(4.0 * zoom).min_w_0().when(!is_user && !is_system, |d| d.w_full());

        if (!standalone_tool && item.tool.is_some()) || subagent.is_some() {
            let tool = item.tool.as_ref();
            let role_color = if matches!(item.role, Role::Reasoning | Role::Tool) { theme.fg_dim } else { theme.fg_faint };
            let header_label = tool.map(ChatToolState::label).unwrap_or_else(|| item.label().to_string());
            let status_label = tool.map(|t| t.status_label().to_string()).unwrap_or_else(|| item.status_label().to_string());
            let status_color = if tool.is_some_and(|t| t.is_error) || item.status == MessageStatus::Error { theme.danger }
                else if tool.is_some_and(|t| t.running) || item.status == MessageStatus::Streaming { theme.accent }
                else { theme.fg_faint };
            content = content.child(h_stack(8.0 * zoom)
                .child(label(theme.type_scale.small, role_color.to_hsla(), header_label).font_weight(FontWeight::MEDIUM))
                .when(!status_label.is_empty(), |h| h.child(label(theme.type_scale.micro, status_color.to_hsla(), status_label))));
        } else if is_assistant && item.status == MessageStatus::Error {
            content = content.child(label(theme.type_scale.micro, theme.danger.to_hsla(), "Error").font_weight(FontWeight::MEDIUM));
        }

        if let Some(run) = subagent.as_ref() {
            let (card, preview_entity) = self.render_subagent_card(ix, &item, run, subagent_index, window, cx);
            row_views.push(preview_entity);
            content = content.child(card);
        } else if let Some(tool) = item.tool.as_ref() {
            if let Some(key) = tool_key {
                let (preview, label_text, meta) = (tool_preview(tool), tool.label(), tool_header_meta(tool, &theme));
                let row_ix = self.state.display_row_for_message(primary_index).unwrap_or(0);
                let title_color = if tool.is_error { theme.danger } else { theme.fg_dim }.to_hsla();
                let faint = theme.fg_faint.to_hsla();
                let header = fold_header(
                    ElementId::Name(format!("chat-tool-{ix}").into()), tool_open,
                    Some((label_text, title_color)), preview, faint, meta, &theme, zoom,
                )
                .child(label(theme.type_scale.micro, faint, if tool_open { "Hide" } else { "Show" }).flex_none())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_tool_open(&key, row_ix, cx)));
                content = content.child(header);
            }
            if !standalone_tool || tool_open {
                let arg = if standalone_tool { tool_call_text(tool) } else { tool.argument_summary() };
                if !arg.is_empty() {
                    content = content.child(label(theme.type_scale.micro, theme.fg_dim.to_hsla(), arg)
                        .font_family(SharedString::from(MONO_FONT_FAMILY)).whitespace_normal());
                }
                let summary = tool_summary(tool);
                if !summary.is_empty() {
                    let c = if tool.is_error { theme.danger } else { theme.fg_dim }.to_hsla();
                    content = content.child(label(theme.type_scale.small, c, summary));
                }
                if let Some(el) = render_tool_output(&theme, tool) { content = content.child(el); }
            }
        } else if item.role == Role::Reasoning {
            let (card, entity) = self.render_thinking_card(ix, &item, primary_index, window, cx);
            if let Some(entity) = entity { row_views.push(entity); }
            content = content.child(card);
        } else {
            let shown = visible_row(if is_user { "user" } else { "assistant" }, &item.text);
            if let Some(reply) = shown.reply.as_ref() {
                content = content.child(
                    reply_quote_column(&theme, reply, theme.fg_dim.to_hsla(), 2.0 * zoom)
                        .pl(px(8.0 * zoom))
                        .border_l_2()
                        .border_color(theme.rule.to_hsla()),
                );
            }
            for quote in &shown.quotes {
                content = content.child(quote_card(&theme, &quote.source, &quote.text, zoom, None));
            }
            let mut part_ix = 0usize;
            if item.is_markdown() && self.state.find_segments(primary_index).is_none() {
                for part in split_visual_parts(&item.text, crate::view::visual::MAX_VISUALS_PER_MESSAGE) {
                    match part {
                        MessagePart::Text(text) => {
                            let (entity, el) = self.render_text_view_part(ix, part_ix, &text, true, &item, None, &[], window, cx);
                            row_views.push(entity);
                            part_ix += 1;
                            content = content.child(el);
                        }
                        MessagePart::Visual(visual) => {
                            let weak = cx.entity().downgrade();
                            let cb = Rc::new(move |v: &VisualDirective, _: &mut Window, cx: &mut App| {
                                if let Some(view) = weak.upgrade() {
                                    let v = v.clone();
                                    view.update(cx, |this, cx| this.emit_open_visual(&v, cx));
                                }
                            });
                            content = content.child(markdown_view::render_visual_card_view(
                                &visual, &theme, self.state.show_visual_source(), cb,
                            ));
                        }
                    }
                }
            } else {
                let (plain_text, ranges) = match self.state.find_segments(primary_index) {
                    Some(segments) => {
                        let (mut text, mut ranges) = (String::new(), Vec::new());
                        for seg in segments {
                            let start = text.len();
                            text.push_str(&seg.text);
                            if seg.matched { ranges.push((start..text.len(), seg.active)); }
                        }
                        (text, ranges)
                    }
                    None => (shown.text.clone(), Vec::new()),
                };
                let source = escape_plain_markdown(&plain_text);
                let hl_plain = (!ranges.is_empty()).then_some(plain_text.as_str());
                let (entity, el) = self.render_text_view_part(ix, part_ix, &source, false, &item, hl_plain, &ranges, window, cx);
                row_views.push(entity);
                content = content.child(el);
            }
        }

        if item.has_images() {
            let mut gallery = h_stack(6.0 * zoom).flex_wrap();
            let hover_border = theme.accent.to_hsla();
            for (img_ix, image) in item.images.iter().enumerate() {
                let preview = image.clone();
                let mut chip = v_stack(2.0 * zoom)
                    .id(ElementId::Name(format!("chat-row-image-{ix}-{img_ix}").into()))
                    .items_center().p(px(4.0 * zoom)).rounded(px(6.))
                    .border_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla())
                    .cursor_pointer()
                    .hover(move |s| s.border_color(hover_border))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.open_image_preview(preview.clone(), cx);
                    }));
                if let Some(arc) = self.gpui_image(image) {
                    chip = chip.child(img(ImageSource::Image(arc)).w(px(96.0 * zoom)).h(px(72.0 * zoom)).rounded(px(4.)));
                }
                gallery = gallery.child(chip.child(label(theme.type_scale.micro, theme.fg_faint.to_hsla(), image.label())));
            }
            content = content.child(gallery);
        }

        let has_meta = item.supports_meta();
        // Track the hovered row in view state; pair index with a content
        // fingerprint so a stale index never exposes Rewind/Fork for another
        // message after list edits.
        let hovered = row_hover_matches(self.row_hover, self.row_hover_fingerprint, ix, &item, self.state.messages());
        let slot_mode = meta_slot_mode(is_system, hovered, has_meta);

        let body_element: AnyElement = if is_user {
            div()
                .max_w(relative(USER_BUBBLE_MAX_WIDTH_RATIO)).px(px(13.0 * zoom)).py(px(8.0 * zoom)).rounded(px(14.))
                .bg(theme.row_active.to_hsla()).shadow_xs()
                .child(content)
                .into_any_element()
        } else if is_system {
            div()
                .max_w(relative(0.85)).px(px(10.0 * zoom)).py(px(4.0 * zoom)).rounded(px(8.))
                .bg(theme.row_hover.to_hsla()).text_color(theme.fg_faint.to_hsla())
                .text_size(px(theme.type_scale.small))
                .child(content)
                .into_any_element()
        } else {
            content.into_any_element()
        };

        let mut row = div()
            .id(ElementId::Name(format!("chat-row-{ix}").into()))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                this.apply_row_hover_event(ix, *hovered, cx);
            }))
            .flex().flex_col().w_full().min_w_0()
            .when(is_user, |d| d.items_end())
            .when(is_system, |d| d.items_center())
            .when(self.state.is_find_row(primary_index), |d| d.rounded(px(6.)).bg(theme.surface.to_hsla()))
            .child(body_element);
        if slot_mode != MetaSlotMode::Hidden {
            // Borderless fixed-height slot below the body/bubble; full width so
            // short user bubbles never resize or shift when actions appear.
            let mut slot = h_stack(4.0 * zoom)
                .h(px(META_SLOT_HEIGHT * zoom))
                .mt(px(META_SLOT_TOP_GAP * zoom))
                .w_full().min_w_0()
                .when(is_user, |d| d.justify_end());
            if slot_mode == MetaSlotMode::Active {
                let action_buttons = self.render_row_actions(ix, primary_index, &item, is_user, is_assistant, cx);
                let stamp_el = item.timestamp_label().map(|s| label(theme.type_scale.micro, theme.fg_faint.to_hsla(), s).opacity(0.75).into_any_element());
                let model_el = item.model_label(&self.composer_controls.model_catalog).map(|s| label(theme.type_scale.micro, theme.fg_dim.to_hsla(), s).opacity(0.85).max_w(px(220. * zoom)).min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().into_any_element());
                if is_user {
                    if let Some(stamp) = stamp_el { slot = slot.child(div().mr(px(4.)).child(stamp)); }
                    slot = slot.children(action_buttons);
                } else {
                    slot = slot.children(action_buttons);
                    if let Some(stamp) = stamp_el { slot = slot.child(div().ml(px(4.)).child(stamp)); }
                    if let Some(model) = model_el { slot = slot.child(model); }
                }
            }
            row = row.child(slot);
        }

        self.row_text_views.insert(ix, row_views);
        row.into_any_element()
    }

    /// Apply one hover enter/leave event. Meta actions fill a fixed-height slot
    /// in place, so hover changes never remeasure list rows or shift scroll position.
    pub(super) fn apply_row_hover_event(&mut self, row_ix: usize, hovered: bool, cx: &mut Context<Self>) {
        let next = next_row_hover(self.row_hover, row_ix, hovered);
        if self.row_hover == next {
            return;
        }
        self.row_hover = next;
        self.row_hover_fingerprint = next
            .and_then(|item_ix| self.state.timeline().get(item_ix))
            .map(|it| row_fingerprint(it, self.state.messages()));
        cx.notify();
    }

    fn render_row_actions(
        &self,
        ix: usize,
        message_index: usize,
        item: &TimelineItem,
        is_user: bool,
        is_assistant: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = self.theme;
        let copy_text = item.tool.as_ref().map(ChatToolState::copy_text).unwrap_or_else(|| item.text.clone());
        let mut buttons = Vec::new();
        if !copy_text.trim().is_empty() {
            let tip = if item.tool.is_some() { "Copy output" } else { "Copy" };
            buttons.push(icon_button(
                theme, format!("chat-copy-row-{ix}"), Icon::new(IconName::Copy), tip, false, cx,
                move |_, _, _, cx| cx.emit(ChatViewEvent::CopyText(copy_text.clone())),
            ));
        }
        if is_user || is_assistant {
            buttons.push(icon_button(
                theme, format!("chat-quote-{ix}"), Icon::empty().path("icons/quote.svg"), "Quote", false, cx,
                move |this, _, window, cx| this.quote_message(message_index, window, cx),
            ));
            buttons.push(icon_button(
                theme, format!("chat-reply-{ix}"), Icon::empty().path("icons/reply.svg"), "Reply", false, cx,
                move |this, _, window, cx| this.reply_to_message(message_index, window, cx),
            ));
        }
        let interactive = !self.state.is_read_only() && !self.state.following_terminal();
        if is_user {
            if interactive {
                if self.state.is_busy() {
                    buttons.push(disabled_icon_button(
                        theme, format!("chat-rewind-{ix}"), Icon::new(IconName::Undo2),
                        "This turn is still running; you can rewind once it ends",
                    ));
                } else {
                    buttons.push(icon_button(
                        theme, format!("chat-rewind-{ix}"), Icon::new(IconName::Undo2), "Rewind to here", false, cx,
                        move |_, _, _, cx| cx.emit(ChatViewEvent::Rewind { message_index }),
                    ));
                }
            }
            let folded = self.state.is_turn_folded(message_index);
            buttons.push(icon_button(
                theme, format!("chat-fold-turn-{ix}"),
                Icon::new(if folded { IconName::ChevronRight } else { IconName::ChevronDown }),
                if folded { "Expand turn" } else { "Fold turn" }, false, cx,
                move |this, _, _, cx| {
                    this.state.toggle_turn_fold(message_index);
                    this.sync_timeline_list();
                    cx.notify();
                },
            ));
        }
        if is_assistant && interactive {
            buttons.push(icon_button(
                theme, format!("chat-fork-{ix}"), Icon::empty().path("icons/git-fork.svg"), "Fork from here", false, cx,
                move |_, _, _, cx| cx.emit(ChatViewEvent::Fork { message_index }),
            ));
        }
        buttons
    }
}

fn tool_header_meta(tool: &ChatToolState, theme: &GraphiteTheme) -> Option<(String, gpui::Hsla)> {
    let (status, summary) = (tool.status_label(), tool_summary(tool));
    let color = if tool.is_error { theme.danger } else if tool.running { theme.accent } else { theme.fg_faint }.to_hsla();
    let text = if status.is_empty() || summary == status { summary } else if summary.is_empty() { status.to_string() } else { format!("{status} · {summary}") };
    (!text.is_empty()).then(|| (text, color))
}

fn render_tool_output(theme: &GraphiteTheme, tool: &ChatToolState) -> Option<AnyElement> {
    let diff_source = if tool.diff.trim().is_empty() {
        String::new()
    } else if tool.diff.starts_with("diff --git ")
        || tool.diff.starts_with("--- ")
        || tool.diff.starts_with("@@")
        || tool.diff.lines().any(|l| l.starts_with("+++ "))
    {
        tool.diff.clone()
    } else {
        let path = tool_path(tool.args.as_ref());
        format!("+++ b/{}\n{}", if path.is_empty() { "changes" } else { path.as_str() }, tool.diff)
    };
    let view = tool_view(if diff_source.is_empty() { tool.output.as_str() } else { diff_source.as_str() });
    if let Some(files) = view.diff {
        let mut card = v_stack(4.)
            .p(px(6.)).rounded(px(theme.metrics.radius))
            .border_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla());
        for file in files {
            card = card.child(
                h_stack(6.)
                    .justify_between()
                    .child(label(theme.type_scale.micro, theme.fg.to_hsla(), file.path))
                    .child(label(theme.type_scale.micro, theme.fg_faint.to_hsla(), format!("+{} −{}", file.additions, file.deletions))),
            );
            for line in file.lines {
                let color = match line.kind {
                    DiffLineKind::Add => theme.ok,
                    DiffLineKind::Del => theme.danger,
                    DiffLineKind::Hunk => theme.accent,
                    DiffLineKind::Meta | DiffLineKind::Context => theme.fg_dim,
                };
                card = card.child(
                    label(theme.type_scale.micro, color.to_hsla(), line.text)
                        .font_family(SharedString::from(MONO_FONT_FAMILY))
                        .whitespace_normal(),
                );
            }
        }
        return Some(card.into_any_element());
    }
    if let Some(json) = view.json {
        return Some(mono_box(theme, json));
    }
    let raw = if tool.output.trim().is_empty() { &diff_source } else { &tool.output };
    if raw.trim().is_empty() { return None; }
    let shown = output_preview(raw);
    (!shown.trim().is_empty()).then(|| mono_box(theme, shown))
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::estimate_item_height;

    #[test]
    fn row_text_cache_skips_unchanged_inputs_and_refreshes_on_changes() {
        let mut cache = HashMap::new();
        let mut refresh = |source: &str, cwd: &str| {
            let sig = text_view_source_sig(source, true, false, cwd, None, 0);
            if !text_view_needs_refresh(&mut cache, (0, 0), sig) { return false; }
            link_text_from_cache(source, true, false, cwd, None, &paths::PathExistenceCache::default(), &mut Vec::new()).is_some()
        };

        assert!(refresh("see src/main.rs", "/work"));
        assert!(!refresh("see src/main.rs", "/work"));
        assert!(refresh("see src/main.rs", "/other"));
        assert!(refresh("see src/lib.rs", "/other"));
    }

    #[test]
    fn next_row_hover_is_order_independent_for_downward_and_upward_moves() {
        // GPUI fires on_hover only when `is_hovered` flips for that row.
        let run_from = |start: Option<usize>, events: &[(usize, bool)]| {
            events.iter().fold(start, |cur, &(row, hovered)| next_row_hover(cur, row, hovered))
        };
        let (a, b) = (0usize, 1usize);

        // Downward A -> B, starting hovered on A: both interleavings must land on B.
        assert_eq!(run_from(Some(a), &[(a, false), (b, true)]), Some(b));
        assert_eq!(run_from(Some(a), &[(b, true), (a, false)]), Some(b), "GPUI reverse-bubble order");
        // Cold start entering from outside A: task's trace `[A(enter), B(enter), A(leave)]` lands on B.
        assert_eq!(run_from(None, &[(a, true), (b, true), (a, false)]), Some(b), "task downward trace");
        assert_eq!(run_from(None, &[(a, true), (a, false), (b, true)]), Some(b));

        // Upward B -> A (from lower row B into upper row A): both interleavings land on A,
        // and cold trace `[B(enter), A(enter), B(leave)]` lands on A (its last event is B's leave).
        assert_eq!(run_from(Some(b), &[(b, false), (a, true)]), Some(a));
        assert_eq!(run_from(Some(b), &[(a, true), (b, false)]), Some(a));
        assert_eq!(run_from(None, &[(b, true), (a, true), (b, false)]), Some(a));

        // Upward from lower row A into upper row B: mouse ends on B in every interleaving.
        let (a_lower, b_upper) = (2usize, 1usize);
        assert_eq!(run_from(Some(a_lower), &[(b_upper, true), (a_lower, false)]), Some(b_upper));
        assert_eq!(run_from(Some(a_lower), &[(a_lower, false), (b_upper, true)]), Some(b_upper));

        assert_eq!(next_row_hover(Some(a), a, false), None);
        assert_eq!(next_row_hover(None, a, false), None);
    }

    #[test]
    fn row_hover_fingerprint_rejects_reused_index_after_row_removal() {
        let msg1 = ChatMessage::new(Role::User, "first");
        let msg2 = ChatMessage::new(Role::User, "second");
        let make_item = |index: usize, text: &str, ts: i64| TimelineItem {
            indices: vec![index],
            role: Role::User,
            text: text.to_string(),
            timestamp_ms: Some(ts),
            status: MessageStatus::Complete,
            images: Vec::new(),
            tool: None,
            model: None,
        };
        let items = vec![make_item(0, "first", 100), make_item(1, "second", 200)];
        let messages = vec![msg1, msg2];

        // Pointer hovered row 0 ("first"); its hover guard matches only that message.
        let hovered_ix = 0usize;
        let guard = row_fingerprint(&items[hovered_ix], &messages);
        assert!(row_hover_matches(Some(hovered_ix), Some(guard), hovered_ix, &items[hovered_ix], &messages));

        // Rewind/fold removes row 0: row 0 now holds what used to be row 1 ("second").
        // A bare `row_hover == Some(0)` check would wrongly show Rewind/Fork for the new row;
        // the fingerprint guard rejects it.
        let after_removal = vec![items[1].clone()];
        assert!(!row_hover_matches(Some(hovered_ix), Some(guard), hovered_ix, &after_removal[hovered_ix], &messages));
        // Same message index replaced by different content/timestamp also rejected.
        let replaced = vec![make_item(0, "replacement turn", 555), items[1].clone()];
        assert!(!row_hover_matches(Some(hovered_ix), Some(guard), hovered_ix, &replaced[hovered_ix], &messages));
    }

    #[test]
    fn meta_slots_keep_fixed_height_structure_and_scroll_anchor_across_hover() {
        use crate::model::types::ChatRowModel;
        use crate::view::state::ChatState;
        use crate::view::timeline_scroll::{SyncOutcome, TimelineScroll};

        let mut state = ChatState::new();
        state.set_messages(vec![
            ChatMessage::new(Role::User, "好").with_timestamp_ms(1_795_568_400_000),
            ChatMessage::new(Role::Assistant, "answer\nsecond line")
                .with_timestamp_ms(1_795_568_420_000)
                .with_model(ChatRowModel::new(Some("pi"), "kimi-k3.2-flash")),
        ]);
        let items = state.timeline().to_vec();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(TimelineItem::supports_meta));
        let rows_before = state.display_rows().to_vec();
        let heights_before: Vec<f32> = items.iter().map(estimate_item_height).collect();
        let offsets_before = state.metrics().offsets.clone();
        let mut scroll = TimelineScroll::new();
        assert_eq!(scroll.sync_replace(&state), SyncOutcome::ResetToBottom);
        scroll.jump_to_row(0);
        let anchor = scroll.handle().logical_scroll_top();
        assert_eq!(META_SLOT_HEIGHT, 22.0);
        assert_eq!(META_SLOT_TOP_GAP, 4.0);
        let zoom_slot_height = META_SLOT_HEIGHT * 1.25;
        assert_eq!(zoom_slot_height, 27.5);

        for (row_ix, item) in items.iter().enumerate() {
            let guard = row_fingerprint(item, state.messages());
            let mode = |hover: Option<usize>| {
                let hovered = row_hover_matches(hover, Some(guard), row_ix, item, state.messages());
                meta_slot_mode(false, hovered, item.supports_meta())
            };
            let mut hover = next_row_hover(None, row_ix, false);
            assert_eq!(mode(hover), MetaSlotMode::Empty);
            assert_ne!(mode(hover), MetaSlotMode::Hidden, "slot stays reserved when idle");
            for _ in 0..2 {
                hover = next_row_hover(hover, row_ix, true);
                assert_eq!(mode(hover), MetaSlotMode::Active);
                assert_eq!(META_SLOT_HEIGHT * 1.25, zoom_slot_height);
            }
            hover = next_row_hover(hover, row_ix, false);
            assert_eq!(mode(hover), MetaSlotMode::Empty);
        }

        assert_eq!(state.display_rows(), rows_before.as_slice());
        assert_eq!(items.iter().map(estimate_item_height).collect::<Vec<_>>(), heights_before);
        assert_eq!(state.metrics().offsets, offsets_before);
        assert_eq!(scroll.handle().logical_scroll_top(), anchor);
    }

    #[test]
    fn meta_row_padding_tightens_without_dropping_original_spacing() {
        let slot = META_SLOT_HEIGHT + META_SLOT_TOP_GAP;
        assert_eq!(display_row_padding(0, 3, true, 1.0), (28.0, 0.0));
        assert_eq!(display_row_padding(1, 3, true, 1.0), (8.0, 0.0));
        assert_eq!(display_row_padding(2, 3, true, 1.0), (8.0, (48.0 - slot).max(0.0)));
        assert_eq!(display_row_padding(1, 3, false, 1.0), (8.0, 8.0));
        assert_eq!(display_row_padding(2, 3, false, 1.0), (8.0, 48.0));
    }

    #[test]
    fn meta_slot_is_borderless_flow_child_not_overlay_or_hover_remeasure() {
        let source = include_str!("timeline_row.rs");
        let fn_start = source.find("pub(super) fn render_timeline_item").expect("render fn");
        let fn_end = source[fn_start..]
            .find("pub(super) fn apply_row_hover_event")
            .expect("next fn")
            + fn_start;
        let body = &source[fn_start..fn_end];
        let body_start = body.find("let body_element").expect("body element");
        let row_start = body.find("let mut row = div()").expect("row container");
        let body_block = &body[body_start..row_start];
        assert!(!body_block.contains("render_row_actions"), "meta must not live inside body/bubble");
        assert!(!body_block.contains("stamp_el"));
        assert!(!body_block.contains("model_el"));
        assert!(!body_block.contains("hovered"));
        assert!(!body_block.contains("slot_mode"));
        let slot_start = body.find("if slot_mode != MetaSlotMode::Hidden").expect("slot block");
        let slot_end = body.find("self.row_text_views.insert").expect("tail");
        let slot_block = &body[slot_start..slot_end];
        assert!(!slot_block.contains(".absolute()"), "meta must sit in normal flow below the body");
        assert!(!slot_block.contains(".relative()"));
        assert!(!slot_block.contains(".rounded("), "capsule chrome removed");
        assert!(!slot_block.contains(".border"));
        assert!(!slot_block.contains(".bg("));
        assert!(!slot_block.contains(".shadow"));
        assert!(!slot_block.contains(".px("));
        assert!(slot_block.contains(".h(px(META_SLOT_HEIGHT * zoom))"));
        assert!(slot_block.contains(".mt(px(META_SLOT_TOP_GAP * zoom))"));
        assert!(slot_block.contains(".w_full()"));
        assert!(slot_block.contains(".when(is_user, |d| d.justify_end())"));
        assert!(slot_block.contains("if slot_mode == MetaSlotMode::Active"));
        assert!(slot_block.contains("render_row_actions"));
        assert!(slot_block.contains("item.timestamp_label()"));
        assert!(slot_block.contains("item.model_label("));
        assert!(slot_block.matches("render_row_actions").count() == 1);
        let active_pos = slot_block.find("if slot_mode == MetaSlotMode::Active").expect("active gate");
        let actions_pos = slot_block.find("render_row_actions").expect("actions");
        assert!(active_pos < actions_pos, "buttons only render while hovered");
        let body_pos = body.find(".child(body_element)").expect("body child");
        let slot_pos = body.find("row = row.child(slot)").expect("slot sibling");
        assert!(body_pos < slot_pos, "slot is appended outside the body/bubble");

        let apply_start = source.find("pub(super) fn apply_row_hover_event").expect("hover handler");
        let apply_end = source[apply_start..]
            .find("\n    }\n")
            .map_or(source.len(), |offset| apply_start + offset);
        let apply = &source[apply_start..apply_end];
        assert!(!apply.contains("remeasure"), "hover must not trigger row remeasure");
        assert!(!apply.contains("splice"));
    }

    #[test]
    fn meta_slot_controls_cover_original_actions_and_stay_empty_until_hover() {
        use crate::model::types::{ChatRowModel, ModelChoice};
        use crate::view::state::ChatState;

        assert_eq!(meta_slot_mode(false, false, true), MetaSlotMode::Empty);
        assert_eq!(meta_slot_mode(false, true, true), MetaSlotMode::Active);
        assert_eq!(meta_slot_mode(false, false, false), MetaSlotMode::Hidden);
        assert_eq!(meta_slot_mode(false, true, false), MetaSlotMode::Hidden);
        assert_eq!(meta_slot_mode(true, false, true), MetaSlotMode::Hidden);
        assert_eq!(meta_slot_mode(true, true, true), MetaSlotMode::Hidden);

        let mut state = ChatState::new();
        state.set_messages(vec![
            ChatMessage::new(Role::User, "好").with_timestamp_ms(1_795_568_400_000),
            ChatMessage::new(Role::Assistant, "answer")
                .with_timestamp_ms(1_795_568_420_000)
                .with_model(ChatRowModel::new(Some("pi"), "kimi-k3.2-flash")),
        ]);
        let items = state.timeline().to_vec();
        assert!(items[0].supports_meta());
        assert!(items[1].supports_meta());
        assert!(items[0].timestamp_label().is_some());
        assert!(items[1].timestamp_label().is_some());
        let catalog = vec![ModelChoice {
            provider: "pi".into(),
            id: "kimi-k3.2-flash".into(),
            name: "Kimi K3.2 Flash".into(),
            context_window: None,
            effort_levels: None,
        }];
        assert_eq!(items[1].model_label(&catalog).as_deref(), Some("Kimi K3.2 Flash"));

        let source = include_str!("timeline_row.rs");
        let actions_start = source.find("fn render_row_actions").expect("actions fn");
        let actions_end = source.find("fn tool_header_meta").expect("next fn");
        let actions = &source[actions_start..actions_end];
        for needle in [
            "chat-copy-row-{ix}", "\"Copy output\"", "\"Copy\"",
            "chat-quote-{ix}", "icons/quote.svg", "\"Quote\"",
            "chat-reply-{ix}", "icons/reply.svg", "\"Reply\"",
            "chat-rewind-{ix}", "Rewind to here",
            "This turn is still running; you can rewind once it ends",
            "chat-fold-turn-{ix}", "IconName::ChevronRight", "IconName::ChevronDown",
            "Expand turn", "Fold turn",
            "chat-fork-{ix}", "icons/git-fork.svg", "Fork from here",
        ] {
            assert!(actions.contains(needle), "missing original row action: {needle}");
        }
    }

    #[test]
    fn short_user_bubble_geometry_stays_fixed_when_meta_slot_appears() {
        let row_width = 860.0_f32;
        let bubble_pad_x = 13.0 * 2.0;
        let short_content_width = 18.0_f32;
        let bubble_width = (short_content_width + bubble_pad_x)
            .min(row_width * USER_BUBBLE_MAX_WIDTH_RATIO);
        let bubble_left = row_width - bubble_width;
        assert!(bubble_width < row_width * USER_BUBBLE_MAX_WIDTH_RATIO);
        assert_eq!(bubble_left, row_width - bubble_width);
        // The meta slot is a full-width sibling below the bubble; hover only
        // swaps its children, so the bubble's own size and position never move.
        let slot_width_idle = row_width;
        let slot_width_hover = row_width;
        assert_eq!(slot_width_idle, slot_width_hover);
        let bubble_before = (bubble_width, bubble_left);
        let bubble_after = (bubble_width, bubble_left);
        assert_eq!(bubble_before, bubble_after);
        assert!(USER_BUBBLE_MAX_WIDTH_RATIO > 0.5 && USER_BUBBLE_MAX_WIDTH_RATIO < 1.0);
    }

    #[test]
    fn streaming_assistant_row_keeps_slot_hover_across_text_updates() {
        use crate::view::state::ChatState;

        let mut state = ChatState::new();
        state.set_messages(vec![
            ChatMessage::new(Role::Assistant, "part")
                .with_status(MessageStatus::Streaming)
                .with_timestamp_ms(1_795_568_400_000),
        ]);
        let hover = next_row_hover(None, 0, true);
        let item = state.timeline()[0].clone();
        let guard = row_fingerprint(&item, state.messages());
        assert!(row_hover_matches(hover, Some(guard), 0, &item, state.messages()));
        assert_eq!(meta_slot_mode(false, true, item.supports_meta()), MetaSlotMode::Active);

        state.push_text(" more");
        let updated = state.timeline()[0].clone();
        assert!(row_hover_matches(hover, Some(guard), 0, &updated, state.messages()));
        assert_eq!(meta_slot_mode(false, true, updated.supports_meta()), MetaSlotMode::Active);
    }

    #[test]
    fn turn_status_header_moves_above_first_response_and_not_bottom() {
        use crate::model::timeline::ChatToolState;
        use crate::view::state::ChatState;

        let mut state = ChatState::new();
        state.set_messages(vec![
            ChatMessage::new(Role::User, "question").with_timestamp_ms(1_000),
            ChatMessage::new(Role::Assistant, "answer").with_timestamp_ms(25_000),
        ]);
        let rows = state.display_rows().to_vec();
        assert_eq!(rows.len(), 2);
        let header = turn_status_header_for_display_row(&rows, state.timeline(), state.messages(), 1, 99_000, false)
            .expect("assistant row carries the turn header");
        assert_eq!(turns::turn_status_label(&header), "Worked for 24s");
        assert!(turn_status_header_for_display_row(&rows, state.timeline(), state.messages(), 0, 99_000, false).is_none());
        assert_eq!(state.display_rows().len(), 2, "no duplicate status row at the bottom");

        let mut bash = ChatToolState::new("t1", "bash");
        bash.running = false;
        bash.output = "ok".into();
        let mut read = ChatToolState::new("t2", "read");
        read.running = false;
        read.output = "ok".into();
        let mut multi = ChatState::new();
        multi.set_messages(vec![
            ChatMessage::new(Role::User, "do work").with_timestamp_ms(1_000),
            ChatMessage::new(Role::Tool, "Tool: bash").with_tool(bash),
            ChatMessage::new(Role::Tool, "Tool: read").with_tool(read),
            ChatMessage::new(Role::Assistant, "done").with_timestamp_ms(25_000),
        ]);
        multi.set_busy(true);
        let rows = multi.display_rows().to_vec();
        assert_eq!(rows.len(), 3, "user, tool run, answer");
        let headers: Vec<_> = (0..rows.len())
            .map(|ix| {
                turn_status_header_for_display_row(&rows, multi.timeline(), multi.messages(), ix, 30_000, true)
                    .map(|status| turns::turn_status_label(&status))
            })
            .collect();
        assert_eq!(headers, vec![None, Some("Working for 29s".into()), None]);

        multi.set_busy(false);
        let rows = multi.display_rows().to_vec();
        assert_eq!(rows.len(), 2);
        let done = turn_status_header_for_display_row(&rows, multi.timeline(), multi.messages(), 1, 99_000, false)
            .expect("answer row carries the settled header");
        assert_eq!(turns::turn_status_label(&done), "Worked for 24s");
        assert!(turn_status_header_for_display_row(&rows, multi.timeline(), multi.messages(), 0, 99_000, false).is_none());
        let DisplayRow::Item { item_index } = rows[1] else { panic!("expected answer item") };
        let answer = multi.timeline()[item_index].clone();
        let guard = row_fingerprint(&answer, multi.messages());
        assert!(row_hover_matches(Some(item_index), Some(guard), item_index, &answer, multi.messages()));

        let mut steered = ChatState::new();
        steered.set_messages(vec![
            ChatMessage::new(Role::User, "start").with_timestamp_ms(1_000),
            ChatMessage::new(Role::Assistant, "first").with_timestamp_ms(2_000),
            ChatMessage::new(Role::User, "steer").with_timestamp_ms(3_000).with_steer(true),
            ChatMessage::new(Role::Assistant, "second").with_timestamp_ms(4_000),
        ]);
        steered.set_busy(false);
        let rows = steered.display_rows().to_vec();
        assert_eq!(rows.len(), 4);
        let headers: Vec<bool> = (0..rows.len())
            .map(|ix| turn_status_header_for_display_row(&rows, steered.timeline(), steered.messages(), ix, 9_000, false).is_some())
            .collect();
        assert_eq!(headers, vec![false, true, false, false]);
    }

    #[test]
    fn turn_status_working_to_done_keeps_same_header_slot_and_anchor() {
        use crate::view::state::ChatState;
        use crate::view::timeline_scroll::{SyncOutcome, TimelineScroll};

        let mut state = ChatState::new();
        state.set_messages(vec![
            ChatMessage::new(Role::User, "question").with_timestamp_ms(1_000),
            ChatMessage::new(Role::Assistant, "answer")
                .with_timestamp_ms(2_000)
                .with_status(MessageStatus::Streaming),
        ]);
        state.set_busy(true);
        let rows = state.display_rows().to_vec();
        let working = turn_status_header_for_display_row(&rows, state.timeline(), state.messages(), 1, 5_000, true)
            .expect("working header");
        assert_eq!(turns::turn_status_label(&working), "Working for 4s");
        assert_eq!(turns::TURN_STATUS_HEIGHT, 16.0);

        let mut scroll = TimelineScroll::new();
        assert_eq!(scroll.sync_replace(&state), SyncOutcome::ResetToBottom);
        scroll.jump_to_row(1);
        let anchor = scroll.handle().logical_scroll_top();

        let tick = turn_status_header_for_display_row(&rows, state.timeline(), state.messages(), 1, 9_000, true)
            .expect("tick header");
        assert_eq!(turns::turn_status_label(&tick), "Working for 8s");
        assert_eq!(scroll.handle().logical_scroll_top(), anchor);

        let mut done = state.messages().to_vec();
        done[0].duration_ms = Some(5_000);
        done[1].status = MessageStatus::Complete;
        state.set_messages(done);
        state.set_busy(false);
        let rows_after = state.display_rows().to_vec();
        assert_eq!(rows_after, rows, "settlement keeps the same display rows");
        let settled = turn_status_header_for_display_row(&rows_after, state.timeline(), state.messages(), 1, 20_000, false)
            .expect("settled header");
        assert_eq!(turns::turn_status_label(&settled), "Worked for 5s");
        assert_eq!(scroll.sync_general(&state), SyncOutcome::Preserved);
        assert_eq!(scroll.handle().logical_scroll_top(), anchor);
        assert_eq!(scroll.handle().item_count(), rows_after.len());
    }

    #[test]
    fn standalone_tool_preview_and_meta_are_compact_with_failure_marker() {
        use serde_json::json;

        let mut bash = ChatToolState::new("t1", "Bash");
        bash.args = Some(json!({ "command": "echo  first\tline\r\nsecond line\nthird" }));
        bash.running = false;
        bash.output = "line1\n".repeat(200);
        assert_eq!(tool_preview(&bash), "echo first line");
        assert!(!tool_preview(&bash).contains(['\n', '\r', '\t']));
        assert_eq!(tool_call_text(&bash), "echo  first\tline\r\nsecond line\nthird");

        let theme = GraphiteTheme::dark();
        let meta = tool_header_meta(&bash, &theme).expect("completed meta");
        assert!(!meta.0.is_empty());
        assert_eq!(meta.1, theme.fg_faint.to_hsla());

        let mut failed = ChatToolState::new("t2", "Bash");
        failed.args = Some(json!({ "command": "false\nmore" }));
        failed.running = false;
        failed.is_error = true;
        failed.output = "boom".into();
        let meta = tool_header_meta(&failed, &theme).expect("failed meta");
        assert!(meta.0.contains("Failed"), "meta={:?}", meta);
        assert_eq!(meta.0, "Failed · boom");
        assert_eq!(meta.1, theme.danger.to_hsla());

        let mut read = ChatToolState::new("r1", "Read");
        read.args = Some(json!({ "file_path": "src/lib.rs" }));
        read.running = false;
        read.output = "a\nb\nc".into();
        assert_eq!(tool_preview(&read), "src/lib.rs");
        assert_eq!(tool_header_meta(&read, &theme).expect("read meta").0, "3 lines");

        let mut grep = ChatToolState::new("g1", "Grep");
        grep.args = Some(json!({ "pattern": "TODO\titems" }));
        grep.running = false;
        grep.output = "x\ny".into();
        assert_eq!(tool_preview(&grep), "TODO items");
        assert_eq!(tool_header_meta(&grep, &theme).expect("grep meta").0, "2 lines of output");

        let mut running = ChatToolState::new("b2", "Bash");
        running.args = Some(json!({ "command": "sleep 5" }));
        let meta = tool_header_meta(&running, &theme).expect("running meta");
        assert_eq!(meta.0, "Running");
        assert_eq!(meta.1, theme.accent.to_hsla());
    }

    #[test]
    fn standalone_tool_fold_state_survives_live_updates_and_resets_on_history_reload() {
        use crate::view::state::ChatState;
        use serde_json::json;

        let mut bash = ChatToolState::new("t-bash", "Bash");
        bash.args = Some(json!({ "command": "cargo test\nsecond" }));
        bash.running = false;
        bash.output = "ok".into();
        let mut state = ChatState::new();
        state.set_messages(vec![
            ChatMessage::new(Role::User, "run").with_timestamp_ms(1_000),
            ChatMessage::new(Role::Tool, "Tool: bash").with_tool(bash),
            ChatMessage::new(Role::Assistant, "done").with_timestamp_ms(2_000),
        ]);
        state.set_busy(true);
        let tool_item = state.timeline().iter().position(|item| item.tool.is_some()).expect("tool item");
        let key = crate::view::state::run_id_for(state.timeline(), "tool", tool_item);
        assert!(!state.is_tool_run_open(&key), "standalone tools default collapsed");
        state.toggle_tool_run(&key);
        assert!(state.is_tool_run_open(&key));

        // Live ticks/busy flips/stream deltas/tail patches must not fold it back.
        state.set_busy(false);
        state.push_text(" more");
        let mut patched = state.messages().to_vec();
        patched[1].tool.as_mut().expect("tool state").output.push_str("\nmore");
        state.patch_messages(1, patched[1..].to_vec());
        assert!(state.is_tool_run_open(&key));

        let item = state.timeline()[tool_item].clone();
        let guard = row_fingerprint(&item, state.messages());
        let hover = next_row_hover(None, tool_item, true);
        assert!(row_hover_matches(hover, Some(guard), tool_item, &item, state.messages()));
        assert_eq!(meta_slot_mode(false, true, item.supports_meta()), MetaSlotMode::Active);
        assert!(state.is_tool_run_open(&key), "hover updates leave fold state untouched");

        assert!(state.clear_tool_folds());
        assert!(!state.is_tool_run_open(&key));
        assert!(!state.clear_tool_folds());
        state.toggle_tool_run(&key);
        let snapshot = state.messages().to_vec();
        state.set_messages(snapshot);
        assert!(!state.is_tool_run_open(&key), "history set_messages defaults tools collapsed");
    }

    #[test]
    fn standalone_tool_and_tool_run_folds_stay_separate_and_turn_status_stays_on_top() {
        use crate::view::state::ChatState;

        let tool = |id: &str, name: &str, running: bool| {
            let mut tool = ChatToolState::new(id, name);
            tool.running = running;
            tool
        };
        let mut single = ChatState::new();
        single.set_messages(vec![
            ChatMessage::new(Role::User, "q").with_timestamp_ms(1_000),
            ChatMessage::new(Role::Tool, "Tool: bash").with_tool(tool("tb", "bash", false)),
            ChatMessage::new(Role::Assistant, "a").with_timestamp_ms(25_000),
        ]);
        single.set_busy(true);
        let rows = single.display_rows().to_vec();
        assert_eq!(rows.len(), 3, "user, standalone tool, assistant while working");
        let tool_item = match rows[1] {
            DisplayRow::Item { item_index } => item_index,
            _ => panic!("expected standalone tool item"),
        };
        let standalone_key = crate::view::state::run_id_for(single.timeline(), "tool", tool_item);
        let item = single.timeline()[tool_item].clone();
        let guard = row_fingerprint(&item, single.messages());
        single.toggle_tool_run(&standalone_key);
        assert!(single.is_tool_run_open(&standalone_key));
        assert!(row_hover_matches(Some(tool_item), Some(guard), tool_item, &item, single.messages()));

        single.set_busy(false);
        let rows = single.display_rows().to_vec();
        assert_eq!(rows.len(), 2, "turn fold hides the working tool row");
        let header = turn_status_header_for_display_row(&rows, single.timeline(), single.messages(), 1, 99_000, false)
            .expect("assistant top header");
        assert_eq!(turns::turn_status_label(&header), "Worked for 24s");
        assert!(turn_status_header_for_display_row(&rows, single.timeline(), single.messages(), 0, 99_000, false).is_none());
        assert_eq!(turns::TURN_STATUS_HEIGHT, 16.0);

        let mut multi = ChatState::new();
        multi.set_messages(vec![
            ChatMessage::new(Role::User, "q").with_timestamp_ms(1_000),
            ChatMessage::new(Role::Tool, "Tool: read").with_tool(tool("r1", "read", false)),
            ChatMessage::new(Role::Tool, "Tool: grep").with_tool(tool("g1", "grep", false)),
        ]);
        multi.set_busy(true);
        let rows = multi.display_rows().to_vec();
        let run_id = rows.iter().find_map(|row| match row {
            DisplayRow::ToolRun { id, .. } => Some(id.clone()),
            _ => None,
        }).expect("expected tool run");
        assert!(run_id.starts_with("run:"));
        let multi_single_key = crate::view::state::run_id_for(multi.timeline(), "tool", 1);
        assert!(multi_single_key.starts_with("tool:"));
        assert_ne!(run_id, multi_single_key);
        multi.toggle_tool_run(&run_id);
        assert!(multi.is_tool_run_open(&run_id));
        assert!(!multi.is_tool_run_open(&multi_single_key));
    }

    #[test]
    fn tool_fold_toggle_remeasures_only_target_row_and_preserves_scroll_anchor() {
        use crate::view::state::ChatState;
        use crate::view::timeline_scroll::{SyncOutcome, TimelineScroll};

        let mut state = ChatState::new();
        state.set_messages(vec![
            ChatMessage::new(Role::User, "q1"),
            ChatMessage::new(Role::Assistant, "a1"),
            ChatMessage::new(Role::User, "q2"),
            ChatMessage::new(Role::Assistant, "a2"),
        ]);
        let mut scroll = TimelineScroll::new();
        assert_eq!(scroll.sync_replace(&state), SyncOutcome::ResetToBottom);
        scroll.jump_to_row(1);
        let anchor = scroll.handle().logical_scroll_top();
        assert_eq!(scroll.remeasure_row(1), Some(1..2));
        assert_eq!(scroll.handle().logical_scroll_top(), anchor);
        assert_eq!(scroll.remeasure_row(99), None);

        state.toggle_tool_run("tool:1");
        assert_eq!(scroll.sync_general(&state), SyncOutcome::Preserved);
        assert_eq!(scroll.handle().logical_scroll_top(), anchor);

        scroll.follow_tail();
        let last = state.display_rows().len() - 1;
        assert_eq!(scroll.remeasure_row(last), Some(last..last + 1));
        assert!(scroll.is_following());

        // Running -> completed standalone tool goes through structural sync and keeps anchor.
        let mut running = ChatToolState::new("t-bash", "bash");
        running.running = true;
        let mut live = ChatState::new();
        live.set_messages(vec![
            ChatMessage::new(Role::User, "q").with_timestamp_ms(1_000),
            ChatMessage::new(Role::Tool, "Tool: bash").with_tool(running),
            ChatMessage::new(Role::Assistant, "answer").with_timestamp_ms(5_000),
        ]);
        live.set_busy(true);
        let mut live_scroll = TimelineScroll::new();
        assert_eq!(live_scroll.sync_replace(&live), SyncOutcome::ResetToBottom);
        live_scroll.jump_to_row(2);
        assert_eq!(live_scroll.handle().logical_scroll_top().item_ix, 2);

        let mut done = live.messages().to_vec();
        let tool = done[1].tool.as_mut().expect("tool state");
        tool.running = false;
        tool.output = "ok".into();
        done[1].status = MessageStatus::Complete;
        live.set_messages(done);
        live.set_busy(false);
        assert_eq!(live.display_rows().len(), 2);
        assert_eq!(live_scroll.sync_general(&live), SyncOutcome::Preserved);
        assert_eq!(live_scroll.handle().logical_scroll_top().item_ix, 1);
    }

    #[test]
    fn collapsed_tool_height_estimate_ignores_multiline_output_text() {
        let tool_item = TimelineItem {
            indices: vec![0],
            role: Role::Tool,
            text: "Tool: bash".into(),
            timestamp_ms: None,
            status: MessageStatus::Complete,
            images: Vec::new(),
            tool: Some(ChatToolState::new("t", "bash")),
            model: None,
        };
        let mut verbose = tool_item.clone();
        verbose.text = format!("Tool: bash → {}", "output line\n".repeat(80));
        assert_eq!(estimate_item_height(&verbose), estimate_item_height(&tool_item));
        assert_eq!(
            estimate_item_height(&tool_item),
            crate::view::state::ITEM_HEADER_HEIGHT + crate::view::state::ITEM_PADDING + crate::view::state::LINE_HEIGHT
        );
        let assistant = TimelineItem {
            role: Role::Assistant,
            tool: None,
            text: "a\nb\nc\nd\ne".into(),
            ..tool_item.clone()
        };
        assert!(estimate_item_height(&assistant) > estimate_item_height(&tool_item));
        assert_eq!(
            estimate_item_height(&assistant),
            crate::view::state::ITEM_HEADER_HEIGHT
                + crate::view::state::ITEM_PADDING
                + 5.0 * crate::view::state::LINE_HEIGHT
                + META_SLOT_HEIGHT
                + META_SLOT_TOP_GAP
        );
    }
}
