//! Domain types, constants, runtime/event traits, and in-memory registry for orchestration.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum active workers (`running` or `waiting_answer`) per coordinator session.
pub const MAX_ACTIVE_WORKERS_PER_PARENT: usize = 8;
/// Consecutive worker failures per parent session that trip the dispatch circuit breaker.
pub const DISPATCH_CIRCUIT_BREAK_FAILURES: u32 = 3;
/// Default inactivity timeout (seconds) before emitting a stall warning (no auto-kill).
pub const DEFAULT_WORKER_TIMEOUT_SECS: u64 = 600;
/// Default grace period before reaping an idle `Completed`/`Failed` worker child process.
pub const DEFAULT_IDLE_REAP_DELAY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchRole { Coordinator, Worker }

impl OrchRole {
    pub fn as_str(self) -> &'static str {
        match self { Self::Coordinator => "coordinator", Self::Worker => "worker" }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerStatus { Running, WaitingAnswer, Completed, Failed, Cancelled, Interrupted }

impl WorkerStatus {
    pub fn is_active(self) -> bool { matches!(self, Self::Running | Self::WaitingAnswer) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingQuestion { pub question: String, pub options: Vec<String>, pub asked_at: u64 }

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkerUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_cost_usd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerRecord {
    pub id: String,
    pub parent_session_id: String,
    pub tab_id: String,
    pub session_id: String,
    pub title: String,
    pub task: String,
    pub agent: String,
    pub cwd: String,
    #[serde(default)] pub provider: Option<String>,
    pub model: Option<String>,
    #[serde(default)] pub effort: Option<String>,
    pub permission: String,
    #[serde(default)] pub send_key: Option<String>,
    pub status: WorkerStatus,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default)] pub started_at: u64,
    #[serde(default)] pub finished_at: Option<u64>,
    #[serde(default)] pub duration_ms: u64,
    #[serde(default)] pub timeout_secs: u64,
    #[serde(default)] pub last_activity_at: u64,
    #[serde(default)] pub stalled: bool,
    #[serde(default)] pub usage: WorkerUsage,
    pub summary: Option<String>,
    pub artifacts: Vec<String>,
    pub pending_question: Option<PendingQuestion>,
    pub depth: u8,
    #[serde(default)] pub waiting_approval: bool,
    #[serde(default)] pub approval_tool: Option<String>,
    #[serde(default)] pub worktree: Option<WorkerWorktree>,
    #[serde(default)] pub run_id: Option<String>,
    #[serde(default)] pub task_id: Option<String>,
    #[serde(default)] pub bot_item_id: Option<String>,
    #[serde(default)] pub stop_reason: Option<String>,
}

/// Git worktree isolation metadata attached to a worker spawned with `--worktree`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkerWorktree {
    pub repo_root: String,
    pub path: String,
    pub branch: String,
    pub base_branch: Option<String>,
    pub base_commit: String,
    #[serde(default)] pub merged: bool,
    #[serde(default)] pub cleaned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeDiffSnapshot {
    pub worker_id: String,
    pub branch: String,
    pub worktree_path: String,
    pub repo_root: String,
    pub base_commit: String,
    pub changed_files: Vec<String>,
    pub stat: String,
    pub diff: String,
    pub truncated: bool,
    pub has_uncommitted: bool,
    pub commit_count: usize,
    pub merged: bool,
    pub cleaned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeMergeResult {
    pub merged: bool,
    pub strategy: String,
    pub message: String,
    pub conflicts: Vec<String>,
    pub worker: WorkerRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeCleanupRemoved {
    pub id: String, pub path: String, #[serde(skip_serializing_if = "Option::is_none")] pub branch: Option<String>, pub branch_deleted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeCleanupSkipped { pub id: String, pub path: String, pub reason: String }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeCleanupError { pub id: String, pub path: String, pub error: String }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeCleanupReport {
    pub ok: bool, pub dry_run: bool, pub removed: Vec<WorktreeCleanupRemoved>,
    pub skipped: Vec<WorktreeCleanupSkipped>, pub errors: Vec<WorktreeCleanupError>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchContext {
    pub session_id: String,
    pub role: OrchRole,
    pub worker_id: Option<String>,
}

impl LaunchContext {
    pub fn coordinator(session_id: impl Into<String>) -> Self {
        Self { session_id: session_id.into(), role: OrchRole::Coordinator, worker_id: None }
    }
    pub fn worker(session_id: impl Into<String>, worker_id: impl Into<String>) -> Self {
        Self { session_id: session_id.into(), role: OrchRole::Worker, worker_id: Some(worker_id.into()) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerLaunch {
    pub worker_id: String,
    pub parent_session_id: String,
    pub tab_id: String,
    pub session_id: String,
    pub agent: String,
    pub cwd: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: String,
    pub resume: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParentSessionState {
    RpcIdle { tab_id: String, agent: String },
    RpcBusy { tab_id: String, agent: String },
    TerminalOrOffline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeKind { Ask, Done, ImplicitDone, Failed, Stalled, GateApproved, GateRejected }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WakeItem {
    pub worker_id: String,
    pub worker_title: String,
    pub agent: String,
    pub kind: WakeKind,
    pub status: WorkerStatus,
    pub text: String,
    pub options: Vec<String>,
    pub artifacts: Vec<String>,
    pub created_at: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum OrchEvent {
    WorkerSpawned { worker: WorkerRecord },
    WorkerUpdated { worker: WorkerRecord },
    WorkerAsked { worker: WorkerRecord },
    WorkerDone { worker: WorkerRecord },
    WorkerStopped { worker: WorkerRecord },
    ParentWoken { parent_session_id: String, item_count: usize },
    ParentNotice { parent_session_id: String, items: Vec<WakeItem>, formatted_prompt: String },
    CircuitBreakerChanged { parent_session_id: String, failures: u32, open: bool },
    TasksChanged { parent_session_id: String, run_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CircuitBreakerSnapshot { pub parent_session_id: String, pub failures: u32, pub open: bool }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParentNoticeSnapshot {
    pub parent_session_id: String,
    pub items: Vec<WakeItem>,
    pub formatted_prompt: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus { Active, Completed, Failed, Cancelled }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchRun {
    pub id: String,
    pub parent_session_id: String,
    pub title: String,
    pub status: RunStatus,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus { Pending, Ready, WaitingGate, Running, Completed, Failed, Blocked, Cancelled }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchTask {
    pub id: String,
    pub run_id: String,
    pub parent_session_id: String,
    pub title: String,
    #[serde(default)] pub description: String,
    #[serde(default)] pub deps: Vec<String>,
    #[serde(default)] pub requires_gate: bool,
    #[serde(default)] pub gate_approved: Option<bool>,
    #[serde(default)] pub gate_note: Option<String>,
    pub status: TaskStatus,
    #[serde(default)] pub worker_id: Option<String>,
    #[serde(default)] pub summary: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TasksChangedPayload { pub parent_session_id: String, pub run_id: String }

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct PersistedOrchState {
    pub(super) version: u32,
    pub(super) workers: Vec<WorkerRecord>,
    pub(super) runs: Vec<OrchRun>,
    pub(super) tasks: Vec<OrchTask>,
}

/// Side-effect boundary for the orchestration service.
pub trait OrchRuntime: Send + Sync + 'static {
    fn allowed_project_roots(&self) -> Vec<PathBuf>;
    fn default_cwd_for_session(&self, session_id: &str) -> Option<PathBuf>;
    fn default_agent_for_session(&self, session_id: &str) -> Option<String>;
    fn parent_session_state(&self, parent_session_id: &str) -> ParentSessionState;
    fn spawn_worker_process(&self, launch: &WorkerLaunch) -> Result<(), String>;
    fn send_prompt(&self, tab_id: &str, agent: &str, text: &str) -> Result<(), String>;
    fn stop_worker_process(&self, tab_id: &str, reason: &str);
    fn emit_event(&self, event: OrchEvent);
    fn list_models(&self, agent: Option<&str>) -> Value;
}

/// Framework-neutral sink for orchestration UI pushes.
pub trait OrchEventSink: Send + Sync + 'static {
    fn emit(&self, event: OrchEvent);
}

#[derive(Debug, Default)]
pub(super) struct Registry {
    pub(super) workers: HashMap<String, WorkerRecord>,
    pub(super) by_session: HashMap<String, String>,
    pub(super) pending_wakes: HashMap<String, Vec<WakeItem>>,
    pub(super) optimistic_busy: HashMap<String, bool>,
    pub(super) manual_notices: HashMap<String, Vec<WakeItem>>,
    pub(super) consecutive_failures: HashMap<String, u32>,
    pub(super) send_keys: HashMap<(String, String), String>,
    pub(super) runs: HashMap<String, OrchRun>,
    pub(super) tasks: HashMap<String, OrchTask>,
    /// Scheduled idle process reaps for `Completed`/`Failed` workers: `worker_id -> (deadline, generation)`.
    pub(super) pending_reaps: HashMap<String, (Instant, u64)>,
    /// Monotonic lifecycle generation per worker; bumped on spawn, send, and resume.
    pub(super) worker_generations: HashMap<String, u64>,
    /// Workers whose child process has been reaped or exited while preserving their record.
    pub(super) reaped_workers: HashSet<String>,
}
