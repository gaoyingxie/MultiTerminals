//! Form drafts, `mt_gpui_ui::form::ValidateForm` / `FormState<T>` validation,
//! and Bots UI state action builders.

mod state_ops;

use std::collections::HashSet;

use base64::Engine as _;
use mt_gpui_ui::form::{FormState, ValidateForm, ValidationErrors};
use mt_plugin_bots::types::{
    normalize_bot_effort, normalize_bot_permission, validate_bot_permission, BotAccentColor,
    BotAgent, BotAutomation, BotAutomationCreateInput, BotAutomationUpdateInput, BotCreateInput,
    BotHandoffCreateInput, BotHandoffKind, BotItem, BotItemAttachmentInput, BotItemLinkKind,
    BotItemPriority, BotItemStatus, BotLinkedProject, BotLookAroundUpdateInput, BotRecord,
    BotScheduleKind, BotTakeoverInput, BotTemplate, BotTemplateAutomation,
};

pub use crate::model::effort::{
    effort_label, effort_options_for_agent, next_effort, next_effort_for_agent, validate_effort,
    validate_effort_for_agent, EFFORT_OPTIONS,
};
use crate::actions::BotsAction;
use crate::events::{BotThreadNoticeKind, BotsViewEvent, ThreadActivity};
use crate::model::{
    format_relative_time, parse_bot_avatar, template_default_avatar, validate_bot_name,
    validate_schedule_input,
};
use crate::state::BotsUiState;

pub const PERMISSION_OPTIONS: [(&str, &str); 6] = [
    ("acceptEdits", "Accept edits"),
    ("auto", "Auto"),
    ("plan", "Plan only"),
    ("manual", "Manual approval"),
    ("dontAsk", "Don't ask"),
    ("bypassPermissions", "Bypass permissions"),
];
pub const TIDY_UP_TITLE: &str = "Nightly Memory Tidy-up";
pub const TIDY_UP_SCHEDULE_EXPR: &str = "30 3 * * *";
pub const TIDY_UP_PROMPT: &str = "Review recent daily notes in memory/*.md and distill durable facts, decisions, and lessons into MEMORY.md. Remove stale or duplicate entries and keep MEMORY.md concise and well-structured. Reply with NO_REPLY when memory is already clean and no changes were needed.";

/// Wrap any [`ValidateForm`] draft in a shared `mt_gpui_ui::form::FormState<T>`
/// controller for deferred (`dirty`/`touched`) error display.
pub fn form_state<T: Clone + ValidateForm>(draft: T) -> FormState<T> {
    FormState::new(draft)
}

/// Validate a draft via [`ValidateForm`], returning the first field error if any.
pub fn validate_draft<T: ValidateForm>(draft: &T) -> Result<(), String> {
    let mut errs = ValidationErrors::new();
    draft.validate(&mut errs);
    match errs.as_map().values().next() {
        Some(msg) => Err(msg.clone()),
        None => Ok(()),
    }
}

pub fn permission_label(value: &str) -> &str {
    PERMISSION_OPTIONS.iter().find(|(v, _)| *v == value).map(|(_, l)| *l).unwrap_or(value)
}

pub fn next_permission(value: &str) -> &'static str {
    let idx = PERMISSION_OPTIONS.iter().position(|(v, _)| *v == value).unwrap_or(0);
    PERMISSION_OPTIONS[(idx + 1) % PERMISSION_OPTIONS.len()].0
}

pub fn validate_permission(raw: &str) -> Result<String, String> { validate_bot_permission(raw) }

pub fn validate_avatar_value(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Avatar is required (pick a mascot, emoji, initials, or upload).".into());
    }
    parse_bot_avatar(trimmed)
        .map(|_| trimmed.to_string())
        .ok_or_else(|| "Avatar must be a mascot id (mascot:<id>), an emoji, text:<initials>, or an uploaded data:image/... URI.".into())
}

fn clean_provider_model(raw: &str, label: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() { return Ok(None); }
    if trimmed.chars().count() > 120 { return Err(format!("{label} must be 120 characters or fewer.")); }
    if trimmed.chars().any(char::is_control) { return Err(format!("{label} cannot contain control characters.")); }
    Ok(Some(trimmed.to_string()))
}

