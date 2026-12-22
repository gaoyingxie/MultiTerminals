//! Profile draft diffing and WORKSPACES.md purpose drafts.

use std::collections::BTreeMap;

use mt_plugin_bots::types::{
    normalize_bot_effort, normalize_bot_permission, validate_bot_effort, validate_bot_permission,
    BotAccentColor, BotAgent, BotLinkedProject, BotRecord, BotStatus, BotUpdateInput,
};
use mt_plugin_bots::workspaces::Purposes;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileDraft {
    pub name: String,
    pub role: String,
    pub accent_color: BotAccentColor,
    pub agent: BotAgent,
    pub model: String,
    pub provider: String,
    pub effort: String,
    pub permission: String,
}

impl ProfileDraft {
    pub fn from_bot(bot: &BotRecord) -> Self {
        Self {
            name: bot.name.clone(),
            role: bot.role.clone(),
            accent_color: bot.accent_color,
            agent: bot.agent,
            model: bot.model.clone().unwrap_or_default(),
            provider: bot.provider.clone().unwrap_or_default(),
            effort: normalize_bot_effort(bot.agent, bot.effort.as_deref()).unwrap_or_default(),
            permission: normalize_bot_permission(&bot.permission),
        }
    }
}

/// Build an update patch containing only fields the draft changed. Empty
/// optional strings clear an existing provider/model/effort via `Some(None)`;
/// unchanged fields stay `None` so the backend leaves them untouched.
pub fn diff_profile_draft(bot: &BotRecord, draft: &ProfileDraft) -> Result<Option<BotUpdateInput>, String> {
    let name = crate::model::items::validate_bot_name(&draft.name)?;
    let mut input = BotUpdateInput {
        id: bot.id.clone(),
        ..Default::default()
    };
    let mut changed = false;
    if name != bot.name {
        input.name = Some(name);
        changed = true;
    }
    let role = draft.role.trim().to_string();
    if role != bot.role {
        input.role = Some(role);
        changed = true;
    }
    if draft.agent != bot.agent {
        input.agent = Some(draft.agent);
        changed = true;
    }
    if draft.accent_color != bot.accent_color {
        input.accent_color = Some(draft.accent_color);
        changed = true;
    }
    let permission = validate_bot_permission(&draft.permission)?;
    if permission != bot.permission {
        input.permission = Some(permission);
        changed = true;
    }
    let patch_opt = |original: &Option<String>, raw: &str| -> Option<Option<String>> {
        let next = raw.trim();
        let next_opt = (!next.is_empty()).then(|| next.to_string());
        if *original == next_opt {
            None
        } else {
            Some(next_opt)
        }
    };
    if let Some(v) = patch_opt(&bot.provider, &draft.provider) {
        input.provider = Some(v);
        changed = true;
    }
    if let Some(v) = patch_opt(&bot.model, &draft.model) {
        input.model = Some(v);
        changed = true;
    }
    let effort = validate_bot_effort(draft.agent, &draft.effort)?;
    if effort != bot.effort {
        input.effort = Some(effort);
        changed = true;
    }
    Ok(changed.then_some(input))
}

