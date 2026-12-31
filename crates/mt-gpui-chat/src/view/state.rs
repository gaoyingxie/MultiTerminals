//! Pure chat view state: messages, streaming updates, timeline grouping,
//! estimated layout heights, composer and approval transitions.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::model::approval::{tui_choice_keys, TuiPermissionPrompt};
use crate::model::find::{highlight_segments, visible_row, FindRow, FindSegment, FindState};
use crate::model::quote::{compose_quoted_prompt, parse_quotes, source_text, PendingQuote, QuoteSource};
use crate::model::reply::{make_reply_ref, with_reply, ChatReplyRef, ChatReplyRole};
use crate::model::session::{
    update_completion as compute_completion, CompletionState, CompletionUpdate, PromptHistory,
};
use crate::model::startup::StartupCard;
use crate::model::task_dock::TaskSnapshot;
use crate::model::timeline::{draws_task_card, folds_tool_run, ChatToolState};
use crate::model::types::{ChatBackgroundTask, ChatCommand, ChatImage, ChatRowModel, ModelChoice, SubagentStatus, SubagentStep};
use crate::view::attachment::{
    self, validate_image_add, AttachmentError, ImageAttachment, TextAttachment,
    MAX_TEXT_ATTACHMENT_BYTES, MAX_TEXT_ATTACHMENT_COUNT,
};
use crate::view::subagent::is_subagent_tool;

pub use mt_gpui_chat_model::message::{format_timestamp, ChatMessage, MessageStatus, Role};

/// Usage tier shared by the context ring, percentage label and progress bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextTone { Normal, Warning, Danger }

impl ContextTone {
    pub fn for_percent(percent: u64) -> Self {
        if percent >= 85 { Self::Danger } else if percent >= 70 { Self::Warning } else { Self::Normal }
    }
}

/// Pure presentation model for the compact telemetry popover.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextPopover {
    pub percent_label: String,
    pub bar_fraction: f32,
    pub tone: ContextTone,
    pub used_label: String,
    pub max_label: String,
    pub output_speed_label: Option<String>,
    pub cache_hit_label: Option<String>,
}

/// Composer context ring reading (`measured == false` means no provider usage yet, estimated from text).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContextMeter {
    pub tokens: u64,
    pub window: u64,
    pub percent: u64,
    pub measured: bool,
    pub cache_hit_rate: Option<f64>,
}

fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 { out.push(','); }
        out.push(ch);
    }
    out
}

impl ContextMeter {
    /// Hover card model: used percentage only (never a remaining/`left` figure), token budget,
    /// output speed and cache hit rate. Missing samples render as `—` in the view.
    pub fn popover(&self, tps: Option<f64>) -> ContextPopover {
        let percent = self.percent.min(100);
        let tps = tps.filter(|v| v.is_finite() && *v >= 0.0);
        let cache = self.cache_hit_rate.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 100.0));
        ContextPopover {
            percent_label: format!("{percent}%"),
            bar_fraction: if percent > 0 { (percent as f32 / 100.0).max(0.03) } else { 0.0 },
            tone: ContextTone::for_percent(percent),
            used_label: format!("{} used", group_thousands(self.tokens)),
            max_label: if self.window > 0 { format!("Max {}", group_thousands(self.window)) } else { "Max —".into() },
            output_speed_label: tps.map(|v| format!("{v:.1} tps")),
            cache_hit_label: cache.map(|v| format!("{v:.1}%")),
        }
    }
}

/// One rendered timeline row (consecutive assistant chunks merge into one row).
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineItem {
    pub indices: Vec<usize>,
    pub role: Role,
    pub text: String,
    pub timestamp_ms: Option<i64>,
    pub status: MessageStatus,
    pub images: Vec<ChatImage>,
    pub tool: Option<ChatToolState>,
    pub model: Option<ChatRowModel>,
}

impl TimelineItem {
    pub fn label(&self) -> &'static str { self.role.label() }
    pub fn timestamp_label(&self) -> Option<String> { self.timestamp_ms.map(format_timestamp) }
    pub fn status_label(&self) -> &'static str { self.status.label() }
    pub fn is_streaming(&self) -> bool { self.status == MessageStatus::Streaming }
    pub fn is_markdown(&self) -> bool { self.role.is_markdown() }
    pub fn is_monospace(&self) -> bool { self.role.is_monospace() }
    pub fn is_reasoning(&self) -> bool { self.role == Role::Reasoning }
    pub fn has_images(&self) -> bool { !self.images.is_empty() }
    pub fn image_count(&self) -> usize { self.images.len() }
    pub fn image_labels(&self) -> Vec<String> { self.images.iter().map(ChatImage::label).collect() }
    pub fn model_label(&self, catalog: &[ModelChoice]) -> Option<String> { (self.role == Role::Assistant).then(|| self.model.as_ref().map(|m| m.label(catalog))).flatten() }

    pub fn supports_meta(&self) -> bool {
        if matches!(self.role, Role::System) { return false; }
        if matches!(self.role, Role::User | Role::Assistant) { return true; }
        let text = self.tool.as_ref().map_or(self.text.as_str(), |tool| {
            if tool.output.is_empty() { tool.diff.as_str() } else { tool.output.as_str() }
        });
        self.timestamp_ms.is_some() || !text.trim().is_empty()
    }

    pub fn images_label(&self) -> Option<String> {
        match self.images.len() {
            0 => None,
            1 => Some("1 image".to_string()),
            n => Some(format!("{n} images")),
        }
    }
}

