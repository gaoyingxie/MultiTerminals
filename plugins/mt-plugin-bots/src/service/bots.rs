//! Bot records, profile files and memory notes.
//!
//! Split out of `lib.rs`; see `service/mod.rs` for the layout.

use crate::*;

impl BotsService {
    pub fn create_bot(&self, input: BotCreateInput) -> Result<BotRecord, String> {
        let name = input.name.trim().to_string();
        if name.is_empty() {
            return Err("bot name cannot be empty".to_string());
        }

        let tmpl = input
            .template_id
            .as_deref()
            .and_then(templates::find_template);

        let role = input
            .role
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .or_else(|| tmpl.as_ref().map(|t| t.role.clone()))
            .unwrap_or_default();

        let avatar = input
            .avatar
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty())
            .or_else(|| tmpl.as_ref().map(|t| t.avatar.clone()))
            .unwrap_or_else(|| derive_avatar(&name));

        let accent_color = input
            .accent_color
            .or_else(|| tmpl.as_ref().map(|t| t.accent_color))
            .unwrap_or(BotAccentColor::Blue);

        let agent = input.agent.unwrap_or(BotAgent::Pi);
        let permission = match input.permission.as_deref() {
            Some(raw) => validate_bot_permission(raw)?,
            None => DEFAULT_PERMISSION.to_string(),
        };
        let effort = match input.effort.as_deref() {
            Some(raw) => validate_bot_effort(agent, raw)?,
            None => None,
        };
        let soul_md = input
            .soul_markdown
            .filter(|s| !s.trim().is_empty())
            .or_else(|| tmpl.as_ref().map(|t| t.soul_markdown.clone()))
            .unwrap_or_else(|| default_soul_markdown(&name, &role));

        let memory_md = input
            .memory_markdown
            .filter(|s| !s.trim().is_empty())
            .or_else(|| tmpl.as_ref().map(|t| t.memory_markdown.clone()))
            .unwrap_or_else(|| default_memory_markdown(&name));

        let now = now_ms();
        let bot_id = mt_host::mint_id("bot");
        let default_sess_id = mt_host::mint_id("bsess");
        let default_session = BotSessionRecord {
            id: default_sess_id.clone(),
            bot_id: bot_id.clone(),
            title: "Main".to_string(),
            agent,
            session_id: default_sess_id.clone(),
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

        let create_suggested = input.create_suggested_automations.unwrap_or(true);

        let bot = {
            let mut inner = self.inner.lock_or_recover();
            let existing_folders: Vec<String> =
                inner.bots.iter().map(|b| b.folder.clone()).collect();
            let folder = store::unique_folder_slug(self.store.bots_dir(), &existing_folders, &name);
            let home_dir = self.store.bots_dir().join(&folder);

            let bot = BotRecord {
                id: bot_id.clone(),
                name,
                folder,
                home_path: home_dir.to_string_lossy().into_owned(),
                role,
                avatar,
                accent_color,
                status: BotStatus::Active,
                agent,
                provider: clean_opt(input.provider),
                model: clean_opt(input.model),
                effort,
                permission,
                linked_projects: input.linked_projects.unwrap_or_default(),
                sessions: vec![default_session],
                active_session_id: Some(default_sess_id.clone()),
                main_session_id: Some(default_sess_id),
                auto_resume_on_limit: input.auto_resume_on_limit.unwrap_or(true),
                look_around: look_around::BotLookAroundConfig::default(),
                terminal_session_ids: Vec::new(),
                imported_from: None,
                disabled_skills: Vec::new(),
                created_at: now,
                updated_at: now,
                extra: serde_json::Map::new(),
            };

            store::ensure_bot_home(&home_dir, &bot, &soul_md, &memory_md)?;
            if let Some(ref template) = tmpl {
                if !template.starter_skills.is_empty() {
                    store::write_starter_skills(&home_dir, &template.starter_skills)?;
                }
            }
            inner.bots.push(bot.clone());
            self.persist_registry_locked(&inner)?;

            if create_suggested {
                if let Some(ref template) = tmpl {
                    let mut added_autos = false;
                    for suggested in &template.suggested_automations {
                        let enabled = suggested.default_enabled;
                        let next_run_at = if enabled {
                            compute_next_run(
                                &suggested.schedule_kind,
                                &suggested.schedule_expr,
                                now,
                            )
                            .ok()
                            .flatten()
                        } else {
                            None
                        };
                        inner.automations.push(BotAutomation {
                            id: mt_host::mint_id("auto"),
                            bot_id: bot.id.clone(),
                            title: suggested.title.clone(),
                            prompt: suggested.prompt.clone(),
                            kind: BotAutomationKind::Standard,
                            enabled,
                            schedule_kind: suggested.schedule_kind,
                            schedule_expr: suggested.schedule_expr.clone(),
                            last_run_at: None,
                            next_run_at,
                            last_status: None,
                            last_summary: None,
                            created_at: now,
                            updated_at: now,
                            extra: serde_json::Map::new(),
                        });
                        added_autos = true;
                    }
                    if added_autos {
                        self.persist_automations_locked(&inner)?;
                    }
                }
            }

            bot
        };

        if !bot.linked_projects.is_empty() || Path::new(&bot.home_path).join("skills").is_dir() {
            if let Err(err) = skills_mount::sync_bot_skills_with_disabled(
                Path::new(&bot.home_path),
                &bot.linked_projects,
                &bot.disabled_skills,
            )
            {
                log(
                    "bots",
                    "failed to mount linked-project skills on bot creation",
                    Some(&format!("{}: {err}", bot.id)),
                );
            }
        }
        self.emit_changed("bot_created");
        Ok(bot)
    }

