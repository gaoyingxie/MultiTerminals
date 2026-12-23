//! Home files, archives, observability and group turns.

use crate::*;

impl BotsService {
    pub fn home_list(&self, bot_id: &str, rel_path: Option<&str>) -> Result<Vec<home_fs::BotHomeEntry>, String> {
        home_fs::list_dir(&self.bot_home_path(bot_id)?, rel_path)
    }

    pub fn home_read(&self, bot_id: &str, rel_path: &str) -> Result<home_fs::BotHomeFileContent, String> {
        home_fs::read_file(&self.bot_home_path(bot_id)?, rel_path)
    }

    pub fn home_write(&self, bot_id: &str, rel_path: &str, content: &str) -> Result<(), String> {
        home_fs::write_file(&self.bot_home_path(bot_id)?, rel_path, content)?;
        self.emit_changed("bot_home_updated");
        Ok(())
    }

    pub fn home_delete(&self, bot_id: &str, rel_path: &str) -> Result<(), String> {
        home_fs::delete_entry(&self.bot_home_path(bot_id)?, rel_path)?;
        self.emit_changed("bot_home_updated");
        Ok(())
    }

    pub fn execute_group_bot_turn(
        &self, bot: BotRecord, group_id: &str, group_name: &str, operation_id: &str, session_id: &str, prompt: String,
    ) -> Result<String, String> {
        if !self.is_enabled() { return Err("bots plugin is disabled".into()); }
        let now = now_ms();
        let synthetic_automation = BotAutomation {
            id: format!("group:{group_id}:{operation_id}"), bot_id: bot.id.clone(),
            title: format!("Group: {group_name}"), prompt: prompt.clone(),
            kind: BotAutomationKind::Standard, schedule_kind: BotScheduleKind::Once,
            schedule_expr: String::new(), enabled: false, last_run_at: None, next_run_at: None,
            last_status: None, last_summary: None, created_at: now, updated_at: now,
            extra: serde_json::Map::new(),
        };
        let req = scheduler::AutomationExecRequest {
            bot, automation: synthetic_automation, run_id: operation_id.into(),
            run_session_id: session_id.into(),
            execution_policy: mt_host::execution_policy::SessionExecutionPolicy::Full,
            prompt, attempt: 1, max_attempts: 1, progress: None,
        };
        self.register_active_run_session(session_id);
        let result = if self.is_enabled() {
            self.runner.execute(req).map(|res| res.reply_text)
        } else {
            Err("bots plugin is disabled".into())
        };
        self.unregister_active_run_session(session_id);
        result
    }

    pub(crate) fn build_export_source(&self, bot_id: &str) -> Result<archive::BotExportSource, String> {
        let (bot, automations) = {
            let inner = self.inner.lock_or_recover();
            let bot = inner.bots.iter().find(|b| b.id == bot_id).cloned()
                .ok_or_else(|| format!("bot not found: {bot_id}"))?;
            let automations = inner.automations.iter().filter(|a| a.bot_id == bot_id).cloned().collect::<Vec<_>>();
            (bot, automations)
        };
        let home = Path::new(&bot.home_path);
        let tool_candidates: Vec<_> = mcp_tools::load_bot_tools(home).servers.into_iter().map(|srv| {
            archive::ExportToolCandidate {
                name: srv.name,
                transport: match srv.transport {
                    mcp_tools::BotMcpTransport::Http => archive::ExportToolTransport::Http,
                    mcp_tools::BotMcpTransport::Stdio => archive::ExportToolTransport::Stdio,
                },
                url: srv.url, header_names: srv.header_names, headers: Default::default(),
                command: srv.command, args: srv.args, env: Default::default(),
            }
        }).collect();
        archive::collect_export_source_from_home(&bot, home, &automations, &tool_candidates).map_err(|e| e.to_string())
    }

    pub fn archive_scan(&self, bot_id: &str, include_memory: bool) -> Result<BotArchiveScanResult, String> {
        let source = self.build_export_source(bot_id)?;
        let preview = archive::scan_bot_export(&source, &archive::BotExportOptions { include_memory, ..Default::default() })
            .map_err(|e| e.to_string())?;
        Ok(BotArchiveScanResult {
            clean: preview.clean, entry_names: preview.entry_names,
            skipped_stdio_tools: preview.skipped_stdio_tools, findings: preview.findings, manifest: preview.manifest,
        })
    }