/// Group messages into timeline rows: consecutive assistant chunks merge.
pub fn build_timeline(messages: &[ChatMessage]) -> Vec<TimelineItem> {
    let mut items: Vec<TimelineItem> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if let Some(item) = items.last_mut().filter(|i| message.role == Role::Assistant && i.role == Role::Assistant) {
            if !item.text.is_empty() && !message.text.is_empty() { item.text.push_str("\n\n"); }
            item.text.push_str(&message.text);
            item.indices.push(index);
            item.images.extend(message.images.iter().cloned());
            if item.timestamp_ms.is_none() { item.timestamp_ms = message.timestamp_ms; }
            item.status = message.status;
            if item.tool.is_none() { item.tool = message.tool.clone(); }
            if message.model.is_some() { item.model = message.model.clone(); }
        } else {
            items.push(TimelineItem {
                indices: vec![index], role: message.role, text: message.text.clone(), timestamp_ms: message.timestamp_ms,
                status: message.status, images: message.images.clone(), tool: message.tool.clone(), model: message.model.clone(),
            });
        }
    }
    items
}

#[derive(Debug, Clone, PartialEq)]
pub enum DisplayRow {
    Item { item_index: usize },
    ToolRun { id: String, item_indices: Vec<usize> },
    SubagentRun { id: String, item_indices: Vec<usize> },
}

pub(super) fn run_id_for(timeline: &[TimelineItem], prefix: &str, timeline_index: usize) -> String {
    let fallback_idx = timeline[timeline_index].indices.first().copied().unwrap_or(timeline_index);
    timeline[timeline_index]
        .tool
        .as_ref()
        .filter(|t| !t.id.is_empty())
        .map(|t| format!("{prefix}:{}", t.id))
        .unwrap_or_else(|| format!("{prefix}:{fallback_idx}"))
}

/// Fold messages into display rows: hide finished turns' working rows unless opened,
/// fold user-folded turns, then group subagent rosters and tool runs.
pub fn build_display_rows(
    timeline: &[TimelineItem],
    _messages: &[ChatMessage],
    busy: bool,
    folded_turns: &HashSet<usize>,
    opened_turns: &HashSet<usize>,
    reasoning_default_open: &mut HashSet<usize>,
) -> Vec<DisplayRow> {
    let mut turns: Vec<(usize, bool, bool)> = Vec::new();
    let mut current_user: Option<usize> = None;
    for (ti, item) in timeline.iter().enumerate() {
        if item.role == Role::User {
            turns.push((item.indices.first().copied().unwrap_or(ti), false, false));
            current_user = Some(turns.len() - 1);
            continue;
        }
        let Some(turn_idx) = current_user else { continue };
        let entry = &mut turns[turn_idx];
        if item.status == MessageStatus::Streaming || item.tool.as_ref().is_some_and(|t| t.running) {
            entry.1 = true;
        }
        if item.role == Role::Assistant && !item.text.trim().is_empty() {
            entry.2 = true;
        }
    }
    if busy {
        if let Some(last) = turns.last_mut() { last.1 = true; }
    }

    let mut filtered = Vec::new();
    let mut turn_at: Option<(usize, bool, bool)> = None;
    reasoning_default_open.clear();
    for (ti, item) in timeline.iter().enumerate() {
        if item.role == Role::User {
            let key = item.indices.first().copied().unwrap_or(ti);
            turn_at = Some(turns.iter().find(|(k, _, _)| *k == key).copied().unwrap_or((key, busy, false)));
            filtered.push(ti);
            continue;
        }
        let blank_done_assistant =
            item.role == Role::Assistant && item.status != MessageStatus::Streaming && item.text.trim().is_empty();
        let Some((user_key, working, answered)) = turn_at else {
            if !blank_done_assistant { filtered.push(ti); }
            continue;
        };
        if folded_turns.contains(&user_key) || blank_done_assistant { continue; }
        if item.role == Role::Reasoning && working && !answered {
            if let Some(&mi) = item.indices.first() { reasoning_default_open.insert(mi); }
        }
        let collapsed = !working && !opened_turns.contains(&user_key);
        if collapsed && item.role == Role::Reasoning { continue; }
        if collapsed && item.role == Role::Tool
            && !item.tool.as_ref().is_some_and(|t| !t.is_error && draws_task_card(&t.name))
        {
            continue;
        }
        filtered.push(ti);
    }

    let mut display = Vec::new();
    let mut at = 0usize;
    while at < filtered.len() {
        let ti = filtered[at];
        let item = &timeline[ti];
        let tool = item.tool.as_ref();
        if item.role == Role::Tool && tool.is_some_and(|t| is_subagent_tool(&t.name)) {
            let mut end = at;
            while end < filtered.len()
                && timeline[filtered[end]].role == Role::Tool
                && timeline[filtered[end]].tool.as_ref().is_some_and(|t| is_subagent_tool(&t.name))
            {
                end += 1;
            }
            if end - at >= 2 {
                display.push(DisplayRow::SubagentRun {
                    id: run_id_for(timeline, "subagents", ti),
                    item_indices: filtered[at..end].to_vec(),
                });
                at = end;
                continue;
            }
        }
        if item.role == Role::Tool
            && tool.is_some_and(|t| !is_subagent_tool(&t.name) && !draws_task_card(&t.name))
        {
            let (mut scan, mut end, mut calls) = (at, at, 0usize);
            while scan < filtered.len() {
                let c = &timeline[filtered[scan]];
                if c.role == Role::Tool {
                    if c.tool.as_ref().is_some_and(|t| is_subagent_tool(&t.name) || draws_task_card(&t.name)) {
                        break;
                    }
                    calls += 1;
                    end = scan + 1;
                    scan += 1;
                } else if c.role == Role::Reasoning {
                    scan += 1;
                } else {
                    break;
                }
            }
            if folds_tool_run(calls) {
                display.push(DisplayRow::ToolRun {
                    id: run_id_for(timeline, "run", ti),
                    item_indices: filtered[at..end].to_vec(),
                });
                at = end;
                continue;
            }
        }
        display.push(DisplayRow::Item { item_index: ti });
        at += 1;
    }
    display
}