    pub fn update_bot(&self, input: BotUpdateInput) -> Result<BotRecord, String> {
        let now = now_ms();
        let linked_projects_changed = input.linked_projects.is_some();
        let updated = {
            let mut inner = self.inner.lock_or_recover();
            let bot = inner
                .bots
                .iter_mut()
                .find(|b| b.id == input.id)
                .ok_or_else(|| format!("bot not found: {}", input.id))?;

            if let Some(name) = input.name.as_deref() {
                if name.trim().is_empty() {
                    return Err("bot name cannot be empty".to_string());
                }
            }
            let next_agent = input.agent.unwrap_or(bot.agent);
            let next_permission = match input.permission.as_deref() {
                Some(raw) => Some(validate_bot_permission(raw)?),
                None => None,
            };
            let next_effort = if let Some(effort) = input.effort.as_ref() {
                Some(match effort {
                    Some(raw) => validate_bot_effort(next_agent, raw)?,
                    None => None,
                })
            } else if next_agent != bot.agent {
                Some(validate_bot_effort(
                    next_agent,
                    bot.effort.as_deref().unwrap_or(""),
                )?)
            } else {
                None
            };

            if let Some(name) = input.name {
                bot.name = name.trim().to_string();
            }
            if let Some(role) = input.role {
                bot.role = role.trim().to_string();
            }
            if let Some(avatar) = input.avatar {
                let trimmed = avatar.trim();
                if !trimmed.is_empty() {
                    bot.avatar = trimmed.to_string();
                }
            }
            if let Some(accent) = input.accent_color {
                bot.accent_color = accent;
            }
            if let Some(status) = input.status {
                bot.status = status;
            }
            if input.agent.is_some() {
                bot.agent = next_agent;
            }
            if let Some(provider) = input.provider {
                bot.provider = clean_opt(provider);
            }
            if let Some(model) = input.model {
                bot.model = clean_opt(model);
            }
            if let Some(effort) = next_effort {
                bot.effort = effort;
            }
            if let Some(permission) = next_permission {
                bot.permission = permission;
            }
            if let Some(linked) = input.linked_projects {
                bot.linked_projects = linked;
            }
            if let Some(auto_resume) = input.auto_resume_on_limit {
                bot.auto_resume_on_limit = auto_resume;
            }
            bot.updated_at = now;

            let snapshot_bot = bot.clone();
            let _ = store::sync_bot_metadata(&snapshot_bot);
            self.persist_registry_locked(&inner)?;
            snapshot_bot
        };

        if linked_projects_changed {
            if let Err(err) = skills_mount::sync_bot_skills_with_disabled(
                Path::new(&updated.home_path),
                &updated.linked_projects,
                &updated.disabled_skills,
            ) {
                log(
                    "bots",
                    "failed to sync linked-project skills on bot update",
                    Some(&format!("{}: {err}", updated.id)),
                );
            }
        }
        self.emit_changed("bot_updated");
        Ok(updated)
    }

