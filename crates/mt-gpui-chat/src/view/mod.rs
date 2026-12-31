//! GPUI chat view layer.
//!
//! [`ChatView`] is a GPUI entity rendering a virtualized message timeline
//! (`gpui::list` + pure estimated layout metrics), streaming assistant markdown,
//! the composer, panels and approval bar. It owns no protocol rules: host actions
//! surface as [`ChatViewEvent`]s.

pub mod attachment;
pub mod links;
pub mod markdown_view;
pub mod paths;
pub mod question_rail;
pub mod selection_model;
pub mod state;
pub mod timeline_scroll;

pub use mt_gpui_chat_model::subagent;
pub use mt_gpui_chat_model::visual;

mod chrome;
mod composer;
mod context_ring;
mod find_bar;
mod image_preview;
mod panels;
mod run_cards;
mod settling_list;
mod startup_card;
mod subagent_sheet;
mod thinking;
mod timeline_row;
mod turns;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    canvas, div, px, AnyElement, App, Context, DispatchPhase, Entity, EventEmitter, Focusable,
    Image, ImageFormat, KeyDownEvent, Render, ScrollEvent, ScrollHandle, Subscription, Window,
};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use gpui_component::text::TextViewState;
use gpui_component::scroll::ScrollableElement;
use mt_gpui_theme::GraphiteTheme;

use crate::model::approval::TuiPermissionPrompt;
use crate::model::quote::compose_quoted_prompt;
use crate::model::reply::ChatReplyRef;
use crate::model::task_dock::TaskSnapshot;
use crate::model::types::{ChatBackgroundTask, ChatCommand, ChatImage, ModelChoice};
use crate::view::attachment::AttachmentError;
use crate::view::selection_model::{compose_row_selection, SelectionQuoteModel};
use crate::view::visual::VisualDirective;

pub use crate::model::task_dock::{TaskGoal, TaskItem, TaskSource, TaskStatus};
pub use markdown_view::render_blocks;
pub use state::{
    build_display_rows, build_timeline, estimate_item_height, estimate_text_lines,
    format_timestamp, ApprovalAction, ChatHintBar, ChatMessage, ChatState, ChatViewEvent,
    ComposerPickerKind, CompletionKeyOutcome, ContextMeter, DisplayRow, MessageStatus, Role, SubagentDetail, SubagentTarget,
    TimelineItem, TimelineMetrics,
};

/// Bot persona shown in the chat header and empty state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChatPersona {
    pub name: String,
    pub role: String,
    pub avatar: String,
    pub accent_color: String,
    pub subtitle: Option<String>,
}

/// Compact picker metadata rendered inside the floating composer card footer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ComposerControls {
    pub model_label: Option<String>,
    pub thinking_label: Option<String>,
    pub effort_label: Option<String>,
    pub permission_label: Option<String>,
    pub model_catalog: Vec<ModelChoice>,
}

pub type AttachmentPicker = Rc<dyn Fn(&mut Window, &mut App) -> Vec<String>>;
/// Host-rendered queue strip, positioned directly above the composer.
pub type QueuePanelFactory = Rc<dyn Fn() -> AnyElement>;

