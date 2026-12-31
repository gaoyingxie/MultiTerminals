//! GPUI Bots plugin view: construction, background action pump, input state,
//! external event subscription, host chat bindings, and root layout.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, AnyView, App, ClickEvent, Context, Entity, Hsla, Image, IntoElement,
    Render, SharedString, Subscription, Window,
};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use mt_gpui_chat::markdown::MarkdownDoc;
use mt_gpui_chat::view::markdown_view::render_blocks;
use mt_gpui_chat::view::visual::VisualDirective;
use mt_gpui_chat::model::types::ModelChoice;
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::avatar::AvatarCircle;
use mt_plugin_bots::mcp_tools::BotMcpTransport;
use mt_plugin_bots::types::{
    BotAccentColor, BotAgent, BotAutomationCreateInput, BotItem, BotItemPriority, BotLinkedProject,
    BotSnapshot, BotWakeEvent,
};
use mt_plugin_bots::BotsService;

use crate::actions::{execute_action, ActionOutcome, BotsAction};
use crate::bridge::BotsBridge;
use crate::chrome::compute_responsive_layout;
use crate::events::{
    BotChatPersona, BotThreadContext, BotThreadNotice, BotsEventHandle, BotsExternalEvent,
    BotsViewEvent, ThreadActivity,
};
use crate::forms::BotWorker;
use crate::state::{BotClickTarget, BotHistoryEntry, BotWorkspaceTab, BotsUiState};

pub type BotsViewEventHandler = Arc<dyn Fn(&BotsViewEvent) + Send + Sync>;

/// Host callback mounting a live Bot Thread chat view inside `BotsView`'s center column.
pub type BotChatSlotRenderer =
    Rc<dyn Fn(&str, &str, &mut Window, &mut App) -> Option<AnyElement>>;
pub type BotModelCatalogLoader = Arc<dyn Fn(BotAgent) -> Vec<ModelChoice> + Send + Sync>;