    pub fn delete_bot(&self, bot_id: &str, delete_files: bool) -> Result<(), String> {
        let home_path = {
            let mut inner = self.inner.lock_or_recover();
            let idx = inner
                .bots
                .iter()
                .position(|b| b.id == bot_id)
                .ok_or_else(|| format!("bot not found: {bot_id}"))?;
            let removed = inner.bots.remove(idx);

            let removed_auto_ids: HashSet<String> = inner
                .automations
                .iter()
                .filter(|a| a.bot_id == bot_id)
                .map(|a| a.id.clone())
                .collect();

            inner.items.retain(|i| i.bot_id != bot_id);
            inner.automations.retain(|a| a.bot_id != bot_id);
            inner
                .runs
                .retain(|r| r.bot_id != bot_id && !removed_auto_ids.contains(&r.automation_id));
            let triggers_removed_before = inner.triggers.len();
            inner.triggers.retain(|t| t.bot_id != bot_id);
            let triggers_dirty = inner.triggers.len() != triggers_removed_before;
            inner
                .handoffs
                .retain(|h| h.from_bot_id != bot_id && h.to_bot_id != bot_id);
            inner
                .in_flight
                .retain(|auto_id| !removed_auto_ids.contains(auto_id));
            let runtime_dirty = inner.delivery_queue.remove_for_bot(bot_id) > 0
                || inner.usage_limits.clear_for_bot(bot_id) > 0;


            self.persist_registry_locked(&inner)?;
            self.persist_items_locked(&inner)?;
            self.persist_automations_locked(&inner)?;
            self.persist_handoffs_locked(&inner)?;
            if triggers_dirty {
                self.persist_triggers_locked(&inner)?;
            }
            if runtime_dirty {
                let _ = self.persist_runtime_state_locked(&inner);
            }
            PathBuf::from(removed.home_path)
        };
        let group_sessions_to_abort = self
            .group_extension()
            .map(|ext| ext.on_bot_deleted(bot_id))
            .unwrap_or_default();
        abort_sessions_async(group_sessions_to_abort);

        // Always purge per-bot DPAPI secrets and orphan transcripts on delete.
        if let Err(err) = secrets_dpapi::delete_all_bot_secrets(&self.data_dir, bot_id) {
            log("bots", "failed to delete bot secrets on bot deletion", Some(&err));
        }
        if home_path.is_dir() {
            let _ = transcript::prune_orphan_transcripts(&home_path, &HashSet::new());
        }
        // Always safely unmount linked-project skills (junctions/symlinks/copies) before removing
        // or detaching a bot home so external project repositories can never be traversed on delete.
        let bots_root = self.store.bots_dir();
        if home_path.starts_with(bots_root) && home_path != bots_root {
            if let Err(err) = skills_mount::unmount_bot_skills(&home_path) {
                log(
                    "bots",
                    "failed to unmount linked-project skills on bot deletion",
                    Some(&err),
                );
            }
        }
        if delete_files {
            // Safety guard: only delete directories strictly inside <data_dir>/bots/.
            let bots_root = self.store.bots_dir();
            if home_path.starts_with(bots_root) && home_path != bots_root {
                // On Windows, a recently-terminated child process may release its cwd handle
                // a few milliseconds after exit; retry briefly before logging a non-fatal warning.
                let mut last_err: Option<String> = None;
                for attempt in 0..4 {
                    match store::delete_bot_home(bots_root, &home_path) {
                        Ok(()) => {
                            last_err = None;
                            break;
                        }
                        Err(err) => {
                            last_err = Some(err);
                            if attempt < 3 {
                                std::thread::sleep(std::time::Duration::from_millis(80));
                            }
                        }
                    }
                }
                if let Some(err) = last_err {
                    log(
                        "bots",
                        "deleted bot registry entry, but home dir cleanup was blocked",
                        Some(&err),
                    );
                }
            } else {
                log(
                    "bots",
                    "refused to delete bot home outside bots root",
                    Some(&home_path.display().to_string()),
                );
            }
        }

        self.emit_changed("bot_deleted");
        Ok(())
    }

    pub fn read_profile(&self, bot_id: &str) -> Result<BotProfileFiles, String> {
        let bot = self
            .get_bot(bot_id)
            .ok_or_else(|| format!("bot not found: {bot_id}"))?;
        store::read_profile_files(&bot)
    }

