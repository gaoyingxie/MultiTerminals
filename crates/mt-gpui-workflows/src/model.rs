//! Pure domain helpers for the Workflows UI (free of GPUI/theme dependencies).

use std::collections::{HashMap, HashSet};

use mt_plugin_workflows::types::{
    WorkflowRun, WorkflowRunStatus, WorkflowStepKind, WorkflowStepOverride, WorkflowStepRun,
    WorkflowStepSpec, WorkflowStepStatus, WorkflowWorkspaceMode,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const WORKFLOW_AGENT_IDS: [&str; 3] = ["pi", "claude", "codex"];
pub const WORKFLOW_EFFORT_OPTIONS: [&str; 9] = [
    "", "off", "none", "minimal", "low", "medium", "high", "xhigh", "max",
];
pub const WORKFLOW_PERMISSION_OPTIONS: [&str; 2] = ["default", "full"];

pub fn workflow_effort_options_for_agent(agent: &str) -> Vec<&'static str> {
    std::iter::once("").chain(mt_host::agent_policy::effort_levels(agent).iter().copied()).collect()
}

pub fn cycle_step_agent(step: &mut WorkflowStepSpec) -> String {
    let cur = if step.agent.is_empty() { "pi" } else { step.agent.as_str() };
    let pos = WORKFLOW_AGENT_IDS.iter().position(|a| *a == cur).unwrap_or(0);
    let next = WORKFLOW_AGENT_IDS[(pos + 1) % WORKFLOW_AGENT_IDS.len()].to_string();
    step.agent = next.clone();
    step.provider = None;
    step.model = None;
    if step.effort.as_deref().is_some_and(|e| !workflow_effort_options_for_agent(&next).contains(&e.trim())) {
        step.effort = None;
    }
    next
}

pub fn cycle_step_effort(step: &mut WorkflowStepSpec) -> Option<String> {
    let agent = if step.agent.trim().is_empty() { "pi" } else { step.agent.trim() };
    let opts = workflow_effort_options_for_agent(agent);
    let cur = step.effort.as_deref().unwrap_or("");
    let next = opts[(opts.iter().position(|o| *o == cur).unwrap_or(0) + 1) % opts.len()];
    step.effort = (!next.is_empty()).then(|| next.to_string());
    step.effort.clone()
}

/// Merge a launch override into a step spec (`Some("")` clears inherited provider/model/effort).
pub fn apply_override_to_spec(step: &mut WorkflowStepSpec, ov: &WorkflowStepOverride) {
    if let Some(a) = ov.agent.as_deref().map(str::trim).filter(|a| !a.is_empty()) { step.agent = a.into(); }
    if let Some(p) = &ov.provider { step.provider = Some(p.trim().into()).filter(|s: &String| !s.is_empty()); }
    if let Some(m) = &ov.model { step.model = Some(m.trim().into()).filter(|s: &String| !s.is_empty()); }
    if let Some(e) = &ov.effort { step.effort = Some(e.trim().into()).filter(|s: &String| !s.is_empty()); }
    if let Some(p) = ov.permission.as_deref().map(str::trim).filter(|p| !p.is_empty()) { step.permission = p.into(); }
}

/// Group DAG steps into left-to-right topological columns preserving declaration order.
pub fn compute_pipeline_columns(steps: &[WorkflowStepSpec]) -> Vec<Vec<WorkflowStepSpec>> {
    if steps.is_empty() { return Vec::new(); }
    let by_id: HashMap<&str, &WorkflowStepSpec> = steps.iter().map(|s| (s.id.as_str(), s)).collect();
    let order: HashMap<&str, usize> = steps.iter().enumerate().map(|(i, s)| (s.id.as_str(), i)).collect();

    fn depth_of(
        id: &str,
        by_id: &HashMap<&str, &WorkflowStepSpec>,
        memo: &mut HashMap<String, usize>,
        visiting: &mut HashSet<String>,
    ) -> usize {
        if let Some(&cached) = memo.get(id) { return cached; }
        if !visiting.insert(id.to_string()) { return 0; }
        let col = by_id.get(id).map_or(0, |step| {
            step.deps.iter()
                .filter(|d| by_id.contains_key(d.as_str()))
                .map(|d| depth_of(d, by_id, memo, visiting) + 1)
                .max()
                .unwrap_or(0)
        });
        visiting.remove(id);
        memo.insert(id.to_string(), col);
        col
    }

    let (mut memo, mut visiting) = (HashMap::new(), HashSet::new());
    let max_col = steps.iter().map(|s| depth_of(&s.id, &by_id, &mut memo, &mut visiting)).max().unwrap_or(0);
    let mut columns = vec![Vec::new(); max_col + 1];
    for step in steps {
        let d = depth_of(&step.id, &by_id, &mut memo, &mut visiting);
        columns[d].push(step.clone());
    }
    for col in &mut columns { col.sort_by_key(|s| *order.get(s.id.as_str()).unwrap_or(&0)); }
    columns
}

