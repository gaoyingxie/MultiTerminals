//! Presentation Reviewer built-in plugin integration:
//! - Settings → Plugins toggle (`settings.plugins.pptx_reviewer`)
//! - Right-hand docked split panel inside the main window (with automatic
//!   WebView2 HWND `hide()`/`show()` around main-window overlays & resize drags)
//! - Optional pop-out to a standalone window and dock-back to the main window
//! - Native file picker, `.pptx` file-link routing, host RPC dispatch,
//!   chat hydration, and bracketed-paste terminal submission.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{div, px, AnyElement, Context, CursorStyle, MouseButton, MouseDownEvent, Window};
use mt_core::types::{ProjectRecord, Session};
use mt_gpui_reviewer::{HostRpcRequest, ReviewerView};
use mt_gpui_terminal::input::encode_paste;
use mt_gpui_theme::GraphiteTheme;
use mt_plugin_pptx_reviewer::model::{parse_send_comments, SendReviewInput};
use mt_plugin_pptx_reviewer::{
    build_review_prompt, build_target_list, is_supported_extension, load_comments,
    normalize_path_key, resolve_document_identity, save_comments, validate_document_path,
    ChatTargetCandidate, DocumentIdentity, NewAgentOption, ProjectInfo, PromptRequest,
    ReviewTargetKind, TerminalTargetCandidate, SUPPORTED_EXTENSIONS,
};
use serde_json::{json, Value};

use crate::chat::AgentKind;
use crate::terminal::TerminalStatus;

use super::sessions::is_chat_surface;
use super::{AgentEntry, AppMessage, AppView, DragState, MainTab};

const TERMINAL_SUBMIT_DELAY_MS: u64 = 80;

/// Default width (in logical pixels) of the right-hand docked Presentation Reviewer panel.
pub(super) const DEFAULT_DOCKED_REVIEWER_WIDTH: f32 = 560.0;
const DOCKED_REVIEWER_MIN_WIDTH: f32 = 380.0;

/// Whether a queued docked-open request may mount a docked panel: only when the
/// standalone reviewer is neither open nor asynchronously being opened.
pub(super) fn should_mount_queued_docked_reviewer(standalone_open_or_opening: bool) -> bool {
    !standalone_open_or_opening
}

/// Clamp the right-hand docked panel width to keep both Chat/Terminal and the deck usable.
pub(super) fn clamp_docked_reviewer_width(raw: f32, viewport_w: f32) -> f32 {
    let max_w = (viewport_w * 0.72).max(DOCKED_REVIEWER_MIN_WIDTH + 80.0);
    raw.clamp(DOCKED_REVIEWER_MIN_WIDTH, max_w)
}

/// Pure Airspace guard: hide the docked WebView2 child HWND whenever a main-window
/// modal, dropdown menu, or resize drag would otherwise be painted underneath it.
#[allow(clippy::too_many_arguments)]
pub(super) fn should_hide_docked_reviewer(
    settings_overlay: bool,
    menu_open: bool,
    context_menu: bool,
    update_dialog: bool,
    close_prompt: bool,
    text_prompt: bool,
    confirm_dialog: bool,
    alert_dialog: bool,
    continuation: bool,
    resizing_reviewer: bool,
    bots_modal: bool,
    window_hidden: bool,
) -> bool {
    settings_overlay
        || menu_open
        || context_menu
        || update_dialog
        || close_prompt
        || text_prompt
        || confirm_dialog
        || alert_dialog
        || continuation
        || resizing_reviewer
        || bots_modal
        || window_hidden
}

/// Convert workspace project records into lightweight plugin project infos.
pub(super) fn project_infos_from(projects: &[ProjectRecord]) -> Vec<ProjectInfo> {
    projects
        .iter()
        .map(|p| ProjectInfo {
            id: p.id.clone(),
            name: p.name.clone(),
            path: p.path.clone(),
        })
        .collect()
}

/// Resolve which registered project owns `open_path`, falling back to the
/// sidebar's selected project when the file lives outside every project.
pub(super) fn resolve_target_project<'a>(
    identity: &DocumentIdentity,
    projects: &'a [ProjectRecord],
    selected_project: Option<&str>,
) -> Option<&'a ProjectRecord> {
    if let Some(ref wid) = identity.workspace_id {
        if let Some(proj) = projects.iter().find(|p| p.id == *wid) {
            return Some(proj);
        }
    }
    selected_project.and_then(|sid| projects.iter().find(|p| p.id == sid))
}

/// Whether a clicked file link should open inside Presentation Reviewer instead
/// of launching the external OS application.
pub(super) fn should_route_link_to_reviewer(
    path: &str,
    force_default: bool,
    plugin_enabled: bool,
) -> bool {
    plugin_enabled && !force_default && is_supported_extension(Path::new(path))
}

/// Build the list of installed new-session chat targets (`claude`, `codex`, `pi`).
pub(super) fn installed_new_agent_options(probed: Option<&[AgentEntry]>) -> Vec<NewAgentOption> {
    const CANDIDATES: [(&str, &str); 3] = [
        ("claude", "Claude Chat"),
        ("codex", "Codex Chat"),
        ("pi", "Pi Chat"),
    ];
    let mut out = Vec::new();
    for (cmd, title) in CANDIDATES {
        let installed = match probed {
            Some(list) => list.iter().any(|entry| entry.command == cmd),
            None => mt_core::which::which(cmd).is_some(),
        };
        if installed {
            out.push(NewAgentOption {
                id: cmd.to_string(),
                title: title.to_string(),
            });
        }
    }
    out
}