    pub fn write_profile(
        &self,
        bot_id: &str,
        file: &str,
        content: &str,
    ) -> Result<BotProfileFiles, String> {
        let bot = self
            .get_bot(bot_id)
            .ok_or_else(|| format!("bot not found: {bot_id}"))?;
        let profile = store::write_profile_file(&bot, file, content)?;
        self.emit_changed("profile_updated");
        Ok(profile)
    }

    pub fn append_memory(&self, bot_id: &str, text: &str) -> Result<BotProfileFiles, String> {
        let bot = self
            .get_bot(bot_id)
            .ok_or_else(|| format!("bot not found: {bot_id}"))?;
        let profile = store::append_memory(&bot, text)?;
        self.emit_changed("memory_appended");
        Ok(profile)
    }

    pub fn write_memory_note(
        &self,
        bot_id: &str,
        name: &str,
        content: &str,
        append: bool,
    ) -> Result<BotProfileFiles, String> {
        let bot = self
            .get_bot(bot_id)
            .ok_or_else(|| format!("bot not found: {bot_id}"))?;
        let profile = store::write_memory_note(&bot, name, content, append)?;
        self.emit_changed("memory_note_updated");
        Ok(profile)
    }

    pub fn list_memory_history(&self, bot_id: &str) -> Result<Vec<memory_history::MemorySnapshot>, String> {
        if self.get_bot(bot_id).is_none() { return Err(format!("bot not found: {bot_id}")); }
        memory_history::list_memory_history(self.store.bots_dir(), bot_id)
    }

    pub fn undo_memory_snapshot(&self, bot_id: &str, snapshot_id: &str) -> Result<BotMemoryUndoResult, String> {
        let bot = self.get_bot(bot_id).ok_or_else(|| format!("bot not found: {bot_id}"))?;
        let bots_dir = self.store.bots_dir();
        let mut history = memory_history::load_history(bots_dir, bot_id);
        let index = history.snapshots.iter().position(|s| s.id == snapshot_id)
            .ok_or_else(|| format!("memory snapshot not found: {snapshot_id}"))?;
        if history.snapshots[index].undone {
            let profile = store::read_profile_files(&bot)?;
            let memory_history = memory_history::list_memory_history(bots_dir, bot_id)?;
            return Ok(BotMemoryUndoResult {
                bot_id: bot_id.to_string(), snapshot_id: snapshot_id.to_string(), already_undone: true,
                message: "Snapshot already undone — MEMORY.md was left unchanged.".into(),
                profile, memory_history,
            });
        }
        let before = history.snapshots[index].before_content.clone();
        history.snapshots[index].undone = true;
        store::atomic_write(&Path::new(&bot.home_path).join("MEMORY.md"), before.as_bytes())?;
        memory_history::save_history(bots_dir, bot_id, &history)?;
        let profile = store::read_profile_files(&bot)?;
        let memory_history = memory_history::list_memory_history(bots_dir, bot_id)?;
        self.emit_changed("memory_snapshot_undone");
        Ok(BotMemoryUndoResult {
            bot_id: bot_id.to_string(), snapshot_id: snapshot_id.to_string(), already_undone: false,
            message: "Restored MEMORY.md from snapshot.".into(), profile, memory_history,
        })
    }

    pub fn workspace_purposes(&self, bot_id: &str) -> Result<workspaces::Purposes, String> {
        let bot = self
            .get_bot(bot_id)
            .ok_or_else(|| format!("bot not found: {bot_id}"))?;
        Ok(workspaces::read(Path::new(&bot.home_path)))
    }