pub(crate) struct Inputs {
    pub create_name: Entity<InputState>,
    pub create_role: Entity<InputState>,
    pub create_model: Entity<InputState>,
    pub create_provider: Entity<InputState>,
    pub create_purpose: Entity<TextareaState>,
    pub create_avatar_custom: Entity<InputState>,
    pub profile_name: Entity<InputState>,
    pub profile_role: Entity<InputState>,
    pub purpose_text: Entity<TextareaState>,
    pub edit_name: Entity<InputState>,
    pub edit_role: Entity<InputState>,
    pub edit_model: Entity<InputState>,
    pub edit_provider: Entity<InputState>,
    pub edit_effort: Entity<InputState>,
    pub edit_permission: Entity<InputState>,
    pub memory_append: Entity<TextareaState>,
    pub knowledge_editor: Entity<TextareaState>,
    pub knowledge_search: Entity<InputState>,
    pub new_note_name: Entity<InputState>,
    pub item_title: Entity<InputState>,
    pub item_desc: Entity<TextareaState>,
    pub item_attachments: Entity<TextareaState>,
    pub answer_text: Entity<TextareaState>,
    pub answer_attachments: Entity<TextareaState>,
    pub item_edit_title: Entity<InputState>,
    pub item_edit_desc: Entity<TextareaState>,
    pub item_link_ref: Entity<InputState>,
    pub item_link_label: Entity<InputState>,
    pub item_link_url: Entity<InputState>,
    pub auto_title: Entity<InputState>,
    pub auto_prompt: Entity<TextareaState>,
    pub auto_expr: Entity<InputState>,
    pub trigger_title: Entity<InputState>,
    pub trigger_project: Entity<InputState>,
    pub trigger_pattern: Entity<InputState>,
    pub trigger_cooldown: Entity<InputState>,
    pub trigger_prompt: Entity<TextareaState>,
    pub mcp_name: Entity<InputState>,
    pub mcp_url: Entity<InputState>,
    pub mcp_command: Entity<InputState>,
    pub mcp_args: Entity<InputState>,
    pub mcp_headers: Entity<TextareaState>,
    pub mcp_env: Entity<TextareaState>,
    pub mcp_import_raw: Entity<TextareaState>,
    pub skill_slug: Entity<InputState>,
    pub skill_name: Entity<InputState>,
    pub skill_description: Entity<InputState>,
    pub skill_markdown: Entity<TextareaState>,
    pub skill_search: Entity<InputState>,
    pub skill_copy_slug: Entity<InputState>,
    pub import_path: Entity<InputState>,
    pub import_name: Entity<InputState>,
    pub archive_export_path: Entity<InputState>,
    pub archive_export_note: Entity<TextareaState>,
    pub obs_query: Entity<InputState>,
    pub takeover_path: Entity<InputState>,
    pub takeover_goal: Entity<TextareaState>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ProfileSelectKind { Agent, Model, Effort, Permission }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TopBarMenu { NewThreadAgent(i32, i32), BotActions(i32, i32) }

pub struct BotsView {
    pub(crate) state: BotsUiState,
    pub(crate) theme: GraphiteTheme,
    pub(crate) backend: Arc<BotsService>,
    pub(crate) bridge: BotsBridge<ActionOutcome>,
    pub(crate) inputs: Inputs,
    pub(crate) selected_purpose: usize,
    pub(crate) synced_profile_key: Option<(String, usize)>,
    pub(crate) new_item_priority: BotItemPriority,
    pub(crate) trigger_enabled: bool,
    pub(crate) pending_post_create_tidy_up: bool,
    pub(crate) pending_post_create_automations: Vec<BotAutomationCreateInput>,
    create_inputs_dirty: bool,
    pub(crate) takeover_inputs_dirty: bool,
    pub(crate) view_event_handler: Option<BotsViewEventHandler>,
    pub(crate) event_handle: BotsEventHandle,
    pub(crate) avatar_cache: HashMap<String, Arc<Image>>,
    pub(crate) synced_knowledge_key: Option<String>,
    pub(crate) knowledge_query: String,
    pub(crate) expanded_memory_snapshots: HashSet<String>,
    pub(crate) groups_sidebar: Option<Entity<mt_gpui_groups::GroupsView>>,
    pub(crate) chat_slot_renderer: Option<BotChatSlotRenderer>,
    pub(crate) chat_body: Option<AnyView>,
    pub(crate) host_collapsed: bool,
    pub(crate) profile_select: Option<(ProfileSelectKind, i32, i32)>,
    pub(crate) model_catalog_loader: Option<BotModelCatalogLoader>,
    pub(crate) profile_avatar_anchor: (i32, i32),
    pub(crate) topbar_menu: Option<TopBarMenu>,
    pub(crate) e2e_pending_item: Option<String>,
    pub(crate) synced_item_edit_key: Option<String>,
    pub(crate) host_sidebar_width: f32,
    _subscriptions: Vec<Subscription>,
}

fn empty_snapshot() -> BotSnapshot {
    BotSnapshot {
        bots: vec![], items: vec![], automations: vec![], runs: vec![], templates: vec![],
        handoffs: vec![], queued_deliveries: vec![], usage_limits: vec![], suggestions: vec![],
        groups: vec![], triggers: vec![], memory_history: Default::default(), needs_you_count: 0,
    }
}

pub(crate) fn accent_hsla(color: BotAccentColor) -> Hsla {
    let hex = match color {
        BotAccentColor::Blue => 0x4f8ff7,
        BotAccentColor::Amber => 0xe5a039,
        BotAccentColor::Green => 0x3fb97a,
        BotAccentColor::Purple => 0x9b72f2,
        BotAccentColor::Rose => 0xe56582,
        BotAccentColor::Teal => 0x2fb8b0,
    };
    mt_gpui_theme::Color::hex(hex).to_hsla()
}

pub(crate) fn render_markdown(markdown: &str, theme: &GraphiteTheme, id_base: &str) -> AnyElement {
    let mut doc = MarkdownDoc::with_scheme(theme.scheme);
    doc.set_source(markdown);
    render_blocks(doc.blocks(), theme, id_base, Rc::new(|_: &VisualDirective, _: &mut Window, _: &mut App| {}))
}

pub(crate) fn text_block(text: impl Into<SharedString>, size: f32, color: Hsla) -> AnyElement {
    div().text_size(px(size)).text_color(color).child(text.into()).into_any_element()
}

pub(crate) fn transport_label_for(transport: BotMcpTransport) -> &'static str {
    match transport { BotMcpTransport::Http => "HTTP", BotMcpTransport::Stdio => "Stdio" }
}

fn e2e_workspace_tab() -> Option<BotWorkspaceTab> {
    match std::env::var("MT_GPUI_E2E_BOTS_TAB").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "chat" => Some(BotWorkspaceTab::Chat),
        "items" => Some(BotWorkspaceTab::Items),
        "automations" => Some(BotWorkspaceTab::Automations),
        "profile" => Some(BotWorkspaceTab::Profile),
        _ => None,
    }
}

fn push_action(bridge: &BotsBridge<ActionOutcome>, backend: &Arc<BotsService>, action: BotsAction) {
    let tx = bridge.sender();
    let backend = Arc::clone(backend);
    let spawned = bridge.spawn(async move {
        let outcome = tokio::task::spawn_blocking(move || execute_action(&backend, &action))
            .await
            .unwrap_or_else(|err| ActionOutcome {
                action: BotsAction::Refresh,
                result: Err(format!("worker join error: {err}")),
                snapshot: None, snapshot_error: None,
            });
        let _ = tx.send(outcome);
    });
    if spawned.is_err() {
        let _ = bridge.send(ActionOutcome {
            action: BotsAction::Refresh,
            result: Err("background bridge is closed".into()),
            snapshot: None, snapshot_error: None,
        });
    }
}