fn validate_schedule_validation(kind: BotScheduleKind, expr: &str) -> Result<(), String> {
    validate_schedule_input(kind, expr)?;
    mt_plugin_bots::cron::compute_next_run(&kind, expr.trim(), mt_plugin_bots::now_ms())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

// ------------------------------------------------------------ CreateBotDraft

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateBotDraft {
    pub name: String,
    pub role: String,
    pub template_id: Option<String>,
    pub avatar: String,
    pub accent_color: BotAccentColor,
    pub agent: BotAgent,
    pub provider: String,
    pub model: String,
    pub effort: String,
    pub permission: String,
    pub workspace_purpose: String,
    pub create_suggested: bool,
    pub enable_tidy_up: bool,
    pub template_category: String,
    pub linked_projects: Vec<BotLinkedProject>,
    pub selected_suggested_indices: Vec<usize>,
}

impl Default for CreateBotDraft {
    fn default() -> Self {
        Self {
            name: String::new(), role: String::new(), template_id: None,
            avatar: "mascot:A1".into(), accent_color: BotAccentColor::Blue, agent: BotAgent::Pi,
            provider: String::new(), model: String::new(), effort: String::new(),
            permission: "acceptEdits".into(), workspace_purpose: String::new(),
            create_suggested: true, enable_tidy_up: false, template_category: "all".into(),
            linked_projects: Vec::new(), selected_suggested_indices: Vec::new(),
        }
    }
}

impl ValidateForm for CreateBotDraft {
    fn validate(&self, errs: &mut ValidationErrors) {
        if let Err(e) = validate_bot_name(&self.name) { errs.add("name", e); }
        errs.max_len("role", &self.role, 200, "Role must be 200 characters or fewer.");
        if let Err(e) = validate_permission(&self.permission) { errs.add("permission", e); }
        if let Err(e) = validate_effort_for_agent(self.agent, &self.effort) { errs.add("effort", e); }
        if let Err(e) = clean_provider_model(&self.provider, "Provider") { errs.add("provider", e); }
        if let Err(e) = clean_provider_model(&self.model, "Model") { errs.add("model", e); }
        if let Err(e) = validate_avatar_value(&self.avatar) { errs.add("avatar", e); }
        errs.max_len("workspace_purpose", &self.workspace_purpose, 500, "Workspace purpose must be 500 characters or fewer.");
    }
}

impl CreateBotDraft {
    pub fn apply_template(&mut self, tpl: &BotTemplate) {
        self.template_id = Some(tpl.id.clone());
        self.name = tpl.name.clone();
        self.role = tpl.role.clone();
        self.avatar = template_default_avatar(Some(&tpl.id));
        self.accent_color = tpl.accent_color;
        self.selected_suggested_indices = tpl.suggested_automations.iter().enumerate()
            .filter(|(_, a)| a.default_enabled).map(|(i, _)| i).collect();
        self.create_suggested = !tpl.suggested_automations.is_empty()
            && self.selected_suggested_indices.len() == tpl.suggested_automations.len();
    }

    pub fn clear_template(&mut self) {
        self.template_id = None;
        self.avatar = "mascot:A1".into();
        self.selected_suggested_indices.clear();
        self.create_suggested = false;
    }

    fn template_suggested_count(&self, templates: &[BotTemplate]) -> usize {
        self.template_id.as_deref()
            .and_then(|id| templates.iter().find(|t| t.id == id))
            .map(|t| t.suggested_automations.len()).unwrap_or(0)
    }

    pub fn is_suggested_selected(&self, templates: &[BotTemplate], idx: usize) -> bool {
        idx < self.template_suggested_count(templates) && self.selected_suggested_indices.contains(&idx)
    }

    pub fn toggle_suggested(&mut self, templates: &[BotTemplate], idx: usize) {
        let total = self.template_suggested_count(templates);
        if idx >= total { return; }
        if let Some(pos) = self.selected_suggested_indices.iter().position(|i| *i == idx) {
            self.selected_suggested_indices.remove(pos);
        } else {
            self.selected_suggested_indices.push(idx);
            self.selected_suggested_indices.sort_unstable();
        }
        self.selected_suggested_indices.retain(|i| *i < total);
        self.create_suggested = total > 0 && self.selected_suggested_indices.len() == total;
    }

    pub fn select_all_suggested(&mut self, templates: &[BotTemplate]) {
        let total = self.template_suggested_count(templates);
        self.selected_suggested_indices = (0..total).collect();
        self.create_suggested = total > 0;
    }

    pub fn clear_all_suggested(&mut self, _templates: &[BotTemplate]) {
        self.selected_suggested_indices.clear();
        self.create_suggested = false;
    }

    pub fn suggested_count(&self, templates: &[BotTemplate]) -> (usize, usize) {
        let total = self.template_suggested_count(templates);
        (self.selected_suggested_indices.iter().filter(|i| **i < total).count(), total)
    }

    pub fn create_all_suggested(&self, templates: &[BotTemplate]) -> bool {
        let (sel, total) = self.suggested_count(templates);
        total > 0 && sel == total
    }

    pub fn pending_suggested_automations(&self, templates: &[BotTemplate]) -> Vec<BotAutomationCreateInput> {
        let Some(tpl) = self.template_id.as_deref().and_then(|id| templates.iter().find(|t| t.id == id)) else {
            return Vec::new();
        };
        if self.create_all_suggested(templates) { return Vec::new(); }
        tpl.suggested_automations.iter().enumerate()
            .filter(|(idx, _)| self.selected_suggested_indices.contains(idx))
            .map(|(_, auto)| BotAutomationCreateInput {
                bot_id: String::new(), title: auto.title.clone(), prompt: auto.prompt.clone(),
                kind: None, schedule_kind: auto.schedule_kind,
                schedule_expr: auto.schedule_expr.clone(), enabled: Some(true),
            }).collect()
    }

    pub fn toggle_linked_project(&mut self, project: &BotLinkedProject) {
        if let Some(pos) = self.linked_projects.iter().position(|p| p.project_id == project.project_id || p.path == project.path) {
            self.linked_projects.remove(pos);
        } else {
            self.linked_projects.push(project.clone());
        }
    }

    pub fn is_linked_project(&self, project: &BotLinkedProject) -> bool {
        self.linked_projects.iter().any(|p| p.project_id == project.project_id || p.path == project.path)
    }

    pub fn to_action(&self, templates: &[BotTemplate]) -> Result<BotsAction, String> {
        validate_draft(self)?;
        let name = validate_bot_name(&self.name)?;
        let role = self.role.trim();
        let permission = validate_permission(&self.permission)?;
        let effort = validate_effort_for_agent(self.agent, &self.effort)?;
        let provider = clean_provider_model(&self.provider, "Provider")?;
        let model = clean_provider_model(&self.model, "Model")?;
        let avatar = validate_avatar_value(&self.avatar)?;
        let purpose = self.workspace_purpose.trim();
        let tpl = self.template_id.as_deref().and_then(|id| templates.iter().find(|t| t.id == id));
        let soul_markdown = (!purpose.is_empty()).then(|| {
            let base = tpl.map(|t| t.soul_markdown.clone())
                .unwrap_or_else(|| format!("# {name}\n\n{}\n", if role.is_empty() { "Bot" } else { role }));
            format!("{base}\n\n## Workspace purpose\n{purpose}\n")
        });
        Ok(BotsAction::CreateBot(BotCreateInput {
            name, role: Some(role.to_string()), avatar: Some(avatar),
            accent_color: Some(self.accent_color), template_id: self.template_id.clone(),
            agent: Some(self.agent), provider, model, effort, permission: Some(permission),
            linked_projects: Some(self.linked_projects.clone()), soul_markdown, memory_markdown: None,
            create_suggested_automations: Some(self.create_all_suggested(templates)),
            auto_resume_on_limit: Some(true),
        }))
    }
}

// ------------------------------------------------------------ Item / Snooze

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteBotModal {
    pub bot_id: String,
    pub bot_name: String,
    pub delete_files: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemEditDraft {
    pub title: String,
    pub description: String,
    pub priority: BotItemPriority,
}

impl Default for ItemEditDraft {
    fn default() -> Self { Self { title: String::new(), description: String::new(), priority: BotItemPriority::Normal } }
}

impl ValidateForm for ItemEditDraft {
    fn validate(&self, errs: &mut ValidationErrors) {
        errs.require_non_empty("title", &self.title, "Task title is required.");
    }
}

impl ItemEditDraft {
    pub fn from_item(item: &BotItem) -> Self {
        Self { title: item.title.clone(), description: item.description.clone(), priority: item.priority }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnoozePreset { OneHour, FourHours, OneDay, Clear }

impl SnoozePreset {
    pub const ALL: [SnoozePreset; 4] = [Self::OneHour, Self::FourHours, Self::OneDay, Self::Clear];
    pub fn label(self) -> &'static str {
        match self { Self::OneHour => "1h", Self::FourHours => "4h", Self::OneDay => "1d", Self::Clear => "Unsnooze" }
    }
    pub fn offset_ms(self) -> Option<u64> {
        match self { Self::OneHour => Some(3_600_000), Self::FourHours => Some(14_400_000), Self::OneDay => Some(86_400_000), Self::Clear => None }
    }
}

pub fn iso_from_epoch_ms(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let (year, month, day) = mt_plugin_bots::cron::civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, (rem % 3600) / 60, rem % 60)
}

pub fn parse_attachment_paths(raw: &str) -> Vec<BotItemAttachmentInput> {
    raw.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| BotItemAttachmentInput::Path(l.to_string())).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemLinkDraft {
    pub kind: BotItemLinkKind,
    pub r#ref: String,
    pub label: String,
    pub url: String,
}

impl Default for ItemLinkDraft {
    fn default() -> Self {
        Self { kind: BotItemLinkKind::Worker, r#ref: String::new(), label: String::new(), url: String::new() }
    }
}

impl ValidateForm for ItemLinkDraft {
    fn validate(&self, errs: &mut ValidationErrors) {
        errs.require_non_empty("ref", &self.r#ref, "Link reference is required (session/worker id or PR number/URL).");
        errs.add_if(self.kind == BotItemLinkKind::Unknown, "kind", "Unsupported link kind.");
    }
}

impl ItemLinkDraft {
    pub fn cycle_kind(&mut self) {
        self.kind = match self.kind {
            BotItemLinkKind::Worker => BotItemLinkKind::PullRequest,
            BotItemLinkKind::PullRequest => BotItemLinkKind::Worktree,
            _ => BotItemLinkKind::Worker,
        };
    }
    pub fn kind_label(&self) -> &'static str {
        match self.kind {
            BotItemLinkKind::Worker => "Worker",
            BotItemLinkKind::PullRequest => "PR",
            BotItemLinkKind::Worktree => "Worktree",
            BotItemLinkKind::Unknown => "Unknown",
        }
    }
}

// ------------------------------------------------------------ AutomationDraft

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationDraft {
    pub editing_id: Option<String>,
    pub title: String,
    pub prompt: String,
    pub schedule_kind: BotScheduleKind,
    pub expr: String,
    pub schedule_touched: bool,
    pub enabled: bool,
    pub agent: BotAgent,
    pub effort: String,
    pub permission: String,
    pub template_id: Option<String>,
}

impl ValidateForm for AutomationDraft {
    fn validate(&self, errs: &mut ValidationErrors) {
        errs.require_non_empty("title", &self.title, "Automation title is required.");
        errs.max_len("title", &self.title, 120, "Automation title must be 120 characters or fewer.");
        errs.require_non_empty("prompt", &self.prompt, "Automation prompt is required.");
        if let Err(e) = validate_schedule_validation(self.schedule_kind, self.expr.trim()) { errs.add("expr", e); }
        if let Err(e) = validate_permission(&self.permission) { errs.add("permission", e); }
        if let Err(e) = validate_effort_for_agent(self.agent, &self.effort) { errs.add("effort", e); }
    }
}

fn bot_runtime_defaults(bot: Option<&BotRecord>) -> (BotAgent, String, String) {
    let agent = bot.map(|b| b.agent).unwrap_or(BotAgent::Pi);
    let effort = bot.and_then(|b| normalize_bot_effort(agent, b.effort.as_deref())).unwrap_or_default();
    let perm = bot.map(|b| normalize_bot_permission(&b.permission)).unwrap_or_else(|| "acceptEdits".into());
    (agent, effort, perm)
}

impl AutomationDraft {
    pub fn new_for_bot(bot: Option<&BotRecord>) -> Self {
        let (agent, effort, permission) = bot_runtime_defaults(bot);
        Self {
            editing_id: None, title: String::new(), prompt: String::new(),
            schedule_kind: BotScheduleKind::Interval, expr: String::new(),
            schedule_touched: false, enabled: true, agent, effort, permission, template_id: None,
        }
    }

    pub fn from_automation(auto: &BotAutomation, bot: Option<&BotRecord>) -> Self {
        let (agent, effort, permission) = bot_runtime_defaults(bot);
        Self {
            editing_id: Some(auto.id.clone()), title: auto.title.clone(), prompt: auto.prompt.clone(),
            schedule_kind: auto.schedule_kind, expr: auto.schedule_expr.clone(),
            schedule_touched: false, enabled: auto.enabled, agent, effort, permission, template_id: None,
        }
    }

    pub fn apply_template(&mut self, tpl: &BotTemplateAutomation, id: Option<String>) {
        self.template_id = id;
        self.editing_id = None;
        self.title = tpl.title.clone();
        self.prompt = tpl.prompt.clone();
        self.schedule_kind = tpl.schedule_kind;
        self.expr = tpl.schedule_expr.clone();
        self.schedule_touched = true;
        self.enabled = tpl.default_enabled;
    }

    pub fn next_run_preview(&self, now_ms: u64) -> Result<String, String> {
        validate_schedule_validation(self.schedule_kind, &self.expr)?;
        let next = mt_plugin_bots::cron::compute_next_run(&self.schedule_kind, self.expr.trim(), now_ms)
            .map_err(|e| e.to_string())?;
        Ok(match next {
            Some(ts) => format!("Next run {} ({})", format_relative_time(Some(ts), now_ms), iso_from_epoch_ms(ts)),
            None => "Not scheduled".to_string(),
        })
    }

    pub fn to_action(&self, bot_id: &str) -> Result<BotsAction, String> {
        validate_draft(self)?;
        let (title, prompt, expr) = (self.title.trim(), self.prompt.trim(), self.expr.trim());
        let schedule_expr = match self.schedule_kind {
            BotScheduleKind::Once => iso_from_epoch_ms(
                mt_plugin_bots::cron::compute_next_run(&self.schedule_kind, expr, mt_plugin_bots::now_ms())
                    .ok().flatten().unwrap_or_else(mt_plugin_bots::now_ms),
            ),
            _ => expr.to_string(),
        };
        if let Some(id) = &self.editing_id {
            Ok(BotsAction::UpdateAutomation(BotAutomationUpdateInput {
                id: id.clone(), title: Some(title.to_string()), prompt: Some(prompt.to_string()),
                schedule_kind: Some(self.schedule_kind), schedule_expr: Some(schedule_expr),
                enabled: Some(self.enabled),
            }))
        } else {
            Ok(BotsAction::CreateAutomation(BotAutomationCreateInput {
                bot_id: bot_id.to_string(), title: title.to_string(), prompt: prompt.to_string(),
                kind: None, schedule_kind: self.schedule_kind, schedule_expr, enabled: Some(self.enabled),
            }))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationTemplateChoice {
    pub id: String,
    pub label: String,
    pub template_id: String,
    pub template_name: String,
    pub recommended: bool,
    pub title: String,
    pub prompt: String,
    pub schedule_kind: BotScheduleKind,
    pub schedule_expr: String,
    pub default_enabled: bool,
}

pub fn automation_template_choices(templates: &[BotTemplate], bot: Option<&BotRecord>) -> Vec<AutomationTemplateChoice> {
    let bot_tpl = bot.and_then(|b| b.extra.get("templateId").or_else(|| b.extra.get("template_id")))
        .and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
    let role_key = bot.map(|b| b.role.trim().to_lowercase()).unwrap_or_default();
    let name_key = bot.map(|b| b.name.trim().to_lowercase()).unwrap_or_default();
    let own_tpl = templates.iter().find(|t| {
        bot_tpl == Some(t.id.as_str())
            || (!role_key.is_empty() && t.role.trim().to_lowercase() == role_key)
            || (!name_key.is_empty() && t.name.trim().to_lowercase() == name_key)
    });

    let (mut seen, mut rec, mut others) = (HashSet::<String>::new(), Vec::new(), Vec::new());
    let push_tpl = |tpl: &BotTemplate, is_own: bool, seen: &mut HashSet<String>, out: &mut Vec<AutomationTemplateChoice>| {
        for (idx, a) in tpl.suggested_automations.iter().enumerate() {
            let key = a.title.trim().to_lowercase();
            if key.is_empty() || !seen.insert(key) { continue; }
            out.push(AutomationTemplateChoice {
                id: format!("{}:{idx}", tpl.id), label: format!("{} · {}", tpl.name, a.title),
                template_id: tpl.id.clone(), template_name: tpl.name.clone(), recommended: is_own,
                title: a.title.clone(), prompt: a.prompt.clone(), schedule_kind: a.schedule_kind,
                schedule_expr: a.schedule_expr.clone(), default_enabled: a.default_enabled,
            });
        }
    };
    if let Some(tpl) = own_tpl { push_tpl(tpl, true, &mut seen, &mut rec); }
    if seen.insert(TIDY_UP_TITLE.to_lowercase()) {
        rec.push(AutomationTemplateChoice {
            id: "builtin:tidy-up".into(), label: format!("Built-in · {TIDY_UP_TITLE}"),
            template_id: "builtin".into(), template_name: "Built-in".into(), recommended: true,
            title: TIDY_UP_TITLE.into(), prompt: TIDY_UP_PROMPT.into(),
            schedule_kind: BotScheduleKind::Cron, schedule_expr: TIDY_UP_SCHEDULE_EXPR.into(),
            default_enabled: false,
        });
    }
    for tpl in templates.iter().filter(|t| own_tpl.is_none_or(|o| o.id != t.id)) {
        push_tpl(tpl, false, &mut seen, &mut others);
    }
    rec.extend(others);
    rec
}

// ------------------------------------------------------------ LookAround / Handoff / Archive / Takeover

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookAroundDraft {
    pub enabled: bool,
    pub every_hours: u32,
    pub start_hour: u8,
    pub end_hour: u8,
    pub weekdays_only: bool,
}

impl Default for LookAroundDraft {
    fn default() -> Self { Self { enabled: false, every_hours: 4, start_hour: 8, end_hour: 20, weekdays_only: true } }
}

impl ValidateForm for LookAroundDraft {
    fn validate(&self, errs: &mut ValidationErrors) {
        errs.add_if(![2, 4, 8, 24].contains(&self.every_hours), "every_hours", "Look-around cadence must be 2, 4, 8, or 24 hours.");
        errs.add_if(self.start_hour > 23, "start_hour", "Start hour must be 0-23.");
        errs.add_if(self.end_hour == 0 || self.end_hour > 24, "end_hour", "End hour must be 1-24.");
        errs.add_if(self.start_hour == self.end_hour, "end_hour", "Start and end hour must differ.");
    }
}

impl LookAroundDraft {
    pub fn from_bot(bot: &BotRecord) -> Self {
        let l = &bot.look_around;
        Self { enabled: l.enabled, every_hours: l.every_hours, start_hour: l.start_hour, end_hour: l.end_hour, weekdays_only: l.weekdays_only }
    }
    pub fn cycle_hours(&mut self) {
        self.every_hours = match self.every_hours { 2 => 4, 4 => 8, 8 => 24, _ => 2 };
    }
    pub fn to_action(&self, bot_id: &str) -> Result<BotsAction, String> {
        validate_draft(self)?;
        Ok(BotsAction::LookAroundUpdate(BotLookAroundUpdateInput {
            bot_id: bot_id.to_string(), enabled: Some(self.enabled), every_hours: Some(self.every_hours),
            start_hour: Some(self.start_hour), end_hour: Some(self.end_hour), weekdays_only: Some(self.weekdays_only),
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LookAroundState {
    pub bot_id: Option<String>,
    pub draft: LookAroundDraft,
}

impl LookAroundState {
    pub fn from_bot(bot: &BotRecord) -> Self { Self { bot_id: Some(bot.id.clone()), draft: LookAroundDraft::from_bot(bot) } }
    pub fn draft(&self) -> &LookAroundDraft { &self.draft }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffDraft {
    pub to_bot: String,
    pub kind: BotHandoffKind,
    pub title: String,
    pub message: String,
    pub priority: BotItemPriority,
}

impl Default for HandoffDraft {
    fn default() -> Self {
        Self { to_bot: String::new(), kind: BotHandoffKind::Handoff, title: String::new(), message: String::new(), priority: BotItemPriority::Normal }
    }
}

impl ValidateForm for HandoffDraft {
    fn validate(&self, errs: &mut ValidationErrors) {
        errs.require_non_empty("to_bot", &self.to_bot, "Choose a target bot for the handoff.");
        errs.require_non_empty("title", &self.title, "Handoff title is required.");
        errs.require_non_empty("message", &self.message, "Handoff message is required.");
    }
}

impl HandoffDraft {
    pub fn cycle_kind(&mut self) {
        self.kind = match self.kind {
            BotHandoffKind::Handoff => BotHandoffKind::Question,
            BotHandoffKind::Question => BotHandoffKind::Status,
            _ => BotHandoffKind::Handoff,
        };
    }
    pub fn kind_label(&self) -> &'static str {
        match self.kind { BotHandoffKind::Handoff => "Handoff", BotHandoffKind::Question => "Question", BotHandoffKind::Status => "Status" }
    }
    pub fn to_action(&self, from_bot_id: &str) -> Result<BotsAction, String> {
        validate_draft(self)?;
        Ok(BotsAction::HandoffCreate(BotHandoffCreateInput {
            from_bot_id: from_bot_id.to_string(), to_bot: self.to_bot.trim().to_string(),
            kind: Some(self.kind), title: self.title.trim().to_string(),
            message: self.message.trim().to_string(), priority: Some(self.priority),
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunTranscriptState {
    pub bot_id: String,
    pub run_id: String,
    pub offset: usize,
    pub limit: usize,
    pub total: usize,
    pub truncated: bool,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveExportDraft {
    pub dest_path: String,
    pub include_memory: bool,
    pub setup_note: String,
}

impl Default for ArchiveExportDraft {
    fn default() -> Self { Self { dest_path: String::new(), include_memory: true, setup_note: String::new() } }
}

impl ValidateForm for ArchiveExportDraft {
    fn validate(&self, errs: &mut ValidationErrors) {
        errs.require_non_empty("dest_path", &self.dest_path, "Export path is required.");
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TakeoverDraft {
    pub bot_id: String,
    pub project_path: String,
    pub project_name: Option<String>,
    pub goal: String,
    pub source_tab_id: Option<String>,
    pub fresh: bool,
}

impl ValidateForm for TakeoverDraft {
    fn validate(&self, errs: &mut ValidationErrors) {
        errs.require_non_empty("bot_id", &self.bot_id, "Choose a bot to take over the project.");
        errs.require_non_empty("project_path", &self.project_path, "Project path is required.");
        errs.require_non_empty("goal", &self.goal, "Goal is required.");
    }
}

impl TakeoverDraft {
    pub fn to_action(&self) -> Result<BotsAction, String> {
        validate_draft(self)?;
        Ok(BotsAction::Takeover(BotTakeoverInput {
            bot_id: self.bot_id.trim().to_string(),
            project_path: self.project_path.trim().to_string(),
            project_name: self.project_name.clone().filter(|n| !n.trim().is_empty()),
            goal: self.goal.trim().to_string(),
            source_tab_id: self.source_tab_id.clone().filter(|s| !s.trim().is_empty()),
            create_new_session: Some(self.fresh),
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotWorker {
    pub id: String,
    pub bot_id: String,
    pub bot_item_id: Option<String>,
    pub title: String,
    pub status: String,
    pub waiting_approval: bool,
    pub created_at: u64,
    pub stalled: bool,
    pub approval_tool: Option<String>,
    pub pending_question: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestionRow {
    pub id: String,
    pub bot_id: String,
    pub title: String,
    pub rationale: String,
    pub priority: BotItemPriority,
}

// ------------------------------------------------------------ Pure Helpers

pub(crate) fn is_cancelled_worker_status(status: &str) -> bool {
    crate::projection::is_cancelled_worker_status(status)
}

pub fn classify_thread_activity_transition(prev: &ThreadActivity, next: &ThreadActivity) -> Option<BotThreadNoticeKind> {
    if next.attention && !prev.attention { Some(BotThreadNoticeKind::NeedsInput) }
    else if prev.working && !next.working && !next.attention { Some(BotThreadNoticeKind::Done) }
    else { None }
}

pub fn detect_new_needs_you(state: &BotsUiState, known: &HashSet<String>, now_ms: u64) -> Vec<BotsViewEvent> {
    state.snapshot.items.iter()
        .filter(|i| i.status == BotItemStatus::NeedsYou && !crate::model::is_item_snoozed(i, now_ms) && !known.contains(&i.id))
        .map(|i| BotsViewEvent::AttentionNeedsYou { bot_id: i.bot_id.clone(), item_id: i.id.clone(), title: i.title.clone() })
        .collect()
}

pub fn format_transcript_line(line: &mt_plugin_bots::transcript::BotRunTranscriptLine) -> String {
    use mt_plugin_bots::transcript::BotRunTranscriptLine as L;
    match line {
        L::Prompt { ts, text } => format!("[{ts}] Prompt: {text}"),
        L::ToolCall { ts, tool, input } => match input.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(i) => format!("[{ts}] Tool {tool}: {i}"),
            None => format!("[{ts}] Tool {tool}"),
        },
        L::PolicyDenied { ts, tool, reason } => format!("[{ts}] Policy denied {tool}: {reason}"),
        L::Assistant { ts, text } => format!("[{ts}] Assistant: {text}"),
        L::Error { ts, message } => format!("[{ts}] Error: {message}"),
        L::Usage { ts, input_tokens, output_tokens, cache_tokens, cost_usd } => format!(
            "[{ts}] Usage: in {input_tokens} / out {output_tokens} / cache {cache_tokens} / cost {}",
            cost_usd.map(|c| format!("${c:.4}")).unwrap_or_else(|| "-".into())
        ),
        L::Truncated { ts, .. } => format!("[{ts}] Transcript truncated"),
    }
}

pub fn resolve_avatar_input(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() { return Err("Enter an emoji, initials, image path, or data URL.".into()); }
    if trimmed.starts_with("data:image/") || trimmed.starts_with("mascot:") || trimmed.starts_with("text:")
        || parse_bot_avatar(trimmed).is_some()
    {
        return validate_avatar_value(trimmed);
    }
    let path = std::path::Path::new(trimmed);
    if path.is_file() {
        let meta = std::fs::metadata(path).map_err(|e| format!("Avatar file: {e}"))?;
        if meta.len() > 512 * 1024 { return Err("Avatar image must be 512 KB or smaller.".into()); }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let mime = match ext.as_str() {
            "png" => "png", "jpg" | "jpeg" => "jpeg", "gif" => "gif", "webp" => "webp",
            _ => return Err("Avatar image must be .png, .jpg, .jpeg, .gif, or .webp.".into()),
        };
        let bytes = std::fs::read(path).map_err(|e| format!("Read avatar image: {e}"))?;
        return Ok(format!("data:image/{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(&bytes)));
    }
    let clean: String = trimmed.chars().filter(|c| !c.is_control()).collect();
    if !clean.is_empty() && clean.chars().count() <= 3 && clean.chars().all(char::is_alphanumeric) {
        return validate_avatar_value(&format!("text:{clean}"));
    }
    Err("Avatar must be a mascot id, emoji, 1-3 initials, an existing image file path, or a data:image URL.".into())
}