    /// The single writer for `WORKSPACES.md`: the Profile card passes `owner`,
    /// `mt-bot workspace note` passes `bot`. An empty `text` clears the section.
    pub fn set_workspace_purpose(
        &self,
        bot_id: &str,
        project_id: &str,
        text: &str,
        source: &str,
    ) -> Result<workspaces::Purposes, String> {
        let bot = self
            .get_bot(bot_id)
            .ok_or_else(|| format!("bot not found: {bot_id}"))?;
        let purposes = workspaces::set_purpose(
            Path::new(&bot.home_path),
            project_id,
            text,
            source,
            now_ms(),
        )?;
        self.emit_changed("workspaces_updated");
        Ok(purposes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoopRunner;
    impl AutomationRunner for NoopRunner {
        fn execute(
            &self,
            _req: AutomationExecRequest,
        ) -> Result<AutomationExecResult, String> {
            Ok(AutomationExecResult {
                reply_text: "NO_REPLY".to_string(),
                session_id: None,
                activity: Vec::new(),
                has_transcript: false,
            })
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-svc-{label}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn create_and_update_bot_validate_permission_and_agent_effort() {
        let dir = temp_dir("runtime-validation");
        let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));

        for bad_permission in ["full", "default", "bogus", "   "] {
            let err = svc
                .create_bot(BotCreateInput {
                    name: format!("Bad Permission {bad_permission}"),
                    permission: Some(bad_permission.to_string()),
                    ..Default::default()
                })
                .unwrap_err();
            assert!(
                err.contains("Unsupported permission")
                    || err.contains("Permission mode is required"),
                "err={err}"
            );
        }
        for (agent, effort) in [
            (BotAgent::Codex, "max"),
            (BotAgent::Claude, "off"),
            (BotAgent::Pi, "ultra"),
        ] {
            let err = svc
                .create_bot(BotCreateInput {
                    name: format!("Bad Effort {}", agent.as_str()),
                    agent: Some(agent),
                    effort: Some(effort.to_string()),
                    ..Default::default()
                })
                .unwrap_err();
            assert!(err.contains("Unsupported effort"), "err={err}");
        }

        let bot = svc
            .create_bot(BotCreateInput {
                name: "Claude Max".to_string(),
                agent: Some(BotAgent::Claude),
                effort: Some("max".to_string()),
                permission: Some("plan".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(bot.effort.as_deref(), Some("max"));
        assert_eq!(bot.permission, "plan");

        // Invalid updates are rejected before mutating the stored bot.
        for (permission, effort) in [
            (Some("full".to_string()), None),
            (Some("bogus".to_string()), None),
            (None, Some(Some("ultra".to_string()))),
            (None, Some(Some("off".to_string()))),
        ] {
            assert!(svc
                .update_bot(BotUpdateInput {
                    id: bot.id.clone(),
                    permission,
                    effort,
                    ..Default::default()
                })
                .is_err());
        }
        // Changing agent while keeping a now-unsupported effort is rejected.
        assert!(svc
            .update_bot(BotUpdateInput {
                id: bot.id.clone(),
                agent: Some(BotAgent::Codex),
                ..Default::default()
            })
            .is_err());
        let unchanged = svc.get_bot(&bot.id).unwrap();
        assert_eq!(unchanged.agent, BotAgent::Claude);
        assert_eq!(unchanged.effort.as_deref(), Some("max"));
        assert_eq!(unchanged.permission, "plan");

        // Valid update and clearing effort via null/blank both normalize cleanly.
        let updated = svc
            .update_bot(BotUpdateInput {
                id: bot.id.clone(),
                effort: Some(Some("xhigh".to_string())),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(updated.effort.as_deref(), Some("xhigh"));
        let cleared = svc
            .update_bot(BotUpdateInput {
                id: bot.id.clone(),
                effort: Some(None),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(cleared.effort, None);

        // Old persisted records normalize on load instead of reaching the CLI raw.
        let legacy = svc
            .create_bot(BotCreateInput {
                name: "Legacy Codex".to_string(),
                agent: Some(BotAgent::Codex),
                ..Default::default()
            })
            .unwrap();
        let registry_path = dir.join("bots").join("registry.json");
        let mut json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&registry_path).unwrap()).unwrap();
        for record in json["bots"].as_array_mut().unwrap() {
            if record["id"] == legacy.id {
                record["permission"] = serde_json::Value::String("full".to_string());
                record["effort"] = serde_json::Value::String("max".to_string());
            }
        }
        std::fs::write(&registry_path, serde_json::to_string_pretty(&json).unwrap()).unwrap();
        drop(svc);

        let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
        let loaded = reloaded.get_bot(&legacy.id).unwrap();
        assert_eq!(loaded.permission, "bypassPermissions");
        assert_eq!(loaded.effort, None);
        let listed = reloaded.list_bots();
        let loaded = listed.iter().find(|b| b.id == legacy.id).unwrap();
        assert_eq!(loaded.permission, "bypassPermissions");
        assert_eq!(loaded.effort, None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