/// Resolve a bot thread's launch runtime the way old `mountBotChatSession`
/// did: the thread's own agent wins; model/provider/effort are inherited only
/// when the thread uses the bot's configured agent; a pi `provider/model`
/// string with no explicit provider is split; Claude/Codex permissions are
/// normalized into ChatPermission values.
pub fn resolve_thread_runtime(
    bot: &BotRecord,
    thread_agent: BotAgent,
) -> (String, Option<String>, Option<String>, Option<String>, String) {
    let agent = thread_agent.as_str().to_string();
    let runtime_inherited = thread_agent == bot.agent;
    let mut provider = runtime_inherited.then(|| bot.provider.clone()).flatten();
    let mut model = runtime_inherited.then(|| bot.model.clone()).flatten();
    let effort = if runtime_inherited {
        normalize_bot_effort(thread_agent, bot.effort.as_deref())
    } else {
        None
    };
    if agent == "pi" && provider.is_none() {
        if let Some(raw) = model.clone() {
            if let Some((prov, rest)) = raw.split_once('/') {
                if !prov.is_empty() && !rest.is_empty() {
                    provider = Some(prov.to_string());
                    model = Some(rest.to_string());
                }
            }
        }
    }
    let permission = if agent == "claude" || agent == "codex" {
        normalize_bot_permission(&bot.permission)
    } else {
        String::new()
    };
    (agent, provider, model, effort, permission)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurposeRow {
    pub project_id: String,
    pub name: String,
    pub path: String,
    pub linked: bool,
    pub text: String,
    pub source: String,
    pub updated_ms: u64,
}

/// Drafts keyed by project id for the Profile tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PurposeDrafts {
    pub values: BTreeMap<String, String>,
}

impl PurposeDrafts {
    pub fn from_purposes(bot: &BotRecord, purposes: &Purposes) -> Self {
        let mut values = BTreeMap::new();
        for project in &bot.linked_projects {
            let text = purposes
                .purpose(&project.project_id)
                .map(|p| p.text.clone())
                .unwrap_or_default();
            values.insert(project.project_id.clone(), text);
        }
        for entry in &purposes.entries {
            values
                .entry(entry.project_id.clone())
                .or_insert_with(|| entry.text.clone());
        }
        Self { values }
    }

    pub fn set(&mut self, project_id: &str, text: String) {
        self.values.insert(project_id.to_string(), text);
    }

    pub fn get(&self, project_id: &str) -> &str {
        self.values.get(project_id).map(String::as_str).unwrap_or("")
    }
}

pub fn workspace_rows(bot: &BotRecord, purposes: &Purposes, drafts: &PurposeDrafts) -> Vec<PurposeRow> {
    let mut rows: Vec<PurposeRow> = Vec::new();
    for project in &bot.linked_projects {
        let entry = purposes.purpose(&project.project_id);
        rows.push(PurposeRow {
            project_id: project.project_id.clone(),
            name: project.name.clone(),
            path: project.path.clone(),
            linked: true,
            text: drafts.get(&project.project_id).to_string(),
            source: entry.map(|e| e.source.clone()).unwrap_or_default(),
            updated_ms: entry.map(|e| e.updated_ms).unwrap_or(0),
        });
    }
    for entry in &purposes.entries {
        if bot
            .linked_projects
            .iter()
            .any(|p| p.project_id == entry.project_id)
        {
            continue;
        }
        rows.push(PurposeRow {
            project_id: entry.project_id.clone(),
            name: entry.project_id.clone(),
            path: String::new(),
            linked: false,
            text: drafts.get(&entry.project_id).to_string(),
            source: entry.source.clone(),
            updated_ms: entry.updated_ms,
        });
    }
    rows
}

/// Purpose changes needed to bring WORKSPACES.md in line with drafts. An empty
/// draft clears an existing section; unchanged drafts are skipped.
pub fn diff_purpose_drafts(
    purposes: &Purposes,
    drafts: &PurposeDrafts,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (project_id, raw) in &drafts.values {
        seen.push(project_id.clone());
        let next = raw.trim();
        let current = purposes
            .purpose(project_id)
            .map(|p| p.text.trim().to_string())
            .unwrap_or_default();
        if next != current {
            out.push((project_id.clone(), next.to_string()));
        }
    }
    for entry in &purposes.entries {
        if seen.iter().any(|id| id == &entry.project_id) {
            continue;
        }
        if !entry.text.trim().is_empty() {
            out.push((entry.project_id.clone(), String::new()));
        }
    }
    out
}

