//! Chat sessions, transcripts and takeover.
//!
//! Split out of `lib.rs`; see `service/mod.rs` for the layout.

use crate::*;

/// `(bot_id, worker_id)` pairs whose linked item already reached a terminal
/// status; failed Task threads for these stay tucked in History by default.
fn resolved_item_workers(items: &[BotItem]) -> HashSet<(String, String)> {
    items
        .iter()
        .filter(|item| item.status.is_terminal())
        .flat_map(|item| {
            item.links
                .iter()
                .filter(|link| link.kind == BotItemLinkKind::Worker)
                .map(move |link| (item.bot_id.clone(), link.r#ref.clone()))
        })
        .collect()
}

/// True when a thread is not eligible to become the active tab on its own:
/// archived/cancelled threads, completed/done Task threads, and failed Task
/// threads whose linked item already resolved.
fn hidden_history_thread(
    bot: &BotRecord,
    session: &BotSessionRecord,
    resolved_workers: &HashSet<(String, String)>,
) -> bool {
    if session.archived || session.is_cancelled_task() {
        return true;
    }
    let is_task = session.source == BotSessionSource::Task || session.worker_status.is_some();
    if !is_task {
        return false;
    }
    match session
        .worker_status
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("completed" | "done") => true,
        Some("failed") => session.worker_id.as_deref().is_some_and(|worker_id| {
            resolved_workers.contains(&(bot.id.clone(), worker_id.to_string()))
        }),
        _ => false,
    }
}

/// Pick the session that takes focus when the active thread is closed: the
/// newest thread that is actually shown in the sidebar/tab strip, else Main.
/// Never returns a hidden History-only thread, or closing one tab would make
/// that hidden tab pop back into the strip.
fn fallback_active_session_id(
    bot: &BotRecord,
    resolved_workers: &HashSet<(String, String)>,
) -> Option<String> {
    bot.sessions
        .iter()
        .rev()
        .find(|session| !hidden_history_thread(bot, session, resolved_workers))
        .map(|session| session.id.clone())
        .or_else(|| bot.main_session_id_resolved().map(str::to_string))
}

impl BotsService {
    pub fn session_create(
        &self,
        bot_id: &str,
        title: Option<String>,
        agent: Option<BotAgent>,
    ) -> Result<BotSessionRecord, String> {
        self.session_create_in_dir(bot_id, title, agent, None)
    }

    /// Create a chat thread pinned to an explicit working directory (used by
    /// "Continue in a new session" so the new thread stays in the source
    /// thread's directory instead of falling back to the bot home).
    pub fn session_create_in_dir(
        &self,
        bot_id: &str,
        title: Option<String>,
        agent: Option<BotAgent>,
        cwd: Option<String>,
    ) -> Result<BotSessionRecord, String> {
        let now = now_ms();
        let session = {
            let mut inner = self.inner.lock_or_recover();
            let bot = inner
                .bots
                .iter_mut()
                .find(|b| b.id == bot_id)
                .ok_or_else(|| format!("bot not found: {bot_id}"))?;

            // A thread is pinned to one agent from the moment it is created:
            // the bot's agent is only the default, so switching the bot later
            // (or picking a different CLI for this one chat) leaves older
            // threads on the agent whose transcript they actually hold.
            let agent = agent.unwrap_or(bot.agent);
            let sess_id = mt_host::mint_id("bsess");
            let named_title = title
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty());
            let resolved_title = named_title
                .clone()
                .unwrap_or_else(|| format!("Thread {}", bot.sessions.len() + 1));
            let cwd = cwd
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty());

            let record = BotSessionRecord {
                id: sess_id.clone(),
                bot_id: bot.id.clone(),
                title: resolved_title,
                title_auto: named_title.map(|_| false),
                agent,
                session_id: sess_id.clone(),
                created_at: now,
                updated_at: now,
                source: BotSessionSource::Chat,
                automation_id: None,
                archived: false,
                worker_id: None,
                worker_status: None,
                parent_session_id: None,
                worktree_path: None,
                cwd,
                extra: serde_json::Map::new(),
            };
            bot.sessions.push(record.clone());
            bot.active_session_id = Some(sess_id);
            bot.updated_at = now;

            self.persist_registry_locked(&inner)?;
            record
        };

        self.emit_changed("session_created");
        Ok(session)
    }

    pub fn session_select(&self, bot_id: &str, session_id: &str) -> Result<BotRecord, String> {
        let (updated, changed) = {
            let mut inner = self.inner.lock_or_recover();
            let bot = inner
                .bots
                .iter_mut()
                .find(|b| b.id == bot_id)
                .ok_or_else(|| format!("bot not found: {bot_id}"))?;

            let found = bot
                .sessions
                .iter()
                .find(|s| s.id == session_id || s.session_id == session_id)
                .map(|s| s.id.clone())
                .ok_or_else(|| format!("session not found on bot {bot_id}: {session_id}"))?;

            if bot.active_session_id.as_deref() == Some(found.as_str()) {
                (bot.clone(), false)
            } else {
                bot.active_session_id = Some(found);
                let cloned = bot.clone();
                self.persist_registry_locked(&inner)?;
                (cloned, true)
            }
        };

        if changed {
            self.emit_changed("session_selected");
        }
        Ok(updated)
    }

    pub fn session_update_conversation(
        &self,
        bot_id: &str,
        session_id: &str,
        conversation_id: &str,
    ) -> Result<BotRecord, String> {
        let trimmed = conversation_id.trim();
        if trimmed.is_empty() {
            return Err("conversationId must not be empty".to_string());
        }
        let now = now_ms();
        let (updated, changed) = {
            let mut inner = self.inner.lock_or_recover();
            let bot = inner
                .bots
                .iter_mut()
                .find(|b| b.id == bot_id)
                .ok_or_else(|| format!("bot not found: {bot_id}"))?;
            let sess = bot
                .sessions
                .iter_mut()
                .find(|s| s.id == session_id || s.session_id == session_id)
                .ok_or_else(|| format!("session not found on bot {bot_id}: {session_id}"))?;
            if sess.session_id == trimmed {
                (bot.clone(), false)
            } else {
                sess.session_id = trimmed.to_string();
                sess.updated_at = now;
                bot.updated_at = now;
                let cloned = bot.clone();
                self.persist_registry_locked(&inner)?;
                (cloned, true)
            }
        };
        if changed {
            self.emit_changed("session_updated");
        }
        Ok(updated)
    }

    /// Persist a thread title.
    ///
    /// `auto` marks the title as the agent's own (Claude generates one, Codex names
    /// its thread, pi names the session, else the first prompt seeds it). An agent
    /// title never replaces one the owner, an automation or an import gave
    /// explicitly; `auto: false` is that explicit rename and always wins.
    ///
    /// Naming a thread is not activity: `updated_at` stays put so the sidebar's
    /// newest-first order does not jump while a turn is finishing.
    pub fn session_update_title(
        &self,
        bot_id: &str,
        session_id: &str,
        title: &str,
        auto: bool,
    ) -> Result<BotRecord, String> {
        let trimmed: String = title.trim().chars().take(120).collect();
        if trimmed.is_empty() {
            return Err("title must not be empty".to_string());
        }
        let next_auto = Some(auto);
        let (updated, changed) = {
            let mut inner = self.inner.lock_or_recover();
            let bot = inner
                .bots
                .iter_mut()
                .find(|b| b.id == bot_id)
                .ok_or_else(|| format!("bot not found: {bot_id}"))?;
            let is_main = bot.is_main_session(session_id);
            let sess = bot
                .sessions
                .iter_mut()
                .find(|s| s.id == session_id || s.session_id == session_id)
                .ok_or_else(|| format!("session not found on bot {bot_id}: {session_id}"))?;
            if is_main && !trimmed.eq_ignore_ascii_case("main") {
                if auto {
                    (bot.clone(), false)
                } else {
                    return Err("Main thread title is fixed to \"Main\"".to_string());
                }
            } else if (auto && (is_main || sess.title_auto == Some(false)))
                || (sess.title == trimmed && sess.title_auto == next_auto)
            {
                (bot.clone(), false)
            } else {
                sess.title = if is_main { "Main".to_string() } else { trimmed };
                sess.title_auto = if is_main { Some(false) } else { next_auto };
                let cloned = bot.clone();
                self.persist_registry_locked(&inner)?;
                (cloned, true)
            }
        };
        if changed {
            self.emit_changed("session_title_updated");
        }
        Ok(updated)
    }

    pub fn session_delete(&self, bot_id: &str, session_id: &str) -> Result<BotRecord, String> {
        let now = now_ms();
        let (updated, reason) = {
            let mut inner = self.inner.lock_or_recover();
            let resolved_workers = resolved_item_workers(&inner.items);
            let bot = inner
                .bots
                .iter_mut()
                .find(|b| b.id == bot_id)
                .ok_or_else(|| format!("bot not found: {bot_id}"))?;

            if bot.is_main_session(session_id) {
                return Err(
                    "Main thread cannot be closed; use Reset Main to start a fresh Main context"
                        .to_string(),
                );
            }

            let idx = bot
                .sessions
                .iter()
                .position(|s| s.id == session_id || s.session_id == session_id)
                .ok_or_else(|| format!("session not found on bot {bot_id}: {session_id}"))?;

            let is_active_task =
                bot.sessions[idx].source == BotSessionSource::Task && !bot.sessions[idx].archived;

            let (closed_id, closed_conv_id, reason) = if is_active_task {
                let sess = &mut bot.sessions[idx];
                sess.archived = true;
                sess.updated_at = now;
                (
                    sess.id.clone(),
                    sess.session_id.clone(),
                    "session_archived",
                )
            } else {
                let removed = bot.sessions.remove(idx);
                (removed.id, removed.session_id, "session_deleted")
            };

            if bot.active_session_id.as_deref() == Some(closed_id.as_str())
                || bot.active_session_id.as_deref() == Some(closed_conv_id.as_str())
            {
                bot.active_session_id = fallback_active_session_id(bot, &resolved_workers);
            }
            bot.updated_at = now;
            let cloned = bot.clone();
            self.persist_registry_locked(&inner)?;
            // Queued deliveries are deliberately NOT dropped with the thread:
            // that silently discarded a queued owner answer. The recovery sweep
            // re-homes any delivery whose session no longer exists
            // (`recovery.rs::rehome_orphaned_deliveries`) on the next tick, or at
            // boot, and drains it once the surviving thread is idle.
            let runtime_dirty = inner.usage_limits.clear_stop(&closed_conv_id).is_some();
            if runtime_dirty {
                let _ = self.persist_runtime_state_locked(&inner);
            }
            (cloned, reason)
        };

        self.emit_changed(reason);
        Ok(updated)
    }

    /// Close a non-Main thread on behalf of `mt-bot thread close --id <thread_id>`.
    ///
    /// Strictly enforces Main thread protection, removes normal Chat/Automation and
    /// finished/abandoned Task threads directly from `bot.sessions`, and preserves
    /// the archive-without-killing-live-worker rule for running Task threads.
    pub fn session_close_from_cli(
        &self,
        bot_id: &str,
        session_id: &str,
    ) -> Result<(BotRecord, String, &'static str), (u16, String)> {
        let target = session_id.trim();
        if target.is_empty() {
            return Err((400, "thread id must not be empty".to_string()));
        }
        let now = now_ms();
        let (updated, closed_id, action, reason) = {
            let mut inner = self.inner.lock_or_recover();
            let resolved_workers = resolved_item_workers(&inner.items);
            let bot = inner
                .bots
                .iter_mut()
                .find(|b| b.id == bot_id)
                .ok_or_else(|| (404, format!("bot not found: {bot_id}")))?;

            if bot.is_main_session(target) {
                return Err((
                    403,
                    "Main thread cannot be closed; use Reset Main to start a fresh Main context"
                        .to_string(),
                ));
            }

            let idx = bot
                .sessions
                .iter()
                .position(|s| {
                    s.id == target
                        || s.session_id == target
                        || (s.source == BotSessionSource::Task
                            && s.worker_id.as_deref() == Some(target))
                })
                .ok_or_else(|| (404, format!("session not found on bot {bot_id}: {target}")))?;

            if bot.is_main_session(&bot.sessions[idx].id)
                || bot.is_main_session(&bot.sessions[idx].session_id)
            {
                return Err((
                    403,
                    "Main thread cannot be closed; use Reset Main to start a fresh Main context"
                        .to_string(),
                ));
            }

            let is_live_task = bot.sessions[idx].source == BotSessionSource::Task
                && bot.sessions[idx]
                    .worker_status
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|st| {
                        st.eq_ignore_ascii_case("running")
                            || st.eq_ignore_ascii_case("waiting_answer")
                    });

            if is_live_task && bot.sessions[idx].archived {
                let wid_hint = bot.sessions[idx]
                    .worker_id
                    .as_deref()
                    .unwrap_or("<worker_id>");
                return Err((
                    409,
                    format!(
                        "Task thread's worker is still running; stop it first with `mt-orch stop --worker {wid_hint}`"
                    ),
                ));
            }

            let (closed_id, closed_conv_id, action, reason) = if is_live_task {
                let sess = &mut bot.sessions[idx];
                sess.archived = true;
                sess.updated_at = now;
                (
                    sess.id.clone(),
                    sess.session_id.clone(),
                    "archived",
                    "session_archived",
                )
            } else {
                let removed = bot.sessions.remove(idx);
                (
                    removed.id,
                    removed.session_id,
                    "deleted",
                    "session_deleted",
                )
            };

            if bot.active_session_id.as_deref() == Some(closed_id.as_str())
                || bot.active_session_id.as_deref() == Some(closed_conv_id.as_str())
            {
                bot.active_session_id = fallback_active_session_id(bot, &resolved_workers);
            }
            bot.updated_at = now;
            let cloned = bot.clone();
            self.persist_registry_locked(&inner)
                .map_err(|e| (500, e))?;
            let runtime_dirty = inner.usage_limits.clear_stop(&closed_conv_id).is_some();
            if runtime_dirty {
                let _ = self.persist_runtime_state_locked(&inner);
            }
            (cloned, closed_id, action, reason)
        };

        self.emit_changed(reason);
        Ok((updated, closed_id, action))
    }

    /// Archive the current Main Coordinator thread and rotate in a fresh Main thread
    /// that carries over any queued deliveries and reloads `SOUL.md` / `MEMORY.md` on its next turn.
    pub fn session_reset_main(&self, bot_id: &str) -> Result<BotSessionRecord, String> {
        let now = now_ms();
        let new_session = {
            let mut inner = self.inner.lock_or_recover();
            let bot = inner
                .bots
                .iter_mut()
                .find(|b| b.id == bot_id)
                .ok_or_else(|| format!("bot not found: {bot_id}"))?;

            let old_main_ids: Option<(String, String)> = bot
                .main_session()
                .map(|s| (s.id.clone(), s.session_id.clone()));

            let active_valid = bot.active_session_id.as_deref().is_some_and(|aid| bot.sessions.iter().any(|s| !s.archived && (s.id == aid || s.session_id == aid)));
            let was_active = !active_valid || old_main_ids.as_ref().is_some_and(|(oid, oconv)| bot.active_session_id.as_deref().is_some_and(|aid| aid == oid || aid == oconv));
            if let Some((ref oid, _)) = old_main_ids {
                if let Some(old_main) = bot.sessions.iter_mut().find(|s| s.id == *oid) {
                    old_main.archived = true;
                    old_main.updated_at = now;
                    let title = old_main.title.trim();
                    if title.is_empty() || title.eq_ignore_ascii_case("main") { old_main.title = "Main (archived)".to_string(); old_main.title_auto = Some(false); }
                }
            }

            let new_id = mt_host::mint_id("bsess");
            let record = BotSessionRecord {
                id: new_id.clone(),
                bot_id: bot.id.clone(),
                title: "Main".to_string(),
                agent: bot.agent,
                session_id: new_id.clone(),
                created_at: now,
                updated_at: now,
                source: BotSessionSource::Chat,
                title_auto: Some(false),
                automation_id: None,
                archived: false,
                worker_id: None,
                worker_status: None,
                parent_session_id: None,
                worktree_path: None,
                cwd: None,
                extra: serde_json::Map::new(),
            };
            bot.sessions.insert(0, record.clone());
            bot.main_session_id = Some(new_id.clone());
            if was_active {
                bot.active_session_id = Some(new_id.clone());
            }
            bot.updated_at = now;

            self.persist_registry_locked(&inner)?;

            let mut runtime_dirty = false;
            if let Some((ref oid, ref oconv)) = old_main_ids {
                let moved = inner.delivery_queue.reassign_session(
                    bot_id,
                    &[oid.as_str(), oconv.as_str()],
                    &new_id,
                );
                if moved > 0 {
                    runtime_dirty = true;
                }
                if inner.usage_limits.clear_stop(oid).is_some()
                    || inner.usage_limits.clear_stop(oconv).is_some()
                {
                    runtime_dirty = true;
                }
            }
            if runtime_dirty {
                let _ = self.persist_runtime_state_locked(&inner);
            }
            record
        };

        self.emit_changed("main_session_reset");
        Ok(new_session)
    }

    /// List threads for a bot (active top-bar threads by default, or all including archived).
    pub fn session_list(
        &self,
        bot_id: &str,
        include_archived: bool,
    ) -> Result<(Option<String>, Option<String>, Vec<BotSessionRecord>), String> {
        let inner = self.inner.lock_or_recover();
        let bot = inner
            .bots
            .iter()
            .find(|b| b.id == bot_id)
            .ok_or_else(|| format!("bot not found: {bot_id}"))?;
        let main_id = bot.main_session_id_resolved().map(str::to_string);
        let active_id = bot.active_session_id.clone();
        let threads = bot
            .sessions
            .iter()
            .filter(|s| include_archived || !s.archived)
            .cloned()
            .collect();
        Ok((main_id, active_id, threads))
    }

    /// Upsert a background Task Thread tab mirrored from an orchestrated worker.
    /// Deliberately keeps `active_session_id` unchanged so Main stays focused while dispatching.
    /// Cancelled/stopped workers remove their Task thread instead of keeping a stale tab.
    pub fn sync_worker_session(
        &self,
        bot_id: &str,
        sync: &mt_host::host_spi::BotWorkerSessionSync,
    ) {
        let now = now_ms();
        let status = sync.status.trim();
        let cancelled = status.eq_ignore_ascii_case("cancelled")
            || status.eq_ignore_ascii_case("canceled")
            || status.eq_ignore_ascii_case("stopped");
        let changed = {
            let mut inner = self.inner.lock_or_recover();
            let resolved_workers = resolved_item_workers(&inner.items);
            let Some(bot) = inner.bots.iter_mut().find(|b| b.id == bot_id) else {
                return;
            };
            let matches_worker = |s: &BotSessionRecord| {
                s.source == BotSessionSource::Task
                    && (s.worker_id.as_deref() == Some(sync.worker_id.as_str())
                        || s.id == sync.tab_id
                        || (!sync.session_id.trim().is_empty() && s.session_id == sync.session_id))
            };
            let existing_idx = bot.sessions.iter().position(matches_worker);

            if cancelled {
                if existing_idx.is_none() {
                    return;
                }
                let mut removed_ids = Vec::new();
                let mut removed_convs = Vec::new();
                bot.sessions.retain(|s| {
                    if matches_worker(s) {
                        removed_ids.push(s.id.clone());
                        removed_convs.push(s.session_id.clone());
                        false
                    } else {
                        true
                    }
                });
                let active_was_removed = bot.active_session_id.as_deref().is_some_and(|aid| {
                    removed_ids.iter().any(|id| id == aid)
                        || removed_convs.iter().any(|cid| cid == aid)
                });
                if active_was_removed {
                    bot.active_session_id = fallback_active_session_id(bot, &resolved_workers);
                }
                bot.updated_at = now;
                let _ = self.persist_registry_locked(&inner);
                let mut runtime_dirty = false;
                for conv in removed_convs {
                    if inner.usage_limits.clear_stop(&conv).is_some() {
                        runtime_dirty = true;
                    }
                }
                if runtime_dirty {
                    let _ = self.persist_runtime_state_locked(&inner);
                }
                true
            } else {
                let agent = match sync.agent.trim().to_ascii_lowercase().as_str() {
                    "claude" => BotAgent::Claude,
                    "codex" => BotAgent::Codex,
                    "pi" => BotAgent::Pi,
                    _ => bot.agent,
                };
                let clean_title = sync.title.trim();
                let resolved_title = if clean_title.is_empty() {
                    format!("Task {}", sync.worker_id)
                } else {
                    clean_title.chars().take(120).collect()
                };
                let resolved_session_id = if sync.session_id.trim().is_empty() {
                    sync.tab_id.clone()
                } else {
                    sync.session_id.clone()
                };

                if let Some(existing) = existing_idx.map(|idx| &mut bot.sessions[idx]) {
                    let mut dirty = false;
                    let was_finished = matches!(
                        existing.worker_status.as_deref(),
                        Some("completed" | "done" | "failed" | "interrupted")
                    );
                    if existing.worker_id.as_deref() != Some(sync.worker_id.as_str()) {
                        existing.worker_id = Some(sync.worker_id.clone());
                        dirty = true;
                    }
                    if existing.worker_status.as_deref() != Some(status) {
                        existing.worker_status = Some(status.to_string());
                        dirty = true;
                    }
                    if !sync.session_id.trim().is_empty() && existing.session_id != sync.session_id
                    {
                        existing.session_id = sync.session_id.clone();
                        dirty = true;
                    }
                    if existing.worktree_path != sync.worktree_path {
                        existing.worktree_path = sync.worktree_path.clone();
                        dirty = true;
                    }
                    if !sync.cwd.trim().is_empty()
                        && existing.cwd.as_deref() != Some(sync.cwd.as_str())
                    {
                        existing.cwd = Some(sync.cwd.clone());
                        dirty = true;
                    }
                    // If a closed/archived task worker is resumed after finishing
                    // (e.g. completed -> running), bring its tab back into the top
                    // bar so the user can monitor it. Running/waiting updates for a
                    // worker whose thread the user closed must not revive it.
                    if existing.archived && status == "running" && was_finished {
                        existing.archived = false;
                        dirty = true;
                    }
                    if dirty {
                        existing.updated_at = now;
                        bot.updated_at = now;
                        let _ = self.persist_registry_locked(&inner);
                    }
                    dirty
                } else {
                    bot.sessions.push(BotSessionRecord {
                        id: sync.tab_id.clone(),
                        bot_id: bot.id.clone(),
                        title: resolved_title,
                        agent,
                        session_id: resolved_session_id,
                        created_at: now,
                        updated_at: now,
                        source: BotSessionSource::Task,
                        title_auto: Some(false),
                        automation_id: None,
                        archived: false,
                        worker_id: Some(sync.worker_id.clone()),
                        worker_status: Some(status.to_string()),
                        parent_session_id: if sync.parent_session_id.trim().is_empty() {
                            None
                        } else {
                            Some(sync.parent_session_id.clone())
                        },
                        worktree_path: sync.worktree_path.clone(),
                        cwd: if sync.cwd.trim().is_empty() {
                            None
                        } else {
                            Some(sync.cwd.clone())
                        },
                        extra: serde_json::Map::new(),
                    });
                    bot.updated_at = now;
                    let _ = self.persist_registry_locked(&inner);
                    true
                }
            }
        };

        if changed {
            self.emit_changed("task_session_synced");
        }
    }

    // --------------------------------------------------------- Phase 2: Transcript & Continue in Chat

    pub fn read_run_transcript(
        &self,
        bot_id: &str,
        run_id: &str,
        offset: usize,
        limit: usize,
    ) -> Result<transcript::BotRunTranscriptPage, String> {
        let home = self.bot_home_path(bot_id)?;
        transcript::read_transcript(&home, run_id, offset, limit)
    }

    pub fn continue_run_in_chat(
        &self,
        bot_id: &str,
        run_id: &str,
        prompt: Option<String>,
    ) -> Result<BotRunContinueInChatResult, String> {
        let (bot, run, auto_title) = {
            let inner = self.inner.lock_or_recover();
            let bot = inner
                .bots
                .iter()
                .find(|b| b.id == bot_id)
                .cloned()
                .ok_or_else(|| format!("bot not found: {bot_id}"))?;
            let run = inner
                .runs
                .iter()
                .find(|r| r.id == run_id && r.bot_id == bot_id)
                .cloned()
                .ok_or_else(|| format!("run not found on bot {bot_id}: {run_id}"))?;
            let title = inner
                .automations
                .iter()
                .find(|a| a.id == run.automation_id)
                .map(|a| a.title.clone())
                .unwrap_or_else(|| {
                    if run.kind.as_deref() == Some("look_around") {
                        "Look around".to_string()
                    } else {
                        run.automation_id.clone()
                    }
                });
            (bot, run, title)
        };

        let mut context_lines = Vec::new();
        context_lines.push(format!(
            "Continuing from previous run `{}` ({}, status: {:?}).",
            run.id, auto_title, run.status
        ));
        if let Some(ref summary) = run.summary {
            if !summary.trim().is_empty() {
                context_lines.push(format!("Summary:\n{}", summary.trim()));
            }
        }
        if let Some(ref err) = run.error {
            if !err.trim().is_empty() {
                context_lines.push(format!("Error:\n{}", err.trim()));
            }
        }
        let home = Path::new(&bot.home_path);
        if transcript::has_transcript(home, run_id) {
            if let Ok(page) = transcript::read_transcript(home, run_id, 0, 60) {
                let mut excerpts = Vec::new();
                for line in page.lines {
                    match line {
                        transcript::BotRunTranscriptLine::ToolCall { tool, input, .. } => {
                            let inp: String = input
                                .as_deref()
                                .unwrap_or("")
                                .chars()
                                .take(160)
                                .collect();
                            excerpts.push(format!("- [tool] {tool} {inp}"));
                        }
                        transcript::BotRunTranscriptLine::PolicyDenied { tool, reason, .. } => {
                            excerpts.push(format!("- [policy_denied] {tool}: {reason}"));
                        }
                        transcript::BotRunTranscriptLine::Assistant { text, .. } => {
                            let preview: String = text.trim().chars().take(400).collect();
                            if !preview.is_empty() {
                                excerpts.push(format!("- [assistant] {preview}"));
                            }
                        }
                        transcript::BotRunTranscriptLine::Error { message, .. } => {
                            excerpts.push(format!("- [error] {message}"));
                        }
                        _ => {}
                    }
                }
                if !excerpts.is_empty() {
                    context_lines.push(format!("Transcript excerpt:\n{}", excerpts.join("\n")));
                }
            }
        } else if !run.activity.is_empty() {
            context_lines.push(format!("Activity:\n- {}", run.activity.join("\n- ")));
        }

        let user_followup = prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Please continue from this run and propose concrete next steps.");
        let initial_prompt = format!(
            "{}\n\nFollow-up instruction:\n{user_followup}",
            context_lines.join("\n\n")
        );

        let session = self.session_create(
            bot_id,
            Some(format!("Follow-up: {auto_title}")),
            None,
        )?;
        let delivered = self.deliver_or_queue(
            bot_id,
            &session.id,
            BotDeliveryKind::Takeover,
            run.item_id.clone(),
            initial_prompt.clone(),
            false,
        );
        self.emit_wake(BotWakeEvent {
            bot_id: bot_id.to_string(),
            session_id: session.id.clone(),
            item_id: run.item_id.unwrap_or_default(),
            prompt: initial_prompt.clone(),
            delivered,
        });

        Ok(BotRunContinueInChatResult {
            session,
            initial_prompt,
            delivered,
        })
    }

    // --------------------------------------------------------- Phase 3: Takeover

    pub fn takeover(&self, input: BotTakeoverInput) -> Result<BotTakeoverResult, String> {
        let project_path = input.project_path.trim().to_string();
        if project_path.is_empty() {
            return Err("takeover project_path must not be empty".to_string());
        }
        let goal = input.goal.trim().to_string();
        if goal.is_empty() {
            return Err("takeover goal must not be empty".to_string());
        }

        let now = now_ms();
        let create_new = input.create_new_session.unwrap_or(false);
        let (mut bot, linked_changed, existing_session) = {
            let mut inner = self.inner.lock_or_recover();
            let bot = inner
                .bots
                .iter_mut()
                .find(|b| b.id == input.bot_id)
                .ok_or_else(|| format!("bot not found: {}", input.bot_id))?;

            let already_linked = bot
                .linked_projects
                .iter()
                .any(|p| p.path.eq_ignore_ascii_case(&project_path));
            if !already_linked {
                let derived_name = input
                    .project_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .or_else(|| {
                        Path::new(&project_path)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                    })
                    .unwrap_or_else(|| project_path.clone());
                bot.linked_projects.push(types::BotLinkedProject {
                    project_id: mt_host::mint_id("proj"),
                    name: derived_name,
                    path: project_path.clone(),
                });
                bot.updated_at = now;
            }

            let session = if create_new {
                None
            } else {
                bot.active_session_id
                    .as_deref()
                    .and_then(|sid| {
                        bot.sessions
                            .iter()
                            .find(|s| s.id == sid || s.session_id == sid)
                            .cloned()
                    })
                    .or_else(|| bot.sessions.first().cloned())
            };
            let bot_cloned = bot.clone();

            if !already_linked {
                self.persist_registry_locked(&inner)?;
            }

            (bot_cloned, !already_linked, session)
        };

        if linked_changed {
            if let Err(err) =
                skills_mount::sync_bot_skills_with_disabled(
                    Path::new(&bot.home_path),
                    &bot.linked_projects,
                    &bot.disabled_skills,
                )
            {
                log(
                    "bots",
                    "failed to resync skills mount after takeover project link",
                    Some(&format!("{}: {err}", bot.id)),
                );
            }
        }

        let title_first_line = goal
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("Takeover task")
            .trim();
        let short_title: String = {
            let mut s: String = title_first_line.chars().take(72).collect();
            if title_first_line.chars().count() > 72 {
                s.push('…');
            }
            s
        };

        let session = match existing_session {
            Some(sess) => sess,
            None => {
                let sess_title = input
                    .project_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|name| format!("{name}: {short_title}"))
                    .unwrap_or_else(|| short_title.clone());
                let created = self.session_create(&input.bot_id, Some(sess_title), None)?;
                if let Some(refreshed) = self.get_bot(&input.bot_id) {
                    bot = refreshed;
                }
                created
            }
        };

        let mut summary = goal.clone();
        if let Some(tab_id) = input
            .source_tab_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            summary.push_str(&format!("\n\nSource tab: {tab_id}"));
        }

        let mut desc = format!("Project: {project_path}\n\n{summary}");
        if desc.trim().is_empty() {
            desc = goal.clone();
        }
        let item = self.create_item(BotItemCreateInput {
            bot_id: input.bot_id.clone(),
            session_id: Some(session.id.clone()),
            title: short_title,
            description: Some(desc),
            status: Some(BotItemStatus::Working),
            priority: Some(BotItemPriority::Normal),
            question: None,
            artifacts: None,
            kind: Some(BotItemKind::Task),
            attachments: None,
        })?;

        let source_note = input
            .source_tab_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|id| format!("\nSource tab: {id}"))
            .unwrap_or_default();
        let wake_prompt = format!(
            "Worktree takeover handed to you by the owner.\n\nProject: {project_path}{source_note}\nItem ID: {}\n\nGoal:\n{goal}\n\nInspect the workspace, take over execution, and keep item `{}` updated via `mt-bot item update`.",
            item.id, item.id
        );

        let delivered = self.deliver_or_queue(
            &input.bot_id,
            &session.id,
            BotDeliveryKind::Takeover,
            Some(item.id.clone()),
            wake_prompt.clone(),
            false,
        );
        self.emit_wake(BotWakeEvent {
            bot_id: input.bot_id.clone(),
            session_id: session.id.clone(),
            item_id: item.id.clone(),
            prompt: wake_prompt,
            delivered,
        });
        self.emit_changed("bot_takeover");

        Ok(BotTakeoverResult {
            bot,
            item,
            session,
            delivered,
        })
    }

    pub(crate) fn register_active_run_session(&self, session_id: &str) {
        if !session_id.is_empty() {
            self.active_run_sessions
                .lock_or_recover()
                .insert(session_id.to_string());
        }
    }

    pub(crate) fn unregister_active_run_session(&self, session_id: &str) {
        if !session_id.is_empty() {
            self.active_run_sessions
                .lock_or_recover()
                .remove(session_id);
        }
    }
}