pub fn format_step_model_line(step: &WorkflowStepSpec) -> String {
    match step.kind {
        WorkflowStepKind::Gate => return "Human approval gate".into(),
        WorkflowStepKind::Signoff => return "Final review & sign-off".into(),
        WorkflowStepKind::Agent => {}
    }
    let agent = if step.agent.is_empty() { "pi" } else { step.agent.as_str() };
    let provider = step.provider.as_deref().filter(|p| !p.is_empty());
    let model = step.model.as_deref().filter(|m| !m.is_empty());
    let model_part = match (provider, model) {
        (Some(p), Some(m)) => format!("{p}/{m}"),
        (_, Some(m)) => m.into(),
        (_, None) => "default model".into(),
    };
    let effort_part = step.effort.as_deref().filter(|e| !e.is_empty()).map(|e| format!(" · {e}")).unwrap_or_default();
    format!("{agent} · {model_part}{effort_part}")
}

pub fn step_status_label(status: WorkflowStepStatus) -> &'static str {
    match status {
        WorkflowStepStatus::Pending => "Pending",
        WorkflowStepStatus::Ready => "Queued",
        WorkflowStepStatus::Running => "Running",
        WorkflowStepStatus::WaitingGate => "Awaiting approval",
        WorkflowStepStatus::WaitingSignoff => "Ready for sign-off",
        WorkflowStepStatus::Completed => "Done",
        WorkflowStepStatus::Failed => "Failed",
        WorkflowStepStatus::Skipped => "Skipped",
        WorkflowStepStatus::Cancelled => "Cancelled",
        WorkflowStepStatus::Interrupted => "Interrupted",
    }
}

pub fn run_status_label(status: WorkflowRunStatus) -> &'static str {
    match status {
        WorkflowRunStatus::Running => "Running",
        WorkflowRunStatus::WaitingGate => "Gate waiting",
        WorkflowRunStatus::WaitingSignoff => "Sign-off",
        WorkflowRunStatus::Completed => "Completed",
        WorkflowRunStatus::Failed => "Failed",
        WorkflowRunStatus::Cancelled => "Cancelled",
        WorkflowRunStatus::Interrupted => "Interrupted",
    }
}

pub fn is_run_active(status: WorkflowRunStatus) -> bool {
    matches!(status, WorkflowRunStatus::Running | WorkflowRunStatus::WaitingGate | WorkflowRunStatus::WaitingSignoff)
}

pub fn needs_owner_attention(run: &WorkflowRun) -> bool {
    matches!(run.status, WorkflowRunStatus::WaitingGate | WorkflowRunStatus::WaitingSignoff | WorkflowRunStatus::Interrupted)
        || run.step_runs.iter().any(|s| s.waiting_approval || matches!(s.status, WorkflowStepStatus::Failed | WorkflowStepStatus::Interrupted))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunTotals {
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub completed_steps: usize,
    pub total_steps: usize,
}

pub fn compute_run_totals(run: &WorkflowRun) -> RunTotals {
    let mut totals = RunTotals { total_tokens: 0, cost_usd: 0.0, completed_steps: 0, total_steps: run.step_runs.len() };
    for step in &run.step_runs {
        totals.total_tokens = totals.total_tokens.saturating_add(step.usage.total_tokens);
        totals.cost_usd += step.usage.cost_usd.unwrap_or(0.0);
        if step.status.is_terminal_ok() { totals.completed_steps += 1; }
    }
    totals
}

pub fn format_tokens_compact(tokens: u64) -> String {
    if tokens < 1_000 { tokens.to_string() }
    else if tokens < 1_000_000 { format!("{:.1}k", tokens as f64 / 1_000.0) }
    else { format!("{:.2}M", tokens as f64 / 1_000_000.0) }
}

pub fn format_cost_usd(cost_usd: Option<f64>) -> String {
    match cost_usd {
        Some(c) if c.is_finite() && c > 0.0 => if c < 0.01 { format!("${c:.4}") } else { format!("${c:.2}") },
        _ => "$0.00".into(),
    }
}

pub fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 { return format!("{ms}ms"); }
    let total_sec = ((ms as f64) / 1_000.0).round() as u64;
    if total_sec < 60 {
        let secs = (ms as f64) / 1_000.0;
        return if secs < 9.95 { format!("{secs:.1}s") } else { format!("{total_sec}s") };
    }
    if total_sec < 3_600 {
        let (m, s) = (total_sec / 60, total_sec % 60);
        return if s == 0 { format!("{m}m") } else { format!("{m}m {s}s") };
    }
    let total_min = ((ms as f64) / 60_000.0).round() as u64;
    let (h, m) = (total_min / 60, total_min % 60);
    if m == 0 { format!("{h}h") } else { format!("{h}h {m}m") }
}

