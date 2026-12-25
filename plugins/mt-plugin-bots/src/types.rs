//! Wire and persistence types for MultiTerminals Bots.

use std::collections::BTreeMap;

use mt_host::agent_kind::AgentKind;
use serde::{Deserialize, Deserializer, Serialize};

use super::delivery_queue::BotQueuedDelivery;
use super::look_around::{BotLookAroundConfig, BotSuggestion};
use super::mcp_tools::BotMcpTransport;
use super::memory_history::MemorySnapshot;
use super::usage_limit::{BotItemWaitKind, UsageLimitStop};

pub const BOTS_STORE_VERSION: u32 = 1;
pub const BOT_PERMISSIONS: &[&str] = mt_host::agent_policy::CHAT_PERMISSIONS;

fn default_store_version() -> u32 { BOTS_STORE_VERSION }
fn default_true() -> bool { true }
fn is_false(v: &bool) -> bool { !*v }
fn default_one() -> u32 { 1 }
fn default_trigger_cooldown_secs() -> u64 { 900 }

fn deserialize_double_option<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotStatus { Active, Paused }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotAgent { Pi, Claude, Codex }

impl From<BotAgent> for AgentKind {
    fn from(a: BotAgent) -> Self {
        match a { BotAgent::Pi => Self::Pi, BotAgent::Claude => Self::Claude, BotAgent::Codex => Self::Codex }
    }
}

impl From<AgentKind> for BotAgent {
    fn from(a: AgentKind) -> Self {
        match a { AgentKind::Pi => Self::Pi, AgentKind::Claude => Self::Claude, AgentKind::Codex => Self::Codex }
    }
}

impl BotAgent {
    pub fn as_str(self) -> &'static str { AgentKind::from(self).as_str() }
    pub fn allowed_efforts(self) -> &'static [&'static str] { AgentKind::from(self).effort_levels() }
}