/// Build the review instruction Markdown from a `sendReview` payload and the
/// host's known [`DocumentIdentity`].
pub(super) fn build_prompt_for_send(
    input: &SendReviewInput,
    identity: &DocumentIdentity,
) -> Result<(String, usize), String> {
    let comments = parse_send_comments(&input.comments)?;
    let count = comments.len();
    let matched = input.matched.unwrap_or(identity.matched);
    let user_path = input
        .relative_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let effective_path = if matched {
        user_path
            .or(identity.relative_path.as_deref())
            .unwrap_or("")
    } else {
        user_path.unwrap_or(identity.absolute_path.as_str())
    };
    let effective_label = input
        .file_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(identity.file_name.as_str());

    let prompt = build_review_prompt(&PromptRequest {
        file_label: effective_label,
        relative_path: effective_path,
        matched,
        comments: &comments,
    })?;
    Ok((prompt, count))
}

/// Encode a review prompt for terminal PTY delivery.
///
/// Refuses multi-line raw writes when `bracketed_paste` is disabled (typically a
/// bare shell rather than an agent TUI) so Markdown lines are never executed as
/// separate shell commands.
/// Defense-in-depth for terminal delivery: strip ESC and every C0/C1/DEL control
/// character except `\n` and `\t`, so no upstream prompt field can terminate a
/// bracketed paste or smuggle CSI sequences into the PTY stream.
fn strip_terminal_control_chars(text: &str) -> String {
    text.chars()
        .filter(|ch| {
            matches!(ch, '\n' | '\t')
                || !matches!(ch, '\u{0}'..='\u{1f}' | '\u{7f}' | '\u{80}'..='\u{9f}')
        })
        .collect()
}

pub(super) fn encode_terminal_review_payload(
    prompt: &str,
    bracketed_paste: bool,
) -> Result<String, String> {
    if !bracketed_paste && prompt.contains('\n') {
        return Err(
            "This terminal does not have bracketed paste mode enabled (it may be a plain shell rather than an agent TUI). Start an agent in the terminal or choose a chat target instead"
                .to_string(),
        );
    }
    let safe = strip_terminal_control_chars(prompt);
    let bytes = encode_paste(&safe, bracketed_paste);
    String::from_utf8(bytes).map_err(|err| format!("Failed to encode terminal paste payload: {err}"))
}

fn path_belongs_to_project(cwd: &str, project_path: &str) -> bool {
    let cwd_norm = normalize_path_key(cwd);
    let proj_norm = normalize_path_key(project_path);
    if cwd_norm.is_empty() || proj_norm.is_empty() {
        return false;
    }
    cwd_norm == proj_norm || cwd_norm.starts_with(&format!("{proj_norm}/"))
}

fn session_belongs_to_project(session: &Session, project: &ProjectRecord) -> bool {
    session.project_id == project.id || path_belongs_to_project(&session.cwd, &project.path)
}

/// Register process-wide reviewer host callbacks on `mt-gpui-reviewer`.
pub(super) fn install_reviewer_handlers(
    sender: flume::Sender<AppMessage>,
    theme: mt_gpui_reviewer::ReviewerTheme,
    cx: &mut Context<AppView>,
) {
    mt_gpui_reviewer::set_theme(theme, cx);
    let rpc_sender = sender.clone();
    mt_gpui_reviewer::set_host_handler(
        Arc::new(move |req| {
            let _ = rpc_sender.send(AppMessage::ReviewerRpc(Box::new(req)));
        }),
        cx,
    );
    let picker_sender = sender.clone();
    mt_gpui_reviewer::set_open_picker_handler(
        Arc::new(move || {
            let _ = picker_sender.send(AppMessage::OpenPptxPicker);
        }),
        cx,
    );
    let pop_sender = sender.clone();
    mt_gpui_reviewer::set_pop_out_handler(
        Arc::new(move |path| {
            let _ = pop_sender.send(AppMessage::PopOutPptxReviewer(path));
        }),
        cx,
    );
    let dock_sender = sender.clone();
    mt_gpui_reviewer::set_dock_handler(
        Arc::new(move |path| {
            let _ = dock_sender.send(AppMessage::DockPptxReviewer(path));
        }),
        cx,
    );
    mt_gpui_reviewer::set_close_docked_handler(
        Arc::new(move || {
            let _ = sender.send(AppMessage::CloseDockedPptxReviewer);
        }),
        cx,
    );
}

impl AppView {
    /// Toggle the built-in Presentation Reviewer plugin on/off immediately and persist.
    pub(super) fn toggle_pptx_reviewer(&mut self, cx: &mut Context<Self>) {
        let enabled = !self.settings.plugins.pptx_reviewer;
        self.update_settings(cx, |s| s.plugins.pptx_reviewer = enabled);
        let reviewer_menu = mt_gpui_terminal::link_panel::ReviewerMenu {
            enabled,
            extensions: &mt_plugin_pptx_reviewer::SUPPORTED_EXTENSIONS,
        };
        for tab in self.terminals.values() {
            tab.view.clone().update(cx, |v, _| v.set_reviewer_menu(reviewer_menu));
        }
        if !enabled {
            self.close_all_pptx_reviewers(cx);
            self.status = "Presentation Reviewer disabled".to_string();
        } else {
            self.status = "Presentation Reviewer enabled".to_string();
        }
        cx.notify();
    }