    pub fn archive_export(
        &self, bot_id: &str, dest_path: &str, include_memory: bool, setup_note: Option<String>,
    ) -> Result<BotArchiveExportResult, String> {
        let trimmed_dest = dest_path.trim();
        if trimmed_dest.is_empty() { return Err("destination archive path cannot be empty".into()); }
        let source = self.build_export_source(bot_id)?;
        let options = archive::BotExportOptions { include_memory, setup_note: clean_opt(setup_note), ..Default::default() };
        let preview = archive::scan_bot_export(&source, &options).map_err(|e| e.to_string())?;
        if !preview.clean {
            return Ok(BotArchiveExportResult {
                exported: false, dest_path: None, entry_names: preview.entry_names,
                skipped_stdio_tools: preview.skipped_stdio_tools,
                blocked_reason: Some(format!("export blocked: detected {} potential secret(s); redact or deselect affected files before exporting", preview.findings.len())),
                findings: preview.findings, manifest: Some(preview.manifest),
            });
        }
        let exported = archive::export_bot_archive_to_file(&source, &options, Path::new(trimmed_dest)).map_err(|e| e.to_string())?;
        Ok(BotArchiveExportResult {
            exported: true, dest_path: Some(trimmed_dest.into()), entry_names: exported.entry_names,
            skipped_stdio_tools: exported.skipped_stdio_tools, findings: Vec::new(),
            blocked_reason: None, manifest: Some(exported.manifest),
        })
    }

    pub fn archive_inspect(&self, zip_path: &str) -> Result<BotArchiveInspectResult, String> {
        let trimmed = zip_path.trim();
        if trimmed.is_empty() { return Err("archive path cannot be empty".into()); }
        let pkg = archive::import_bot_archive_from_file(Path::new(trimmed)).map_err(|e| e.to_string())?;
        let mut memory_files: Vec<String> = pkg.memory_markdown.is_some().then(|| "MEMORY.md".to_string()).into_iter()
            .chain(pkg.memory_notes.iter().map(|(f, _)| format!("memory/{f}"))).collect();
        let has_memory = !memory_files.is_empty();
        let mut warnings = Vec::new();
        if !pkg.tools_requiring_confirmation.is_empty() {
            warnings.push(format!("Package declares {} HTTP MCP tool(s); review URLs and configure credentials manually after import (stdio commands and secrets are never imported).", pkg.tools_requiring_confirmation.len()));
        }
        if !pkg.schedules.is_empty() {
            warnings.push(format!("All {} imported schedule(s) will start disabled and must be enabled manually.", pkg.schedules.len()));
        }
        if has_memory {
            warnings.push(format!("Package includes {} memory file(s); importing memory is optional.", memory_files.len()));
        }
        let has_skill_scripts = pkg.skills.iter().any(|s| s.files.iter().any(|(rel, _)| {
            let l = rel.to_ascii_lowercase();
            [".mjs", ".js", ".ts", ".py", ".sh", ".ps1"].iter().any(|ext| l.ends_with(ext))
        }));
        if has_skill_scripts {
            warnings.push("Package contains skill script file(s); review them before running.".into());
        }
        let skills = pkg.skills.iter().map(|s| s.slug.clone()).collect();
        let _ = &mut memory_files;
        Ok(BotArchiveInspectResult {
            manifest: pkg.manifest, skills, tools: pkg.tools_requiring_confirmation,
            schedules: pkg.schedules, memory_files, has_memory, warnings,
        })
    }

    pub fn archive_import(&self, zip_path: &str, name_override: Option<String>, import_memory: bool) -> Result<BotArchiveImportResult, String> {
        let trimmed = zip_path.trim();
        if trimmed.is_empty() { return Err("archive path cannot be empty".into()); }
        let pkg = archive::import_bot_archive_from_file(Path::new(trimmed)).map_err(|e| e.to_string())?;
        let bot = self.create_bot(BotCreateInput {
            name: clean_opt(name_override).unwrap_or_else(|| pkg.manifest.name.clone()),
            role: Some(pkg.manifest.role.clone()),
            avatar: clean_opt(Some(pkg.manifest.avatar.clone())),
            accent_color: Some(pkg.manifest.accent_color),
            agent: Some(parse_agent_hint(pkg.manifest.agent_hint.as_deref())),
            soul_markdown: Some(pkg.soul_markdown.clone()),
            memory_markdown: import_memory.then(|| pkg.memory_markdown.clone()).flatten(),
            create_suggested_automations: Some(false),
            ..Default::default()
        })?;
        let home_dir = PathBuf::from(&bot.home_path);
        let mut imported_skills = Vec::new();
        for skill in &pkg.skills {
            write_skill_bundle_files(&home_dir, &skill.slug, &skill.files)?;
            imported_skills.push(skill.slug.clone());
        }
        let mut imported_memory_files = Vec::new();
        if import_memory {
            if pkg.memory_markdown.is_some() { imported_memory_files.push("MEMORY.md".into()); }
            for (filename, content) in &pkg.memory_notes {
                store::write_memory_note(&bot, filename, content, false)?;
                imported_memory_files.push(format!("memory/{filename}"));
            }
        }
        let mut imported_automations = Vec::new();
        for sched in &pkg.schedules {
            imported_automations.push(self.create_automation(BotAutomationCreateInput {
                bot_id: bot.id.clone(), title: sched.title.clone(), prompt: sched.prompt.clone(),
                kind: Some(sched.kind), schedule_kind: sched.schedule_kind,
                schedule_expr: sched.schedule_expr.clone(), enabled: Some(false),
            })?);
        }
        if !imported_skills.is_empty() {
            if let Err(err) = skills_mount::sync_bot_skills_with_disabled(&home_dir, &bot.linked_projects, &bot.disabled_skills) {
                log("bots", "failed to mirror imported archive skills", Some(&format!("{}: {err}", bot.id)));
            }
        }
        self.emit_changed("bot_imported_archive");
        Ok(BotArchiveImportResult {
            bot, imported_skills, imported_memory_files, imported_automations,
            tools_requiring_confirmation: pkg.tools_requiring_confirmation, setup_note: pkg.manifest.setup_note,
        })
    }