/// GPUI chat surface: timeline + composer + approval bar + overlays.
pub struct ChatView {
    pub(super) state: ChatState,
    pub(super) theme: GraphiteTheme,
    image_cache: HashMap<u64, Option<Arc<Image>>>,
    pub(super) image_preview: Option<ChatImage>,
    pub(super) code_cache: Arc<Mutex<HashMap<u64, crate::markdown::CodeBlock>>>,
    pub(super) row_text_sig: HashMap<(usize, usize), u64>,
    pub(super) row_linked_sig: HashMap<(usize, usize), u64>,
    pub(super) session_generation: u64,
    pub(super) composer_input: Entity<TextareaState>,
    completion_scroll: ScrollHandle,
    pub(super) approval_input: Entity<TextareaState>,
    pub(super) approval_prompt_sig: Option<String>,
    pub(super) timeline_scroll: timeline_scroll::TimelineScroll,
    pub(super) cwd: String,
    pub(super) home: Option<String>,
    pub(super) subagent_stop_enabled: bool,
    pub(super) find_input: Entity<InputState>,
    file_index: Vec<String>,
    commands: Vec<ChatCommand>,
    live_commands: bool,
    pub(super) selection: SelectionQuoteModel,
    selection_sync_scheduled: bool,
    pub(super) row_text_views: HashMap<usize, Vec<Entity<TextViewState>>>,
    pub(super) row_highlight_sig: HashMap<(usize, usize), u64>,
    cached_questions_rev: u64,
    cached_questions: Vec<question_rail::QuestionRow>,
    pub(super) timeline_size: Rc<Cell<(f32, f32)>>,
    pub(super) rail_latch: Option<question_rail::RailJumpLatch>,
    pub(super) rail_hover: Option<usize>,
    pub(super) row_hover: Option<usize>,
    pub(super) row_hover_fingerprint: Option<u64>,
    pub(super) path_exists_cache: paths::PathExistenceCache,
    pub(super) path_probe_queued: Vec<String>,
    pub(super) path_probe_inflight: HashSet<String>,
    pub(super) path_probe_running: bool,
    pub(super) path_probe_rev: u64,
    pub(super) visible_range: Range<usize>,
    pub(super) reading_row: usize,
    pub(super) follow_intent: timeline_scroll::FollowIntent,
    pub(super) scroll_generation: u64,
    pub(super) last_distance_from_bottom: Option<f32>,
    was_scrollbar_dragging: bool,
    suppress_wheel_until_paint: Rc<Cell<bool>>,
    pre_wheel_scroll: Rc<Cell<Option<(usize, f32, f32)>>>,
    pending_upward_anchor: Rc<Cell<Option<timeline_scroll::PendingUpwardAnchor>>>,
    last_viewport_key: Rc<Cell<Option<(usize, usize, usize, usize, i32, i32)>>>,
    pub(super) draft_tabs: Vec<String>,
    pub(super) draft_index: usize,
    pub(super) attachment_picker: Option<AttachmentPicker>,
    pub(super) persona: Option<ChatPersona>,
    pending_reset_inputs: bool,
    pub(super) loading_history: bool,
    show_header: bool,
    pub(super) chat_width: Option<f32>,
    pub(super) zoom: f32,
    pub(super) composer_controls: ComposerControls,
    queue_panel: Option<QueuePanelFactory>,
    queue_panel_sig: u64,
    status_clock_running: bool,
    status_clock_task: Option<gpui::Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ChatViewEvent> for ChatView {}

impl ChatView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let composer_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Message… (Enter to send, Shift+Enter for a new line)")
                .submit_on_enter(true)
                .auto_grow(1, 6)
        });
        let approval_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Custom answer…")
                .submit_on_enter(true)
                .auto_grow(1, 3)
        });
        let find_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search the transcript")); let weak_view = cx.weak_entity();

        let subscriptions = vec![
            cx.subscribe_in(&composer_input, window, |this: &mut ChatView, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    this.handle_composer_change(text, cx);
                }
                InputEvent::PressEnter { shift, .. } => {
                    if this.state.completion().is_some() {
                        this.accept_completion(window, cx);
                    } else if !*shift {
                        this.submit(window, cx);
                    }
                }
                _ => {}
            }),
            cx.subscribe_in(&find_input, window, |this: &mut ChatView, input, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let query = input.read(cx).value().to_string();
                    this.state.set_find_query(&query);
                    if let Some(row) = this.state.find().current_row() { this.reveal_find_row(row); }
                    cx.notify();
                }
                InputEvent::PressEnter { shift, .. } => {
                    let delta = if *shift { -1 } else { 1 };
                    if let Some(row) = this.state.step_find(delta) { this.reveal_find_row(row); }
                    cx.notify();
                }
                _ => {}
            }),
            cx.subscribe_in(&approval_input, window, |this: &mut ChatView, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.state.set_approval_custom_text(input.read(cx).value().to_string());
                }
                InputEvent::PressEnter { shift, .. } if !*shift => this.submit_approval_custom(window, cx),
                _ => {}
            }),
            cx.intercept_keystrokes(move |event, window, cx| {
                let key = event.keystroke.key.as_str(); if event.keystroke.modifiers.modified() || !matches!(key, "up" | "down" | "enter" | "tab" | "escape") { return; }
                let handled = weak_view.update(cx, |this, cx| {
                    if !this.composer_input.read(cx).focus_handle(cx).is_focused(window) { return false; } match this.state.handle_completion_key(key) {
                        CompletionKeyOutcome::Ignored => {}
                        CompletionKeyOutcome::Moved(index) => { this.completion_scroll.scroll_to_item(index); cx.notify(); return true; }
                        CompletionKeyOutcome::Accept => { this.accept_completion(window, cx); return true; }
                        CompletionKeyOutcome::Closed => { cx.notify(); return true; }
                    }
                    if matches!(key, "up" | "down") && (this.state.composer().trim().is_empty() || this.state.history().index() >= 0) { this.recall_history(if key == "up" { -1 } else { 1 }, window, cx); return true; }
                    false
                }).unwrap_or(false); if handled { cx.stop_propagation(); }
            }),
        ];
        let timeline_scroll = timeline_scroll::TimelineScroll::new();
        let weak_ready = cx.weak_entity();
        timeline_scroll.handle().set_item_measurement_readiness(move |row_ix, cx| {
            weak_ready.read_with(cx, |this, cx| this.display_row_measurement_ready(row_ix, cx)).unwrap_or(true)
        });

        Self {
            state: ChatState::new(), theme: GraphiteTheme::dark(),
            image_cache: HashMap::new(), image_preview: None,
            code_cache: Arc::new(Mutex::new(HashMap::new())),
            row_text_sig: HashMap::new(), row_linked_sig: HashMap::new(), session_generation: 0,
            composer_input, completion_scroll: ScrollHandle::new(),
            approval_input, approval_prompt_sig: None, timeline_scroll,
            cwd: String::new(), home: None, subagent_stop_enabled: false,
            find_input, file_index: Vec::new(), commands: Vec::new(), live_commands: false,
            selection: SelectionQuoteModel::new(), selection_sync_scheduled: false,
            row_text_views: HashMap::new(), row_highlight_sig: HashMap::new(),
            cached_questions_rev: 0, cached_questions: Vec::new(),
            timeline_size: Rc::new(Cell::new((0.0, 0.0))),
            rail_latch: None, rail_hover: None, row_hover: None, row_hover_fingerprint: None,
            path_exists_cache: paths::PathExistenceCache::default(),
            path_probe_queued: Vec::new(), path_probe_inflight: HashSet::new(),
            path_probe_running: false, path_probe_rev: 0,
            visible_range: 0..0, reading_row: 0,
            follow_intent: timeline_scroll::FollowIntent::Following, scroll_generation: 0,
            last_distance_from_bottom: None, was_scrollbar_dragging: false,
            suppress_wheel_until_paint: Rc::new(Cell::new(false)),
            pre_wheel_scroll: Rc::new(Cell::new(None)),
            pending_upward_anchor: Rc::new(Cell::new(None)),
            last_viewport_key: Rc::new(Cell::new(None)),
            draft_tabs: vec![String::new()], draft_index: 0,
            attachment_picker: None, persona: None, pending_reset_inputs: false,
            loading_history: false, show_header: true, chat_width: None, zoom: 1.0,
            composer_controls: ComposerControls::default(),
            queue_panel: None, queue_panel_sig: 0,
            status_clock_running: false, status_clock_task: None, _subscriptions: subscriptions,
        }
    }

    pub fn state(&self) -> &ChatState { &self.state }
    pub fn queue_panel_sig(&self) -> u64 { self.queue_panel_sig }
    pub fn messages(&self) -> &[ChatMessage] { self.state.messages() }
    pub fn composer_value(&self, cx: &App) -> String { self.composer_input.read(cx).value().to_string() }
    pub fn theme(&self) -> &GraphiteTheme { &self.theme }
    pub fn is_busy(&self) -> bool { self.state.is_busy() }
    pub fn composer_input(&self) -> &Entity<TextareaState> { &self.composer_input }
    pub fn cwd(&self) -> &str { &self.cwd }
    pub fn notice(&self) -> Option<&str> { self.state.notice() }
    pub fn persona(&self) -> Option<&ChatPersona> { self.persona.as_ref() }
    pub fn background_tasks(&self) -> &[ChatBackgroundTask] { self.state.background_tasks() }
    pub fn task_dock(&self) -> Option<&TaskSnapshot> { self.state.task_dock() }
    pub fn task_dock_open(&self) -> bool { self.state.task_dock_open() }
    pub fn subagent_sheet(&self) -> Option<&SubagentTarget> { self.state.subagent_sheet() }
    pub fn subagent_detail(&self) -> Option<SubagentDetail> { self.state.subagent_detail() }
    pub fn is_loading_history(&self) -> bool { self.loading_history }
    pub fn chat_width(&self) -> Option<f32> { self.chat_width }
    pub fn zoom(&self) -> f32 { self.zoom }
    pub fn code_wrap(&self) -> bool { self.state.code_wrap() }
    pub fn show_visual_source(&self) -> bool { self.state.show_visual_source() }

    pub fn set_cwd(&mut self, cwd: impl Into<String>, cx: &mut Context<Self>) {
        let cwd = cwd.into();
        if self.cwd == cwd { return; }
        self.cwd = cwd;
        cx.notify();
    }
    pub fn set_home(&mut self, home: Option<String>, cx: &mut Context<Self>) {
        if self.home == home { return; }
        self.home = home;
        cx.notify();
    }
    pub fn set_persona(&mut self, persona: Option<ChatPersona>, cx: &mut Context<Self>) { self.persona = persona; cx.notify(); }
    pub fn set_attachment_picker(&mut self, picker: Option<AttachmentPicker>) { self.attachment_picker = picker; }
    pub fn set_background_tasks(&mut self, tasks: Vec<ChatBackgroundTask>, cx: &mut Context<Self>) { self.state.set_background_tasks(tasks); cx.notify(); }
    pub fn set_task_dock(&mut self, dock: Option<TaskSnapshot>, cx: &mut Context<Self>) { self.state.set_task_dock(dock); cx.notify(); }
    pub fn toggle_task_dock(&mut self, cx: &mut Context<Self>) { self.state.toggle_task_dock(); cx.notify(); }
    pub fn close_subagent_sheet(&mut self, cx: &mut Context<Self>) { self.state.close_subagent_sheet(); cx.notify(); }
    pub fn set_theme(&mut self, theme: GraphiteTheme, cx: &mut Context<Self>) { self.theme = theme; cx.notify(); }
    pub fn toggle_code_wrap(&mut self, cx: &mut Context<Self>) { self.state.toggle_code_wrap(); self.timeline_scroll.remeasure_all(); cx.notify(); }
    pub fn toggle_visual_source(&mut self, cx: &mut Context<Self>) { self.state.toggle_visual_source(); self.timeline_scroll.remeasure_all(); cx.notify(); }
    pub fn set_read_only(&mut self, on: bool, cx: &mut Context<Self>) { if self.state.is_read_only() != on { self.state.set_read_only(on); cx.notify(); } }
    pub fn set_approval(&mut self, prompt: Option<TuiPermissionPrompt>, cx: &mut Context<Self>) { self.state.set_approval(prompt); cx.notify(); }
    pub fn clear_approval(&mut self, cx: &mut Context<Self>) { self.state.set_approval(None); cx.notify(); }
    pub fn set_commands(&mut self, commands: Vec<ChatCommand>, live: bool) { self.commands = commands; self.live_commands = live; }
    pub fn set_file_index(&mut self, files: Vec<String>) { self.file_index = files; }
    pub fn set_reply_target(&mut self, reference: Option<ChatReplyRef>, cx: &mut Context<Self>) {
        if self.state.reply_target() != reference.as_ref() { self.state.set_reply_target(reference); cx.notify(); }
    }
    pub fn set_tps(&mut self, tps: Option<f64>, cx: &mut Context<Self>) { if self.state.set_tps(tps) { cx.notify(); } }
    pub fn set_following_terminal(&mut self, on: bool, cx: &mut Context<Self>) { if self.state.set_following_terminal(on) { cx.notify(); } }
    pub fn set_connection_closed(&mut self, on: bool, cx: &mut Context<Self>) { if self.state.set_connection_closed(on) { cx.notify(); } }
    pub fn set_notice(&mut self, notice: impl Into<String>, cx: &mut Context<Self>) {
        let notice = notice.into();
        if self.state.notice() != Some(notice.as_str()) { self.state.set_notice(notice); cx.notify(); }
    }
    pub fn set_hint_bar(&mut self, hint: Option<ChatHintBar>, cx: &mut Context<Self>) { if self.state.set_hint_bar(hint) { cx.notify(); } }
    pub fn set_jump_target(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        if self.state.jump_target() != index { self.state.set_jump_target(index); cx.notify(); }
    }
    pub fn set_read_only_messages(&mut self, messages: Vec<ChatMessage>, cx: &mut Context<Self>) { self.set_messages(messages, cx); }
    pub fn set_selection_quote(&mut self, text: Option<String>, cx: &mut Context<Self>) { self.state.set_selection_quote(text); cx.notify(); }

    pub fn set_context_meter(
        &mut self, tokens: u64, window: u64, percent: u64, measured: bool,
        cache_hit_rate: Option<f64>, cx: &mut Context<Self>,
    ) {
        if self.state.set_context_meter(tokens, window, percent, measured, cache_hit_rate) { cx.notify(); }
    }

    pub fn set_queue_panel(&mut self, sig: u64, panel: Option<QueuePanelFactory>, cx: &mut Context<Self>) {
        if self.queue_panel_sig != sig || self.queue_panel.is_some() != panel.is_some() {
            self.queue_panel_sig = sig;
            self.queue_panel = panel;
            cx.notify();
        }
    }

    pub fn reset_session_view(&mut self, cx: &mut Context<Self>) {
        self.state = ChatState::new();
        self.clear_row_caches();
        self.image_cache.clear();
        self.image_preview = None;
        self.draft_tabs = vec![String::new()];
        self.draft_index = 0;
        self.persona = None;
        self.pending_reset_inputs = true;
        self.loading_history = false;
        self.queue_panel = None;
        self.queue_panel_sig = 0;
        self.stop_status_clock();
        self.timeline_scroll.reset_session();
        cx.notify();
    }

    fn has_working_turn(&self) -> bool {
        turns::has_working_turn(self.state.messages(), turns::now_ms(), self.state.is_busy())
    }

    fn stop_status_clock(&mut self) {
        self.status_clock_running = false;
        drop(self.status_clock_task.take());
    }

    /// A working turn owns one shared 1-second clock; it stops the moment the
    /// turn settles or the view goes idle.
    fn sync_status_clock(&mut self, cx: &mut Context<Self>) {
        if !self.has_working_turn() {
            self.stop_status_clock();
            return;
        }
        if self.status_clock_running { return; }
        self.status_clock_running = true;
        let weak = cx.entity().downgrade();
        let task = cx.spawn(async move |_this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep = weak
                    .update(cx, |view, cx| {
                        if !view.status_clock_running { return false; }
                        if !view.has_working_turn() {
                            view.status_clock_running = false;
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep { break; }
            }
        });
        self.status_clock_task = Some(task);
    }

    fn clear_row_caches(&mut self) {
        self.cached_questions_rev = 0; self.cached_questions.clear(); self.selection.clear();
        self.row_text_views.clear(); self.row_highlight_sig.clear();
        self.row_text_sig.clear(); self.row_linked_sig.clear();
        self.session_generation = self.session_generation.wrapping_add(1);
        self.rail_latch = None; self.reading_row = 0;
        self.follow_intent = timeline_scroll::FollowIntent::Following;
        self.scroll_generation = self.scroll_generation.wrapping_add(1);
        self.last_distance_from_bottom = None; self.was_scrollbar_dragging = false;
        self.pending_upward_anchor.set(None); self.last_viewport_key.set(None);
        self.rail_hover = None; self.row_hover = None; self.row_hover_fingerprint = None;
    }

    fn finish_attach<E>(&mut self, result: Result<(), E>, msg: impl FnOnce(&E) -> String, cx: &mut Context<Self>) -> Result<(), E> {
        match &result {
            Ok(()) => self.state.clear_notice(),
            Err(e) => self.state.set_notice(msg(e)),
        }
        cx.notify();
        result
    }

    pub fn attach_image_bytes(
        &mut self, name: impl Into<String>, mime_hint: Option<&str>, bytes: &[u8], cx: &mut Context<Self>,
    ) -> Result<(), AttachmentError> {
        let res = self.state.attach_image_bytes(name, mime_hint, bytes);
        self.finish_attach(res, |e| e.message().to_string(), cx)
    }

    pub fn attach_image_path(&mut self, path: &str, bytes: &[u8], cx: &mut Context<Self>) -> Result<(), AttachmentError> {
        let res = self.state.attach_image_path(path, bytes);
        self.finish_attach(res, |e| e.message().to_string(), cx)
    }

    pub fn attach_text_path(&mut self, path: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let res = self.state.attach_text_path(path);
        self.finish_attach(res, Clone::clone, cx)
    }

    pub fn remove_image(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let removed = self.state.remove_image(index).is_some();
        if removed { cx.notify(); }
        removed
    }

    pub fn remove_text_attachment(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let removed = self.state.remove_text_attachment(index).is_some();
        if removed { cx.notify(); }
        removed
    }

    pub fn set_drafts(&mut self, tabs: Vec<String>, index: usize, cx: &mut Context<Self>) {
        let tabs = if tabs.is_empty() { vec![String::new()] } else { tabs };
        let index = index.min(tabs.len().saturating_sub(1));
        if self.draft_tabs != tabs || self.draft_index != index {
            let show_tabs = self.draft_tabs.len() > 1 || tabs.len() > 1;
            self.draft_tabs = tabs;
            self.draft_index = index;
            if show_tabs { cx.notify(); }
        }
    }

    pub fn paste_file_paths(&mut self, paths: &[String], window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.handle_pasted_paths(paths, cx) {
            self.composer_input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }

    pub(super) fn handle_pasted_paths(&mut self, paths: &[String], cx: &mut Context<Self>) -> Option<String> {
        if paths.is_empty() { return None; }
        let mut text_paths = Vec::new();
        for path in paths {
            if attachment::mime_for_extension(path).is_some() {
                if let Ok(bytes) = std::fs::read(path) {
                    match self.state.attach_image_path(path, &bytes) {
                        Ok(()) => self.state.clear_notice(),
                        Err(e) => self.state.set_notice(e.message()),
                    }
                    continue;
                }
            }
            if std::path::Path::new(path).is_file() {
                match self.state.attach_text_path(path) {
                    Ok(()) => { self.state.clear_notice(); continue; }
                    Err(msg) => self.state.set_notice(msg),
                }
            }
            text_paths.push(path.clone());
        }
        let next = (!text_paths.is_empty()).then(|| {
            let joined = attachment::format_pasted_paths(&text_paths);
            let existing = self.composer_input.read(cx).value().to_string();
            let text = attachment::join_pasted_text(&existing, &joined);
            self.state.set_composer_text(text.clone());
            text
        });
        cx.notify();
        next
    }

    pub(super) fn gpui_image(&mut self, image: &ChatImage) -> Option<Arc<Image>> {
        let key = image.content_hash();
        if let Some(cached) = self.image_cache.get(&key) {
            return cached.clone();
        }
        if self.image_cache.len() >= 128 { self.image_cache.clear(); }
        let decoded = decode_gpui_image(image);
        self.image_cache.insert(key, decoded.clone());
        decoded
    }

    fn display_questions(&mut self) -> &[question_rail::QuestionRow] {
        let rev = self.state.timeline_revision();
        if self.cached_questions_rev != rev {
            self.cached_questions =
                question_rail::collect_display_questions(self.state.timeline(), self.state.display_rows());
            self.cached_questions_rev = rev;
        }
        &self.cached_questions
    }

    pub fn set_subagent_stop_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.subagent_stop_enabled != enabled { self.subagent_stop_enabled = enabled; cx.notify(); }
    }

    pub fn open_subagent_message(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let opened = self.state.open_subagent_message(index);
        if opened { cx.notify(); }
        opened
    }

    pub fn open_background_subagent(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let opened = self.state.open_background_subagent(id);
        if opened { cx.notify(); }
        opened
    }

    pub fn set_messages(&mut self, messages: Vec<ChatMessage>, cx: &mut Context<Self>) {
        self.state.set_messages(messages);
        self.image_preview = None;
        self.clear_row_caches();
        self.state.set_selection_quote(None);
        let outcome = self.timeline_scroll.sync_replace(&self.state);
        self.apply_scroll_outcome(outcome);
        self.sync_status_clock(cx);
        cx.notify();
    }

    pub fn patch_messages(&mut self, prefix_len: usize, tail: Vec<ChatMessage>, cx: &mut Context<Self>) {
        if prefix_len == 0 {
            self.set_messages(tail, cx);
            return;
        }
        let preserved = self
            .state
            .timeline()
            .iter()
            .take_while(|item| item.indices.iter().all(|&i| i < prefix_len))
            .count()
            .saturating_sub(1);
        self.state.patch_messages(prefix_len, tail);
        // Tail replacement can shift/reuse item indices: never keep a stale hover
        // pointing at a different message (Rewind/Fork would target the wrong row).
        self.row_hover = None;
        self.row_hover_fingerprint = None;
        self.row_text_views.retain(|&ix, _| ix < preserved);
        self.row_highlight_sig.retain(|&(ix, _), _| ix < preserved);
        self.row_text_sig.retain(|&(ix, _), _| ix < preserved);
        self.row_linked_sig.retain(|&(ix, _), _| ix < preserved);
        let outcome = self.timeline_scroll.sync_patch(&self.state, prefix_len);
        self.apply_scroll_outcome(outcome);
        self.sync_status_clock(cx);
        cx.notify();
    }

    pub fn scroll_timeline_by(&mut self, delta: f32, cx: &mut Context<Self>) {
        if !delta.is_finite() || delta == 0.0 { return; }
        let list = self.timeline_scroll.handle();
        let top = list.logical_scroll_top();
        let pre = (delta < 0.0).then(|| (top.item_ix, f32::from(top.offset_in_item), -f32::from(list.scroll_px_offset_for_scrollbar().y)));
        self.timeline_scroll.scroll_by(delta);
        self.apply_scroll_input(delta < 0.0, delta.abs(), pre, cx);
    }
    pub fn push_text(&mut self, delta: &str, cx: &mut Context<Self>) {
        self.state.push_text(delta);
        let outcome = self.timeline_scroll.sync_streaming(&self.state);
        self.apply_scroll_outcome(outcome);
        if !self.status_clock_running { self.sync_status_clock(cx); }
        cx.notify();
    }

    pub fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.state.set_busy(busy);
        self.sync_timeline_list();
        self.sync_status_clock(cx);
        cx.notify();
    }

    pub fn set_loading_history(&mut self, loading: bool, cx: &mut Context<Self>) {
        if self.loading_history != loading { self.loading_history = loading; cx.notify(); }
    }

    pub fn set_show_header(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.show_header != show { self.show_header = show; cx.notify(); }
    }

    pub fn set_chat_width(&mut self, width: Option<f32>, cx: &mut Context<Self>) {
        let normalized = width.filter(|w| w.is_finite() && *w > 0.0);
        if self.chat_width != normalized { self.chat_width = normalized; self.timeline_scroll.remeasure_all(); cx.notify(); }
    }

    pub fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        if !zoom.is_finite() || zoom <= 0.0 { return; }
        let clamped = zoom.clamp(0.6, 2.5);
        if (self.zoom - clamped).abs() >= 0.001 { self.zoom = clamped; self.timeline_scroll.remeasure_all(); cx.notify(); }
    }

    pub fn set_composer_controls(&mut self, controls: ComposerControls, cx: &mut Context<Self>) {
        if self.composer_controls != controls { self.composer_controls = controls; cx.notify(); }
    }

    pub fn choose_approval(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(action) = self.state.choose_approval(index) {
            cx.emit(ChatViewEvent::Approval(action));
            cx.notify();
        }
    }

    pub fn submit_approval_custom_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        self.state.set_approval_custom_text(text);
        if let Some(action) = self.state.submit_approval_custom() {
            cx.emit(ChatViewEvent::Approval(action));
            cx.notify();
            true
        } else {
            false
        }
    }

    pub fn cancel_approval(&mut self, cx: &mut Context<Self>) {
        if let Some(action) = self.state.cancel_approval() {
            cx.emit(ChatViewEvent::Approval(action));
            cx.notify();
        }
    }

    pub(super) fn sync_timeline_list(&mut self) {
        // Fold / tool-run / busy structural changes re-index display rows.
        self.row_hover = None;
        self.row_hover_fingerprint = None;
        let outcome = self.timeline_scroll.sync_general(&self.state);
        self.apply_scroll_outcome(outcome);
    }

    pub(super) fn toggle_tool_open(&mut self, id: &str, row: usize, cx: &mut Context<Self>) {
        self.state.toggle_tool_run(id);
        let _ = self.timeline_scroll.remeasure_row(row);
        cx.notify();
    }

    pub fn collapse_tool_expansions(&mut self, cx: &mut Context<Self>) {
        if self.state.clear_tool_folds() { self.timeline_scroll.remeasure_all(); cx.notify(); }
    }

    fn apply_scroll_outcome(&mut self, outcome: timeline_scroll::SyncOutcome) {
        if outcome.reset_to_bottom() { self.enter_following(); }
        else if self.follow_intent.is_following() { self.state.back_to_bottom(); }
    }
    fn item_measurement_ready(&self, item_ix: usize, cx: &App) -> bool {
        self.row_text_views.get(&item_ix).is_none_or(|views| views.iter().all(|v| !v.read(cx).is_parsing()))
    }
    pub(super) fn display_row_measurement_ready(&self, row_ix: usize, cx: &App) -> bool {
        match self.state.display_rows().get(row_ix) {
            Some(DisplayRow::Item { item_index }) => self.item_measurement_ready(*item_index, cx),
            Some(DisplayRow::ToolRun { item_indices, .. } | DisplayRow::SubagentRun { item_indices, .. }) => item_indices.iter().all(|&ix| self.item_measurement_ready(ix, cx)),
            None => true,
        }
    }

    pub(super) fn emit_open_visual(&mut self, visual: &VisualDirective, cx: &mut Context<Self>) {
        cx.emit(ChatViewEvent::OpenVisual { file: visual.file.clone(), title: visual.title.clone() });
    }

    pub(super) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer_input.read(cx).value().to_string();
        self.state.set_composer_text(text);
        if let Some(submission) = self.state.take_submission() {
            self.composer_input.update(cx, |input, cx| input.set_value("", window, cx));
            cx.emit(submission.into_event());
            cx.notify();
        }
    }

    pub(super) fn submit_approval_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.approval_input.read(cx).value().to_string();
        self.state.set_approval_custom_text(text);
        if let Some(action) = self.state.submit_approval_custom() {
            self.approval_input.update(cx, |input, cx| input.set_value("", window, cx));
            cx.emit(ChatViewEvent::Approval(action));
            cx.notify();
        }
    }

    pub fn set_composer_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.state.set_composer_text(text);
        self.composer_input.update(cx, |input, cx| input.set_value(text, window, cx));
        self.state.close_completion();
        cx.notify();
    }

    pub fn set_composer_draft(&mut self, draft: &str, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.state.load_draft(draft);
        self.composer_input.update(cx, |input, cx| input.set_value(&body, window, cx));
        self.state.close_completion();
        cx.notify();
    }

    pub fn draft_storage_text(&self, cx: &App) -> String {
        let body = self.composer_input.read(cx).value();
        compose_quoted_prompt(&body, self.state.pending_quotes())
    }
    pub fn insert_composer_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut next = self.composer_input.read(cx).value().to_string();
        if !next.is_empty() && !next.ends_with(char::is_whitespace) && !next.ends_with('\n') {
            next.push(' ');
        }
        next.push_str(text);
        self.set_composer_text(&next, window, cx);
    }

    pub fn append_composer_block(&mut self, block: &str, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self.composer_input.read(cx).value().to_string();
        let next = if existing.trim().is_empty() { block.to_string() }
            else if existing.ends_with("\n\n") { format!("{existing}{block}") }
            else if existing.ends_with('\n') { format!("{existing}\n{block}") }
            else { format!("{existing}\n\n{block}") };
        self.set_composer_text(&next, window, cx);
    }

    pub fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer_input.update(cx, |input, cx| input.focus(window, cx));
    }

    pub fn quote_selection(&mut self, text: &str, label: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_selection(cx);
        if self.state.quote_selection(text, label).is_some() {
            self.composer_input.update(cx, |input, cx| input.focus(window, cx));
            cx.notify();
        }
    }

    pub(super) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        let views: Vec<Entity<TextViewState>> =
            self.row_text_views.values().flat_map(|v| v.iter().cloned()).collect();
        for view in views {
            view.update(cx, |state, cx| state.clear_selection(cx));
        }
        self.selection.clear();
        self.state.set_selection_quote(None);
        cx.notify();
    }

    fn handle_composer_change(&mut self, text: String, cx: &mut Context<Self>) {
        let files = (!self.file_index.is_empty()).then_some(self.file_index.as_slice());
        let (notify, reset_scroll) = self.state.apply_composer_change(text, files, &self.commands, self.live_commands);
        if reset_scroll { self.completion_scroll.scroll_to_item(0); }
        if notify { cx.notify(); }
    }

    fn any_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.composer_input.read(cx).focus_handle(cx).is_focused(window)
            || self.find_input.read(cx).focus_handle(cx).is_focused(window)
            || self.approval_input.read(cx).focus_handle(cx).is_focused(window)
    }

    fn schedule_selection_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection_sync_scheduled { return; }
        self.selection_sync_scheduled = true;
        let weak = cx.entity().downgrade();
        window.defer(cx, move |_, cx| {
            if let Some(entity) = weak.upgrade() {
                entity.update(cx, |this, cx| {
                    this.selection_sync_scheduled = false;
                    this.sync_selection_from_views(cx);
                });
            }
        });
    }

    fn sync_selection_from_views(&mut self, cx: &mut Context<Self>) {
        if self.row_text_views.is_empty() && self.selection.is_empty() && self.state.selection_quote().is_none() { return; }
        let mut indices: Vec<usize> = self.row_text_views.keys().copied().collect();
        indices.sort_unstable();
        let mut model = SelectionQuoteModel::new();
        for ix in indices {
            let (Some(item), Some(views)) = (self.state.timeline().get(ix), self.row_text_views.get(&ix)) else { continue };
            let (kind, ts) = (self.selection_kind(item), item.timestamp_ms);
            let parts: Vec<String> = views.iter().map(|v| v.read_with(cx, |s, _| s.selected_text())).collect();
            let text = compose_row_selection(parts.iter().map(String::as_str));
            model.set_row(ix, kind, ts, text.as_deref());
        }
        let next_quote = model.quote();
        if model == self.selection && self.state.selection_quote() == next_quote.as_ref().map(|q| q.text.as_str()) { return; }
        match next_quote {
            Some(q) => self.state.set_selection_quote_with_source(Some(q.text), Some(q.source)),
            None => self.state.set_selection_quote(None),
        }
        self.selection = model;
        cx.notify();
    }

    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.open_find();
        self.find_input.update(cx, |i, cx| { i.set_value("", window, cx); i.focus(window, cx); });
        cx.notify();
    }

    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.close_find();
        self.find_input.update(cx, |i, cx| i.set_value("", window, cx));
        cx.notify();
    }

    pub fn set_find_query(&mut self, query: &str, cx: &mut Context<Self>) {
        self.state.set_find_query(query);
        if let Some(row) = self.state.find().current_row() { self.reveal_find_row(row); }
        cx.notify();
    }

    pub fn step_find(&mut self, delta: i64, cx: &mut Context<Self>) {
        if let Some(row) = self.state.step_find(delta) { self.reveal_find_row(row); }
        cx.notify();
    }

    fn enter_following(&mut self) {
        self.follow_intent = timeline_scroll::FollowIntent::Following;
        self.rail_latch = None; self.pending_upward_anchor.set(None);
        self.timeline_scroll.follow_tail(); self.state.back_to_bottom();
    }
    fn detach_by_reader(&mut self) {
        self.follow_intent = timeline_scroll::FollowIntent::DetachedByReader;
        self.timeline_scroll.detach_follow(); self.state.set_pinned_to_bottom(false);
    }
    pub(super) fn begin_programmatic_jump(&mut self, target: timeline_scroll::JumpTarget) {
        self.scroll_generation = self.scroll_generation.wrapping_add(1);
        self.follow_intent = timeline_scroll::FollowIntent::JumpSettling { target, arrived: false, generation: self.scroll_generation };
        self.pending_upward_anchor.set(None); self.suppress_wheel_until_paint.set(true);
    }
    pub(super) fn back_to_bottom_and_follow(&mut self, cx: &mut Context<Self>) {
        self.state.back_to_bottom(); self.rail_latch = None;
        self.begin_programmatic_jump(timeline_scroll::JumpTarget::Tail);
        self.timeline_scroll.follow_tail(); cx.notify();
    }
    pub(super) fn effective_reading_row(&self) -> usize { self.rail_latch.map(|l| l.row).unwrap_or(self.reading_row) }
    pub(super) fn reveal_find_row(&mut self, message_row: usize) {
        if let Some(row) = self.state.display_row_for_message(message_row) {
            self.state.set_pinned_to_bottom(false); self.rail_latch = None;
            self.begin_programmatic_jump(timeline_scroll::JumpTarget::Row(row));
            self.timeline_scroll.jump_to_row(row);
        }
    }
    fn sync_viewport_snapshot(&mut self, snap: timeline_scroll::ViewportSnapshot, dist_from_bottom: Option<f32>, dragging: bool, scrolled: bool, sent_gen: u64, cx: &mut Context<Self>) {
        self.visible_range = snap.visible_range.clone(); self.reading_row = snap.reading_row;
        self.last_distance_from_bottom = dist_from_bottom;
        let list = self.timeline_scroll.handle();
        let near_bottom = dist_from_bottom.is_some_and(|d| d <= timeline_scroll::BOTTOM_REARM_THRESHOLD_PX);
        if dragging {
            if !self.was_scrollbar_dragging { self.scroll_generation = self.scroll_generation.wrapping_add(1); self.pending_upward_anchor.set(None); }
            self.was_scrollbar_dragging = true;
            if near_bottom { self.enter_following(); } else { self.detach_by_reader(); }
        } else if self.was_scrollbar_dragging {
            self.was_scrollbar_dragging = false;
            if near_bottom { self.enter_following(); }
        }
        if let timeline_scroll::FollowIntent::JumpSettling { target, generation, .. } = self.follow_intent {
            if generation == sent_gen && generation == self.scroll_generation {
                let ready = match target {
                    timeline_scroll::JumpTarget::Row(r) => self.display_row_measurement_ready(r, cx),
                    timeline_scroll::JumpTarget::Tail => { let n = self.state.display_rows().len(); n == 0 || self.display_row_measurement_ready(n - 1, cx) }
                };
                if timeline_scroll::jump_has_arrived(target, &snap, dist_from_bottom, ready) {
                    match target {
                        timeline_scroll::JumpTarget::Tail => self.enter_following(),
                        timeline_scroll::JumpTarget::Row(row) => {
                            self.follow_intent = timeline_scroll::FollowIntent::DetachedByReader;
                            if let Some(latch) = self.rail_latch.as_mut().filter(|l| l.row == row) {
                                match timeline_scroll::row_rel_top(&list, row) { Some(rel) => latch.land(rel), None => self.rail_latch = None }
                            }
                        }
                    }
                } else if let timeline_scroll::JumpTarget::Row(row) = target { self.timeline_scroll.jump_to_row(row); }
            }
        } else if let Some(latch) = self.rail_latch {
            if !latch.is_still_locked(timeline_scroll::row_rel_top(&list, latch.row)) { self.rail_latch = None; }
        }
        if !self.follow_intent.is_settling() && scrolled && (!self.selection.is_empty() || self.state.selection_quote().is_some()) {
            self.selection.clear(); self.state.set_selection_quote(None);
        }
        cx.notify();
    }
    fn apply_scroll_input(&mut self, upward: bool, dist: f32, pre: Option<(usize, f32, f32)>, cx: &mut Context<Self>) {
        self.scroll_generation = self.scroll_generation.wrapping_add(1);
        let (list, cur) = (self.timeline_scroll.handle(), self.pending_upward_anchor.get());
        if upward {
            self.detach_by_reader();
            self.pending_upward_anchor.set(timeline_scroll::detect_unmeasured_upward_entry(&list, pre, cur));
            cx.notify();
        } else {
            self.pending_upward_anchor.set(timeline_scroll::update_pending_upward_on_downward(&list, cur, dist));
            if !self.follow_intent.is_following() && timeline_scroll::is_within_bottom(&list, timeline_scroll::BOTTOM_REARM_THRESHOLD_PX) { self.enter_following(); cx.notify(); }
            else if self.follow_intent.is_settling() { self.detach_by_reader(); cx.notify(); }
        }
    }
    fn on_settling_wheel_applied(&mut self, upward: bool, _dist: f32, _pre: Option<(usize, f32, f32)>, cx: &mut Context<Self>) {
        self.scroll_generation = self.scroll_generation.wrapping_add(1);
        let list = self.timeline_scroll.handle();
        if upward {
            self.detach_by_reader();
            cx.notify();
        } else if !self.follow_intent.is_following() && timeline_scroll::is_within_bottom(&list, timeline_scroll::BOTTOM_REARM_THRESHOLD_PX) {
            self.enter_following();
            cx.notify();
        } else if self.follow_intent.is_settling() {
            self.detach_by_reader();
            cx.notify();
        }
    }
    fn handle_timeline_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let (dy, pre) = (event.delta.pixel_delta(px(20.)).y, self.pre_wheel_scroll.take());
        if dy != px(0.) { self.apply_scroll_input(dy > px(0.), f32::from(dy).abs(), pre, cx); }
    }

    pub fn reply_to_message(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.reply_to_message(index) {
            self.composer_input.update(cx, |i, cx| i.focus(window, cx));
            cx.notify();
        }
    }

    pub fn quote_message(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.quote_message(index).is_some() {
            self.composer_input.update(cx, |i, cx| i.focus(window, cx));
            cx.notify();
        }
    }

    fn accept_completion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((text, caret)) = self.state.accept_completion() {
            self.composer_input.update(cx, |i, cx| { i.set_value(&text, window, cx); i.set_selected_range(caret..caret, cx); });
            cx.notify();
        }
    }

    pub(super) fn accept_completion_item(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.state.set_completion_index(index);
        self.accept_completion(window, cx);
    }

    fn recall_history(&mut self, step: i64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.state.recall_history(step) {
            self.composer_input.update(cx, |i, cx| i.set_value(&text, window, cx));
            cx.notify();
        }
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        if self.image_preview.is_some() {
            if key == "escape" { cx.stop_propagation(); self.close_image_preview(cx); }
            return;
        }
        if ctrl && key.eq_ignore_ascii_case("f") {
            cx.stop_propagation();
            self.open_find(window, cx);
            return;
        }
        if self.state.find().is_open() && key == "escape" {
            cx.stop_propagation();
            self.close_find(window, cx);
            return;
        }
        if key == "escape" && self.state.approval().is_some() {
            cx.stop_propagation();
            self.cancel_approval(cx);
            return;
        }
        if key == "escape" && (self.state.selection_quote().is_some() || !self.selection.is_empty()) {
            cx.stop_propagation();
            self.clear_selection(cx);
            return;
        }
    }
}