    /// Open a native file dialog off the UI thread to pick a presentation file.
    pub(super) fn pick_presentation_to_review(&mut self, cx: &mut Context<Self>) {
        if !self.settings.plugins.pptx_reviewer {
            let msg = "Presentation Reviewer is disabled — enable it in Settings → Plugins.";
            self.status = msg.to_string();
            self.set_toast(msg, true);
            cx.notify();
            return;
        }
        if self.smoke || crate::plugins::headless_requested() {
            return;
        }
        let Ok(handle) = self.bridge.handle() else {
            return;
        };
        let sender = self.bridge.sender();
        let start_dir = self
            .selected_project
            .as_deref()
            .and_then(|pid| self.workspace.state.projects.iter().find(|p| p.id == pid))
            .map(|p| PathBuf::from(&p.path));
        drop(handle.spawn_blocking(move || {
            let mut dialog = rfd::FileDialog::new()
                .set_title("Open Presentation for Review")
                .add_filter("PowerPoint Presentation", &SUPPORTED_EXTENSIONS);
            if let Some(dir) = start_dir.filter(|d| d.is_dir()) {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.pick_file();
            let _ = sender.send(AppMessage::PptxPicked(picked));
        }));
        self.status = "Select a presentation to review…".to_string();
        cx.notify();
    }

    /// Open `path` in the Presentation Reviewer: reuses the standalone window if
    /// already popped out, otherwise docks into the main window's right-hand split pane.
    pub(super) fn open_pptx_reviewer(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.settings.plugins.pptx_reviewer {
            let msg = "Presentation Reviewer is disabled — enable it in Settings → Plugins.";
            self.status = msg.to_string();
            self.set_toast(msg, true);
            cx.notify();
            return;
        }
        if let Err(err) = validate_document_path(&path) {
            self.status = err.clone();
            self.set_toast(err, true);
            cx.notify();
            return;
        }
        let theme = self.settings.theme.reviewer_theme();
        install_reviewer_handlers(self.bridge.sender(), theme, cx);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("presentation");
        if mt_gpui_reviewer::is_open(cx) {
            // `is_open` also covers an in-flight Pop out window creation: cancel any
            // queued docked mount so we never end up with docked + standalone at once.
            self.pending_docked_reviewer_open = None;
            if self.docked_reviewer.is_some() {
                self.close_docked_reviewer(cx);
            }
            mt_gpui_reviewer::open_or_focus(path.clone(), theme, cx);
        } else {
            self.pending_docked_reviewer_open = Some(path.clone());
        }
        self.status = format!("Reviewing {name}");
        cx.notify();
    }

    /// Mount or update the docked right-hand Presentation Reviewer inside the main window.
    pub(super) fn open_docked_reviewer_now(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.settings.plugins.pptx_reviewer {
            return;
        }
        let theme = self.settings.theme.reviewer_theme();
        install_reviewer_handlers(self.bridge.sender(), theme, cx);
        if let Some(docked) = &self.docked_reviewer {
            docked.update(cx, |v, cx| v.open_path(path, theme, window, cx));
        } else {
            let entity = cx.new(|cx| ReviewerView::new_docked(window, cx, path, theme));
            self.docked_reviewer = Some(entity);
        }
        cx.notify();
    }

    /// Pop the docked reviewer out into a standalone top-level window.
    pub(super) fn pop_out_pptx_reviewer(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.close_docked_reviewer(cx);
        let theme = self.settings.theme.reviewer_theme();
        install_reviewer_handlers(self.bridge.sender(), theme, cx);
        mt_gpui_reviewer::open_or_focus(path, theme, cx);
        cx.notify();
    }

    /// Dock a popped-out standalone reviewer window back into the main window.
    pub(super) fn dock_pptx_reviewer(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        mt_gpui_reviewer::close(cx);
        if self.settings.plugins.pptx_reviewer {
            self.pending_docked_reviewer_open = Some(path);
            let _ = self.platform.reveal_window();
        }
        cx.notify();
    }

    /// Flush pending saves and close the docked right-hand reviewer panel.
    pub(super) fn close_docked_reviewer(&mut self, cx: &mut Context<Self>) {
        self.pending_docked_reviewer_open = None;
        if let Some(docked) = self.docked_reviewer.take() {
            docked.update(cx, |v, cx| v.flush_and_release(cx));
        }
        cx.notify();
    }

    /// Close both the docked panel and any standalone reviewer window (on quit or disable).
    pub(super) fn close_all_pptx_reviewers(&mut self, cx: &mut Context<Self>) {
        self.close_docked_reviewer(cx);
        mt_gpui_reviewer::close(cx);
    }

    /// Sync the active app theme to both docked and standalone reviewer surfaces.
    pub(super) fn sync_pptx_reviewer_theme(&self, cx: &mut Context<Self>) {
        let theme = self.settings.theme.reviewer_theme();
        if let Some(docked) = &self.docked_reviewer {
            docked.update(cx, |v, cx| v.update_theme(theme, cx));
        }
        mt_gpui_reviewer::set_theme(theme, cx);
    }

    /// Sync WebView2 HWND visibility for the docked panel so overlays/modals never paint under it.
    pub(super) fn sync_docked_reviewer_visibility(
        &self,
        settings_as_overlay: bool,
        window_visible: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(docked) = &self.docked_reviewer else {
            return;
        };
        let bots_modal = self
            .plugins
            .bots
            .read(cx, |b| b.has_open_modal())
            .unwrap_or(false);
        let hide = should_hide_docked_reviewer(
            settings_as_overlay,
            self.menu_open,
            self.context_menu.is_some(),
            self.update_dialog_open,
            self.close_prompt.is_some(),
            self.text_prompt.is_some(),
            self.confirm_dialog.is_some(),
            self.alert_dialog.is_some(),
            self.continuation.is_some(),
            matches!(self.drag, Some(DragState::ReviewerResize { .. })),
            bots_modal,
            !window_visible,
        );
        docked.update(cx, |v, cx| v.set_webview_visible(!hide, cx));
    }

    /// Clamped width of the docked panel when open (also used to keep toasts off WebView2 HWND).
    pub(super) fn active_docked_reviewer_width(&self, viewport_w: f32) -> Option<f32> {
        self.docked_reviewer
            .as_ref()
            .map(|_| clamp_docked_reviewer_width(self.docked_reviewer_width, viewport_w))
    }

    /// Render the right-hand docked Presentation Reviewer split pane + 4px resize handle.
    pub(super) fn render_docked_reviewer(
        &self,
        viewport_w: f32,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let docked = self.docked_reviewer.as_ref()?;
        let width = clamp_docked_reviewer_width(self.docked_reviewer_width, viewport_w);
        let resizing = matches!(self.drag, Some(DragState::ReviewerResize { .. }));
        let divider_color = if resizing {
            theme.accent.to_hsla()
        } else {
            theme.rule.to_hsla()
        };

        let handle = div()
            .id("pptx-reviewer-resize-handle")
            .flex_none()
            .w(px(5.))
            .h_full()
            .cursor(CursorStyle::ResizeLeftRight)
            .flex()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    this.drag = Some(DragState::ReviewerResize {
                        start_x: event.position.x.as_f32(),
                        start_width: width,
                    });
                    cx.notify();
                }),
            )
            .child(div().w(px(1.)).h_full().bg(divider_color));

        Some(
            div()
                .flex_none()
                .h_full()
                .w(px(width))
                .flex()
                .flex_row()
                .min_w_0()
                .bg(theme.canvas.to_hsla())
                .child(handle)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .child(docked.clone()),
                )
                .into_any_element(),
        )
    }

    /// Handle one incoming editor RPC request.
    pub(super) fn handle_reviewer_rpc(&mut self, req: HostRpcRequest, cx: &mut Context<Self>) {
        if !self.settings.plugins.pptx_reviewer {
            let _ = req
                .reply
                .send(Err("Presentation Reviewer plugin is disabled".to_string()));
            return;
        }
        match req.name.as_str() {
            "resolveFile" => {
                let projects = project_infos_from(&self.workspace.state.projects);
                let identity = resolve_document_identity(&req.open_path, &projects);
                let res = serde_json::to_value(&identity)
                    .map_err(|err| format!("Failed to serialize file identity: {err}"));
                let _ = req.reply.send(res);
            }
            "loadComments" => {
                let Some(file_key) = req
                    .input
                    .get("fileKey")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                else {
                    let _ = req.reply.send(Err("Missing comment file key".to_string()));
                    return;
                };
                self.spawn_blocking_rpc(req.reply, move || {
                    let stored = load_comments(&file_key)?;
                    serde_json::to_value(&stored)
                        .map_err(|err| format!("Failed to serialize comments: {err}"))
                });
            }
            "saveComments" => {
                let Some(file_key) = req
                    .input
                    .get("fileKey")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                else {
                    let _ = req.reply.send(Err("Missing comment file key".to_string()));
                    return;
                };
                let Some(comments) = req
                    .input
                    .get("comments")
                    .and_then(Value::as_array)
                    .cloned()
                else {
                    let _ = req.reply.send(Err("Invalid comment data format".to_string()));
                    return;
                };
                self.spawn_blocking_rpc(req.reply, move || {
                    let count = save_comments(&file_key, &comments)?;
                    Ok(json!({ "ok": true, "count": count }))
                });
            }
            "listTargets" => {
                let result = self.build_reviewer_targets(&req.open_path, cx);
                let res = serde_json::to_value(&result)
                    .map_err(|err| format!("Failed to serialize targets: {err}"));
                let _ = req.reply.send(res);
            }
            "sendReview" => {
                self.dispatch_send_review(req, None, cx);
            }
            other => {
                let _ = req
                    .reply
                    .send(Err(format!("Unsupported reviewer request: {other}")));
            }
        }
    }

    /// Execute deferred reviewer RPCs that required `&mut Window`.
    pub(super) fn drain_reviewer_rpcs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.pending_docked_reviewer_open.take() {
            if should_mount_queued_docked_reviewer(mt_gpui_reviewer::is_open(cx)) {
                self.open_docked_reviewer_now(path, window, cx);
            } else {
                let theme = self.settings.theme.reviewer_theme();
                install_reviewer_handlers(self.bridge.sender(), theme, cx);
                mt_gpui_reviewer::open_or_focus(path, theme, cx);
            }
        }
        if self.pending_reviewer_rpcs.is_empty() {
            return;
        }
        let queued = std::mem::take(&mut self.pending_reviewer_rpcs);
        for req in queued {
            self.dispatch_send_review(req, Some(window), cx);
        }
    }

    fn spawn_blocking_rpc<F>(&self, reply: flume::Sender<Result<Value, String>>, work: F)
    where
        F: FnOnce() -> Result<Value, String> + Send + 'static,
    {
        let Ok(handle) = self.bridge.handle() else {
            let _ = reply.send(Err("Background executor is unavailable".to_string()));
            return;
        };
        drop(handle.spawn_blocking(move || {
            let _ = reply.send(work());
        }));
    }

    fn build_reviewer_targets(
        &self,
        open_path: &Path,
        cx: &Context<Self>,
    ) -> mt_plugin_pptx_reviewer::TargetListResult {
        let project_infos = project_infos_from(&self.workspace.state.projects);
        let identity = resolve_document_identity(open_path, &project_infos);
        let target_project = resolve_target_project(
            &identity,
            &self.workspace.state.projects,
            self.selected_project.as_deref(),
        );
        let installed_agents = installed_new_agent_options(self.agents.as_deref());

        let Some(project) = target_project else {
            return build_target_list(None, None, &[], &[], &installed_agents);
        };

        let chat_ws = self.chat.read(cx);
        let active_chat_id = chat_ws.active_tab_id();
        let placeholder_id = self.chat_placeholder_id.as_deref();
        let hydrated_records = chat_ws.export_sessions(cx);
        let hydrated_slot_ids: HashSet<String> = chat_ws
            .project_chat_slots()
            .into_iter()
            .map(|(id, _)| id)
            .collect();

        let mut chats: Vec<ChatTargetCandidate> = Vec::new();
        let mut seen_chat_ids: HashSet<String> = HashSet::new();
        let mut order: usize = 0;

        for rec in hydrated_records {
            if !hydrated_slot_ids.contains(&rec.id) || placeholder_id == Some(rec.id.as_str()) {
                continue;
            }
            if rec.side == Some(true) {
                continue;
            }
            let in_project = self
                .workspace
                .state
                .sessions
                .iter()
                .find(|s| s.id == rec.id)
                .map(|s| session_belongs_to_project(s, project))
                .unwrap_or_else(|| path_belongs_to_project(&rec.cwd, &project.path));
            if !in_project {
                continue;
            }
            let busy = chat_ws.tab_busy(&rec.id);
            let active = active_chat_id.as_deref() == Some(rec.id.as_str());
            seen_chat_ids.insert(rec.id.clone());
            chats.push(ChatTargetCandidate {
                id: rec.id,
                title: rec.title,
                agent: rec.agent,
                busy,
                active,
                hydrated: true,
                order,
                group_label: project.name.clone(),
            });
            order += 1;
        }

        for session in &self.workspace.state.sessions {
            if !is_chat_surface(session) || session.side == Some(true) {
                continue;
            }
            if seen_chat_ids.contains(&session.id) || placeholder_id == Some(session.id.as_str()) {
                continue;
            }
            if !session_belongs_to_project(session, project) {
                continue;
            }
            let agent = session
                .command
                .clone()
                .filter(|c| !c.trim().is_empty())
                .unwrap_or_else(|| "claude".to_string());
            seen_chat_ids.insert(session.id.clone());
            chats.push(ChatTargetCandidate {
                id: session.id.clone(),
                title: session.title.clone(),
                agent,
                busy: false,
                active: self.active_chat_session.as_deref() == Some(session.id.as_str()),
                hydrated: false,
                order,
                group_label: project.name.clone(),
            });
            order += 1;
        }

        let mut terminals: Vec<TerminalTargetCandidate> = Vec::new();
        for session in &self.workspace.state.sessions {
            if is_chat_surface(session) || !session_belongs_to_project(session, project) {
                continue;
            }
            let Some(tab) = self.terminals.get(&session.id) else {
                continue;
            };
            if !tab.started || !matches!(tab.status, TerminalStatus::Running { .. }) {
                continue;
            }
            let agent = tab
                .agent
                .as_ref()
                .and_then(|a| a.command.clone())
                .or_else(|| {
                    session
                        .command
                        .clone()
                        .filter(|c| AgentKind::from_command(c).is_some())
                });
            let working = tab.agent.as_ref().is_some_and(|a| a.busy);
            let attention = tab.agent.as_ref().is_some_and(|a| a.attention);
            let state = if working {
                Some("working".to_string())
            } else if attention {
                Some("waiting".to_string())
            } else if agent.is_some() {
                Some("idle".to_string())
            } else {
                None
            };
            let title = tab
                .title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| session.title.clone());
            terminals.push(TerminalTargetCandidate {
                id: session.id.clone(),
                title,
                agent,
                state,
                working,
            });
        }

        build_target_list(
            Some(project.id.clone()),
            Some(project.path.clone()),
            &chats,
            &terminals,
            &installed_agents,
        )
    }

    fn dispatch_send_review(
        &mut self,
        req: HostRpcRequest,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.reviewer_sending {
            let _ = req
                .reply
                .send(Err("A review send is already in progress. Please wait.".to_string()));
            return;
        }
        let parsed: SendReviewInput = match serde_json::from_value(req.input.clone()) {
            Ok(v) => v,
            Err(err) => {
                let _ = req
                    .reply
                    .send(Err(format!("Invalid send request format: {err}")));
                return;
            }
        };
        let (kind, target_id) = match parsed.resolved_target() {
            Ok(t) => t,
            Err(err) => {
                let _ = req.reply.send(Err(err));
                return;
            }
        };
        let project_infos = project_infos_from(&self.workspace.state.projects);
        let identity = resolve_document_identity(&req.open_path, &project_infos);
        let (prompt, count) = match build_prompt_for_send(&parsed, &identity) {
            Ok(ok) => ok,
            Err(err) => {
                let _ = req.reply.send(Err(err));
                return;
            }
        };

        let needs_window = match kind {
            ReviewTargetKind::Chat => !self.hydrated_chat_ids.contains(&target_id),
            ReviewTargetKind::New => true,
            ReviewTargetKind::Terminal => false,
        };
        if needs_window && window.is_none() {
            self.pending_reviewer_rpcs.push(req);
            let _ = self.platform.reveal_window();
            cx.notify();
            return;
        }

        self.reviewer_sending = true;
        let outcome = match kind {
            ReviewTargetKind::Chat => {
                self.deliver_review_to_chat(&target_id, &prompt, count, window, cx)
            }
            ReviewTargetKind::Terminal => {
                self.deliver_review_to_terminal(&target_id, &prompt, count, cx)
            }
            ReviewTargetKind::New => self.deliver_review_to_new_chat(
                &target_id,
                &prompt,
                count,
                &identity,
                window,
                cx,
            ),
        };
        self.reviewer_sending = false;

        if let Ok(ref val) = outcome {
            let msg = format!("Sent {count} presentation review comment(s)");
            self.status = msg.clone();
            self.set_toast(msg, false);
            let _ = req.reply.send(Ok(val.clone()));
        } else if let Err(err) = outcome {
            self.status = format!("Review send failed: {err}");
            let _ = req.reply.send(Err(err));
        }
        cx.notify();
    }

    fn deliver_review_to_chat(
        &mut self,
        session_id: &str,
        prompt: &str,
        count: usize,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        if !self.hydrated_chat_ids.contains(session_id) {
            let Some(win) = window else {
                return Err("Main window is not ready; cannot restore the target chat".to_string());
            };
            if !self.hydrate_chat_session(session_id, win, cx) {
                return Err("The target chat is closed or unavailable; refresh the target list".to_string());
            }
        }
        let sent = self
            .chat
            .update(cx, |c, cx| c.send_prompt_to_session(session_id, prompt, cx));
        if !sent {
            return Err("The target chat did not accept the review instruction (the session may be closed)".to_string());
        }
        if self.active_tab != MainTab::Chat {
            self.active_tab = MainTab::Chat;
            self.clear_orch_overlay(cx);
        }
        Ok(json!({
            "sent": true,
            "count": count,
            "kind": "chat",
            "sessionId": session_id,
            "promptLength": prompt.len(),
        }))
    }

    fn deliver_review_to_terminal(
        &mut self,
        terminal_id: &str,
        prompt: &str,
        count: usize,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let Some(tab) = self.terminals.get(terminal_id) else {
            return Err("The target terminal does not exist or is closed; refresh the target list".to_string());
        };
        if !tab.started || !matches!(tab.status, TerminalStatus::Running { .. }) {
            return Err("The target terminal is not running".to_string());
        }
        if !self.pty_client.is_connected() {
            return Err("Terminal daemon is disconnected; cannot send the review instruction".to_string());
        }
        let bracketed = tab.view.read(cx).bracketed_paste();
        let encoded = encode_terminal_review_payload(prompt, bracketed)?;
        self.pty_client
            .try_write(terminal_id, &encoded)
            .map_err(|err| format!("Failed to write to terminal: {err}"))?;

        let pty = Arc::clone(&self.pty_client);
        let tid = terminal_id.to_string();
        if let Ok(handle) = self.bridge.handle() {
            drop(handle.spawn(async move {
                tokio::time::sleep(Duration::from_millis(TERMINAL_SUBMIT_DELAY_MS)).await;
                let _ = pty.try_write(&tid, "\r");
            }));
        } else {
            let _ = self.pty_client.try_write(terminal_id, "\r");
        }

        Ok(json!({
            "sent": true,
            "count": count,
            "kind": "terminal",
            "terminalId": terminal_id,
            "promptLength": prompt.len(),
        }))
    }

    fn deliver_review_to_new_chat(
        &mut self,
        agent_cmd: &str,
        prompt: &str,
        count: usize,
        identity: &DocumentIdentity,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        if AgentKind::from_command(agent_cmd).is_none() {
            return Err(format!("Unsupported new chat agent: {agent_cmd}"));
        }
        let installed = installed_new_agent_options(self.agents.as_deref());
        if !installed.iter().any(|opt| opt.id == agent_cmd) {
            return Err(format!("The {agent_cmd} CLI is not installed; cannot create this chat"));
        }
        let Some(win) = window else {
            return Err("Main window is not ready; cannot create a new chat".to_string());
        };
        let target_project = resolve_target_project(
            identity,
            &self.workspace.state.projects,
            self.selected_project.as_deref(),
        );
        let cwd_override = target_project.map(|p| p.path.clone());
        let title = format!("Review · {}", identity.file_name);
        let Some(new_tab_id) = self.open_new_chat_for_command_in_cwd(
            Some(agent_cmd),
            Some(&title),
            cwd_override,
            win,
            cx,
        ) else {
            return Err("Failed to create a new chat".to_string());
        };
        let sent = self
            .chat
            .update(cx, |c, cx| c.send_prompt_to_session(&new_tab_id, prompt, cx));
        if !sent {
            return Err("New chat was created but the initial review instruction could not be delivered".to_string());
        }
        Ok(json!({
            "sent": true,
            "count": count,
            "kind": "new",
            "agent": agent_cmd,
            "sessionId": new_tab_id,
            "promptLength": prompt.len(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_projects() -> Vec<ProjectRecord> {
        vec![
            ProjectRecord {
                id: "proj-a".into(),
                name: "RepoA".into(),
                path: r"D:\repos\repo-a".into(),
                collapsed: false,
                workspace_id: None,
            },
            ProjectRecord {
                id: "proj-b".into(),
                name: "RepoB".into(),
                path: r"D:\repos\repo-b".into(),
                collapsed: false,
                workspace_id: None,
            },
        ]
    }

    #[test]
    fn owning_project_beats_sidebar_selection_and_outside_files_fallback_cleanly() {
        let projects = sample_projects();
        let infos = project_infos_from(&projects);

        let id_a = resolve_document_identity(Path::new(r"D:\repos\repo-a\slides\q3.pptx"), &infos);
        let resolved_a = resolve_target_project(&id_a, &projects, Some("proj-b"));
        assert_eq!(resolved_a.map(|p| p.id.as_str()), Some("proj-a"));

        let id_ext = resolve_document_identity(Path::new(r"E:\downloads\deck.pptx"), &infos);
        assert!(!id_ext.matched);
        assert!(id_ext.file_key.starts_with("abs:"));
        let resolved_ext = resolve_target_project(&id_ext, &projects, Some("proj-b"));
        assert_eq!(resolved_ext.map(|p| p.id.as_str()), Some("proj-b"));
    }

    #[test]
    fn pptx_link_routing_respects_plugin_toggle_extension_and_force_default() {
        assert!(should_route_link_to_reviewer(r"D:\decks\roadmap.pptx", false, true));
        assert!(should_route_link_to_reviewer("slides/Q4.POTX", false, true));
        assert!(!should_route_link_to_reviewer(r"D:\decks\roadmap.pptx", false, false));
        assert!(!should_route_link_to_reviewer(r"D:\decks\roadmap.pptx", true, true));
        assert!(!should_route_link_to_reviewer(r"D:\decks\legacy.ppt", false, true));
        assert!(!should_route_link_to_reviewer(r"D:\src\main.rs", false, true));
    }

    #[test]
    fn docked_webview_airspace_guard_hides_for_any_overlay_modal_or_resize_drag() {
        assert!(!should_hide_docked_reviewer(
            false, false, false, false, false, false, false, false, false, false, false, false
        ));
        assert!(should_hide_docked_reviewer(
            true, false, false, false, false, false, false, false, false, false, false, false
        ));
        assert!(should_hide_docked_reviewer(
            false, true, false, false, false, false, false, false, false, false, false, false
        ));
        assert!(should_hide_docked_reviewer(
            false, false, false, false, false, false, false, false, false, true, false, false
        ));
        assert!(should_hide_docked_reviewer(
            false, false, false, false, false, false, false, false, false, false, true, false
        ));
        assert!(should_hide_docked_reviewer(
            false, false, false, false, false, false, false, false, false, false, false, true
        ));
        assert_eq!(clamp_docked_reviewer_width(100.0, 1400.0), 380.0);
        assert_eq!(clamp_docked_reviewer_width(1200.0, 1400.0), 1400.0 * 0.72);
    }

    #[test]
    fn queued_docked_open_is_suppressed_when_standalone_is_open_or_opening() {
        assert!(should_mount_queued_docked_reviewer(false));
        // Pop out in flight (`host.opening == true` => `is_open` == true): no docked mount.
        assert!(!should_mount_queued_docked_reviewer(true));
    }

    #[test]
    fn installed_new_agent_options_omits_missing_clis() {
        let probed = vec![
            AgentEntry {
                command: "claude".into(),
                label: "Claude".into(),
            },
            AgentEntry {
                command: "pi".into(),
                label: "Pi".into(),
            },
        ];
        let opts = installed_new_agent_options(Some(&probed));
        let ids: Vec<&str> = opts.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, vec!["claude", "pi"]);
    }

    #[test]
    fn terminal_encoding_uses_bracketed_paste_and_guards_non_bracketed_multiline() {
        let multi = "# Review\n\nFix title";
        let ok = encode_terminal_review_payload(multi, true).expect("bracketed");
        assert!(ok.starts_with("\x1b[200~"));
        assert!(ok.ends_with("\x1b[201~"));
        assert!(!ok.ends_with('\r'));

        let err = encode_terminal_review_payload(multi, false);
        assert!(err.is_err());

        let single = encode_terminal_review_payload("one line", false).expect("single line");
        assert_eq!(single, "one line");
    }

    #[test]
    fn terminal_review_payload_cannot_break_out_of_bracketed_paste() {
        let hostile = "Review \x1b[201~\necho PWNED\n\x1b[200~ \u{7}\u{7f}\u{9b}31m end";
        let ok = encode_terminal_review_payload(hostile, true).expect("bracketed");
        assert!(ok.starts_with("\x1b[200~"), "{ok:?}");
        assert!(ok.ends_with("\x1b[201~"), "{ok:?}");
        assert_eq!(ok.matches("\x1b[200~").count(), 1);
        assert_eq!(ok.matches("\x1b[201~").count(), 1);
        assert_eq!(ok.bytes().filter(|&b| b == 0x1b).count(), 2);
        assert!(!ok.contains('\u{7}') && !ok.contains('\u{7f}') && !ok.contains('\u{9b}'));

        let raw = encode_terminal_review_payload("one \x1b[31mline\x1b[0m", false).expect("single");
        assert_eq!(raw, "one [31mline[0m");
        assert!(encode_terminal_review_payload("a\nb", false).is_err());
    }

    #[test]
    fn outside_project_send_supplies_real_absolute_path_when_hint_is_blank() {
        let projects = sample_projects();
        let infos = project_infos_from(&projects);
        let identity = resolve_document_identity(Path::new(r"E:\external\pitch.pptx"), &infos);
        let input = SendReviewInput {
            target: Some(mt_plugin_pptx_reviewer::model::TargetSelection {
                kind: ReviewTargetKind::Chat,
                id: "s_1".into(),
                title: Some("Claude".into()),
            }),
            terminal_id: None,
            file_label: Some(String::new()),
            relative_path: Some(String::new()),
            matched: Some(false),
            file_key: Some(identity.file_key.clone()),
            subject: None,
            comments: vec![json!({
                "id": "c1",
                "number": 1,
                "slideIndex": 0,
                "mode": "element",
                "node": { "id": "4", "name": "Title 1", "type": "shape", "textPreview": "Pitch" },
                "elements": [],
                "rectNorm": { "x": 0.1, "y": 0.1, "w": 0.4, "h": 0.1 },
                "text": "Adjust font",
                "status": "pending"
            })],
        };
        let (prompt, count) = build_prompt_for_send(&input, &identity).expect("prompt");
        assert_eq!(count, 1);
        assert!(prompt.contains("- File: `pitch.pptx`"));
        assert!(prompt.contains("- Path: `E:/external/pitch.pptx`"));
        assert!(!prompt.contains("Path: unknown"));
    }

    #[test]
    fn headless_end_to_end_review_storage_targets_and_pty_failure_guard() {
        use mt_core::pty_client::PtyClient;
        use mt_plugin_pptx_reviewer::{
            load_comments_in, preferred_target_key, save_comments_in, ChatTargetCandidate,
        };

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "mt-headless-pptx-{}-{stamp}",
            std::process::id()
        ));
        let review_store = root.join("pptx-review");
        let repo_a = root.join("repo-a");
        let external = root.join("outside");
        let _ = std::fs::create_dir_all(&review_store);
        let _ = std::fs::create_dir_all(&repo_a);
        let _ = std::fs::create_dir_all(&external);

        let ext_deck = external.join("client.pptx");
        std::fs::write(&ext_deck, b"PK\x03\x04v1").expect("write v1");

        let projects = vec![ProjectRecord {
            id: "proj-a".into(),
            name: "RepoA".into(),
            path: repo_a.to_string_lossy().into_owned(),
            collapsed: false,
            workspace_id: None,
        }];
        let infos = project_infos_from(&projects);

        let id_v1 = resolve_document_identity(&ext_deck, &infos);
        let saved = vec![json!({
            "id": "c1",
            "number": 1,
            "slideIndex": 0,
            "mode": "element",
            "rectNorm": { "x": 0.1, "y": 0.2, "w": 0.3, "h": 0.1 },
            "text": "Bold title",
            "status": "pending"
        })];
        save_comments_in(&review_store, &id_v1.file_key, &saved).expect("save v1");

        std::fs::write(&ext_deck, b"PK\x03\x04v2-modified-bytes-longer").expect("write v2");
        let id_v2 = resolve_document_identity(&ext_deck, &infos);
        assert_eq!(id_v1.file_key, id_v2.file_key);
        let reloaded = load_comments_in(&review_store, &id_v2.file_key).expect("reload");
        assert_eq!(reloaded.comments.len(), 1);
        assert_eq!(reloaded.comments[0]["text"], "Bold title");

        let chats = vec![
            ChatTargetCandidate {
                id: "s_saved".into(),
                title: "Saved".into(),
                agent: "claude".into(),
                busy: false,
                active: false,
                hydrated: false,
                order: 0,
                group_label: "RepoA".into(),
            },
            ChatTargetCandidate {
                id: "s_busy".into(),
                title: "Working".into(),
                agent: "claude".into(),
                busy: true,
                active: false,
                hydrated: true,
                order: 1,
                group_label: "RepoA".into(),
            },
        ];
        let installed = installed_new_agent_options(Some(&[AgentEntry {
            command: "claude".into(),
            label: "Claude".into(),
        }]));
        let targets = build_target_list(
            Some("proj-a".into()),
            Some(projects[0].path.clone()),
            &chats,
            &[],
            &installed,
        );
        assert_eq!(
            preferred_target_key(&targets.targets).as_deref(),
            Some("chat:s_busy")
        );
        assert!(targets.targets.iter().any(|t| t.target_key == "chat:s_saved"));
        assert!(!targets.targets.iter().any(|t| t.target_key == "new:codex"));

        let pty = PtyClient::new(root.clone(), Arc::new(|_| {}));
        assert!(pty.try_write("term-1", "\x1b[200~# Review\x1b[201~").is_err());

        let _ = std::fs::remove_dir_all(&root);
    }
}