fn sub_input(
    entity: &Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<BotsView>,
    on_change: impl Fn(&mut BotsView, String) + 'static,
) -> Subscription {
    cx.subscribe_in(entity, window, move |this: &mut BotsView, input, event: &InputEvent, _, cx| {
        if let InputEvent::Change = event {
            on_change(this, input.read(cx).value().to_string());
            cx.notify();
        }
    })
}

fn sub_textarea(
    entity: &Entity<TextareaState>,
    window: &mut Window,
    cx: &mut Context<BotsView>,
    on_change: impl Fn(&mut BotsView, String) + 'static,
) -> Subscription {
    cx.subscribe_in(entity, window, move |this: &mut BotsView, input, event: &InputEvent, _, cx| {
        if let InputEvent::Change = event {
            on_change(this, input.read(cx).value().to_string());
            cx.notify();
        }
    })
}

impl BotsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, backend: Arc<BotsService>, theme: GraphiteTheme) -> Self {
        let inp = |ph: &'static str, w: &mut Window, cx: &mut Context<'_, BotsView>| {
            cx.new(|cx| InputState::new(w, cx).placeholder(ph))
        };
        let area = |ph: &'static str, w: &mut Window, cx: &mut Context<'_, BotsView>| {
            cx.new(|cx| TextareaState::new(w, cx).placeholder(ph).auto_grow(2, 8))
        };
        let inputs = Inputs {
            create_name: inp("e.g. Repo Guardian", window, cx),
            create_role: inp("e.g. Code reviewer and release helper", window, cx),
            create_model: inp("Model (optional)", window, cx),
            create_provider: inp("Provider (optional)", window, cx),
            create_purpose: area("Workspace purpose (optional)", window, cx),
            create_avatar_custom: inp("Emoji, initials, or image path / data URL", window, cx),
            profile_name: inp("Name", window, cx),
            profile_role: inp("Role", window, cx),
            purpose_text: area("What is this workspace for?", window, cx),
            edit_name: inp("Name", window, cx),
            edit_role: inp("Role", window, cx),
            edit_model: inp("Model", window, cx),
            edit_provider: inp("Provider", window, cx),
            edit_effort: inp("Effort", window, cx),
            edit_permission: inp("Permission mode", window, cx),
            memory_append: area("Append a memory note…", window, cx),
            knowledge_editor: area("Knowledge file content (Markdown)", window, cx),
            knowledge_search: inp("Search notes…", window, cx),
            new_note_name: inp("new-note-name", window, cx),
            item_title: inp("Task title", window, cx),
            item_desc: area("Task description", window, cx),
            item_attachments: area("Attachment paths (one per line)", window, cx),
            answer_text: area("Answer the bot's question…", window, cx),
            answer_attachments: area("Attachment paths (one per line)", window, cx),
            item_edit_title: inp("Task title", window, cx),
            item_edit_desc: area("Task description", window, cx),
            item_link_ref: inp("Worker id, session id, PR number/URL, or worktree", window, cx),
            item_link_label: inp("Link label (optional)", window, cx),
            item_link_url: inp("Link URL (optional)", window, cx),
            auto_title: inp("Automation title", window, cx),
            auto_prompt: area("Automation prompt", window, cx),
            auto_expr: inp("Schedule expr (e.g. 30m, 0 9 * * *)", window, cx),
            trigger_title: inp("Trigger title", window, cx),
            trigger_project: inp("Project path", window, cx),
            trigger_pattern: inp("Branch/glob filter (optional)", window, cx),
            trigger_cooldown: inp("900 or 15m", window, cx),
            trigger_prompt: area("Prompt template", window, cx),
            mcp_name: inp("mcp-server-name", window, cx),
            mcp_url: inp("https://…", window, cx),
            mcp_command: inp("Command (e.g. npx)", window, cx),
            mcp_args: inp("-y @modelcontextprotocol/server-github", window, cx),
            mcp_headers: area("Header KEY=VALUE per line", window, cx),
            mcp_env: area("Env KEY=VALUE per line", window, cx),
            mcp_import_raw: area("Paste MCP server JSON (Claude/Codex config)", window, cx),
            skill_slug: inp("skill-slug", window, cx),
            skill_name: inp("Skill name", window, cx),
            skill_description: inp("Skill description", window, cx),
            skill_markdown: area("SKILL.md content", window, cx),
            skill_search: inp("Search skills…", window, cx),
            skill_copy_slug: inp("Target slug (optional)", window, cx),
            import_path: inp("Zip archive path or source path", window, cx),
            import_name: inp("Name override (optional)", window, cx),
            archive_export_path: inp("Destination .mtbot.zip path", window, cx),
            archive_export_note: area("Setup note (optional)", window, cx),
            obs_query: inp("Search transcripts…", window, cx),
            takeover_path: inp("Project path", window, cx),
            takeover_goal: area("What should the bot accomplish?", window, cx),
        };

