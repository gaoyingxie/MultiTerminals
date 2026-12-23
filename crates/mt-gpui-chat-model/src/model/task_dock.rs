//! Task Dock snapshots: pi `todo`, Claude `TodoWrite`, and pi-goal-x goals.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaskStatus { Pending, InProgress, Completed, Skipped }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskItem { pub id: Option<String>, pub label: String, pub active_form: Option<String>, pub status: TaskStatus }

impl TaskItem {
    pub fn display_label(&self) -> &str {
        match (&self.active_form, self.status) {
            (Some(a), TaskStatus::InProgress) if !a.is_empty() => a,
            _ => &self.label,
        }
    }
    pub fn check_mark(&self) -> &'static str {
        match self.status { TaskStatus::Completed => "✓", TaskStatus::InProgress => "•", TaskStatus::Skipped => "–", TaskStatus::Pending => "○" }
    }
    pub fn status_label(&self) -> &'static str {
        match self.status { TaskStatus::Completed => "Completed", TaskStatus::InProgress => "In progress", TaskStatus::Skipped => "Skipped", TaskStatus::Pending => "To do" }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskGoal { pub objective: String, pub status: String, pub tokens_used: Option<u64>, pub active_seconds: Option<u64> }

impl TaskGoal {
    pub fn status_label(&self) -> String { goal_status_label(&self.status) }
    pub fn is_complete(&self) -> bool { self.status.eq_ignore_ascii_case("complete") }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskSource { Todo, TodoWrite, Goal }
impl TaskSource {
    pub fn title(self) -> &'static str { match self { Self::Goal => "Goal", Self::Todo | Self::TodoWrite => "To do" } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSnapshot { pub source: TaskSource, pub tasks: Vec<TaskItem>, pub goal: Option<TaskGoal> }

impl TaskSnapshot {
    pub fn title(&self) -> &'static str { self.source.title() }
    pub fn progress(&self) -> (usize, usize) {
        (self.tasks.iter().filter(|t| t.status == TaskStatus::Completed).count(), self.tasks.len())
    }
    pub fn is_complete_goal(&self) -> bool { self.goal.as_ref().is_some_and(TaskGoal::is_complete) }
    pub fn running_task(&self) -> Option<&TaskItem> { self.tasks.iter().find(|t| t.status == TaskStatus::InProgress) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskDockState { goal: Option<TaskSnapshot>, todo: Option<TaskSnapshot>, todo_from_prior_turn: bool }

impl TaskDockState {
    pub fn observe(&mut self, snapshot: TaskSnapshot) {
        match snapshot.source {
            TaskSource::Goal => self.goal = Some(snapshot),
            TaskSource::Todo | TaskSource::TodoWrite => { self.todo = Some(snapshot); self.todo_from_prior_turn = false; }
        }
    }
    pub fn note_user_prompt(&mut self) { if self.todo.is_some() { self.todo_from_prior_turn = true; } }
    pub fn current(&self) -> Option<TaskSnapshot> {
        if let Some(g) = self.goal.as_ref().filter(|g| !g.is_complete_goal()) { return Some(g.clone()); }
        let todo = self.todo.as_ref()?;
        let eff = if self.todo_from_prior_turn { still_open(todo) } else { todo.clone() };
        (!eff.tasks.is_empty()).then_some(eff)
    }
}

pub fn still_open(s: &TaskSnapshot) -> TaskSnapshot {
    TaskSnapshot {
        source: s.source,
        tasks: s.tasks.iter().filter(|t| t.status != TaskStatus::Completed).cloned().collect(),
        goal: s.goal.clone(),
    }
}

pub fn docked_task_list(snapshots: &[TaskSnapshot]) -> Option<TaskSnapshot> {
    let newest_goal = snapshots.iter().rev().find(|s| s.source == TaskSource::Goal);
    if let Some(g) = newest_goal.filter(|g| !g.is_complete_goal()) { return Some(g.clone()); }
    snapshots.iter().rev().find(|s| s.source != TaskSource::Goal).filter(|t| !t.tasks.is_empty()).cloned()
}

pub fn custom_todo_snapshot(tasks: &Value) -> Option<TaskSnapshot> {
    let list = tasks_of(tasks.as_array()?, "subject");
    (!list.is_empty()).then_some(TaskSnapshot { source: TaskSource::Todo, tasks: list, goal: None })
}

pub fn codex_plan_snapshot(plan: &[Value]) -> Option<TaskSnapshot> {
    let tasks = plan.iter().filter_map(|e| {
        let o = e.as_object()?;
        let label = trim_val(o.get("step"));
        let status = parse_status(o.get("status"))?;
        (!label.is_empty()).then_some(TaskItem { id: None, label, active_form: None, status })
    }).collect();
    Some(TaskSnapshot { source: TaskSource::Todo, tasks, goal: None })
}

fn trim_val(v: Option<&Value>) -> String { v.and_then(Value::as_str).map(str::trim).unwrap_or("").into() }
fn non_neg_u64(v: Option<&Value>) -> Option<u64> {
    v?.as_f64().filter(|n| n.is_finite() && *n >= 0.0).map(|n| n.round() as u64)
}
fn parse_status(v: Option<&Value>) -> Option<TaskStatus> {
    match v.and_then(Value::as_str).unwrap_or("") {
        "completed" | "complete" => Some(TaskStatus::Completed),
        "in_progress" | "inProgress" => Some(TaskStatus::InProgress),
        "skipped" => Some(TaskStatus::Skipped),
        "deleted" => None,
        _ => Some(TaskStatus::Pending),
    }
}

fn tasks_of(entries: &[Value], label_key: &str) -> Vec<TaskItem> {
    entries.iter().filter_map(|e| {
        let o = e.as_object()?;
        let label = trim_val(o.get(label_key));
        let status = parse_status(o.get("status"))?;
        if label.is_empty() { return None; }
        let af = trim_val(o.get("activeForm"));
        let id = match o.get("id") { Some(Value::String(s)) => Some(s.clone()), Some(Value::Number(n)) => Some(n.to_string()), _ => None };
        Some(TaskItem { id, label, active_form: (!af.is_empty()).then_some(af), status })
    }).collect()
}

pub fn task_snapshot(tool_name: &str, args: Option<&Value>, details: Option<&Value>) -> Option<TaskSnapshot> {
    match tool_name.trim().to_ascii_lowercase().as_str() {
        "todo" => Some(TaskSnapshot { source: TaskSource::Todo, tasks: tasks_of(details?.as_object()?.get("tasks")?.as_array()?, "subject"), goal: None }),
        "todowrite" => Some(TaskSnapshot { source: TaskSource::TodoWrite, tasks: tasks_of(args?.as_object()?.get("todos")?.as_array()?, "content"), goal: None }),
        "create_goal" | "update_goal" | "set_goal_tasks" | "update_goal_task" | "get_goal" => {
            let g = details?.as_object()?.get("goal")?.as_object()?;
            let entries = g.get("taskList").and_then(Value::as_object).and_then(|l| l.get("tasks")).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
            let usage = g.get("usage").and_then(Value::as_object);
            Some(TaskSnapshot {
                source: TaskSource::Goal,
                tasks: tasks_of(entries, "title"),
                goal: Some(TaskGoal {
                    objective: trim_val(g.get("objective")),
                    status: trim_val(g.get("status")),
                    tokens_used: non_neg_u64(usage.and_then(|u| u.get("tokensUsed"))),
                    active_seconds: non_neg_u64(usage.and_then(|u| u.get("activeSeconds"))),
                }),
            })
        }
        _ => None,
    }
}

pub fn goal_status_label(status: &str) -> String {
    match status {
        "active" => "In progress", "paused" => "Paused", "blocked" => "Blocked",
        "budget_limited" => "Out of budget", "complete" => "Completed", other => other,
    }.into()
}

pub fn format_task_tokens(tokens: u64) -> String {
    let fmt = |tenths: u64, unit: &str| {
        let (w, f) = (tenths / 10, tenths % 10);
        if f == 0 { format!("{w}{unit}") } else { format!("{w}.{f}{unit}") }
    };
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..10_000 => fmt((tokens + 50) / 100, "k"),
        10_000..1_000_000 => format!("{}k", (tokens + 500) / 1_000),
        _ => fmt((tokens + 50_000) / 100_000, "m"),
    }
}

pub fn format_task_duration(seconds: u64) -> String {
    if seconds < 60 { return format!("{seconds}s"); }
    let minutes = seconds / 60;
    if minutes < 60 { return format!("{minutes}m"); }
    match (minutes / 60, minutes % 60) { (h, 0) => format!("{h}h"), (h, m) => format!("{h}h {m}m") }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pi_todo_reads_details_and_drops_deleted_rows() {
        let details = json!({
            "action": "list",
            "tasks": [
                {"id": 1, "subject": "write the parser", "status": "completed"},
                {"id": 2, "subject": "write tests", "status": "in_progress", "activeForm": "writing tests"},
                {"id": 3, "subject": "deleted", "status": "deleted"},
                {"id": 4, "subject": "waiting", "status": "pending"}
            ]
        });
        let snapshot = task_snapshot("todo", None, Some(&details)).unwrap();
        assert_eq!(snapshot.source, TaskSource::Todo);
        assert_eq!(snapshot.title(), "To do");
        assert_eq!(snapshot.tasks.len(), 3);
        assert_eq!(snapshot.tasks[0].id.as_deref(), Some("1"));
        assert_eq!(snapshot.tasks[1].display_label(), "writing tests");
        assert_eq!(snapshot.progress(), (1, 3));
        assert!(task_snapshot("todo", Some(&json!({"action":"update"})), None).is_none());
    }

    #[test]
    fn claude_todowrite_reads_args_and_tolerates_bad_shapes() {
        let args = json!({ "todos": [
            {"content": "Read the docs", "status": "completed", "activeForm": "Reading the docs"},
            {"content": "Write the card", "status": "in_progress", "activeForm": "Writing the card"},
            {"content": "Ship it", "status": "pending"}
        ]});
        let snapshot = task_snapshot("TodoWrite", Some(&args), None).unwrap();
        assert_eq!(snapshot.source, TaskSource::TodoWrite);
        assert_eq!(snapshot.tasks.len(), 3);
        assert_eq!(snapshot.tasks[1].display_label(), "Writing the card");
        assert!(task_snapshot("TodoWrite", Some(&json!({"todos": "nope"})), None).is_none());
    }

    #[test]
    fn goal_snapshot_carries_objective_usage_and_tasks() {
        let details = json!({
            "version": 3,
            "goal": {
                "id": "g1",
                "objective": "wire the task list into chat",
                "status": "active",
                "usage": {"tokensUsed": 12345, "activeSeconds": 750},
                "taskList": {"tasks": [
                    {"id": "a", "title": "parse three sources", "status": "complete"},
                    {"id": "b", "title": "draw the card", "status": "pending"},
                    {"id": "c", "title": "write the docs", "status": "skipped"}
                ]}
            }
        });
        let snapshot = task_snapshot("update_goal_task", None, Some(&details)).unwrap();
        assert_eq!(snapshot.source, TaskSource::Goal);
        assert_eq!(snapshot.title(), "Goal");
        let goal = snapshot.goal.as_ref().unwrap();
        assert_eq!(goal.objective, "wire the task list into chat");
        assert_eq!(goal.tokens_used, Some(12345));
        assert_eq!(goal.active_seconds, Some(750));
        assert_eq!(snapshot.tasks[0].label, "parse three sources");
        assert_eq!(snapshot.tasks[2].status, TaskStatus::Skipped);
        assert_eq!(snapshot.progress(), (1, 3));
        // Read-only get_goal still feeds the dock.
        assert!(task_snapshot("get_goal", None, Some(&details)).is_some());
    }

    #[test]
    fn goal_status_labels_cover_all_states() {
        assert_eq!(goal_status_label("active"), "In progress");
        assert_eq!(goal_status_label("paused"), "Paused");
        assert_eq!(goal_status_label("blocked"), "Blocked");
        assert_eq!(goal_status_label("budget_limited"), "Out of budget");
        assert_eq!(goal_status_label("complete"), "Completed");
        assert_eq!(goal_status_label("reticulating"), "reticulating");
    }

    #[test]
    fn a_newer_completed_goal_never_falls_back_to_an_older_active_snapshot() {
        let active = |status: &str| TaskSnapshot {
            source: TaskSource::Goal,
            tasks: vec![TaskItem {
                id: None,
                label: "step".into(),
                active_form: None,
                status: TaskStatus::InProgress,
            }],
            goal: Some(TaskGoal {
                objective: "one goal".into(),
                status: status.into(),
                tokens_used: None,
                active_seconds: None,
            }),
        };
        // Regression: old 0.9.9 UI skipped the complete row and kept scanning,
        // resurrecting an older `active` snapshot forever.
        assert_eq!(docked_task_list(&[active("active"), active("complete")]), None);
        let todo = TaskSnapshot {
            source: TaskSource::Todo,
            tasks: vec![TaskItem {
                id: None,
                label: "fallback".into(),
                active_form: None,
                status: TaskStatus::Pending,
            }],
            goal: None,
        };
        let picked = docked_task_list(&[active("active"), todo.clone(), active("complete")]).unwrap();
        assert_eq!(picked, todo);

        let mut state = TaskDockState::default();
        state.observe(active("active"));
        assert_eq!(state.current().unwrap().goal.unwrap().status, "active");
        state.observe(active("complete"));
        assert!(state.current().is_none());
        state.observe(todo.clone());
        assert_eq!(state.current(), Some(todo));
    }

    #[test]
    fn token_and_duration_formatting_matches_compact_header_style() {
        assert_eq!(format_task_tokens(120), "120");
        assert_eq!(format_task_tokens(1200), "1.2k");
        assert_eq!(format_task_tokens(12000), "12k");
        assert_eq!(format_task_tokens(1_300_000), "1.3m");
        assert_eq!(format_task_duration(45), "45s");
        assert_eq!(format_task_duration(720), "12m");
        assert_eq!(format_task_duration(4800), "1h 20m");
        assert_eq!(format_task_duration(7200), "2h");
    }
}