pub const LINE_HEIGHT: f32 = 18.0;
pub const ITEM_HEADER_HEIGHT: f32 = 22.0;
pub const ITEM_PADDING: f32 = 14.0;
pub const META_SLOT_HEIGHT: f32 = 22.0;
pub const META_SLOT_TOP_GAP: f32 = 4.0;
pub const ESTIMATED_CHARS_PER_LINE: usize = 80;
pub const IMAGE_THUMB_HEIGHT: f32 = 72.0;

pub fn estimate_text_lines(text: &str) -> usize {
    text.split('\n').map(|l| l.chars().count().div_ceil(ESTIMATED_CHARS_PER_LINE).max(1)).sum::<usize>().max(1)
}
fn count_code_fences(text: &str) -> usize {
    text.lines().filter(|l| l.trim_start().starts_with("```") || l.trim_start().starts_with("~~~")).count().div_ceil(2)
}
pub fn estimate_item_height(item: &TimelineItem) -> f32 {
    let tool = item.tool.is_some();
    let lines = if tool { 1 } else { estimate_text_lines(&item.text) };
    let fences = if tool { 0.0 } else { count_code_fences(&item.text) as f32 * 12.0 };
    let meta = if item.supports_meta() { META_SLOT_HEIGHT + META_SLOT_TOP_GAP } else { 0.0 };
    ITEM_HEADER_HEIGHT + ITEM_PADDING + lines as f32 * LINE_HEIGHT + fences + item.images.len() as f32 * IMAGE_THUMB_HEIGHT + meta
}

/// Prefix-sum layout used to compute the visible range in O(log n).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimelineMetrics {
    pub heights: Vec<f32>,
    pub offsets: Vec<f32>,
}

impl TimelineMetrics {
    pub fn from_items(items: &[TimelineItem]) -> Self {
        let mut heights = Vec::with_capacity(items.len());
        let mut offsets = Vec::with_capacity(items.len() + 1);
        offsets.push(0.0);
        let mut total = 0.0f32;
        for item in items {
            let h = estimate_item_height(item).max(1.0);
            heights.push(h);
            total += h;
            offsets.push(total);
        }
        Self { heights, offsets }
    }

    pub fn total_height(&self) -> f32 { *self.offsets.last().unwrap_or(&0.0) }
    pub fn offset_of(&self, index: usize) -> Option<f32> { self.offsets.get(index).copied() }

