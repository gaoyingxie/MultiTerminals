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

use super::chrome::{disabled_icon_button, icon_button, label, mono_box, quote_card, reply_quote_column};
use super::selection_model::{
    escape_plain_markdown, split_visual_parts, MessagePart, SelectionRowKind,
};
use super::visual::VisualDirective;
use super::{links, markdown_view, paths, ChatView, ChatViewEvent, DisplayRow, MessageStatus, Role, TimelineItem};
use super::turns;
use crate::model::find::visible_row;
use crate::model::timeline::{
    output_preview, tool_path, tool_summary, tool_view, ChatToolState, DiffLineKind,
};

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
) -> u64 {
    let mut hasher = DefaultHasher::new();
    (source, markdown, streaming, cwd, home).hash(&mut hasher);
    hasher.finish()
}

fn link_text_source(
    source: &str,
    markdown: bool,
    streaming: bool,
    cwd: &str,
    home: Option<&str>,
) -> Option<String> {
    (markdown && !streaming)
        .then(|| paths::linkify_markdown_paths(source, cwd, home))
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
        let text_sig = text_view_source_sig(source, markdown, streaming, &self.cwd, self.home.as_deref());
        let mut created = false;
        let entity = window.use_keyed_state(key, cx, |_window, cx| {
            created = true;
            let linked = link_text_source(source, markdown, streaming, &self.cwd, self.home.as_deref());
            TextViewState::markdown(linked.as_deref().unwrap_or(source), cx)
        });
        if text_view_needs_refresh(&mut self.row_text_sig, (ix, part_ix), text_sig) && !created {
            let linked = link_text_source(source, markdown, streaming, &self.cwd, self.home.as_deref());
            entity.update(cx, |state, cx| state.set_text(linked.as_deref().unwrap_or(source), cx));
        }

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
                        if let Some(chat) = copy_weak.upgrade() {
                            let text = text.to_string();
                            chat.update(cx, |_, cx| { cx.emit(ChatViewEvent::CopyText(text)); cx.notify(); });
                        }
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
        (entity, div().w_full().min_w_0().child(view).into_any_element())
    }

    fn display_row_is_user(&self, row: &DisplayRow) -> bool {
        match row {
            DisplayRow::Item { item_index } => self
                .state
                .timeline()
                .get(*item_index)
                .is_some_and(|item| item.role == Role::User),
            _ => false,
        }
    }

    fn turn_status_for_display_row(&self, ix: usize) -> Option<turns::TurnStatus> {
        let rows = self.state.display_rows();
        if ix + 1 < rows.len() && !self.display_row_is_user(&rows[ix + 1]) {
            return None;
        }
        let user_index = rows[..=ix].iter().rev().find_map(|row| match row {
            DisplayRow::Item { item_index } => {
                let item = self.state.timeline().get(*item_index)?;
                (item.role == Role::User).then(|| item.indices.first().copied()).flatten()
            }
            _ => None,
        })?;
        turns::turn_status_at(self.state.messages(), user_index, turns::now_ms(), self.state.is_busy())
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
        let pt = if ix == 0 { 28.0 * zoom } else { 8.0 * zoom };
        let pb = if ix + 1 == total { 48.0 * zoom } else { 8.0 * zoom };
        let inner = match row {
            DisplayRow::Item { item_index } => self.render_timeline_item(item_index, window, cx),
            DisplayRow::ToolRun { id, item_indices } => self.render_tool_run(ix, &id, &item_indices, window, cx),
            DisplayRow::SubagentRun { id, item_indices } => self.render_subagent_run(ix, &id, &item_indices, window, cx),
        };
        let mut column = div().w_full().min_w_0().mx_auto().child(inner);
        if let Some(status) = self.turn_status_for_display_row(ix) {
            column = column.child(self.render_turn_status(&status));
        }
        if let Some(cap) = self.chat_width {
            column = column.max_w(px(cap));
        }
        div()
            .w_full().min_w_0()
            .pt(px(pt)).pr(px(24.0 * zoom)).pb(px(pb)).pl(px(46.0 * zoom))
            .child(column)
            .into_any_element()
    }

    pub(super) fn render_timeline_item(
        &mut self,
        ix: usize,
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

        let mut content = v_stack(4.0 * zoom).min_w_0().when(!is_user && !is_system, |d| d.w_full());

        if item.tool.is_some() || subagent.is_some() {
            let role_color = if matches!(item.role, Role::Reasoning | Role::Tool) {
                theme.fg_dim
            } else {
                theme.fg_faint
            };
            let header_label = item.tool.as_ref().map(ChatToolState::label).unwrap_or_else(|| item.label().to_string());
            let mut header = h_stack(8.0 * zoom).child(
                label(theme.type_scale.small, role_color.to_hsla(), header_label).font_weight(FontWeight::MEDIUM),
            );
            let status_label = item
                .tool
                .as_ref()
                .map(|t| t.status_label().to_string())
                .unwrap_or_else(|| item.status_label().to_string());
            if !status_label.is_empty() {
                let is_err = item.tool.as_ref().is_some_and(|t| t.is_error) || item.status == MessageStatus::Error;
                let is_run = item.tool.as_ref().is_some_and(|t| t.running) || item.status == MessageStatus::Streaming;
                let status_color = if is_err { theme.danger } else if is_run { theme.accent } else { theme.fg_faint };
                header = header.child(label(theme.type_scale.micro, status_color.to_hsla(), status_label));
            }
            content = content.child(header);
        } else if is_assistant && item.status == MessageStatus::Error {
            content = content.child(
                label(theme.type_scale.micro, theme.danger.to_hsla(), "Error").font_weight(FontWeight::MEDIUM),
            );
        }

        if let Some(run) = subagent.as_ref() {
            let (card, preview_entity) = self.render_subagent_card(ix, &item, run, subagent_index, window, cx);
            row_views.push(preview_entity);
            content = content.child(card);
        } else if let Some(tool) = item.tool.as_ref() {
            let arg = tool.argument_summary();
            if !arg.is_empty() {
                content = content.child(
                    label(theme.type_scale.micro, theme.fg_dim.to_hsla(), arg)
                        .font_family(SharedString::from(MONO_FONT_FAMILY)),
                );
            }
            let summary = tool_summary(tool);
            if !summary.is_empty() {
                let c = if tool.is_error { theme.danger } else { theme.fg_dim }.to_hsla();
                content = content.child(label(theme.type_scale.small, c, summary));
            }
            if let Some(el) = render_tool_output(&theme, tool) {
                content = content.child(el);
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

        let body_element: AnyElement = if is_user {
            div()
                .max_w(relative(0.74)).px(px(13.0 * zoom)).py(px(8.0 * zoom)).rounded(px(14.))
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

        let action_buttons = self.render_row_actions(ix, primary_index, &item, is_user, is_assistant, cx);
        let group_name = SharedString::from(format!("chat-row-{ix}"));
        let stamp_el = item.timestamp_label().map(|s| label(theme.type_scale.micro, theme.fg_faint.to_hsla(), s).opacity(0.75).into_any_element());

        let model_el = item.model_label(&self.composer_controls.model_catalog).map(|s| label(theme.type_scale.micro, theme.fg_dim.to_hsla(), s).opacity(0.85).max_w(px(220. * zoom)).min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().into_any_element());
        let mut row = div()
            .group(group_name.clone())
            .flex().flex_col().w_full().min_w_0()
            .when(is_user, |d| d.items_end())
            .when(is_system, |d| d.items_center())
            .when(self.state.is_find_row(primary_index), |d| d.rounded(px(6.)).bg(theme.surface.to_hsla()))
            .child(body_element);

        if !is_system && (!action_buttons.is_empty() || stamp_el.is_some() || model_el.is_some()) {
            let mut meta = h_stack(4.)
                .h(px(24.0 * zoom)).mt(px(2.0 * zoom))
                .opacity(0.0)
                .group_hover(group_name, |s| s.opacity(1.0));
            if is_user {
                if let Some(stamp) = stamp_el { meta = meta.child(div().mr(px(4.)).child(stamp)); }
                meta = meta.children(action_buttons);
            } else {
                meta = meta.children(action_buttons);
                if let Some(stamp) = stamp_el { meta = meta.child(div().ml(px(4.)).child(stamp)); }
                if let Some(model) = model_el { meta = meta.child(model); }
            }
            row = row.child(meta);
        }

        self.row_text_views.insert(ix, row_views);
        row.into_any_element()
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

    #[test]
    fn row_text_cache_skips_unchanged_inputs_and_refreshes_on_changes() {
        let mut cache = HashMap::new();
        let mut refresh = |source: &str, cwd: &str| {
            let sig = text_view_source_sig(source, true, false, cwd, None);
            if !text_view_needs_refresh(&mut cache, (0, 0), sig) { return false; }
            link_text_source(source, true, false, cwd, None).is_some()
        };

        assert!(refresh("see src/main.rs", "/work"));
        assert!(!refresh("see src/main.rs", "/work"));
        assert!(refresh("see src/main.rs", "/other"));
        assert!(refresh("see src/lib.rs", "/other"));
    }
}