pub fn validate_bot_permission(raw: &str) -> Result<String, String> {
    mt_host::agent_policy::validate_permission(raw).map(str::to_string)
}
pub fn normalize_bot_permission(raw: &str) -> String {
    mt_host::agent_policy::normalize_permission(raw).to_string()
}
pub fn validate_bot_effort(agent: BotAgent, raw: &str) -> Result<Option<String>, String> {
    AgentKind::from(agent).validate_effort(raw)
}
pub fn normalize_bot_effort(agent: BotAgent, raw: Option<&str>) -> Option<String> {
    AgentKind::from(agent).normalize_effort(raw)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotAccentColor { Blue, Amber, Green, Purple, Rose, Teal }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotSessionSource { Chat, Automation, Task }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotLinkedProject { pub project_id: String, pub name: String, pub path: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSessionRecord {
    pub id: String,
    pub bot_id: String,
    pub title: String,
    pub agent: BotAgent,
    pub session_id: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub source: BotSessionSource,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub title_auto: Option<bool>,
    #[serde(default)] pub automation_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")] pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub worker_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cwd: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl BotSessionRecord {
    pub fn is_cancelled_task(&self) -> bool {
        self.source == BotSessionSource::Task && self.worker_status.as_deref().map(str::trim).is_some_and(|s| {
            s.eq_ignore_ascii_case("cancelled") || s.eq_ignore_ascii_case("canceled") || s.eq_ignore_ascii_case("stopped")
        })
    }

    pub fn is_active_task(&self) -> bool {
        self.source == BotSessionSource::Task && self.worker_status.as_deref().map(str::trim).is_some_and(|s| {
            s.eq_ignore_ascii_case("running")
                || s.eq_ignore_ascii_case("waiting")
                || s.eq_ignore_ascii_case("waiting_answer")
                || s.eq_ignore_ascii_case("waiting_approval")
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotRecord {
    pub id: String,
    pub name: String,
    pub folder: String,
    pub home_path: String,
    #[serde(default)] pub role: String,
    pub avatar: String,
    pub accent_color: BotAccentColor,
    pub status: BotStatus,
    pub agent: BotAgent,
    #[serde(default)] pub provider: Option<String>,
    #[serde(default)] pub model: Option<String>,
    #[serde(default)] pub effort: Option<String>,
    pub permission: String,
    #[serde(default)] pub linked_projects: Vec<BotLinkedProject>,
    #[serde(default)] pub sessions: Vec<BotSessionRecord>,
    #[serde(default)] pub active_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub main_session_id: Option<String>,
    #[serde(default = "default_true")] pub auto_resume_on_limit: bool,
    #[serde(default)] pub look_around: BotLookAroundConfig,
    #[serde(default)] pub terminal_session_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<super::import_sources::BotImportOrigin>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub disabled_skills: Vec<String>,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotSessionRole { Main, Chat, Task, Automation }

impl BotSessionRole {
    pub fn as_str(&self) -> &'static str {
        match self { Self::Main => "main", Self::Chat => "chat", Self::Task => "task", Self::Automation => "automation" }
    }
}

impl BotRecord {
    pub fn normalize_runtime_fields(&mut self) -> bool {
        let permission = normalize_bot_permission(&self.permission);
        let effort = normalize_bot_effort(self.agent, self.effort.as_deref());
        let changed = permission != self.permission || effort != self.effort;
        if changed { self.permission = permission; self.effort = effort; }
        changed
    }

    pub fn main_session_id_resolved(&self) -> Option<&str> {
        if let Some(mid) = self.main_session_id.as_deref() {
            if let Some(s) = self.sessions.iter().find(|s| !s.archived && (s.id == mid || s.session_id == mid)) { return Some(s.id.as_str()); }
        }
        let is_main_title = |s: &BotSessionRecord| !s.archived && s.source == BotSessionSource::Chat && (s.title.trim().is_empty() || s.title.trim().eq_ignore_ascii_case("main"));
        self.sessions.iter().filter(|s| is_main_title(s)).max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)))
            .or_else(|| self.sessions.iter().find(|s| !s.archived && s.source == BotSessionSource::Chat))
            .or_else(|| self.sessions.iter().find(|s| !s.archived))
            .map(|s| s.id.as_str())
    }

    pub fn main_session(&self) -> Option<&BotSessionRecord> {
        let mid = self.main_session_id_resolved()?;
        self.sessions.iter().find(|s| s.id == mid || s.session_id == mid)
    }

    pub fn is_main_session(&self, id_or_session_id: &str) -> bool {
        self.main_session().is_some_and(|m| m.id == id_or_session_id || m.session_id == id_or_session_id)
    }

    pub fn session_role(&self, id_or_session_id: &str) -> BotSessionRole {
        if self.is_main_session(id_or_session_id) { return BotSessionRole::Main; }
        self.sessions.iter().find(|s| s.id == id_or_session_id || s.session_id == id_or_session_id)
            .map(|s| match s.source {
                BotSessionSource::Chat => BotSessionRole::Chat,
                BotSessionSource::Task => BotSessionRole::Task,
                BotSessionSource::Automation => BotSessionRole::Automation,
            })
            .unwrap_or(BotSessionRole::Chat)
    }

    pub fn ensure_main_session(&mut self, now: u64) -> bool {
        let is_main_title = |t: &str| t.trim().is_empty() || t.trim().eq_ignore_ascii_case("main");
        let mut dirty = false;
        let existing_main_id = self.main_session_id.as_deref()
            .and_then(|mid| self.sessions.iter().find(|s| !s.archived && s.source == BotSessionSource::Chat && is_main_title(&s.title) && (s.id == mid || s.session_id == mid)))
            .or_else(|| self.sessions.iter().filter(|s| !s.archived && s.source == BotSessionSource::Chat && is_main_title(&s.title)).max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id))))
            .map(|s| s.id.clone());
        if let Some(resolved_id) = existing_main_id {
            if self.main_session_id.as_deref() != Some(resolved_id.as_str()) {
                self.main_session_id = Some(resolved_id.clone());
                dirty = true;
            }
            if let Some(sess) = self.sessions.iter_mut().find(|s| s.id == resolved_id || s.session_id == resolved_id) {
                if sess.title_auto != Some(false) { sess.title_auto = Some(false); dirty = true; }
                if sess.title != "Main" { sess.title = "Main".into(); dirty = true; }
            }
        } else {
            let sess_id = mt_host::mint_id("bsess");
            self.sessions.insert(0, BotSessionRecord {
                id: sess_id.clone(), bot_id: self.id.clone(), title: "Main".into(), agent: self.agent,
                session_id: sess_id.clone(), created_at: now, updated_at: now, source: BotSessionSource::Chat,
                title_auto: Some(false), automation_id: None, archived: false, worker_id: None,
                worker_status: None, parent_session_id: None, worktree_path: None, cwd: None,
                extra: serde_json::Map::new(),
            });
            self.main_session_id = Some(sess_id);
            dirty = true;
        }
        if !self.active_session_id.as_deref().is_some_and(|aid| self.sessions.iter().any(|s| !s.archived && (s.id == aid || s.session_id == aid))) {
            self.active_session_id = self.main_session_id.clone();
            dirty = true;
        }
        dirty
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotScheduleKind { Cron, Interval, Once }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotStarterSkill { pub name: String, pub description: String, pub content: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTemplateAutomation {
    pub title: String, pub prompt: String, pub schedule_kind: BotScheduleKind,
    pub schedule_expr: String, #[serde(default)] pub default_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTemplate {
    pub id: String, pub name: String, pub role: String, pub avatar: String,
    pub accent_color: BotAccentColor, #[serde(default)] pub category: String,
    pub description: String, pub soul_markdown: String, pub memory_markdown: String,
    pub suggested_automations: Vec<BotTemplateAutomation>,
    #[serde(default)] pub starter_skills: Vec<BotStarterSkill>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotItemStatus { Planned, Working, Waiting, NeedsYou, Done, Canceled }

impl BotItemStatus {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "planned" => Some(Self::Planned), "working" => Some(Self::Working),
            "waiting" => Some(Self::Waiting), "needs_you" => Some(Self::NeedsYou),
            "done" => Some(Self::Done), "canceled" => Some(Self::Canceled),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned", Self::Working => "working", Self::Waiting => "waiting",
            Self::NeedsYou => "needs_you", Self::Done => "done", Self::Canceled => "canceled",
        }
    }

    pub fn is_terminal(self) -> bool { matches!(self, Self::Done | Self::Canceled) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotItemPriority { Low, Normal, High, Urgent }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotItemQuestion { pub prompt: String, #[serde(default)] pub options: Vec<String> }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotItemAuthor { Bot, Owner, System }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotItemKind { #[default] Task, Suggestion, #[serde(other)] Unknown }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotItemLinkKind { Worker, PullRequest, Worktree, #[serde(other)] Unknown }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotItemLink {
    pub kind: BotItemLinkKind,
    #[serde(rename = "ref")] pub r#ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub url: Option<String>,
    #[serde(default)] pub linked_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotAttachmentKind { Image, File, #[serde(other)] Unknown }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotItemAttachment {
    pub kind: BotAttachmentKind, pub name: String, pub path: String, #[serde(default)] pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BotItemAttachmentInput {
    Path(String),
    Object {
        path: String,
        #[serde(default)] name: Option<String>,
        #[serde(default)] kind: Option<BotAttachmentKind>,
        #[serde(default)] size: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotPrStatus {
    pub number: u64, pub state: String, pub title: String, pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub mergeable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub checks_summary: Option<String>,
    pub fetched_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotItemUpdate {
    pub id: String, pub author: BotItemAuthor, pub text: String,
    #[serde(default)] pub status: Option<BotItemStatus>,
    pub created_at: u64,
    #[serde(default)] pub attachments: Vec<BotItemAttachment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerDeliveryState { Queued, Delivered, Failed }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerDeliveryStatus {
    pub request_id: String,
    pub state: AnswerDeliveryState,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotItem {
    pub id: String, pub bot_id: String,
    #[serde(default)] pub session_id: Option<String>,
    pub title: String,
    #[serde(default)] pub description: String,
    pub status: BotItemStatus, pub priority: BotItemPriority,
    #[serde(default)] pub question: Option<BotItemQuestion>,
    #[serde(default)] pub owner_answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub answer_delivery: Option<AnswerDeliveryStatus>,
    #[serde(default)] pub artifacts: Vec<String>,
    #[serde(default)] pub updates: Vec<BotItemUpdate>,
    pub created_at: u64, pub updated_at: u64,
    #[serde(default)] pub resolved_at: Option<u64>,
    #[serde(default)] pub source_bot_id: Option<String>,
    #[serde(default)] pub source_bot_name: Option<String>,
    #[serde(default)] pub wait_kind: Option<BotItemWaitKind>,
    #[serde(default)] pub wait_reason: Option<String>,
    #[serde(default)] pub resume_at: Option<u64>,
    #[serde(default)] pub links: Vec<BotItemLink>,
    #[serde(default)] pub kind: BotItemKind,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub snoozed_until: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub waiting_check_back_at: Option<u64>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotAutomationRunStatus { Running, Completed, Quiet, Failed, Skipped }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotAutomationTrigger { Schedule, Manual, Catchup }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotAutomationKind { #[default] Standard, TidyUp }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotAutomation {
    pub id: String, pub bot_id: String, pub title: String, pub prompt: String,
    #[serde(default)] pub kind: BotAutomationKind,
    pub enabled: bool, pub schedule_kind: BotScheduleKind, pub schedule_expr: String,
    #[serde(default)] pub last_run_at: Option<u64>,
    #[serde(default)] pub next_run_at: Option<u64>,
    #[serde(default)] pub last_status: Option<BotAutomationRunStatus>,
    #[serde(default)] pub last_summary: Option<String>,
    pub created_at: u64, pub updated_at: u64,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotAutomationRun {
    pub id: String, pub automation_id: String, pub bot_id: String,
    pub trigger: BotAutomationTrigger, pub status: BotAutomationRunStatus, pub started_at: u64,
    #[serde(default)] pub finished_at: Option<u64>,
    #[serde(default)] pub duration_ms: u64,
    #[serde(default)] pub summary: Option<String>,
    #[serde(default)] pub error: Option<String>,
    #[serde(default)] pub session_id: Option<String>,
    #[serde(default)] pub item_id: Option<String>,
    #[serde(default = "default_one")] pub attempts: u32,
    #[serde(default)] pub retried_reason: Option<String>,
    #[serde(default)] pub activity: Vec<String>,
    #[serde(default)] pub has_transcript: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub kind: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotMemoryNote { pub name: String, pub path: String, pub updated_at: u64, pub size: u64 }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotProfileFiles {
    pub bot_id: String, pub home_path: String, pub soul: String, pub memory: String,
    pub memory_notes: Vec<BotMemoryNote>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotMemoryUndoResult {
    pub bot_id: String, pub snapshot_id: String, pub already_undone: bool, pub message: String,
    pub profile: BotProfileFiles,
    #[serde(default)] pub memory_history: Vec<MemorySnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotTriggerKind { #[default] UnmergedWorktree, CiFailure, PrReviewComment, FileChange }

impl BotTriggerKind {
    #[allow(dead_code)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnmergedWorktree => "unmerged_worktree", Self::CiFailure => "ci_failure",
            Self::PrReviewComment => "pr_review_comment", Self::FileChange => "file_change",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::UnmergedWorktree => "Unmerged worktree", Self::CiFailure => "CI failure",
            Self::PrReviewComment => "PR review comment", Self::FileChange => "File change",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotTriggerAction { #[default] RunAutomation, CreateSuggestion }

impl BotTriggerAction {
    #[allow(dead_code)]
    pub fn as_str(self) -> &'static str {
        match self { Self::RunAutomation => "run_automation", Self::CreateSuggestion => "create_suggestion" }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTrigger {
    pub id: String, pub bot_id: String, pub title: String, pub kind: BotTriggerKind,
    #[serde(default = "default_true")] pub enabled: bool,
    #[serde(default)] pub project_path: Option<String>,
    #[serde(default)] pub glob_or_pattern: Option<String>,
    #[serde(default)] pub prompt_template: String,
    #[serde(default)] pub action: BotTriggerAction,
    #[serde(default = "default_trigger_cooldown_secs")] pub cooldown_secs: u64,
    #[serde(default)] pub last_checked_at: Option<u64>,
    #[serde(default)] pub last_fired_at: Option<u64>,
    #[serde(default)] pub last_fingerprint: Option<String>,
    #[serde(default)] pub last_error: Option<String>,
    #[serde(default)] pub created_at: u64,
    #[serde(default)] pub updated_at: u64,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTriggerCreateInput {
    pub bot_id: String, pub title: String, pub kind: BotTriggerKind,
    #[serde(default)] pub enabled: Option<bool>,
    #[serde(default)] pub project_path: Option<String>,
    #[serde(default)] pub glob_or_pattern: Option<String>,
    #[serde(default)] pub prompt_template: String,
    #[serde(default)] pub action: Option<BotTriggerAction>,
    #[serde(default)] pub cooldown_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTriggerUpdateInput {
    pub id: String,
    #[serde(default)] pub title: Option<String>,
    #[serde(default)] pub kind: Option<BotTriggerKind>,
    #[serde(default)] pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")] pub project_path: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")] pub glob_or_pattern: Option<Option<String>>,
    #[serde(default)] pub prompt_template: Option<String>,
    #[serde(default)] pub action: Option<BotTriggerAction>,
    #[serde(default)] pub cooldown_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTriggerEvaluateResult {
    pub trigger: BotTrigger, pub matched: bool, pub fired: bool, pub deduped: bool,
    pub in_cooldown: bool, pub baseline_established: bool, pub summary: String,
    #[serde(default)] pub fingerprint: Option<String>,
    #[serde(default)] pub error: Option<String>,
    #[serde(default)] pub run_id: Option<String>,
    #[serde(default)] pub suggestion_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSnapshot {
    pub bots: Vec<BotRecord>, pub items: Vec<BotItem>, pub automations: Vec<BotAutomation>,
    pub runs: Vec<BotAutomationRun>, pub templates: Vec<BotTemplate>,
    #[serde(default)] pub handoffs: Vec<BotHandoffRecord>,
    #[serde(default)] pub queued_deliveries: Vec<BotQueuedDelivery>,
    #[serde(default)] pub usage_limits: Vec<UsageLimitStop>,
    #[serde(default)] pub suggestions: Vec<BotSuggestion>,
    #[serde(default)] pub groups: Vec<serde_json::Value>,
    #[serde(default)] pub triggers: Vec<BotTrigger>,
    #[serde(default)] pub memory_history: BTreeMap<String, Vec<MemorySnapshot>>,
    pub needs_you_count: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotCreateInput {
    pub name: String,
    #[serde(default)] pub role: Option<String>,
    #[serde(default)] pub avatar: Option<String>,
    #[serde(default)] pub accent_color: Option<BotAccentColor>,
    #[serde(default)] pub template_id: Option<String>,
    #[serde(default)] pub agent: Option<BotAgent>,
    #[serde(default)] pub provider: Option<String>,
    #[serde(default)] pub model: Option<String>,
    #[serde(default)] pub effort: Option<String>,
    #[serde(default)] pub permission: Option<String>,
    #[serde(default)] pub linked_projects: Option<Vec<BotLinkedProject>>,
    #[serde(default)] pub soul_markdown: Option<String>,
    #[serde(default)] pub memory_markdown: Option<String>,
    #[serde(default)] pub create_suggested_automations: Option<bool>,
    #[serde(default)] pub auto_resume_on_limit: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotUpdateInput {
    pub id: String,
    #[serde(default)] pub name: Option<String>,
    #[serde(default)] pub role: Option<String>,
    #[serde(default)] pub avatar: Option<String>,
    #[serde(default)] pub accent_color: Option<BotAccentColor>,
    #[serde(default)] pub status: Option<BotStatus>,
    #[serde(default)] pub agent: Option<BotAgent>,
    #[serde(default, deserialize_with = "deserialize_double_option")] pub provider: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")] pub model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")] pub effort: Option<Option<String>>,
    #[serde(default)] pub permission: Option<String>,
    #[serde(default)] pub linked_projects: Option<Vec<BotLinkedProject>>,
    #[serde(default)] pub auto_resume_on_limit: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotItemCreateInput {
    pub bot_id: String,
    #[serde(default)] pub session_id: Option<String>,
    pub title: String,
    #[serde(default)] pub description: Option<String>,
    #[serde(default)] pub status: Option<BotItemStatus>,
    #[serde(default)] pub priority: Option<BotItemPriority>,
    #[serde(default)] pub question: Option<BotItemQuestion>,
    #[serde(default)] pub artifacts: Option<Vec<String>>,
    #[serde(default)] pub kind: Option<BotItemKind>,
    #[serde(default)] pub attachments: Option<Vec<BotItemAttachmentInput>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotItemUpdateInput {
    pub id: String,
    #[serde(default)] pub title: Option<String>,
    #[serde(default)] pub description: Option<String>,
    #[serde(default)] pub status: Option<BotItemStatus>,
    #[serde(default)] pub priority: Option<BotItemPriority>,
    #[serde(default, deserialize_with = "deserialize_double_option")] pub question: Option<Option<BotItemQuestion>>,
    #[serde(default)] pub note: Option<String>,
    #[serde(default)] pub author: Option<BotItemAuthor>,
    #[serde(default)] pub artifact: Option<String>,
    #[serde(default)] pub attachments: Option<Vec<BotItemAttachmentInput>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotItemLinkInput {
    pub item_id: String, pub kind: BotItemLinkKind, #[serde(rename = "ref")] pub r#ref: String,
    #[serde(default)] pub label: Option<String>, #[serde(default)] pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotAutomationCreateInput {
    pub bot_id: String, pub title: String, pub prompt: String,
    #[serde(default)] pub kind: Option<BotAutomationKind>,
    pub schedule_kind: BotScheduleKind, pub schedule_expr: String,
    #[serde(default)] pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotAutomationUpdateInput {
    pub id: String,
    #[serde(default)] pub title: Option<String>,
    #[serde(default)] pub prompt: Option<String>,
    #[serde(default)] pub schedule_kind: Option<BotScheduleKind>,
    #[serde(default)] pub schedule_expr: Option<String>,
    #[serde(default)] pub enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotChangedEvent { pub reason: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotWakeEvent {
    pub bot_id: String, pub session_id: String, pub item_id: String, pub prompt: String, pub delivered: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotAutomationProgressPhase { Starting, Streaming, Retrying, Finished, Failed }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotAutomationProgressEvent {
    pub run_id: String, pub automation_id: String, pub bot_id: String,
    pub phase: BotAutomationProgressPhase, pub attempt: u32, pub max_attempts: u32,
    #[serde(default)] pub status_line: Option<String>,
    #[serde(default)] pub text_preview: Option<String>,
    #[serde(default)] pub next_retry_at: Option<u64>,
    pub ts: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotHandoffKind { #[default] Handoff, Question, Status }

impl BotHandoffKind {
    #[allow(dead_code)]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "handoff" => Some(Self::Handoff), "question" => Some(Self::Question), "status" => Some(Self::Status), _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self { Self::Handoff => "handoff", Self::Question => "question", Self::Status => "status" }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotHandoffRecord {
    pub id: String, pub from_bot_id: String, pub from_bot_name: String,
    pub to_bot_id: String, pub to_bot_name: String, pub kind: BotHandoffKind,
    pub title: String, pub message: String, pub priority: BotItemPriority,
    #[serde(default)] pub item_id: Option<String>,
    pub created_at: u64,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotHandoffCreateInput {
    pub from_bot_id: String, pub to_bot: String,
    #[serde(default)] pub kind: Option<BotHandoffKind>,
    pub title: String, pub message: String,
    #[serde(default)] pub priority: Option<BotItemPriority>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotRegistryFile {
    #[serde(default = "default_store_version")] pub version: u32,
    #[serde(default)] pub bots: Vec<BotRecord>,
    #[serde(skip)] pub preserved_bots: Vec<serde_json::Value>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}
impl Default for BotRegistryFile {
    fn default() -> Self { Self { version: BOTS_STORE_VERSION, bots: Vec::new(), preserved_bots: Vec::new(), extra: serde_json::Map::new() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotItemsFile {
    #[serde(default = "default_store_version")] pub version: u32,
    #[serde(default)] pub items: Vec<BotItem>,
    #[serde(skip)] pub preserved_items: Vec<serde_json::Value>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}
impl Default for BotItemsFile {
    fn default() -> Self { Self { version: BOTS_STORE_VERSION, items: Vec::new(), preserved_items: Vec::new(), extra: serde_json::Map::new() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotAutomationsFile {
    #[serde(default = "default_store_version")] pub version: u32,
    #[serde(default)] pub automations: Vec<BotAutomation>,
    #[serde(default)] pub runs: Vec<BotAutomationRun>,
    #[serde(skip)] pub preserved_automations: Vec<serde_json::Value>,
    #[serde(skip)] pub preserved_runs: Vec<serde_json::Value>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}
impl Default for BotAutomationsFile {
    fn default() -> Self {
        Self { version: BOTS_STORE_VERSION, automations: Vec::new(), runs: Vec::new(), preserved_automations: Vec::new(), preserved_runs: Vec::new(), extra: serde_json::Map::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTriggersFile {
    #[serde(default = "default_store_version")] pub version: u32,
    #[serde(default)] pub triggers: Vec<BotTrigger>,
    #[serde(skip)] pub preserved_triggers: Vec<serde_json::Value>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}
impl Default for BotTriggersFile {
    fn default() -> Self { Self { version: BOTS_STORE_VERSION, triggers: Vec::new(), preserved_triggers: Vec::new(), extra: serde_json::Map::new() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotHandoffsFile {
    #[serde(default = "default_store_version")] pub version: u32,
    #[serde(default)] pub handoffs: Vec<BotHandoffRecord>,
    #[serde(skip)] pub preserved_handoffs: Vec<serde_json::Value>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}
impl Default for BotHandoffsFile {
    fn default() -> Self { Self { version: BOTS_STORE_VERSION, handoffs: Vec::new(), preserved_handoffs: Vec::new(), extra: serde_json::Map::new() } }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotLookAroundUpdateInput {
    pub bot_id: String,
    #[serde(default)] pub enabled: Option<bool>,
    #[serde(default)] pub every_hours: Option<u32>,
    #[serde(default)] pub start_hour: Option<u8>,
    #[serde(default)] pub end_hour: Option<u8>,
    #[serde(default)] pub weekdays_only: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSuggestionStartResult {
    pub suggestion: BotSuggestion, pub item: BotItem,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub session_id: Option<String>,
    pub delivered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotRunContinueInChatResult {
    pub session: BotSessionRecord, pub initial_prompt: String, pub delivered: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTakeoverInput {
    pub bot_id: String, pub project_path: String,
    #[serde(default)] pub project_name: Option<String>,
    pub goal: String,
    #[serde(default)] pub source_tab_id: Option<String>,
    #[serde(default)] pub create_new_session: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTakeoverResult {
    pub bot: BotRecord, pub item: BotItem, pub session: BotSessionRecord, pub delivered: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotMcpServerUpsertInput {
    pub bot_id: String, pub name: String, pub transport: BotMcpTransport,
    #[serde(default)] pub url: Option<String>,
    #[serde(default)] pub command: Option<String>,
    #[serde(default)] pub args: Option<Vec<String>>,
    #[serde(default)] pub enabled: Option<bool>,
    #[serde(default)] pub headers: Option<BTreeMap<String, String>>,
    #[serde(default)] pub env: Option<BTreeMap<String, String>>,
    #[serde(default)] pub replace_secrets: Option<bool>,
    #[serde(default)] pub remove_secret_keys: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotArchiveScanResult {
    pub clean: bool, pub entry_names: Vec<String>, pub skipped_stdio_tools: Vec<String>,
    #[serde(default)] pub findings: Vec<super::secret_scan::SecretFinding>,
    pub manifest: super::archive::BotPackageManifest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotArchiveExportResult {
    pub exported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub dest_path: Option<String>,
    pub entry_names: Vec<String>, pub skipped_stdio_tools: Vec<String>,
    #[serde(default)] pub findings: Vec<super::secret_scan::SecretFinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub blocked_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub manifest: Option<super::archive::BotPackageManifest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotArchiveInspectResult {
    pub manifest: super::archive::BotPackageManifest,
    pub skills: Vec<String>, pub tools: Vec<super::archive::BotPackageTool>,
    pub schedules: Vec<super::archive::BotPackageSchedule>, pub memory_files: Vec<String>,
    pub has_memory: bool, #[serde(default)] pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotArchiveImportResult {
    pub bot: BotRecord, pub imported_skills: Vec<String>, pub imported_memory_files: Vec<String>,
    pub imported_automations: Vec<BotAutomation>,
    pub tools_requiring_confirmation: Vec<super::archive::BotPackageTool>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub setup_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotExternalImportResult {
    pub bot: BotRecord, pub origin: super::import_sources::BotImportOrigin,
    pub imported_skills: Vec<String>, pub imported_memory: bool,
    #[serde(default)] pub skipped_entries: Vec<super::import_sources::SkippedImportEntry>,
}