pub fn format_step_tooltip(step: &WorkflowStepSpec, sr: Option<&WorkflowStepRun>) -> String {
    let mut lines = vec![format!("{} ({})", step.title, step.id), format_step_model_line(step)];
    if step.kind == WorkflowStepKind::Agent {
        let mode = match step.workspace_mode {
            WorkflowWorkspaceMode::Shared => "shared",
            WorkflowWorkspaceMode::Worktree => "worktree",
            WorkflowWorkspaceMode::ReadonlyArtifacts => "readonly_artifacts",
        };
        lines.push(format!("Workspace: {mode}"));
    }
    if !step.deps.is_empty() { lines.push(format!("Deps: {}", step.deps.join(", "))); }
    if !step.output_artifacts.is_empty() { lines.push(format!("Outputs: {}", step.output_artifacts.join(", "))); }
    if let Some(sr) = sr {
        lines.push(format!("Status: {}", step_status_label(sr.status)));
        if sr.usage.total_tokens > 0 { lines.push(format!("Tokens: {} tok", format_tokens_compact(sr.usage.total_tokens))); }
        if let (Some(s), Some(f)) = (sr.started_at, sr.finished_at) {
            if f >= s { lines.push(format!("Duration: {}", format_duration_ms(f - s))); }
        }
        if let Some(wt) = &sr.worktree { lines.push(format!("Worktree branch: {}", wt.branch)); }
    }
    lines.join("\n")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepTranscriptLine {
    pub role: String,
    pub text: String,
}

fn push_transcript_entries(out: &mut Vec<StepTranscriptLine>, value: &Value) {
    match value {
        Value::String(text) if !text.trim().is_empty() => out.push(StepTranscriptLine { role: "assistant".into(), text: text.clone() }),
        Value::Array(items) => items.iter().for_each(|i| push_transcript_entries(out, i)),
        Value::Object(obj) => {
            if let Some(msgs) = obj.get("messages").or_else(|| obj.get("transcript")) {
                push_transcript_entries(out, msgs);
                return;
            }
            let text = obj.get("text").or_else(|| obj.get("content")).or_else(|| obj.get("summary")).and_then(Value::as_str).unwrap_or("");
            if text.trim().is_empty() { return; }
            let role = obj.get("role").or_else(|| obj.get("speaker")).or_else(|| obj.get("author")).and_then(Value::as_str).unwrap_or("assistant");
            out.push(StepTranscriptLine { role: role.into(), text: text.into() });
        }
        _ => {}
    }
}

pub fn extract_step_transcript(sr: &WorkflowStepRun) -> Vec<StepTranscriptLine> {
    let mut out = Vec::new();
    if let Some(v) = sr.extra.get("transcript").or_else(|| sr.extra.get("messages")) {
        push_transcript_entries(&mut out, v);
    }
    if out.is_empty() {
        for a in &sr.attempts {
            if let Some(summary) = a.summary.as_deref().filter(|s| !s.trim().is_empty()) {
                out.push(StepTranscriptLine { role: format!("attempt #{}", a.attempt), text: summary.into() });
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredModelOption {
    pub id: String,
    pub provider: Option<String>,
    pub label: String,
}

pub fn flatten_models_for_agent(discovery: Option<&Value>, agent: &str) -> Vec<DiscoveredModelOption> {
    let Some(obj) = discovery.and_then(Value::as_object) else { return Vec::new() };
    let root = obj.get("agents").and_then(Value::as_object).unwrap_or(obj);
    let Some(raw) = root.get(agent) else { return Vec::new() };
    let Some(list) = raw.as_array().or_else(|| raw.as_object().and_then(|o| o.get("models")).and_then(Value::as_array)) else {
        return Vec::new();
    };
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    let mut push_unique = |opt: DiscoveredModelOption| {
        let key = format!("{}::{}", opt.provider.as_deref().unwrap_or(""), opt.id);
        if !opt.id.is_empty() && seen.insert(key) { out.push(opt); }
    };
    for item in list {
        match item {
            Value::String(id) => push_unique(DiscoveredModelOption { id: id.clone(), provider: None, label: id.clone() }),
            Value::Object(map) => {
                let str_f = |k: &str| map.get(k).and_then(Value::as_str).map(str::to_string);
                let id = str_f("id").or_else(|| str_f("model")).or_else(|| str_f("alias")).unwrap_or_default();
                let provider = str_f("provider").filter(|p| !p.is_empty());
                let label = match (&provider, str_f("name")) {
                    (Some(p), _) => format!("{p}/{id}"),
                    (None, Some(n)) if !n.is_empty() => format!("{id} ({n})"),
                    _ => id.clone(),
                };
                push_unique(DiscoveredModelOption { id, provider, label });
            }
            _ => {}
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSpec {
    pub provider: Option<String>,
    pub model: Option<String>,
}

pub fn parse_model_spec(agent: &str, raw: &str) -> ModelSpec {
    let trimmed = raw.trim();
    if trimmed.is_empty() { return ModelSpec { provider: None, model: None }; }
    if agent == "pi" {
        if let Some((p, m)) = trimmed.split_once('/') {
            if !p.is_empty() && !m.is_empty() {
                return ModelSpec { provider: Some(p.trim().into()), model: Some(m.trim().into()) };
            }
        }
    }
    ModelSpec { provider: None, model: Some(trimmed.into()) }
}

pub fn format_model_spec(provider: Option<&str>, model: Option<&str>) -> String {
    let (m, p) = (model.unwrap_or("").trim(), provider.unwrap_or("").trim());
    if m.is_empty() { String::new() } else if p.is_empty() { m.into() } else { format!("{p}/{m}") }
}

pub fn pick_default_step_id(run: &WorkflowRun) -> Option<String> {
    let rank = |sr: &WorkflowStepRun| -> u8 {
        match sr.status {
            WorkflowStepStatus::WaitingGate | WorkflowStepStatus::WaitingSignoff => 0,
            WorkflowStepStatus::Running if sr.waiting_approval => 1,
            WorkflowStepStatus::Running => 2,
            WorkflowStepStatus::Failed | WorkflowStepStatus::Interrupted => 3,
            WorkflowStepStatus::Ready => 4,
            _ => 5,
        }
    };
    run.step_runs.iter().min_by_key(|sr| rank(sr)).map(|sr| sr.step_id.clone())
        .or_else(|| run.steps_spec.first().map(|s| s.id.clone()))
}

pub fn sort_workflow_runs(runs: &[WorkflowRun]) -> Vec<WorkflowRun> {
    let mut sorted = runs.to_vec();
    sorted.sort_by(|a, b| {
        let key = |r: &WorkflowRun| (u8::from(!is_run_active(r.status)), std::cmp::Reverse(r.updated_at));
        key(a).cmp(&key(b))
    });
    sorted
}

pub fn artifact_key(step_id: &str, name: &str) -> String { format!("{step_id}/{name}") }
#[cfg(test)]
mod tests {
    use super::*;
    use mt_plugin_workflows::types::{WorkflowStepUsage, WorkflowWorkspaceMode};
    use serde_json::json;

    fn step(id: &str, deps: &[&str], kind: WorkflowStepKind) -> WorkflowStepSpec {
        WorkflowStepSpec {
            id: id.to_string(),
            title: id.to_string(),
            kind,
            deps: deps.iter().map(|dep| dep.to_string()).collect(),
            role_prompt: String::new(),
            agent: "pi".to_string(),
            provider: None,
            model: None,
            effort: None,
            permission: "default".to_string(),
            workspace_mode: WorkflowWorkspaceMode::Shared,
            input_artifacts: Vec::new(),
            output_artifacts: Vec::new(),
            review_config: None,
            extra: serde_json::Map::new(),
        }
    }

    fn sample_run() -> WorkflowRun {
        serde_json::from_value(json!({
            "id": "wfr_a",
            "templateId": "tpl_1",
            "templateName": "Feature",
            "title": "Run A",
            "projectId": "p1",
            "projectName": "App",
            "cwd": "/app",
            "brief": "Do A",
            "status": "waiting_gate",
            "stepsSpec": [
                { "id": "planner", "title": "planner" },
                { "id": "gate", "title": "gate", "deps": ["planner"], "kind": "gate" }
            ],
            "stepRuns": [
                {
                    "stepId": "planner",
                    "status": "completed",
                    "attempt": 1,
                    "waitingApproval": false,
                    "bounceCount": 0,
                    "artifacts": [],
                    "usage": { "inputTokens": 100, "outputTokens": 50, "totalTokens": 150, "costUsd": 0.02 },
                    "updatedAt": 10,
                    "attempts": []
                },
                {
                    "stepId": "gate",
                    "status": "waiting_gate",
                    "attempt": 0,
                    "waitingApproval": false,
                    "bounceCount": 0,
                    "artifacts": [],
                    "usage": { "totalTokens": 0, "costUsd": 0 },
                    "updatedAt": 20,
                    "attempts": []
                }
            ],
            "runDir": "/tmp/a",
            "createdAt": 10,
            "updatedAt": 20
        }))
        .expect("sample run fixture must deserialize")
    }

    #[test]
    fn constants_match_ts() {
        assert_eq!(WORKFLOW_AGENT_IDS, ["pi", "claude", "codex"]);
        assert_eq!(
            WORKFLOW_EFFORT_OPTIONS,
            ["", "off", "none", "minimal", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(WORKFLOW_PERMISSION_OPTIONS, ["default", "full"]);
        assert_eq!(
            workflow_effort_options_for_agent("claude"),
            ["", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(
            workflow_effort_options_for_agent("codex"),
            ["", "none", "minimal", "low", "medium", "high", "xhigh"]
        );
        assert_eq!(
            workflow_effort_options_for_agent("pi"),
            ["", "off", "minimal", "low", "medium", "high", "xhigh", "max"]
        );
    }

    #[test]
    fn pipeline_columns_layers_diamond_dag_with_parallel_branches() {
        let steps = vec![
            step("planner", &[], WorkflowStepKind::Agent),
            step("contract_gate", &["planner"], WorkflowStepKind::Gate),
            step("backend", &["contract_gate"], WorkflowStepKind::Agent),
            step("frontend", &["contract_gate"], WorkflowStepKind::Agent),
            step("tests", &["contract_gate"], WorkflowStepKind::Agent),
            step(
                "reviewer",
                &["backend", "frontend", "tests"],
                WorkflowStepKind::Agent,
            ),
            step("signoff", &["reviewer"], WorkflowStepKind::Signoff),
        ];
        let cols: Vec<Vec<String>> = compute_pipeline_columns(&steps)
            .into_iter()
            .map(|col| col.into_iter().map(|s| s.id).collect())
            .collect();
        assert_eq!(
            cols,
            vec![
                vec!["planner"],
                vec!["contract_gate"],
                vec!["backend", "frontend", "tests"],
                vec!["reviewer"],
                vec!["signoff"],
            ]
        );
    }

    #[test]
    fn pipeline_columns_ignores_missing_deps_and_handles_cycles() {
        let steps = vec![
            step("a", &["missing"], WorkflowStepKind::Agent),
            step("b", &["a"], WorkflowStepKind::Agent),
        ];
        let cols: Vec<Vec<String>> = compute_pipeline_columns(&steps)
            .into_iter()
            .map(|col| col.into_iter().map(|s| s.id).collect())
            .collect();
        assert_eq!(cols, vec![vec!["a"], vec!["b"]]);

        // Cycle must terminate: depth_of returns 0 for a step already visiting.
        let cyclic = vec![
            step("x", &["y"], WorkflowStepKind::Agent),
            step("y", &["x"], WorkflowStepKind::Agent),
        ];
        let cols = compute_pipeline_columns(&cyclic);
        assert_eq!(cols.len(), 3);
        assert!(cols[2].iter().any(|s| s.id == "x"));
        assert!(cols[1].iter().any(|s| s.id == "y"));
        assert!(cols[0].is_empty());

        assert!(compute_pipeline_columns(&[]).is_empty());
    }

    #[test]
    fn parse_model_spec_splits_pi_provider_and_keeps_bare_model_for_others() {
        assert_eq!(
            parse_model_spec("pi", "anthropic/claude-sonnet-4"),
            ModelSpec {
                provider: Some("anthropic".into()),
                model: Some("claude-sonnet-4".into()),
            }
        );
        assert_eq!(
            parse_model_spec("claude", "opus"),
            ModelSpec {
                provider: None,
                model: Some("opus".into()),
            }
        );
        assert_eq!(
            parse_model_spec("codex", "o3"),
            ModelSpec {
                provider: None,
                model: Some("o3".into()),
            }
        );
        assert_eq!(
            parse_model_spec("pi", "   "),
            ModelSpec {
                provider: None,
                model: None,
            }
        );
        // Only the first slash splits; trailing slash does not split.
        assert_eq!(
            parse_model_spec("pi", " anthropic / claude/opus "),
            ModelSpec {
                provider: Some("anthropic".into()),
                model: Some("claude/opus".into()),
            }
        );
        assert_eq!(
            parse_model_spec("pi", "x/"),
            ModelSpec {
                provider: None,
                model: Some("x/".into()),
            }
        );
        assert_eq!(
            parse_model_spec("pi", "/x"),
            ModelSpec {
                provider: None,
                model: Some("/x".into()),
            }
        );
    }

    #[test]
    fn format_model_spec_trims_and_requires_model() {
        assert_eq!(format_model_spec(Some("anthropic"), Some(" claude ")), "anthropic/claude");
        assert_eq!(format_model_spec(None, Some("opus")), "opus");
        assert_eq!(format_model_spec(Some(" "), Some("opus")), "opus");
        assert_eq!(format_model_spec(Some("anthropic"), Some("  ")), "");
        assert_eq!(format_model_spec(Some("anthropic"), None), "");
    }

    #[test]
    fn flatten_models_normalizes_nested_and_flat_payloads() {
        let nested = json!({
            "agents": {
                "pi": [{ "provider": "anthropic", "id": "claude-sonnet-4" }],
                "claude": ["sonnet", { "alias": "opus", "name": "Claude Opus" }],
                "codex": { "models": [{ "id": "o3" }, "gpt-5"] }
            }
        });
        assert_eq!(
            flatten_models_for_agent(Some(&nested), "pi"),
            vec![DiscoveredModelOption {
                id: "claude-sonnet-4".into(),
                provider: Some("anthropic".into()),
                label: "anthropic/claude-sonnet-4".into(),
            }]
        );
        assert_eq!(
            flatten_models_for_agent(Some(&nested), "claude")
                .into_iter()
                .map(|m| (m.id, m.provider, m.label))
                .collect::<Vec<_>>(),
            vec![
                ("sonnet".to_string(), None, "sonnet".to_string()),
                (
                    "opus".to_string(),
                    None,
                    "opus (Claude Opus)".to_string()
                ),
            ]
        );
        assert_eq!(
            flatten_models_for_agent(Some(&nested), "codex")
                .into_iter()
                .map(|m| m.id)
                .collect::<Vec<_>>(),
            vec!["o3", "gpt-5"]
        );

        // Flat payload + model field + dedupe + missing agent.
        let flat = json!({
            "pi": [
                { "provider": "p", "model": "m" },
                { "provider": "p", "model": "m" },
                { "provider": "", "id": "solo", "name": "Solo" }
            ]
        });
        assert_eq!(
            flatten_models_for_agent(Some(&flat), "pi")
                .into_iter()
                .map(|m| m.label)
                .collect::<Vec<_>>(),
            vec!["p/m", "solo (Solo)"]
        );
        assert!(flatten_models_for_agent(Some(&flat), "claude").is_empty());
        assert!(flatten_models_for_agent(None, "pi").is_empty());
        assert!(flatten_models_for_agent(Some(&json!([])), "pi").is_empty());
    }

    #[test]
    fn format_step_model_line_displays_kind_or_agent_provider_model_effort() {
        assert_eq!(
            format_step_model_line(&step("gate", &[], WorkflowStepKind::Gate)),
            "Human approval gate"
        );
        assert_eq!(
            format_step_model_line(&step("signoff", &[], WorkflowStepKind::Signoff)),
            "Final review & sign-off"
        );
        let mut s = step("planner", &[], WorkflowStepKind::Agent);
        s.agent = "pi".to_string();
        s.provider = Some("anthropic".to_string());
        s.model = Some("claude-opus-4".to_string());
        s.effort = Some("high".to_string());
        assert_eq!(format_step_model_line(&s), "pi · anthropic/claude-opus-4 · high");

        let mut bare = step("planner", &[], WorkflowStepKind::Agent);
        bare.agent = String::new();
        assert_eq!(format_step_model_line(&bare), "pi · default model");
        bare.model = Some("gpt-5".to_string());
        assert_eq!(format_step_model_line(&bare), "pi · gpt-5");
        bare.provider = Some("openai".to_string());
        bare.effort = Some(String::new());
        assert_eq!(format_step_model_line(&bare), "pi · openai/gpt-5");
    }

    #[test]
    fn step_and_run_status_labels_and_active_flags() {
        let step_cases = [
            (WorkflowStepStatus::Pending, "Pending"),
            (WorkflowStepStatus::Ready, "Queued"),
            (WorkflowStepStatus::Running, "Running"),
            (WorkflowStepStatus::WaitingGate, "Awaiting approval"),
            (WorkflowStepStatus::WaitingSignoff, "Ready for sign-off"),
            (WorkflowStepStatus::Completed, "Done"),
            (WorkflowStepStatus::Failed, "Failed"),
            (WorkflowStepStatus::Skipped, "Skipped"),
            (WorkflowStepStatus::Cancelled, "Cancelled"),
            (WorkflowStepStatus::Interrupted, "Interrupted"),
        ];
        for (status, label) in step_cases {
            assert_eq!(step_status_label(status), label);
        }
        let run_cases = [
            (WorkflowRunStatus::Running, "Running", true),
            (WorkflowRunStatus::WaitingGate, "Gate waiting", true),
            (WorkflowRunStatus::WaitingSignoff, "Sign-off", true),
            (WorkflowRunStatus::Completed, "Completed", false),
            (WorkflowRunStatus::Failed, "Failed", false),
            (WorkflowRunStatus::Cancelled, "Cancelled", false),
            (WorkflowRunStatus::Interrupted, "Interrupted", false),
        ];
        for (status, label, active) in run_cases {
            assert_eq!(run_status_label(status), label);
            assert_eq!(is_run_active(status), active);
        }
    }

    #[test]
    fn pick_default_totals_attention_and_sort() {
        let run_a = sample_run();
        let mut run_b = run_a.clone();
        run_b.id = "wfr_b".into();
        run_b.title = "Run B".into();
        run_b.status = WorkflowRunStatus::Completed;
        run_b.updated_at = 999;

        assert_eq!(pick_default_step_id(&run_a).as_deref(), Some("gate"));
        assert!(needs_owner_attention(&run_a));
        assert_eq!(
            compute_run_totals(&run_a),
            RunTotals {
                total_tokens: 150,
                cost_usd: 0.02,
                completed_steps: 1,
                total_steps: 2,
            }
        );
        assert_eq!(
            sort_workflow_runs(&[run_b.clone(), run_a.clone()])
                .into_iter()
                .map(|r| r.id)
                .collect::<Vec<_>>(),
            vec!["wfr_a", "wfr_b"]
        );

        // Both inactive: newest updated_at first.
        let mut older = run_b.clone();
        older.id = "old".into();
        older.updated_at = 5;
        assert_eq!(
            sort_workflow_runs(&[older, run_b.clone()])
                .into_iter()
                .map(|r| r.id)
                .collect::<Vec<_>>(),
            vec!["wfr_b", "old"]
        );

        // Step-run fallback priority order.
        let mut run = run_a.clone();
        run.status = WorkflowRunStatus::Running;
        run.step_runs[0].status = WorkflowStepStatus::Failed;
        run.step_runs[1].status = WorkflowStepStatus::Running;
        run.step_runs[1].waiting_approval = false;
        assert_eq!(pick_default_step_id(&run).as_deref(), Some("gate"));
        run.step_runs[1].waiting_approval = true;
        assert_eq!(pick_default_step_id(&run).as_deref(), Some("gate"));
        run.step_runs[1].status = WorkflowStepStatus::Ready;
        assert_eq!(pick_default_step_id(&run).as_deref(), Some("planner"));
        run.step_runs.clear();
        assert_eq!(pick_default_step_id(&run).as_deref(), Some("planner"));
        run.steps_spec.clear();
        assert_eq!(pick_default_step_id(&run), None);

        // Owner attention from step flags / statuses, and false when idle.
        let mut done = run_a.clone();
        done.status = WorkflowRunStatus::Completed;
        done.step_runs[0].status = WorkflowStepStatus::Completed;
        done.step_runs[1].status = WorkflowStepStatus::Completed;
        assert!(!needs_owner_attention(&done));
        done.step_runs[0].waiting_approval = true;
        assert!(needs_owner_attention(&done));
        done.step_runs[0].waiting_approval = false;
        done.step_runs[0].status = WorkflowStepStatus::Failed;
        assert!(needs_owner_attention(&done));
        done.step_runs[0].status = WorkflowStepStatus::Interrupted;
        assert!(needs_owner_attention(&done));
        let mut interrupted = done.clone();
        interrupted.step_runs[0].status = WorkflowStepStatus::Completed;
        interrupted.status = WorkflowRunStatus::Interrupted;
        assert!(needs_owner_attention(&interrupted));
    }

    #[test]
    fn formatting_helpers_match_ts() {
        assert_eq!(format_tokens_compact(0), "0");
        assert_eq!(format_tokens_compact(999), "999");
        assert_eq!(format_tokens_compact(1000), "1.0k");
        assert_eq!(format_tokens_compact(1500), "1.5k");
        assert_eq!(format_tokens_compact(999_999), "1000.0k");
        assert_eq!(format_tokens_compact(1_000_000), "1.00M");
        assert_eq!(format_tokens_compact(1_234_567), "1.23M");

        assert_eq!(format_cost_usd(None), "$0.00");
        assert_eq!(format_cost_usd(Some(f64::NAN)), "$0.00");
        assert_eq!(format_cost_usd(Some(f64::INFINITY)), "$0.00");
        assert_eq!(format_cost_usd(Some(0.0)), "$0.00");
        assert_eq!(format_cost_usd(Some(-0.5)), "$0.00");
        assert_eq!(format_cost_usd(Some(0.005)), "$0.0050");
        assert_eq!(format_cost_usd(Some(0.0099)), "$0.0099");
        assert_eq!(format_cost_usd(Some(0.01)), "$0.01");
        assert_eq!(format_cost_usd(Some(0.02)), "$0.02");
        assert_eq!(format_cost_usd(Some(1.234)), "$1.23");

        assert_eq!(artifact_key("backend", "diff.patch"), "backend/diff.patch");
    }

    #[test]
    fn run_with_defaults_from_json_and_totals() {
        let mut run = sample_run();
        run.step_runs[0].usage = WorkflowStepUsage {
            total_tokens: 2000,
            cost_usd: None,
            ..Default::default()
        };
        run.step_runs[0].status = WorkflowStepStatus::Skipped;
        let totals = compute_run_totals(&run);
        assert_eq!(totals.completed_steps, 1); // skipped counts as terminal-ok; gate is still waiting
        assert_eq!(totals.total_tokens, 2000);
        assert_eq!(totals.cost_usd, 0.0);
    }

}


#[cfg(test)]
mod parity_model_tests {
    use super::*;
    use mt_plugin_workflows::types::WorkflowWorkspaceMode;
    use serde_json::json;

    fn spec() -> WorkflowStepSpec {
        WorkflowStepSpec {
            id: "plan".into(),
            title: "Plan".into(),
            kind: WorkflowStepKind::Agent,
            deps: vec!["intake".into()],
            role_prompt: "draft".into(),
            agent: "pi".into(),
            provider: Some("anthropic".into()),
            model: Some("claude-sonnet".into()),
            effort: Some("high".into()),
            permission: "default".into(),
            workspace_mode: WorkflowWorkspaceMode::Worktree,
            input_artifacts: vec![],
            output_artifacts: vec!["plan.md".into(), "contract.md".into()],
            review_config: None,
            extra: Default::default(),
        }
    }

    fn step_run() -> WorkflowStepRun {
        serde_json::from_value(json!({
            "stepId": "plan",
            "status": "completed",
            "attempt": 2,
            "waitingApproval": false,
            "bounceCount": 0,
            "artifacts": [],
            "usage": { "totalTokens": 1500, "costUsd": 0.012 },
            "startedAt": 1000,
            "finishedAt": 3500,
            "updatedAt": 3500,
            "attempts": [
                { "attempt": 1, "tabId": "t1", "sessionId": "s1", "agent": "pi", "status": "failed", "startedAt": 0, "summary": "first try", "usage": {} }
            ],
            "worktree": { "repoRoot": "/r", "path": "/r/wt", "branch": "wf/plan", "baseCommit": "abc", "merged": false, "cleaned": false }
        }))
        .unwrap()
    }

    #[test]
    fn duration_formatting_matches_old_renderer() {
        assert_eq!(format_duration_ms(0), "0ms");
        assert_eq!(format_duration_ms(999), "999ms");
        assert_eq!(format_duration_ms(1000), "1.0s");
        assert_eq!(format_duration_ms(9_000), "9.0s");
        assert_eq!(format_duration_ms(12_300), "12s");
        assert_eq!(format_duration_ms(60_000), "1m");
        assert_eq!(format_duration_ms(90_000), "1m 30s");
        assert_eq!(format_duration_ms(3_600_000), "1h");
        assert_eq!(format_duration_ms(5_400_000), "1h 30m");
    }

    #[test]
    fn step_tooltip_includes_old_lines_plus_deps_tokens_duration() {
        let step = spec();
        let sr = step_run();
        let tip = format_step_tooltip(&step, Some(&sr));
        assert!(tip.contains("Plan (plan)"));
        assert!(tip.contains("pi · anthropic/claude-sonnet · high"));
        assert!(tip.contains("Workspace: worktree"));
        assert!(tip.contains("Deps: intake"));
        assert!(tip.contains("Outputs: plan.md, contract.md"));
        assert!(tip.contains("Status: Done"));
        assert!(tip.contains("Tokens: 1.5k tok"));
        assert!(tip.contains("Duration: 2.5s"));
        assert!(tip.contains("Worktree branch: wf/plan"));
        let bare = format_step_tooltip(&step, None);
        assert!(!bare.contains("Status:"));
        assert!(bare.contains("Workspace: worktree"));
    }

    #[test]
    fn gate_tooltip_omits_agent_workspace_line() {
        let mut step = spec();
        step.kind = WorkflowStepKind::Gate;
        let tip = format_step_tooltip(&step, None);
        assert!(tip.contains("Human approval gate"));
        assert!(!tip.contains("Workspace:"));
    }

    #[test]
    fn transcript_reads_extra_messages_and_attempt_fallback() {
        let mut sr = step_run();
        assert_eq!(
            extract_step_transcript(&sr),
            vec![StepTranscriptLine {
                role: "attempt #1".into(),
                text: "first try".into()
            }]
        );
        sr.extra.insert(
            "transcript".into(),
            json!([
                { "role": "user", "text": "build it" },
                { "speaker": "assistant", "content": "done" },
                "plain line"
            ]),
        );
        let lines = extract_step_transcript(&sr);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], StepTranscriptLine { role: "user".into(), text: "build it".into() });
        assert_eq!(lines[1], StepTranscriptLine { role: "assistant".into(), text: "done".into() });
        assert_eq!(lines[2].role, "assistant");

        sr.extra.clear();
        sr.extra.insert("messages".into(), json!("single message"));
        let lines = extract_step_transcript(&sr);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "single message");
    }

    #[test]
    fn transcript_ignores_blank_entries() {
        let mut sr = step_run();
        sr.attempts.clear();
        sr.extra.insert("transcript".into(), json!(["  ", { "role": "user", "text": "" }]));
        assert!(extract_step_transcript(&sr).is_empty());
    }
}

#[cfg(test)]
mod parity_model_extra_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nested_transcript_messages_object_is_flattened() {
        let sr: WorkflowStepRun = serde_json::from_value(json!({
            "stepId": "s",
            "status": "completed",
            "attempt": 1,
            "waitingApproval": false,
            "bounceCount": 0,
            "artifacts": [],
            "usage": {},
            "updatedAt": 1,
            "attempts": [],
            "transcript": { "messages": [
                { "role": "user", "content": "hi" },
                { "author": "bot", "text": "hello" }
            ] }
        }))
        .unwrap();
        let lines = extract_step_transcript(&sr);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].role, "user");
        assert_eq!(lines[1].text, "hello");
    }

    #[test]
    fn transcript_falls_back_to_attempt_summaries_only_when_extra_empty() {
        let sr: WorkflowStepRun = serde_json::from_value(json!({
            "stepId": "s",
            "status": "failed",
            "attempt": 2,
            "waitingApproval": false,
            "bounceCount": 0,
            "artifacts": [],
            "usage": {},
            "updatedAt": 1,
            "attempts": [
                { "attempt": 1, "tabId": "t1", "sessionId": "s1", "agent": "pi", "status": "failed", "startedAt": 0, "summary": "one", "usage": {} },
                { "attempt": 2, "tabId": "t2", "sessionId": "s2", "agent": "pi", "status": "failed", "startedAt": 1, "summary": "two", "usage": {} }
            ]
        }))
        .unwrap();
        let lines = extract_step_transcript(&sr);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].role, "attempt #2");
        assert_eq!(lines[1].text, "two");
    }

    #[test]
    fn cost_formatting_and_model_spec_remain_stable() {
        assert_eq!(format_cost_usd(Some(0.00123)), "$0.0012");
        assert_eq!(format_cost_usd(Some(12.345)), "$12.35");
        let spec = parse_model_spec("claude", "anthropic/claude-opus");
        assert_eq!(spec.provider, None);
        assert_eq!(spec.model.as_deref(), Some("anthropic/claude-opus"));
    }
}