    pub fn visible_range(&self, scroll_top: f32, viewport_height: f32, overscan: usize) -> Range<usize> {
        let count = self.heights.len();
        if count == 0 || viewport_height <= 0.0 { return 0..0; }
        let top = scroll_top.max(0.0);
        let bottom = top + viewport_height;
        let first = self.offsets[1..].partition_point(|&end| end <= top).min(count - 1);
        let last_exclusive = self.offsets[..count]
            .partition_point(|&start| start < bottom)
            .max(first + 1)
            .min(count);
        first.saturating_sub(overscan)..last_exclusive.saturating_add(overscan).min(count)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalAction {
    Choose { index: usize, keys: String },
    Custom(String),
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerPickerKind { Model, Thinking, Effort, Permission }
pub enum CompletionKeyOutcome { Ignored, Moved(usize), Accept, Closed }

/// Events emitted by the GPUI chat view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatViewEvent {
    Send(String),
    SendWithImages { text: String, images: Vec<ChatImage> },
    Approval(ApprovalAction),
    OpenVisual { file: String, title: String },
    OpenLink { url: String },
    OpenFile { path: String, line: Option<i64>, column: Option<i64> },
    OpenFileMenu { path: String, line: Option<i64>, column: Option<i64>, x: i32, y: i32, ctrl: bool, shift: bool },
    StopSubagent { id: String },
    Fork { message_index: usize },
    Rewind { message_index: usize },
    CopyText(String),
    OpenTerminal,
    SelectDraft(usize),
    AddDraft,
    CloseDraft(usize),
    OpenPicker { kind: ComposerPickerKind, x: i32, y: i32 },
    Reopen,
    HintAction { id: String },
    HintDismiss,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatHintBar { pub text: String, pub action_label: Option<String>, pub action_id: Option<String> }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSubmission { pub text: String, pub images: Vec<ChatImage> }
impl ChatSubmission {
    pub fn into_event(self) -> ChatViewEvent {
        if self.images.is_empty() { ChatViewEvent::Send(self.text) } else { ChatViewEvent::SendWithImages { text: self.text, images: self.images } }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentTarget { Message(usize), Background(String) }

#[derive(Debug, Clone, PartialEq)]
pub struct SubagentDetail {
    pub id: Option<String>,
    pub label: String,
    pub prompt: String,
    pub status: SubagentStatus,
    pub tokens: Option<u64>,
    pub steps: Vec<SubagentStep>,
    pub reply: String,
    pub reply_is_error: bool,
    pub reply_truncated: bool,
    pub background: bool,
    pub started_at: Option<f64>,
}

impl SubagentDetail {
    pub fn status_label(&self) -> &'static str { self.status.label() }
    pub fn is_running(&self) -> bool { self.status == SubagentStatus::Running }
}

/// Full pure state behind `ChatView`.
#[derive(Debug, Clone, Default)]
pub struct ChatState {
    messages: Vec<ChatMessage>,
    timeline: Vec<TimelineItem>,
    metrics: TimelineMetrics,
    busy: bool,
    composer: String,
    images: Vec<ImageAttachment>,
    text_attachments: Vec<TextAttachment>,
    notice: Option<String>,
    hint_bar: Option<ChatHintBar>,
    approval: Option<TuiPermissionPrompt>,
    approval_custom: String,
    background_tasks: Vec<ChatBackgroundTask>,
    subagent_sheet: Option<SubagentTarget>,
    task_dock: Option<TaskSnapshot>,
    task_dock_open: bool,
    find: FindState,
    reply_target: Option<ChatReplyRef>,
    completion: Option<CompletionState>,
    history: PromptHistory,
    context_meter: Option<ContextMeter>,
    tps: Option<f64>,
    following_terminal: bool,
    connection_closed: bool,
    new_messages: usize,
    pinned_to_bottom: bool,
    jump_target: Option<usize>,
    code_wrap: bool,
    show_visual_source: bool,
    selection_quote: Option<String>,
    selection_quote_source: Option<QuoteSource>,
    pending_quotes: Vec<PendingQuote>,
    next_quote_id: u64,
    startup: Option<StartupCard>,
    display: Vec<DisplayRow>,
    folded_turns: HashSet<usize>,
    opened_turns: HashSet<usize>,
    open_runs: HashSet<String>,
    reasoning_override: HashMap<usize, bool>,
    reasoning_default_open: HashSet<usize>,
    read_only: bool,
    startup_resources_open: bool,
    timeline_revision: u64,
    message_local_ids: Vec<u64>,
    next_local_id: u64,
}

fn same_msg_slot(a: &ChatMessage, b: &ChatMessage) -> bool {
    a.role == b.role && a.id == b.id && (a.id.is_some() || a.text == b.text || (a.timestamp_ms.is_some() && a.timestamp_ms == b.timestamp_ms))
}
fn grew_msg_slot(a: &ChatMessage, b: &ChatMessage) -> bool {
    a.role == b.role && a.id.is_none() && b.id.is_none() && !a.text.is_empty() && (b.text.starts_with(&a.text) || a.text.starts_with(&b.text))
}
impl ChatState {
    pub fn new() -> Self {
        Self {
            metrics: TimelineMetrics { offsets: vec![0.0], ..Default::default() },
            code_wrap: true,
            next_quote_id: 1,
            timeline_revision: 1,
            next_local_id: 1,
            pinned_to_bottom: true,
            ..Self::default()
        }
    }

    pub fn set_context_meter(&mut self, tokens: u64, window: u64, percent: u64, measured: bool, cache_hit_rate: Option<f64>) -> bool {
        let cache_hit_rate = cache_hit_rate.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 100.0));
        let next = ContextMeter { tokens, window, percent: percent.min(100), measured, cache_hit_rate };
        if self.context_meter == Some(next) { return false; }
        self.context_meter = Some(next);
        true
    }
    pub fn context_meter(&self) -> Option<ContextMeter> { self.context_meter }
    pub fn set_tps(&mut self, tps: Option<f64>) -> bool {
        let next = match tps {
            Some(v) if v.is_finite() && v >= 0.0 => Some(v),
            Some(_) => return false,
            None => None,
        };
        if self.tps == next { return false; }
        self.tps = next;
        true
    }
    pub fn tps(&self) -> Option<f64> { self.tps }
    pub fn set_following_terminal(&mut self, on: bool) -> bool {
        let next_closed = if on { false } else { self.connection_closed };
        if self.following_terminal == on && self.connection_closed == next_closed { return false; }
        self.following_terminal = on;
        self.connection_closed = next_closed;
        true
    }
    pub fn following_terminal(&self) -> bool { self.following_terminal }
    pub fn set_connection_closed(&mut self, on: bool) -> bool {
        if self.connection_closed == on { return false; }
        self.connection_closed = on;
        true
    }
    pub fn connection_closed(&self) -> bool { self.connection_closed }
    pub fn startup_card(&self) -> Option<&StartupCard> { self.startup.as_ref() }
    pub fn set_startup_card(&mut self, card: Option<StartupCard>) { self.startup = card; }
    pub fn startup_resources_open(&self) -> bool { self.startup_resources_open }
    pub fn toggle_startup_resources(&mut self) { self.startup_resources_open = !self.startup_resources_open; }
    pub fn set_hint_bar(&mut self, hint: Option<ChatHintBar>) -> bool {
        if self.hint_bar == hint { return false; }
        self.hint_bar = hint;
        true
    }
    pub fn hint_bar(&self) -> Option<&ChatHintBar> { self.hint_bar.as_ref() }
    pub fn note_new_message(&mut self) { self.new_messages += 1; }
    pub fn new_messages(&self) -> usize { self.new_messages }
    pub fn set_pinned_to_bottom(&mut self, pinned: bool) { self.pinned_to_bottom = pinned; }
    pub fn is_pinned_to_bottom(&self) -> bool { self.pinned_to_bottom }
    pub fn back_to_bottom(&mut self) { self.pinned_to_bottom = true; self.new_messages = 0; }
    pub fn set_jump_target(&mut self, index: Option<usize>) { self.jump_target = index; }
    pub fn jump_target(&self) -> Option<usize> { self.jump_target }
    pub fn code_wrap(&self) -> bool { self.code_wrap }
    pub fn toggle_code_wrap(&mut self) { self.code_wrap = !self.code_wrap; }
    pub fn show_visual_source(&self) -> bool { self.show_visual_source }
    pub fn toggle_visual_source(&mut self) { self.show_visual_source = !self.show_visual_source; }
    pub fn selection_quote(&self) -> Option<&str> { self.selection_quote.as_deref() }
    pub fn selection_quote_source(&self) -> Option<&QuoteSource> { self.selection_quote_source.as_ref() }
    pub fn messages(&self) -> &[ChatMessage] { &self.messages }
    pub fn timeline(&self) -> &[TimelineItem] { &self.timeline }
    pub fn metrics(&self) -> &TimelineMetrics { &self.metrics }
    pub fn task_dock(&self) -> Option<&TaskSnapshot> { self.task_dock.as_ref() }
    pub fn set_task_dock(&mut self, dock: Option<TaskSnapshot>) {
        if dock.is_none() { self.task_dock_open = false; }
        self.task_dock = dock;
    }
    pub fn task_dock_open(&self) -> bool { self.task_dock_open }
    pub fn toggle_task_dock(&mut self) { if self.task_dock.is_some() { self.task_dock_open = !self.task_dock_open; } }
    pub fn background_tasks(&self) -> &[ChatBackgroundTask] { &self.background_tasks }
    pub fn subagent_sheet(&self) -> Option<&SubagentTarget> { self.subagent_sheet.as_ref() }
    pub fn close_subagent_sheet(&mut self) { self.subagent_sheet = None; }
    pub fn display_rows(&self) -> &[DisplayRow] { &self.display }
    pub fn is_tool_run_open(&self, id: &str) -> bool { self.open_runs.contains(id) }
    pub fn toggle_tool_run(&mut self, id: &str) { if !self.open_runs.remove(id) { self.open_runs.insert(id.to_string()); } }
    pub fn clear_tool_folds(&mut self) -> bool { let had = !self.open_runs.is_empty(); self.open_runs.clear(); had }
    pub fn is_turn_folded(&self, user_message_index: usize) -> bool { self.folded_turns.contains(&user_message_index) }
    pub fn is_turn_opened(&self, user_message_index: usize) -> bool { self.opened_turns.contains(&user_message_index) }
    pub fn timeline_revision(&self) -> u64 { self.timeline_revision }
    pub fn set_busy(&mut self, busy: bool) { self.busy = busy; self.rebuild(); }
    pub fn is_busy(&self) -> bool { self.busy }
    pub fn set_read_only(&mut self, on: bool) { self.read_only = on; }
    pub fn is_read_only(&self) -> bool { self.read_only }
    pub fn composer(&self) -> &str { &self.composer }
    pub fn set_composer_text(&mut self, text: impl Into<String>) { self.composer = text.into(); }
    pub fn pending_quotes(&self) -> &[PendingQuote] { &self.pending_quotes }
    pub fn remove_pending_quote(&mut self, id: u64) -> bool {
        let before = self.pending_quotes.len();
        self.pending_quotes.retain(|q| q.id != id);
        self.pending_quotes.len() != before
    }
    pub fn load_draft(&mut self, draft: &str) -> String {
        let (body, blocks) = parse_quotes(draft);
        self.pending_quotes.clear();
        self.next_quote_id = 1;
        for block in blocks {
            let _ = self.push_pending_quote(&block.text, &block.source);
        }
        self.composer = body.clone();
        body
    }
    pub fn draft_storage_text(&self) -> String {
        compose_quoted_prompt(&self.composer, &self.pending_quotes)
    }
    fn push_pending_quote(&mut self, text: &str, source: &str) -> Option<PendingQuote> {
        let id = self.next_quote_id;
        let quote = PendingQuote::new(id, text, source)?;
        self.next_quote_id += 1;
        self.pending_quotes.push(quote.clone());
        Some(quote)
    }
    pub fn find(&self) -> &FindState { &self.find }
    pub fn open_find(&mut self) { self.find.open(); }
    pub fn close_find(&mut self) { self.find.close(); }
    pub fn step_find(&mut self, delta: i64) -> Option<usize> { self.find.step(delta).map(|m| m.row) }
    pub fn is_find_row(&self, row: usize) -> bool { self.find.current_row() == Some(row) }
    pub fn reply_target(&self) -> Option<&ChatReplyRef> { self.reply_target.as_ref() }
    pub fn set_reply_target(&mut self, reference: Option<ChatReplyRef>) { self.reply_target = reference; }
    pub fn clear_reply_target(&mut self) { self.reply_target = None; }
    pub fn remember_prompt(&mut self, text: &str) { self.history.remember(text); }
    pub fn reset_history_cursor(&mut self) { self.history.reset_cursor(); }
    pub fn history(&self) -> &PromptHistory { &self.history }
    pub fn completion(&self) -> Option<&CompletionState> { self.completion.as_ref().filter(|s| s.is_open()) }
    pub fn close_completion(&mut self) { self.completion = None; }
    pub fn images(&self) -> &[ImageAttachment] { &self.images }
    pub fn image_count(&self) -> usize { self.images.len() }
    pub fn image_bytes(&self) -> usize { attachment::total_image_bytes(&self.images) }
    pub fn clear_images(&mut self) { self.images.clear(); }
    pub fn text_attachments(&self) -> &[TextAttachment] { &self.text_attachments }
    pub fn clear_text_attachments(&mut self) { self.text_attachments.clear(); }
    pub fn max_text_attachment_bytes() -> usize { MAX_TEXT_ATTACHMENT_BYTES }
    pub fn notice(&self) -> Option<&str> { self.notice.as_deref() }
    pub fn set_notice(&mut self, notice: impl Into<String>) { self.notice = Some(notice.into()); }
    pub fn clear_notice(&mut self) { self.notice = None; }
    pub fn approval(&self) -> Option<&TuiPermissionPrompt> { self.approval.as_ref() }
    pub fn approval_custom(&self) -> &str { &self.approval_custom }
    pub fn set_approval_custom_text(&mut self, text: impl Into<String>) { self.approval_custom = text.into(); }
    pub fn submit_event(&mut self) -> Option<ChatViewEvent> { self.take_submission().map(ChatSubmission::into_event) }

    pub fn quote_selection(&mut self, text: &str, label: &str) -> Option<PendingQuote> {
        let source = source_text(&QuoteSource::new(label, None));
        self.push_pending_quote(text, &source)
    }

    pub fn set_selection_quote(&mut self, text: Option<String>) {
        self.set_selection_quote_with_source(text, None);
    }

    pub fn set_selection_quote_with_source(&mut self, text: Option<String>, source: Option<QuoteSource>) {
        self.selection_quote = text.filter(|v| !v.trim().is_empty());
        self.selection_quote_source = self.selection_quote.as_ref().and(source);
    }

    pub fn commit_selection_quote(&mut self, label: &str) -> Option<PendingQuote> {
        let text = self.selection_quote.take()?;
        self.selection_quote_source = None;
        self.quote_selection(&text, label)
    }

    pub fn commit_selection_quote_recorded(&mut self) -> Option<PendingQuote> {
        let text = self.selection_quote.take()?;
        let source = self.selection_quote_source.take().unwrap_or_else(|| QuoteSource::new("Selection", None));
        let formatted = source_text(&source);
        self.push_pending_quote(&text, &formatted)
    }
    pub fn find_row_has_match(&self, row: usize) -> bool {
        self.find.is_open() && self.find_segments(row).is_some_and(|s| s.iter().any(|seg| seg.matched))
    }

    pub fn set_background_tasks(&mut self, tasks: Vec<ChatBackgroundTask>) {
        self.background_tasks = tasks;
        if let Some(SubagentTarget::Background(id)) = &self.subagent_sheet {
            if !self.background_tasks.iter().any(|t| &t.id == id) { self.subagent_sheet = None; }
        }
    }

    pub fn open_subagent_message(&mut self, index: usize) -> bool {
        let valid = self.messages.get(index).is_some_and(|m| m.subagent.is_some());
        if valid { self.subagent_sheet = Some(SubagentTarget::Message(index)); }
        valid
    }

    pub fn open_background_subagent(&mut self, id: &str) -> bool {
        let valid = self.background_tasks.iter().any(|t| t.id == id);
        if valid { self.subagent_sheet = Some(SubagentTarget::Background(id.to_string())); }
        valid
    }

    pub fn subagent_detail(&self) -> Option<SubagentDetail> {
        match self.subagent_sheet.as_ref()? {
            SubagentTarget::Message(index) => {
                let msg = self.messages.get(*index)?;
                let run = msg.subagent.as_ref()?;
                Some(SubagentDetail {
                    id: msg.id.clone().or_else(|| Some(format!("message-{index}"))),
                    label: run.label.clone(),
                    prompt: run.prompt.clone(),
                    status: run.status,
                    tokens: run.tokens,
                    steps: run.steps.clone(),
                    reply: run.reply.clone(),
                    reply_is_error: run.reply_is_error,
                    reply_truncated: run.reply_truncated,
                    background: false,
                    started_at: None,
                })
            }
            SubagentTarget::Background(id) => {
                let task = self.background_tasks.iter().find(|t| &t.id == id)?;
                Some(SubagentDetail {
                    id: Some(task.id.clone()),
                    label: task.description.clone(),
                    prompt: format!("{} background task started by the agent.", task.kind_label()),
                    status: SubagentStatus::Running,
                    tokens: None,
                    steps: Vec::new(),
                    reply: String::new(),
                    reply_is_error: false,
                    reply_truncated: false,
                    background: true,
                    started_at: Some(task.started_at),
                })
            }
        }
    }

    fn rebuild(&mut self) {
        self.timeline = build_timeline(&self.messages);
        self.metrics = TimelineMetrics::from_items(&self.timeline);
        let mut default_open = std::mem::take(&mut self.reasoning_default_open);
        self.display = build_display_rows(
            &self.timeline, &self.messages, self.busy, &self.folded_turns, &self.opened_turns, &mut default_open,
        );
        self.reasoning_default_open = default_open;
        self.timeline_revision = self.timeline_revision.wrapping_add(1);
    }

    pub fn display_row_for_message(&self, message_index: usize) -> Option<usize> {
        let has_msg = |item_index: usize| {
            self.timeline.get(item_index).is_some_and(|item| item.indices.contains(&message_index))
        };
        self.display.iter().position(|row| match row {
            DisplayRow::Item { item_index } => has_msg(*item_index),
            DisplayRow::ToolRun { item_indices, .. } | DisplayRow::SubagentRun { item_indices, .. } => {
                item_indices.iter().copied().any(has_msg)
            }
        })
    }

    pub fn toggle_turn_fold(&mut self, user_message_index: usize) {
        if self.folded_turns.remove(&user_message_index) {
            self.opened_turns.insert(user_message_index);
        } else {
            self.folded_turns.insert(user_message_index);
            self.opened_turns.remove(&user_message_index);
        }
        self.rebuild();
    }

    pub fn reasoning_open(&self, message_index: usize) -> bool {
        self.reasoning_override
            .get(&message_index)
            .copied()
            .unwrap_or_else(|| self.reasoning_default_open.contains(&message_index))
    }

    pub fn toggle_reasoning(&mut self, message_index: usize) {
        let next = !self.reasoning_open(message_index);
        self.reasoning_override.insert(message_index, next);
    }

    pub fn message_local_id(&self, index: usize) -> Option<u64> { self.message_local_ids.get(index).copied() }
    fn alloc_local_id(&mut self) -> u64 {
        if self.next_local_id == 0 { self.next_local_id = 1; }
        let id = self.next_local_id; self.next_local_id += 1; id
    }

    pub fn set_messages(&mut self, messages: Vec<ChatMessage>) {
        // History reloads default-collapse tools; live patch_messages keeps manual state.
        self.open_runs.clear();
        if messages.is_empty() {
            self.folded_turns.clear(); self.opened_turns.clear(); self.reasoning_override.clear();
            self.messages.clear(); self.message_local_ids.clear(); self.rebuild(); return;
        }
        let mut next_ids = vec![0u64; messages.len()];
        let mut prefix = self.messages.iter().zip(messages.iter()).take_while(|(a, b)| same_msg_slot(a, b)).count();
        for i in 0..prefix { next_ids[i] = self.message_local_ids[i]; }
        if prefix < self.messages.len().min(messages.len()) && grew_msg_slot(&self.messages[prefix], &messages[prefix]) {
            next_ids[prefix] = self.message_local_ids[prefix]; prefix += 1;
        }
        let suffix = self.messages[prefix..].iter().rev().zip(messages[prefix..].iter().rev()).take_while(|(a, b)| same_msg_slot(a, b)).count();
        let (old_tail, new_tail) = (self.messages.len() - suffix, messages.len() - suffix);
        for off in 0..suffix { next_ids[new_tail + off] = self.message_local_ids[old_tail + off]; }
        for slot in &mut next_ids[prefix..new_tail] { *slot = self.alloc_local_id(); }
        self.messages = messages; self.message_local_ids = next_ids; self.rebuild();
    }

    pub fn patch_messages(&mut self, prefix_len: usize, tail: Vec<ChatMessage>) {
        let keep = prefix_len.min(self.messages.len());
        if keep == 0 && tail.is_empty() { self.set_messages(Vec::new()); return; }
        let old_tail: Vec<ChatMessage> = self.messages.drain(keep..).collect();
        let old_ids: Vec<u64> = self.message_local_ids.drain(keep..).collect();
        for (i, msg) in tail.into_iter().enumerate() {
            let reused = old_tail.get(i).filter(|old| same_msg_slot(old, &msg) || grew_msg_slot(old, &msg)).and_then(|_| old_ids.get(i).copied());
            let id = reused.unwrap_or_else(|| self.alloc_local_id());
            self.messages.push(msg); self.message_local_ids.push(id);
        }
        self.rebuild();
    }

    pub fn push_text(&mut self, delta: &str) -> usize {
        if !self.pinned_to_bottom { self.new_messages += 1; }
        if !self.messages.last().is_some_and(|m| m.role == Role::Assistant) {
            self.messages.push(ChatMessage::new(Role::Assistant, "").with_status(MessageStatus::Streaming));
            let id = self.alloc_local_id(); self.message_local_ids.push(id);
        }
        let index = self.messages.len() - 1;
        let msg = &mut self.messages[index];
        msg.text.push_str(delta); msg.status = MessageStatus::Streaming;
        self.rebuild(); index
    }

    pub fn find_rows(&self) -> Vec<FindRow> {
        self.messages
            .iter()
            .map(|m| FindRow::visible(visible_row(if m.role == Role::User { "user" } else { "assistant" }, &m.text).text))
            .collect()
    }

    pub fn set_find_query(&mut self, query: &str) {
        let rows = self.find_rows();
        self.find.refresh(&rows, query, true);
    }

    pub fn set_find_case_sensitive(&mut self, case_sensitive: bool) {
        self.find.set_case_sensitive(case_sensitive);
        let (query, rows) = (self.find.query().to_string(), self.find_rows());
        self.find.refresh(&rows, &query, false);
    }

    pub fn refresh_find(&mut self) {
        if self.find.is_open() {
            let rows = self.find_rows();
            self.find.reapply(&rows);
        }
    }

    pub fn find_segments(&self, row: usize) -> Option<Vec<FindSegment>> {
        if !self.find.is_open() || self.find.matches().is_empty() { return None; }
        let text = self.find_rows().get(row)?.text.clone();
        Some(highlight_segments(&text, self.find.matches(), row, self.find.query(), self.find.index()))
    }

    pub fn reply_to_message(&mut self, index: usize) -> bool {
        let Some(msg) = self.messages.get(index) else { return false };
        let (role, kind) = if msg.role == Role::User {
            (ChatReplyRole::User, "user")
        } else {
            (ChatReplyRole::Assistant, "assistant")
        };
        let Some(reference) = make_reply_ref(role, &visible_row(kind, &msg.text).text, msg.timestamp_ms) else {
            return false;
        };
        self.reply_target = Some(reference);
        true
    }

    pub fn quote_message(&mut self, index: usize) -> Option<PendingQuote> {
        let msg = self.messages.get(index)?;
        let kind = if msg.role == Role::User { "user" } else { "assistant" };
        let label = match msg.role {
            Role::User => "Your message",
            Role::Assistant => "Assistant reply",
            Role::Reasoning => "Reasoning",
            Role::Tool => "Tool output",
            Role::System => "System notice",
        };
        let text = visible_row(kind, &msg.text).text;
        let source = source_text(&QuoteSource::new(label, msg.timestamp_ms));
        self.push_pending_quote(&text, &source)
    }

    pub fn recall_history(&mut self, step: i64) -> Option<String> {
        let prompts: Vec<String> = self
            .messages
            .iter()
            .filter(|m| m.role == Role::User)
            .map(|m| visible_row("user", &m.text).text.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        let text = self.history.recall(step, &prompts)?;
        self.composer = text.clone();
        self.pending_quotes.clear();
        Some(text)
    }

    pub fn set_completion_index(&mut self, index: usize) {
        if let Some(s) = self.completion.as_mut().filter(|s| index < s.items.len()) { s.index = index; }
    }

    pub fn refresh_completion(
        &mut self, before_caret: &str, caret: usize, files: Option<&[String]>,
        commands: Option<&[ChatCommand]>, live_commands: bool,
    ) -> CompletionUpdate {
        let update = compute_completion(before_caret, caret, files, commands, live_commands);
        self.completion = match &update { CompletionUpdate::Show(state) => Some(state.clone()), _ => None };
        update
    }

    /// Apply a keystroke change from the composer input, skipping completion work on
    /// ordinary typing and returning `(needs_view_notify, reset_completion_scroll)`.
    pub fn apply_composer_change(
        &mut self, text: String, files: Option<&[String]>,
        commands: &[ChatCommand], live_commands: bool,
    ) -> (bool, bool) {
        let prev_can_send = self.can_send();
        let completion_changed = if self.completion.is_some() || has_completion_trigger(&text) {
            let prev = self.completion.clone();
            self.refresh_completion(&text, text.len(), files, Some(commands), live_commands);
            self.completion != prev
        } else {
            false
        };
        self.composer = text;
        self.history.reset_cursor();
        let notify = prev_can_send != self.can_send() || completion_changed;
        (notify, completion_changed && self.completion.is_some())
    }

    pub fn move_completion(&mut self, delta: isize) {
        if let Some(s) = self.completion.as_mut() { s.move_step(delta); }
    }

    pub fn handle_completion_key(&mut self, key: &str) -> CompletionKeyOutcome {
        if self.completion().is_none() { return CompletionKeyOutcome::Ignored; }
        if matches!(key, "down" | "up") { self.move_completion(if key == "down" { 1 } else { -1 }); return CompletionKeyOutcome::Moved(self.completion().map_or(0, |s| s.index)); }
        match key { "enter" | "tab" => CompletionKeyOutcome::Accept, "escape" => { self.close_completion(); CompletionKeyOutcome::Closed } _ => CompletionKeyOutcome::Ignored }
    }

    pub fn accept_completion(&mut self) -> Option<(String, usize)> {
        let (text, caret) = self.completion.as_ref()?.accept(&self.composer)?;
        self.composer = text.clone();
        self.completion = None;
        Some((text, caret))
    }

    pub fn insert_skill_command(&mut self, command: &str) -> String {
        let mut next = self.composer.clone();
        if !next.is_empty() && !next.ends_with(char::is_whitespace) && !next.ends_with('\n') { next.push(' '); }
        next.push_str(command);
        self.composer = next.clone();
        next
    }

    pub fn can_send(&self) -> bool {
        !self.read_only
            && (!self.composer.trim().is_empty() || !self.pending_quotes.is_empty() || !self.images.is_empty() || !self.text_attachments.is_empty())
    }

    pub fn attach_image_bytes(
        &mut self, name: impl Into<String>, mime_hint: Option<&str>, bytes: &[u8],
    ) -> Result<(), AttachmentError> {
        self.attach_image(attachment::image_attachment_from_bytes(name, mime_hint, bytes)?)
    }

    pub fn attach_image_path(&mut self, path: &str, bytes: &[u8]) -> Result<(), AttachmentError> {
        self.attach_image(attachment::image_attachment_from_path_bytes(path, bytes)?)
    }

    pub fn attach_image(&mut self, attachment: ImageAttachment) -> Result<(), AttachmentError> {
        validate_image_add(self.images.len(), self.image_bytes(), attachment.bytes)?;
        self.images.push(attachment);
        Ok(())
    }

    pub fn remove_image(&mut self, index: usize) -> Option<ImageAttachment> {
        (index < self.images.len()).then(|| self.images.remove(index))
    }

    fn push_text_attachment(&mut self, name: &str, path: Option<String>, bytes: &[u8]) -> Result<(), String> {
        if self.text_attachments.len() >= MAX_TEXT_ATTACHMENT_COUNT {
            return Err(format!("At most {MAX_TEXT_ATTACHMENT_COUNT} text files per message."));
        }
        let content = attachment::decode_text_attachment(name, bytes)?;
        self.text_attachments.push(TextAttachment::new(name, path, content, bytes.len()));
        Ok(())
    }

    pub fn attach_text_bytes(&mut self, name: &str, bytes: &[u8]) -> Result<(), String> {
        self.push_text_attachment(name, None, bytes)
    }

    pub fn attach_text_path(&mut self, path: &str) -> Result<(), String> {
        let name = attachment::file_name_from_path(path);
        let bytes = std::fs::read(path).map_err(|e| format!("{name} could not be read: {e}"))?;
        self.push_text_attachment(&name, Some(path.to_string()), &bytes)
    }

    pub fn remove_text_attachment(&mut self, index: usize) -> Option<TextAttachment> {
        (index < self.text_attachments.len()).then(|| self.text_attachments.remove(index))
    }

    pub fn send(&mut self) -> Option<String> {
        let typed = self.composer.trim();
        let text = compose_quoted_prompt(typed, &self.pending_quotes).trim().to_string();
        if text.is_empty() { return None; }
        self.composer.clear();
        self.pending_quotes.clear();
        self.images.clear();
        self.text_attachments.clear();
        self.notice = None;
        Some(text)
    }

    pub fn take_submission(&mut self) -> Option<ChatSubmission> {
        if !self.can_send() { return None; }
        let typed = self.composer.trim().to_string();
        let mut body = typed.clone();
        let attachments = std::mem::take(&mut self.text_attachments);
        let composed = attachment::compose_text_attachments(&attachments, attachment::MAX_TOTAL_TEXT_ATTACHMENT_BYTES);
        if !composed.is_empty() { if !body.is_empty() { body.push_str("\n\n"); } body.push_str(&composed); }
        let body = compose_quoted_prompt(&body, &self.pending_quotes);
        let text = with_reply(&body, self.reply_target.take().as_ref());
        if !typed.is_empty() { self.history.remember(&typed); }
        let images = std::mem::take(&mut self.images).into_iter().map(|i| i.image).collect();
        self.composer.clear();
        self.pending_quotes.clear();
        self.notice = None;
        self.completion = None;
        Some(ChatSubmission { text, images })
    }

    pub fn set_approval(&mut self, prompt: Option<TuiPermissionPrompt>) {
        if self.approval != prompt { self.approval_custom.clear(); }
        self.approval = prompt;
    }

    pub fn choose_approval(&mut self, index: usize) -> Option<ApprovalAction> {
        let prompt = self.approval.as_ref()?;
        let pos = prompt.options.iter().position(|o| o.index == index)?;
        let keys = tui_choice_keys(prompt, pos as i64);
        self.approval = None;
        self.approval_custom.clear();
        Some(ApprovalAction::Choose { index, keys })
    }

    pub fn submit_approval_custom(&mut self) -> Option<ApprovalAction> {
        self.approval.as_ref()?;
        let text = self.approval_custom.trim().to_string();
        if text.is_empty() { return None; }
        self.approval = None;
        self.approval_custom.clear();
        Some(ApprovalAction::Custom(text))
    }

    pub fn cancel_approval(&mut self) -> Option<ApprovalAction> {
        self.approval.as_ref()?;
        self.approval = None;
        self.approval_custom.clear();
        Some(ApprovalAction::Cancel)
    }
}

pub fn has_completion_trigger(text: &str) -> bool { text.starts_with('/') || text.contains('@') }

#[cfg(test)]
#[path = "state_tests.rs"]
mod state_tests;