        let (bridge, bridge_error) = match BotsBridge::new() {
            Ok(bridge) => (bridge, None),
            Err(error) => (BotsBridge::closed(), Some(error)),
        };
        let subs = vec![
            sub_textarea(&inputs.knowledge_editor.clone(), window, cx, |v, t| { v.state.home_draft = t; v.state.home_dirty = true; }),
            sub_input(&inputs.knowledge_search.clone(), window, cx, |v, t| v.knowledge_query = t),
            sub_input(&inputs.skill_search.clone(), window, cx, |v, t| v.state.skill_search = t),
            sub_input(&inputs.auto_expr.clone(), window, cx, |v, t| {
                v.state.automation_draft.expr = t;
                v.state.automation_draft.mark_schedule_touched();
            }),
        ];

        let mut state = BotsUiState::new(empty_snapshot());
        if let Some(tab) = e2e_workspace_tab() { state.select_workspace_tab(tab); }
        if let Some(error) = bridge_error {
            state.error = Some(error);
        } else {
            state.loading += 1;
            push_action(&bridge, &backend, BotsAction::Refresh);
        }

        let pump = bridge.pump_handle();
        cx.spawn(async move |this, cx| {
            while let Ok(outcome) = pump.recv().await {
                if this.update(cx, |view, cx| view.handle_outcome(outcome, cx)).is_err() { break; }
            }
        }).detach();

        let (event_handle, event_rx) = BotsEventHandle::new();
        cx.spawn(async move |this, cx| {
            while let Ok(event) = event_rx.recv_async().await {
                if this.update(cx, |view, cx| view.push_external_event(event, cx)).is_err() { break; }
            }
        }).detach();