pub fn linked_projects_from_pairs(pairs: &[(String, String, String)]) -> Vec<BotLinkedProject> {
    pairs
        .iter()
        .map(|(id, name, path)| BotLinkedProject {
            project_id: id.clone(),
            name: name.clone(),
            path: path.clone(),
        })
        .collect()
}

pub fn bot_status_label(status: BotStatus) -> &'static str {
    match status {
        BotStatus::Active => "Active",
        BotStatus::Paused => "Paused",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_plugin_bots::workspaces::Purpose;

    fn bot() -> BotRecord {
        BotRecord {
            id: "bot_1".into(),
            name: "Reviewer".into(),
            folder: "reviewer".into(),
            home_path: "/tmp/reviewer".into(),
            role: "Code reviewer".into(),
            avatar: "mascot:A1".into(),
            accent_color: mt_plugin_bots::types::BotAccentColor::Blue,
            status: BotStatus::Active,
            agent: BotAgent::Pi,
            provider: Some("anthropic".into()),
            model: Some("claude-sonnet".into()),
            effort: None,
            permission: "acceptEdits".into(),
            linked_projects: vec![BotLinkedProject {
                project_id: "proj_a".into(),
                name: "Alpha".into(),
                path: "C:/alpha".into(),
            }],
            sessions: vec![],
            active_session_id: None,
            main_session_id: None,
            auto_resume_on_limit: true,
            look_around: Default::default(),
            terminal_session_ids: vec![],
            imported_from: None,
            disabled_skills: vec![],
            created_at: 0,
            updated_at: 0,
            extra: Default::default(),
        }
    }

    #[test]
    fn unchanged_profile_draft_yields_no_patch() {
        let b = bot();
        let draft = ProfileDraft::from_bot(&b);
        assert!(diff_profile_draft(&b, &draft).unwrap().is_none());
    }

    #[test]
    fn changed_profile_only_patches_changed_fields_and_can_clear_optionals() {
        let b = bot();
        let mut draft = ProfileDraft::from_bot(&b);
        draft.name = "  New Reviewer  ".into();
        draft.model.clear();
        draft.effort = "high".into();
        draft.accent_color = BotAccentColor::Rose;
        let patch = diff_profile_draft(&b, &draft).unwrap().unwrap();
        assert_eq!(patch.id, "bot_1");
        assert_eq!(patch.name.as_deref(), Some("New Reviewer"));
        assert_eq!(patch.model, Some(None));
        assert_eq!(patch.effort, Some(Some("high".into())));
        assert_eq!(patch.provider, None);
        assert_eq!(patch.role, None);
        assert_eq!(patch.agent, None);
        assert_eq!(patch.accent_color, Some(BotAccentColor::Rose));
    }

    #[test]
    fn invalid_profile_name_or_empty_permission_rejected() {
        let b = bot();
        let mut draft = ProfileDraft::from_bot(&b);
        draft.name = "  ".into();
        assert!(diff_profile_draft(&b, &draft).is_err());
        let mut draft = ProfileDraft::from_bot(&b);
        draft.permission = "  ".into();
        assert!(diff_profile_draft(&b, &draft).is_err());
    }

    #[test]
    fn purpose_drafts_diff_only_changed_and_clear_removed_sections() {
        let b = bot();
        let purposes = Purposes {
            entries: vec![
                Purpose {
                    project_id: "proj_a".into(),
                    text: "keep builds green".into(),
                    updated_ms: 10,
                    source: "owner".into(),
                },
                Purpose {
                    project_id: "proj_gone".into(),
                    text: "old".into(),
                    updated_ms: 20,
                    source: "bot".into(),
                },
            ],
        };
        let mut drafts = PurposeDrafts::from_purposes(&b, &purposes);
        assert_eq!(drafts.get("proj_a"), "keep builds green");
        assert_eq!(drafts.get("proj_gone"), "old");
        assert!(diff_purpose_drafts(&purposes, &drafts).is_empty());

        drafts.set("proj_a", "  ship releases  ".into());
        drafts.set("proj_gone", "   ".into());
        let changes = diff_purpose_drafts(&purposes, &drafts);
        assert_eq!(
            changes,
            vec![
                ("proj_a".to_string(), "ship releases".to_string()),
                ("proj_gone".to_string(), String::new()),
            ]
        );
        let rows = workspace_rows(&b, &purposes, &drafts);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].linked);
        assert_eq!(rows[0].name, "Alpha");
        assert!(!rows[1].linked);
        assert_eq!(rows[1].name, "proj_gone");
    }
    #[test]
    fn thread_runtime_respects_thread_agent_and_pi_provider_split() {
        let b = bot();
        let (agent, provider, model, effort, permission) =
            resolve_thread_runtime(&b, BotAgent::Pi);
        assert_eq!(agent, "pi");
        assert_eq!(provider.as_deref(), Some("anthropic"));
        assert_eq!(model.as_deref(), Some("claude-sonnet"));
        assert_eq!(effort, None);
        assert_eq!(permission, "");
        // Cross-agent threads must not inherit the bot's model/provider.
        let (agent, provider, model, effort, permission) =
            resolve_thread_runtime(&b, BotAgent::Claude);
        assert_eq!(agent, "claude");
        assert_eq!(provider, None);
        assert_eq!(model, None);
        assert_eq!(effort, None);
        assert_eq!(permission, "acceptEdits");
        // pi without a separate provider splits `provider/model`.
        let mut b2 = b.clone();
        b2.provider = None;
        b2.model = Some("openai/gpt-5".into());
        b2.permission = "plan".into();
        let (_, provider, model, _, _) = resolve_thread_runtime(&b2, BotAgent::Pi);
        assert_eq!(provider.as_deref(), Some("openai"));
        assert_eq!(model.as_deref(), Some("gpt-5"));
        let (_, _, _, _, permission) = resolve_thread_runtime(&b2, BotAgent::Codex);
        assert_eq!(permission, "plan");
        b2.permission = "bypassPermissions".into();
        let (_, _, _, _, permission) = resolve_thread_runtime(&b2, BotAgent::Codex);
        assert_eq!(permission, "bypassPermissions");
    }

    #[test]
    fn thread_runtime_normalizes_legacy_permission_and_effort() {
        let mut b = bot();
        b.agent = BotAgent::Claude;
        b.permission = "full".into();
        b.effort = Some("max".into());
        let (agent, _, _, effort, permission) = resolve_thread_runtime(&b, BotAgent::Claude);
        assert_eq!(agent, "claude");
        assert_eq!(effort.as_deref(), Some("max"));
        assert_eq!(permission, "bypassPermissions");

        b.permission = "default".into();
        let (_, _, _, _, permission) = resolve_thread_runtime(&b, BotAgent::Claude);
        assert_eq!(permission, "acceptEdits");

        b.permission = "weird".into();
        let (_, _, _, _, permission) = resolve_thread_runtime(&b, BotAgent::Claude);
        assert_eq!(permission, "acceptEdits");

        // Effort max is not legal for Codex and must be dropped instead of leaking to CLI/protocol.
        b.agent = BotAgent::Codex;
        b.effort = Some("max".into());
        let (_, _, _, effort, permission) = resolve_thread_runtime(&b, BotAgent::Codex);
        assert_eq!(effort, None);
        assert_eq!(permission, "acceptEdits");

        // Legacy profile draft normalizes values and diff emits canonical migration patches.
        b.permission = "full".into();
        b.effort = Some("max".into());
        let draft = ProfileDraft::from_bot(&b);
        assert_eq!(draft.permission, "bypassPermissions");
        assert_eq!(draft.effort, "");
        let patch = diff_profile_draft(&b, &draft).unwrap().unwrap();
        assert_eq!(patch.permission.as_deref(), Some("bypassPermissions"));
        assert_eq!(patch.effort, Some(None));
    }

}