    pub fn import_external_bot(
        &self, app: import_sources::ExternalBotApp, source_path: &str, name_override: Option<String>,
    ) -> Result<BotExternalImportResult, String> {
        let trimmed = source_path.trim();
        if trimmed.is_empty() { return Err("external bot source path cannot be empty".into()); }
        let plan = import_sources::build_external_import_plan(app, Path::new(trimmed))?;
        let imported_memory = plan.memory_markdown.is_some() || !plan.memory_notes.is_empty();
        let bot = self.create_bot(BotCreateInput {
            name: clean_opt(name_override).unwrap_or_else(|| plan.name.clone()),
            role: Some(plan.role.clone()),
            soul_markdown: Some(plan.soul_markdown.clone()),
            memory_markdown: plan.memory_markdown.clone(),
            create_suggested_automations: Some(false),
            ..Default::default()
        })?;
        let home_dir = PathBuf::from(&bot.home_path);
        for (filename, content) in &plan.memory_notes { store::write_memory_note(&bot, filename, content, false)?; }
        let mut imported_skills = Vec::new();
        for skill in &plan.skills {
            write_skill_bundle_files(&home_dir, &skill.slug, &[("SKILL.md".into(), skill.skill_markdown.clone())])?;
            imported_skills.push(skill.slug.clone());
        }
        let now = now_ms();
        let updated_bot = {
            let mut inner = self.inner.lock_or_recover();
            let record = inner.bots.iter_mut().find(|b| b.id == bot.id)
                .ok_or_else(|| format!("bot not found after import: {}", bot.id))?;
            record.imported_from = Some(plan.origin.clone());
            record.updated_at = now;
            let cloned = record.clone();
            let _ = store::sync_bot_metadata(&cloned);
            self.persist_registry_locked(&inner)?;
            cloned
        };
        if !imported_skills.is_empty() {
            if let Err(err) = skills_mount::sync_bot_skills_with_disabled(&home_dir, &updated_bot.linked_projects, &updated_bot.disabled_skills) {
                log("bots", "failed to mirror imported external skills", Some(&format!("{}: {err}", updated_bot.id)));
            }
        }
        self.emit_changed("bot_imported_external");
        Ok(BotExternalImportResult {
            bot: updated_bot, origin: plan.origin, imported_skills, imported_memory, skipped_entries: plan.skipped,
        })
    }

    pub fn observability_summary(&self, days: Option<u32>) -> observability::BotObservabilitySummary {
        let (bots, runs) = { let i = self.inner.lock_or_recover(); (i.bots.clone(), i.runs.clone()) };
        observability::summarize_observability(&self.data_dir, &bots, &runs, days, now_ms())
    }

    pub fn transcript_search(
        &self, query: &str, bot_id: Option<&str>, group_id: Option<&str>, limit: Option<usize>,
    ) -> observability::BotTranscriptSearchResponse {
        let (bots, runs) = { let i = self.inner.lock_or_recover(); (i.bots.clone(), i.runs.clone()) };
        let collect_cap = limit.unwrap_or(observability::DEFAULT_SEARCH_LIMIT)
            .clamp(1, observability::MAX_SEARCH_LIMIT).saturating_mul(3);
        let group_hits = if query.trim().is_empty() { Vec::new() } else {
            self.group_extension()
                .map(|ext| ext.search_group_transcripts(&self.data_dir, bot_id, group_id, query, collect_cap))
                .unwrap_or_default()
        };
        observability::search_transcripts(&bots, &runs, group_hits, query, bot_id, group_id, limit)
    }

    pub fn attachments_gc(&self, dry_run: bool) -> observability::BotAttachmentsGcResult {
        let (bots, items) = { let i = self.inner.lock_or_recover(); (i.bots.clone(), i.items.clone()) };
        observability::run_attachments_gc(&self.data_dir, &self.data_dir.join("bots"), &bots, &items, dry_run, now_ms())
    }
}