fn decode_gpui_image(image: &ChatImage) -> Option<Arc<Image>> {
    let format = match image.mime_type.trim().to_ascii_lowercase().as_str() {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        _ => return None,
    };
    let bytes = attachment::decode_base64(&image.data)?;
    (!bytes.is_empty()).then(|| Arc::new(Image::from_bytes(format, bytes)))
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pending_reset_inputs {
            self.pending_reset_inputs = false;
            self.composer_input.update(cx, |i, cx| i.set_value("", window, cx));
            self.find_input.update(cx, |i, cx| i.set_value("", window, cx));
            self.approval_input.update(cx, |i, cx| i.set_value("", window, cx));
        }
        let theme = self.theme;
        let view = cx.entity().downgrade();
        let list_state = self.timeline_scroll.handle();
        let empty = self.state.timeline().is_empty();

        let timeline: AnyElement = if empty {
            startup_card::render_empty_chat_state(self, &theme, cx)
        } else {
            let weak_row = view.clone();
            let weak_ready = view.clone();
            let weak_prewarm = view.clone();
            let weak_wheel = view.clone();
            let compensated_flag = Rc::new(Cell::new(false));
            let list = settling_list::SettlingTimelineList::new(
                list_state.clone(),
                move |ix, window, cx| {
                    weak_row.upgrade()
                        .map(|e| e.update(cx, |this, cx| this.render_display_row(ix, window, cx)))
                        .unwrap_or_else(|| div().into_any_element())
                },
                self.pending_upward_anchor.clone(),
                self.suppress_wheel_until_paint.clone(),
                move |row, cx| {
                    weak_ready
                        .read_with(cx, |this, cx| this.display_row_measurement_ready(row, cx))
                        .unwrap_or(true)
                },
                move |window, cx| {
                    if let Some(e) = weak_prewarm.upgrade() {
                        e.update(cx, |this, cx| this.prewarm_rows_above_viewport(window, cx));
                    }
                },
                compensated_flag.clone(),
                move |upward, dist, pre, cx| {
                    if let Some(e) = weak_wheel.upgrade() {
                        e.update(cx, |this, cx| this.on_settling_wheel_applied(upward, dist, pre, cx));
                    }
                },
            );
            let snap = timeline_scroll::viewport_snapshot(&list_state);
            self.visible_range = snap.visible_range;
            self.reading_row = snap.reading_row;
            let height = self.timeline_size.get().1;
            let highlight_last = timeline_scroll::should_highlight_last_mark(self.follow_intent, self.last_distance_from_bottom, self.rail_latch.is_some());
            let reading = self.effective_reading_row();
            let active_q = question_rail::active_question_for_row(self.display_questions(), reading, highlight_last);
            let protected: Vec<usize> = [active_q, self.rail_hover, self.rail_latch.map(|l| l.row)].into_iter().flatten().collect();
            let model = question_rail::rail_model_with_protected(self.display_questions(), height, &protected);
            let active = question_rail::active_mark_for_row(&model.marks, reading, highlight_last);
            let (rail, overlay) = (self.render_question_rail(&model.marks, active, cx), self.render_timeline_overlay(cx));
            let (size_store, weak_height, list_for_canvas) = (self.timeline_size.clone(), view.clone(), list_state.clone());
            let (viewport_key, suppress_wheel, pre_wheel, pending_upward) = (
                self.last_viewport_key.clone(), self.suppress_wheel_until_paint.clone(), self.pre_wheel_scroll.clone(), self.pending_upward_anchor.clone(),
            );
            let (settling, sent_gen, list_for_paint) = (self.follow_intent.is_settling(), self.scroll_generation, list_state.clone());
            div()
                .relative().flex_1().min_h_0().flex().flex_col()
                .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| this.handle_timeline_scroll(ev, cx)))
                .child(list)
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            let compensated = compensated_flag.get()
                                || timeline_scroll::resolve_pending_upward_anchor(
                                    &list_for_canvas,
                                    &pending_upward,
                                    |row| {
                                        weak_height
                                            .read_with(cx, |this, cx| this.display_row_measurement_ready(row, cx))
                                            .unwrap_or(true)
                                    },
                                );
                            let (w, h) = (f32::from(list_for_canvas.viewport_bounds().size.width), f32::from(bounds.size.height));
                            let (prev_w, prev_h) = size_store.get();
                            let snap = timeline_scroll::viewport_snapshot(&list_for_canvas);
                            let (dist, dragging) = (timeline_scroll::distance_from_bottom(&list_for_canvas), list_for_canvas.is_scrollbar_dragging());
                            if w > 0.0 && prev_w > 0.0 && prev_w != w { timeline_scroll::TimelineScroll::apply_height_hints(&list_for_canvas); }
                            let fit_changed = if prev_w != w || (prev_h - h).abs() > 0.5 {
                                size_store.set((w, h));
                                question_rail::rail_fit(prev_h) != question_rail::rail_fit(h)
                            } else { false };
                            let key = (snap.visible_range.start, snap.visible_range.end, snap.reading_row, snap.top_item, snap.top_offset_px, dist.map_or(-1, |d| d.round() as i32));
                            let prev_key = viewport_key.get();
                            if prev_key != Some(key) || settling || dragging || compensated || fit_changed {
                                let scrolled = prev_key.is_some_and(|p| p.3 != key.3 || p.4 != key.4);
                                viewport_key.set(Some(key));
                                let weak = weak_height.clone();
                                window.defer(cx, move |_, cx| {
                                    if let Some(e) = weak.upgrade() { e.update(cx, |this, cx| this.sync_viewport_snapshot(snap, dist, dragging, scrolled, sent_gen, cx)); }
                                });
                            }
                        },
                        move |bounds, _, window, _cx| {
                            suppress_wheel.set(false);
                            pre_wheel.set(None);
                            let (suppress, pre, list_cap) = (suppress_wheel.clone(), pre_wheel.clone(), list_for_paint.clone());
                            window.on_mouse_event(move |event: &ScrollEvent, phase, _window, cx| {
                                if phase == DispatchPhase::Capture && suppress.get() && bounds.contains(&event.position) {
                                    cx.stop_propagation();
                                } else if phase == DispatchPhase::Capture && bounds.contains(&event.position) && event.delta.pixel_delta(px(20.)).y > px(0.) {
                                    let top = list_cap.logical_scroll_top();
                                    pre.set(Some((top.item_ix, f32::from(top.offset_in_item), -f32::from(list_cap.scroll_px_offset_for_scrollbar().y))));
                                }
                            });
                        },
                    )
                    .absolute().top(px(0.)).left(px(0.)).size_full(),
                )
                .vertical_scrollbar(&list_state)
                .children(rail)
                .children(overlay)
                .into_any_element()
        };

        let (chat_width, zoom) = (self.chat_width, self.zoom);
        let wrap_centered = move |el: AnyElement| -> AnyElement {
            let mut inner = div().w_full().min_w_0().mx_auto().child(el);
            if let Some(cap) = chat_width { inner = inner.max_w(px(cap)); }
            div().flex_none().w_full().px(px(20.0 * zoom)).child(inner).into_any_element()
        };
        let header = self.show_header.then(|| self.render_header(cx).into_any_element());
        let approval = self.render_approval_bar(window, cx).map(&wrap_centered);
        let queue_panel = self.queue_panel.as_ref().map(|render| {
            let cap = chat_width.map(|w| w.min(880.0)).unwrap_or(880.0);
            div()
                .flex_none().w_full().px(px(20.0 * zoom))
                .child(div().w_full().min_w_0().mx_auto().max_w(px(cap)).child(render()))
                .into_any_element()
        });
        let background = self.render_background_strip(cx).map(&wrap_centered);
        let task_dock = self.render_task_dock(cx).map(&wrap_centered);
        let composer = self.render_composer(cx);
        let sheet = self.state.subagent_detail().map(|d| self.render_subagent_sheet(d, cx));
        let find_bar = self.state.find().is_open().then(|| wrap_centered(self.render_find_bar(cx)));
        let status_bars = self.render_status_bars(cx).map(&wrap_centered);

        let mut root = div()
            .relative().size_full().flex().flex_col()
            .bg(theme.canvas.to_hsla()).text_color(theme.fg.to_hsla())
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, w, cx| this.handle_key_down(ev, w, cx)))
            .on_key_up(cx.listener(|this, _: &gpui::KeyUpEvent, w, cx| {
                if !this.any_input_focused(w, cx) { this.schedule_selection_sync(w, cx); }
            }))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, w, cx| this.schedule_selection_sync(w, cx)))
            .children(header)
            .children(find_bar)
            .children(status_bars)
            .child(timeline)
            .children(approval)
            .children(queue_panel)
            .children(background)
            .children(task_dock)
            .child(composer);
        if let Some(sheet) = sheet { root = root.child(sheet); }
        if let Some(preview) = image_preview::render_for_view(self, window.viewport_size(), theme, cx) { root = root.child(preview); }
        root
    }
}

#[cfg(test)]
#[path = "chat_scroll_e2e_tests.rs"]
mod chat_scroll_e2e_tests;