        let e2e_pending_item = std::env::var("MT_GPUI_E2E_BOTS_ITEM").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());

        Self {
            state, theme, backend, bridge, inputs, selected_purpose: 0, synced_profile_key: None,
            new_item_priority: BotItemPriority::Normal, trigger_enabled: true,
            pending_post_create_tidy_up: false, pending_post_create_automations: Vec::new(),
            create_inputs_dirty: false, takeover_inputs_dirty: false, view_event_handler: None,
            event_handle, avatar_cache: HashMap::new(), synced_knowledge_key: None,
            knowledge_query: String::new(), expanded_memory_snapshots: HashSet::new(), groups_sidebar: None, chat_slot_renderer: None,
            chat_body: None, host_collapsed: false,
            host_sidebar_width: 260.0, profile_select: None, topbar_menu: None, model_catalog_loader: None, profile_avatar_anchor: (0, 0),
            e2e_pending_item, synced_item_edit_key: None, _subscriptions: subs,
        }
    }

    pub fn thread_context(&self, bot_id: &str, session_id: &str) -> Option<BotThreadContext> {
        self.state.thread_context(bot_id, session_id)
    }
    pub fn bot_history_entries(&self, bot_id: &str, now_ms: u64) -> Vec<BotHistoryEntry> {
        self.state.bot_history_entries(bot_id, now_ms)
    }
    pub fn open_history_thread(&mut self, bot_id: &str, thread_id: &str, cx: &mut Context<Self>) {
        let Some(session) = self.state.snapshot.bots.iter().find(|b| b.id == bot_id)
            .and_then(|b| b.sessions.iter().find(|s| (s.id == thread_id || s.session_id == thread_id) && !s.is_cancelled_task()))
            .cloned() else { return; };
        if self.state.selected_bot_id.as_deref() != Some(bot_id) { self.select_bot_and_load(bot_id, cx); }
        let action = self.state.click_session(bot_id, &session);
        self.dispatch(action, cx);
        self.flush_view_events();
        cx.notify();
    }
    pub fn reset_main_session(&mut self, bot_id: &str, cx: &mut Context<Self>) {
        self.topbar_menu = None;
        let action = self.state.reset_main_action(bot_id);
        self.dispatch(action, cx);
    }
    /// "Continue in a new session" from a bot chat: create a new thread on the
    /// same bot, pinned to `cwd`, and deliver the handoff prompt to it.
    pub fn continue_in_new_session(
        &mut self,
        bot_id: &str,
        agent: Option<BotAgent>,
        cwd: Option<String>,
        title: Option<String>,
        prompt: String,
        cx: &mut Context<Self>,
    ) {
        if self.state.selected_bot_id.as_deref() != Some(bot_id) {
            self.select_bot_and_load(bot_id, cx);
        }
        self.dispatch(
            BotsAction::CreateContinuationSession {
                bot_id: bot_id.to_string(),
                title,
                agent,
                cwd,
                prompt,
            },
            cx,
        );
    }
    pub fn chat_persona(&self, bot_id: &str) -> Option<BotChatPersona> { self.state.chat_persona(bot_id) }
    pub fn set_groups_sidebar(&mut self, groups: Entity<mt_gpui_groups::GroupsView>, cx: &mut Context<Self>) {
        self.groups_sidebar = Some(groups);
        cx.notify();
    }
    pub fn clear_groups_sidebar(&mut self, cx: &mut Context<Self>) {
        if self.groups_sidebar.take().is_some() { cx.notify(); }
    }
    pub fn set_host_sidebar_width(&mut self, host_sidebar_width: f32, cx: &mut Context<Self>) {
        self.host_sidebar_width = host_sidebar_width.max(0.0);
        cx.notify();
    }
    pub fn render_sidebar_section(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.render_sidebar_section_active(true, true, cx)
    }
    pub fn render_sidebar_section_active(&mut self, bots_active: bool, groups_active: bool, cx: &mut Context<Self>) -> AnyElement {
        self.render_embedded_sidebar(bots_active, groups_active, cx)
    }
    pub fn has_open_modal(&self) -> bool {
        let s = &self.state;
        s.create_open || s.edit_open || s.delete_modal.is_some() || s.import.open
            || s.export_open || s.takeover.is_some() || s.run_transcript.is_some() || s.insights_open
    }
    pub fn is_chat_slot_visible(&self, active_bot_id: Option<&str>) -> bool { self.state.chat_slot_visible(active_bot_id) }
    pub fn close_any_modal(&mut self) -> bool { self.state.close_any_modal() }
    pub fn set_workers(&mut self, workers: Vec<BotWorker>, cx: &mut Context<Self>) { self.state.set_workers(workers); cx.notify(); }
    pub fn take_thread_notices(&mut self) -> Vec<BotThreadNotice> { self.state.take_thread_notices() }
    pub fn thread_activity_by_id(&self, session_id: &str) -> ThreadActivity { self.state.thread_activity_by_id(session_id) }
    pub fn set_chat_slot_renderer(&mut self, renderer: Option<BotChatSlotRenderer>, cx: &mut Context<Self>) { self.chat_slot_renderer = renderer; cx.notify(); }
    pub fn set_chat_body(&mut self, view: Option<AnyView>, cx: &mut Context<Self>) { self.chat_body = view; cx.notify(); }
    pub fn set_known_projects(&mut self, projects: Vec<BotLinkedProject>, cx: &mut Context<Self>) { self.state.set_known_projects(projects); cx.notify(); }
    pub fn set_available_agents(&mut self, agents: Vec<BotAgent>, cx: &mut Context<Self>) { self.state.set_available_agents(agents); cx.notify(); }
    pub fn set_model_catalog_loader(&mut self, loader: BotModelCatalogLoader, cx: &mut Context<Self>) { self.model_catalog_loader = Some(loader); cx.notify(); }
    pub(crate) fn ensure_model_catalog(&mut self, agent: BotAgent) {
        let Some(loader) = self.model_catalog_loader.clone() else { return; };
        if self.state.model_catalogs.contains_key(&agent) || !self.state.model_catalog_loading.insert(agent) { return; }
        let sender = self.event_handle.sender();
        let spawned = self.bridge.spawn(async move { let models = tokio::task::spawn_blocking(move || loader(agent)).await.unwrap_or_default(); let _ = sender.send(BotsExternalEvent::ModelCatalog { agent, models }); });
        if spawned.is_err() { self.state.model_catalog_loading.remove(&agent); }
    }
    pub fn open_create_draft_with_projects(&mut self, projects: Vec<BotLinkedProject>, cx: &mut Context<Self>) {
        self.state.open_create_modal_with_projects(projects);
        self.create_inputs_dirty = true;
        cx.notify();
    }
    pub fn take_pending_wakes(&mut self, session_id: &str, cx: &mut Context<Self>) -> Vec<BotWakeEvent> {
        let wakes = self.state.take_pending_wakes(session_id);
        if !wakes.is_empty() { cx.notify(); }
        wakes
    }
    pub fn pending_wakes_count(&self, session_id: &str) -> usize { self.state.pending_wakes_for(session_id) }
    pub fn bot_on_screen(&self, bot_id: &str) -> bool { self.state.selected_bot_id.as_deref() == Some(bot_id) }

    fn find_session(&self, bot_id: &str, thread_id: &str) -> Option<&mt_plugin_bots::types::BotSessionRecord> {
        self.state.snapshot.bots.iter().find(|b| b.id == bot_id)
            .and_then(|b| b.sessions.iter().find(|s| s.id == thread_id || s.session_id == thread_id))
    }

    pub fn update_thread_conversation(&mut self, bot_id: &str, thread_id: &str, conversation_id: &str, cx: &mut Context<Self>) {
        let trimmed = conversation_id.trim();
        if trimmed.is_empty() || self.find_session(bot_id, thread_id).is_some_and(|s| s.session_id == trimmed) { return; }
        self.dispatch(BotsAction::SessionUpdateConversation {
            bot_id: bot_id.into(), session_id: thread_id.into(), conversation_id: trimmed.into(),
        }, cx);
    }

    pub fn update_thread_title(&mut self, bot_id: &str, thread_id: &str, title: &str, auto: bool, cx: &mut Context<Self>) {
        let trimmed = title.trim();
        if trimmed.is_empty() { return; }
        if let Some(s) = self.find_session(bot_id, thread_id) {
            if (!auto && s.title_auto.is_none() && s.title == trimmed) || (s.title == trimmed && s.title_auto == Some(auto)) { return; }
        }
        self.dispatch(BotsAction::SessionUpdateTitle {
            bot_id: bot_id.into(), session_id: thread_id.into(), title: trimmed.into(), auto,
        }, cx);
    }

    pub fn update_thread_title_opt(&mut self, bot_id: &str, thread_id: &str, title: &str, title_auto: Option<bool>, cx: &mut Context<Self>) {
        if let Some(auto) = title_auto { self.update_thread_title(bot_id, thread_id, title, auto, cx); }
    }

    pub fn persist_thread_binding_sync(
        &self, bot_id: &str, thread_id: &str, conversation_id: Option<&str>, title: &str, auto: bool,
    ) -> Result<(), String> {
        let trimmed = title.trim();
        let eff_auto = if !auto && self.find_session(bot_id, thread_id).is_some_and(|s| s.title_auto.is_none() && s.title == trimmed) {
            None
        } else {
            Some(auto)
        };
        self.persist_thread_binding_opt_sync(bot_id, thread_id, conversation_id, trimmed, eff_auto)
    }

    pub fn persist_thread_binding_opt_sync(
        &self, bot_id: &str, thread_id: &str, conversation_id: Option<&str>, title: &str, title_auto: Option<bool>,
    ) -> Result<(), String> {
        if self.find_session(bot_id, thread_id).is_some_and(|s| s.archived) { return Ok(()); }
        let conv = match conversation_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(t) => self.backend.session_update_conversation(bot_id, thread_id, t).map(|_| ()),
            None => Ok(()),
        };
        let tit = match (title.trim(), title_auto) {
            (t, Some(auto)) if !t.is_empty() => self.backend.session_update_title(bot_id, thread_id, t, auto).map(|_| ()),
            _ => Ok(()),
        };
        conv.and(tit)
    }

    pub fn select_bot(&mut self, bot_id: &str, cx: &mut Context<Self>) { self.select_bot_and_load(bot_id, cx); }

    pub fn focus_item(&mut self, item_id: &str, cx: &mut Context<Self>) {
        let Some(item) = self.state.snapshot.items.iter().find(|i| i.id == item_id).cloned() else { return; };
        self.state.select_workspace_tab(BotWorkspaceTab::Items);
        self.select_bot_and_load(&item.bot_id, cx);
        self.state.select_item(&item);
        cx.notify();
    }

    pub fn open_takeover_for_project(&mut self, project_path: &str, cx: &mut Context<Self>) {
        self.open_takeover_for_project_with_context(project_path, None, None, cx);
    }

    pub fn open_takeover_for_project_with_context(
        &mut self, project_path: &str, project_name: Option<&str>, source_tab_id: Option<&str>, cx: &mut Context<Self>,
    ) {
        self.state.open_takeover_draft_with_context(project_path, project_name, source_tab_id);
        self.takeover_inputs_dirty = true;
        cx.notify();
    }

    pub fn submit_takeover(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let action = self.state.takeover_action()?;
        self.state.takeover = None;
        self.dispatch(action, cx);
        Ok(())
    }

    pub fn state(&self) -> &BotsUiState { &self.state }
    pub fn set_theme(&mut self, theme: GraphiteTheme, cx: &mut Context<Self>) { self.theme = theme; cx.notify(); }
    pub fn event_handle(&self) -> BotsEventHandle { self.event_handle.clone() }
    pub fn set_view_event_handler(&mut self, handler: BotsViewEventHandler) { self.view_event_handler = Some(handler); }

    pub fn flush_view_events(&mut self) {
        let events = self.state.take_events();
        if events.is_empty() { return; }
        let handler = self.view_event_handler.clone();
        for event in events {
            if let BotsViewEvent::Toast { message, error } = &event {
                if *error { self.state.error = Some(message.clone()); } else { self.state.notice = Some(message.clone()); }
            }
            if let Some(h) = &handler { h(&event); }
        }
    }

    pub fn push_external_event(&mut self, event: BotsExternalEvent, cx: &mut Context<Self>) {
        for action in self.state.apply_external_event(event, mt_plugin_bots::now_ms()) {
            self.dispatch(action, cx);
        }
        self.flush_view_events();
        cx.notify();
    }

    pub(crate) fn handle_outcome(&mut self, outcome: ActionOutcome, cx: &mut Context<Self>) {
        let is_create = matches!(outcome.action, BotsAction::CreateBot(_));
        let create_ok = outcome.result.is_ok();
        for action in self.state.apply_outcome(outcome, mt_plugin_bots::now_ms()) {
            self.dispatch(action, cx);
        }
        if is_create {
            if create_ok {
                let pending = std::mem::take(&mut self.pending_post_create_automations);
                if let Some(bot_id) = self.state.selected_bot().map(|b| b.id.clone()) {
                    for mut auto in pending {
                        auto.bot_id = bot_id.clone();
                        self.dispatch(BotsAction::CreateAutomation(auto), cx);
                    }
                }
                if std::mem::take(&mut self.pending_post_create_tidy_up) {
                    if let Ok(action) = self.state.tidy_up_toggle_action() { self.dispatch(action, cx); }
                }
            } else {
                self.pending_post_create_automations.clear();
                self.pending_post_create_tidy_up = false;
            }
        }
        self.flush_view_events();
        cx.notify();
    }

    pub(crate) fn dispatch(&mut self, action: BotsAction, cx: &mut Context<Self>) {
        self.state.loading += 1;
        push_action(&self.bridge, &self.backend, action);
        cx.notify();
    }

    pub(crate) fn close_bot_session(&mut self, bot_id: &str, session_id: &str, cx: &mut Context<Self>) {
        let Some(action) = self.state.close_session_by_id(bot_id, session_id) else { return; };
        self.dispatch(action, cx);
        self.flush_view_events();
        cx.notify();
    }

    pub(crate) fn fail(&mut self, err: String, cx: &mut Context<Self>) { self.state.error = Some(err); cx.notify(); }

    pub(crate) fn set_input_value(&mut self, entity: Entity<InputState>, value: String, window: &mut Window, cx: &mut Context<Self>) {
        entity.update(cx, |s, cx| s.set_value(value, window, cx));
    }

    pub(crate) fn set_textarea_value(&mut self, entity: Entity<TextareaState>, value: String, window: &mut Window, cx: &mut Context<Self>) {
        entity.update(cx, |s, cx| s.set_value(value, window, cx));
    }

    pub(crate) fn sync_profile_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(bot), Some(bundle)) = (self.state.selected_bot().cloned(), self.state.profile.as_ref()) else { return; };
        let key = (bot.id.clone(), self.selected_purpose);
        if self.synced_profile_key.as_ref() == Some(&key) { return; }
        let d = bundle.draft.clone();
        let rows = crate::model::workspace_rows(&bot, &bundle.purposes, &bundle.purpose_drafts);
        if self.selected_purpose >= rows.len() { self.selected_purpose = rows.len().saturating_sub(1); }
        let purpose = rows.get(self.selected_purpose).map(|r| r.text.clone()).unwrap_or_default();
        self.set_input_value(self.inputs.profile_name.clone(), d.name, window, cx);
        self.set_input_value(self.inputs.profile_role.clone(), d.role, window, cx);
        self.set_textarea_value(self.inputs.purpose_text.clone(), purpose, window, cx);
        self.synced_profile_key = Some(key);
    }

    pub(crate) fn sync_create_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let d = self.state.create_draft.clone();
        self.set_input_value(self.inputs.create_name.clone(), d.name, window, cx);
        self.set_input_value(self.inputs.create_role.clone(), d.role, window, cx);
        self.set_input_value(self.inputs.create_model.clone(), d.model, window, cx);
        self.set_input_value(self.inputs.create_provider.clone(), d.provider, window, cx);
        self.set_textarea_value(self.inputs.create_purpose.clone(), d.workspace_purpose, window, cx);
    }

    pub(crate) fn sync_edit_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let d = self.state.edit_draft.clone();
        self.set_input_value(self.inputs.edit_name.clone(), d.name, window, cx);
        self.set_input_value(self.inputs.edit_role.clone(), d.role, window, cx);
        self.set_input_value(self.inputs.edit_model.clone(), d.model, window, cx);
        self.set_input_value(self.inputs.edit_provider.clone(), d.provider, window, cx);
        self.set_input_value(self.inputs.edit_effort.clone(), d.effort, window, cx);
        self.set_input_value(self.inputs.edit_permission.clone(), d.permission, window, cx);
    }

    pub(crate) fn sync_trigger_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let f = self.state.trigger_form.clone();
        self.set_input_value(self.inputs.trigger_title.clone(), f.title, window, cx);
        self.set_input_value(self.inputs.trigger_project.clone(), f.project_path, window, cx);
        self.set_input_value(self.inputs.trigger_pattern.clone(), f.glob_or_pattern, window, cx);
        self.set_input_value(self.inputs.trigger_cooldown.clone(), f.cooldown, window, cx);
        self.set_textarea_value(self.inputs.trigger_prompt.clone(), f.prompt_template, window, cx);
    }

    pub(crate) fn sync_automation_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let d = self.state.automation_draft.clone();
        self.set_input_value(self.inputs.auto_title.clone(), d.title, window, cx);
        self.set_textarea_value(self.inputs.auto_prompt.clone(), d.prompt, window, cx);
        self.set_input_value(self.inputs.auto_expr.clone(), d.expr, window, cx);
    }

    pub(crate) fn apply_e2e_pending_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.e2e_pending_item.take() else { return; };
        let Some(item) = self.state.snapshot.items.iter().find(|i| i.id == id).cloned() else { return; };
        self.state.select_item(&item);
        self.set_input_value(self.inputs.item_edit_title.clone(), item.title, window, cx);
        self.set_textarea_value(self.inputs.item_edit_desc.clone(), item.description, window, cx);
        cx.notify();
    }

    pub(crate) fn sync_item_edit_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = format!("{}:{}", self.state.selected_bot_id.as_deref().unwrap_or(""), self.state.selected_item_id.as_deref().unwrap_or(""));
        if self.synced_item_edit_key.as_deref() == Some(key.as_str()) { return; }
        self.synced_item_edit_key = Some(key);
        if self.state.selected_item_id.is_none() { return; }
        let d = self.state.item_edit.clone();
        self.set_input_value(self.inputs.item_edit_title.clone(), d.title, window, cx);
        self.set_textarea_value(self.inputs.item_edit_desc.clone(), d.description, window, cx);
        self.state.item_link = Default::default();
    }

    pub(crate) fn apply_bot_click_target(&mut self, target: BotClickTarget, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            BotClickTarget::Chat(action) => self.dispatch(action, cx),
            BotClickTarget::Worker => {}
            BotClickTarget::ItemDetail => self.sync_item_edit_selection(window, cx),
        }
        self.flush_view_events();
        cx.notify();
    }

    pub(crate) fn open_knowledge_quick_link(&mut self, rel_path: &str, cx: &mut Context<Self>) {
        let action = self.state.click_knowledge_file(rel_path);
        if self.state.profile.is_none() {
            if let Some(bot_id) = self.state.selected_bot_id.clone() { self.dispatch(BotsAction::LoadProfile { bot_id }, cx); }
        }
        if let Some(action) = action { self.synced_knowledge_key = None; self.dispatch(action, cx); }
        cx.notify();
    }

    pub(crate) fn toggle_item_details(&mut self, item: &BotItem, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.selected_item_id.as_deref() == Some(item.id.as_str()) {
            self.state.selected_item_id = None;
            self.state.item_link = Default::default();
        } else {
            self.state.select_item(item);
            self.state.item_link = Default::default();
            self.synced_item_edit_key = None;
            self.sync_item_edit_selection(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn emit(&mut self, event: BotsViewEvent) { self.state.emit_event(event); }
}

/// Render a circular bot avatar via shared `mt_gpui_ui::avatar::AvatarCircle`.
pub(crate) fn render_avatar_inner(
    theme: GraphiteTheme,
    _cache: &mut HashMap<String, Arc<Image>>,
    name: &str,
    avatar: &str,
    accent: Hsla,
    size: f32,
) -> AnyElement {
    let resolved = crate::model::resolve_bot_display_avatar(None, name, Some(avatar), None);
    AvatarCircle::new(theme, resolved, accent, size).into_any_element()
}

impl Render for BotsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        if std::mem::take(&mut self.create_inputs_dirty) { self.sync_create_inputs(window, cx); }
        self.sync_profile_inputs(window, cx);
        if std::mem::take(&mut self.takeover_inputs_dirty) {
            if let Some(draft) = self.state.takeover.clone() {
                self.set_input_value(self.inputs.takeover_path.clone(), draft.project_path, window, cx);
                self.set_textarea_value(self.inputs.takeover_goal.clone(), draft.goal, window, cx);
            }
        }
        self.state.ensure_look_around_draft();
        let viewport_w = window.viewport_size().width.as_f32();
        let layout_w = (viewport_w - self.host_sidebar_width).max(320.0) + self.host_sidebar_width;
        let layout = compute_responsive_layout(layout_w, self.state.inspector_open, self.state.inspector_narrow_open);

        let mut workspace_row = div()
            .relative().flex_1().min_h_0().min_w_0().flex().flex_row().overflow_hidden()
            .child(self.render_workspace_stage(window, cx));
        if layout.show_inspector && !layout.inspector_overlay {
            workspace_row = workspace_row.child(self.render_activity_right_panel(layout.inspector_width, false, cx));
        } else if layout.show_inspector && layout.inspector_overlay {
            let panel = self.render_activity_right_panel(layout.inspector_width, true, cx);
            workspace_row = workspace_row.child(
                div()
                    .id("bots-inspector-overlay-scrim")
                    .absolute().top(px(0.)).left(px(0.)).size_full()
                    .flex().flex_row().justify_end().bg(theme.scrim.to_hsla())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.state.inspector_narrow_open = false;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .id("bots-inspector-overlay-shell").h_full()
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.stop_propagation()))
                            .child(panel),
                    ),
            );
        }

        let main = div()
            .flex_1().min_w_0().h_full().flex().flex_col().bg(theme.canvas.to_hsla())
            .child(self.render_workspace_topbar(layout, cx))
            .child(self.render_banners(cx))
            .child(workspace_row);
        let modal = self.render_modals(window, cx);

        div()
            .size_full().relative().flex().flex_row()
            .bg(theme.canvas.to_hsla()).text_color(theme.fg.to_hsla())
            .child(div().flex_1().min_w_0().h_full().flex().flex_col().child(main))
            .children(modal)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape"
                    && (this.topbar_menu.take().is_some()
                        || this.profile_select.take().is_some() || this.state.close_profile_avatar_popover()
                        || this.close_any_modal())
                {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
    }
}
