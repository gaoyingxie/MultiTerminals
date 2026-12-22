//! Built-in workflow templates and DAG validation helpers.

use std::collections::{HashMap, HashSet, VecDeque};

use mt_host::agent_kind::AgentKind;
use serde_json::Map;

use crate::types::{
    WorkflowBounceMode, WorkflowReviewConfig, WorkflowStepKind, WorkflowStepSpec, WorkflowTemplate,
    WorkflowWorkspaceMode,
};

pub const ALLOWED_AGENTS: &[&str] = mt_host::agent_policy::ALLOWED_AGENTS;
pub const ALLOWED_PERMISSIONS: &[&str] = &["default", "full"];
/// Per-agent reasoning-effort ladders (delegated to `mt_host::agent_policy`).
pub const CLAUDE_EFFORTS: &[&str] = mt_host::agent_policy::CLAUDE_EFFORT_LEVELS;
pub const CODEX_EFFORTS: &[&str] = mt_host::agent_policy::CODEX_EFFORT_LEVELS;
pub const PI_EFFORTS: &[&str] = mt_host::agent_policy::PI_EFFORT_LEVELS;

pub fn allowed_efforts_for_agent(agent: &str) -> &'static [&'static str] {
    mt_host::agent_policy::strict_effort_levels(agent)
}

/// Validate one step's agent, permission, effort and provider/model shape.
/// Shared by template validation and post-override validation in `start_run`.
pub fn validate_step_spec(step: &WorkflowStepSpec) -> Result<(), String> {
    if step.kind != WorkflowStepKind::Agent {
        return Ok(());
    }
    let agent = step.agent.trim();
    let kind = AgentKind::parse(agent)
        .filter(|k| k.as_str() == agent)
        .ok_or_else(|| format!("Step '{}' has unsupported agent '{}'", step.id, step.agent))?;
    if !ALLOWED_PERMISSIONS.contains(&step.permission.trim()) {
        return Err(format!("Step '{}' has unsupported permission '{}'", step.id, step.permission));
    }
    if let Some(effort) = step.effort.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
        let allowed = kind.effort_levels();
        if !allowed.contains(&effort) {
            return Err(format!(
                "Step '{}' has unsupported effort '{}' for agent '{}' (allowed: {})",
                step.id, effort, agent, allowed.join(", ")
            ));
        }
    }
    if let Some(provider) = step.provider.as_deref().map(str::trim) {
        if provider.is_empty() {
            return Err(format!("Step '{}' provider cannot be empty", step.id));
        }
        if !kind.supports_provider_flag() {
            return Err(format!("Step '{}' cannot set provider '{}' for agent '{}'", step.id, provider, agent));
        }
    }
    if step.model.as_deref().is_some_and(|m| m.trim().is_empty()) {
        return Err(format!("Step '{}' model cannot be empty", step.id));
    }
    if kind.supports_provider_flag()
        && step.provider.as_deref().is_some_and(|p| !p.trim().is_empty())
        && step.model.as_deref().is_none_or(|m| m.trim().is_empty())
    {
        return Err(format!("Step '{}' provider must be given together with model", step.id));
    }
    Ok(())
}

pub fn is_valid_step_id(id: &str) -> bool {
    let t = id.trim();
    !t.is_empty() && t.len() <= 48 && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn validate_template(template: &WorkflowTemplate) -> Result<(), String> {
    if template.name.trim().is_empty() {
        return Err("Workflow name cannot be empty".to_string());
    }
    if template.steps.is_empty() {
        return Err("Workflow must contain at least one step".to_string());
    }
    if template.steps.len() > 32 {
        return Err("Workflow cannot contain more than 32 steps".to_string());
    }

    let mut ids = HashSet::new();
    for step in &template.steps {
        if !is_valid_step_id(&step.id) {
            return Err(format!("Invalid step id '{}': use 1-48 ASCII letters, digits, '-' or '_'", step.id));
        }
        if !ids.insert(step.id.as_str()) {
            return Err(format!("Duplicate step id '{}'", step.id));
        }
        if step.title.trim().is_empty() {
            return Err(format!("Step '{}' title cannot be empty", step.id));
        }
        validate_step_spec(step)?;
    }

    // Validate deps & bounce targets + topological acyclicity (Kahn's algorithm).
    let mut indegree: HashMap<&str, usize> = template.steps.iter().map(|s| (s.id.as_str(), 0)).collect();
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();

    for step in &template.steps {
        let mut seen_deps = HashSet::new();
        for dep in &step.deps {
            if dep == &step.id {
                return Err(format!("Step '{}' cannot depend on itself", step.id));
            }
            if !ids.contains(dep.as_str()) {
                return Err(format!("Step '{}' references unknown dependency '{}'", step.id, dep));
            }
            if seen_deps.insert(dep.as_str()) {
                *indegree.entry(step.id.as_str()).or_insert(0) += 1;
                dependents.entry(dep.as_str()).or_default().push(step.id.as_str());
            }
        }
        if let Some(review) = &step.review_config {
            for target in &review.bounce_targets {
                if !ids.contains(target.as_str()) {
                    return Err(format!("Step '{}' reviewConfig references unknown bounce target '{}'", step.id, target));
                }
                if target == &step.id {
                    return Err(format!("Step '{}' cannot list itself as a bounce target", step.id));
                }
            }
        }
    }

    let mut queue: VecDeque<&str> = indegree.iter().filter_map(|(&id, &deg)| (deg == 0).then_some(id)).collect();
    let mut visited = 0usize;
    while let Some(node) = queue.pop_front() {
        visited += 1;
        for &child in dependents.get(node).into_iter().flatten() {
            if let Some(deg) = indegree.get_mut(child) {
                *deg -= 1;
                if *deg == 0 {
                    queue.push_back(child);
                }
            }
        }
    }

    if visited != template.steps.len() {
        return Err("Workflow dependency graph contains a cycle".to_string());
    }
    Ok(())
}

fn strings(items: &[&str]) -> Vec<String> { items.iter().map(|s| (*s).to_string()).collect() }

fn step_spec(
    kind: WorkflowStepKind,
    id: &str,
    title: &str,
    deps: &[&str],
    effort: Option<&str>,
    workspace_mode: WorkflowWorkspaceMode,
    input_artifacts: &[&str],
    output_artifacts: &[&str],
    role_prompt: &str,
    bounce_targets: Option<&[&str]>,
) -> WorkflowStepSpec {
    WorkflowStepSpec {
        id: id.into(),
        title: title.into(),
        kind,
        deps: strings(deps),
        role_prompt: role_prompt.into(),
        agent: "pi".into(),
        provider: None,
        model: None,
        effort: effort.map(str::to_string),
        permission: "default".into(),
        workspace_mode,
        input_artifacts: strings(input_artifacts),
        output_artifacts: strings(output_artifacts),
        review_config: bounce_targets.map(|targets| WorkflowReviewConfig {
            bounce_targets: strings(targets),
            mode: WorkflowBounceMode::Auto,
            max_bounces: 2,
        }),
        extra: Map::new(),
    }
}

fn agent(id: &str, title: &str, deps: &[&str], effort: &str, mode: WorkflowWorkspaceMode, ins: &[&str], outs: &[&str], prompt: &str, bounce: Option<&[&str]>) -> WorkflowStepSpec {
    step_spec(WorkflowStepKind::Agent, id, title, deps, Some(effort), mode, ins, outs, prompt, bounce)
}

fn human(kind: WorkflowStepKind, id: &str, title: &str, deps: &[&str], ins: &[&str], prompt: &str) -> WorkflowStepSpec {
    step_spec(kind, id, title, deps, None, WorkflowWorkspaceMode::Shared, ins, &[], prompt, None)
}

fn builtin_tpl(id: &str, name: &str, description: &str, now: u64, steps: Vec<WorkflowStepSpec>) -> WorkflowTemplate {
    WorkflowTemplate {
        id: id.into(),
        name: name.into(),
        description: description.into(),
        builtin: true,
        steps,
        created_at: now,
        updated_at: now,
        extra: Map::new(),
    }
}

/// Curated out-of-the-box workflow templates shipped with MultiTerminals.
pub fn builtin_templates(now: u64) -> Vec<WorkflowTemplate> {
    use WorkflowStepKind::{Gate, Signoff};
    use WorkflowWorkspaceMode::{ReadonlyArtifacts, Shared, Worktree};

    vec![
        builtin_tpl(
            "tpl_feature_pipeline",
            "Feature Pipeline",
            "Plan & lock interface contracts -> human contract gate -> parallel backend/frontend/test implementation -> independent cross-model review -> final sign-off.",
            now,
            vec![
                agent("plan", "Planning Agent", &[], "high", ReadonlyArtifacts, &[], &["plan.md", "contract.md"],
                    "Inspect the repository, clarify module boundaries, and lock down the exact interface contract before any implementation starts.\nWrite:\n1. `plan.md`: architecture summary and per-role subtask boundaries (Backend, Frontend, Tests).\n2. `contract.md`: exact API/IPC/type contracts, edge cases, and acceptance criteria.\nDo not implement feature code in this step.", None),
                human(Gate, "contract_gate", "Confirm Contract", &["plan"], &["plan:plan.md", "plan:contract.md"],
                    "Review `plan.md` and `contract.md`. You may edit the contract directly, skip unneeded downstream branches, approve to launch implementation, or reject to bounce back to Planning."),
                agent("backend", "Backend Agent", &["contract_gate"], "medium", Worktree, &["plan:plan.md", "plan:contract.md"], &["summary.md"],
                    "Implement the backend / core logic strictly following `contract.md` and the Backend section of `plan.md`.\nRun relevant unit/compile checks and write a concise summary of changes and verification results to `summary.md`.", None),
                agent("frontend", "Frontend Agent", &["contract_gate"], "medium", Worktree, &["plan:plan.md", "plan:contract.md"], &["summary.md"],
                    "Implement the UI / client integration strictly following `contract.md` and the Frontend section of `plan.md`.\nVerify types/rendering and write a concise summary of changes to `summary.md`.", None),
                agent("tests", "Test Agent", &["contract_gate"], "medium", Worktree, &["plan:plan.md", "plan:contract.md"], &["summary.md"],
                    "Write focused unit and regression tests derived from `contract.md` and `plan.md` covering happy paths, boundary conditions, and error handling.\nSummarize test coverage and run results in `summary.md`.", None),
                agent("review", "Review Agent", &["backend", "frontend", "tests"], "high", ReadonlyArtifacts,
                    &["plan:contract.md", "plan:plan.md", "backend:summary.md", "frontend:summary.md", "tests:summary.md"],
                    &["review.md", "verdict.json"],
                    "Independently audit the implementation against `contract.md` and `plan.md`. Check for missing edge cases, regressions, type mismatches, and hidden risks.\nWrite:\n1. `review.md`: findings grouped by severity and concise change summary.\n2. `verdict.json`: `{\"decision\": \"pass\" | \"reject\", \"summary\": \"...\", \"bounceTo\": [{\"stepId\": \"backend\", \"reason\": \"...\"}]}`.",
                    Some(&["backend", "frontend", "tests"])),
                human(Signoff, "signoff", "Human Sign-off", &["review"], &["review:review.md", "review:verdict.json"],
                    "Inspect the review summary, verify diffs and behavior, and complete the workflow run."),
            ],
        ),
        builtin_tpl(
            "tpl_bugfix_review",
            "Bugfix & Review",
            "Investigate root cause -> approve fix plan -> implement minimal fix + regression test -> independent review -> sign-off.",
            now,
            vec![
                agent("diagnose", "Diagnosis Agent", &[], "high", ReadonlyArtifacts, &[], &["diagnosis.md"],
                    "Reproduce or trace the reported issue in the codebase, identify the root cause, and propose a minimal fix + test plan in `diagnosis.md`. Do not edit source files yet.", None),
                human(Gate, "fix_gate", "Confirm Fix Plan", &["diagnose"], &["diagnose:diagnosis.md"],
                    "Confirm the root cause and fix scope in `diagnosis.md` before modifying code."),
                agent("fix", "Fix Agent", &["fix_gate"], "medium", Shared, &["diagnose:diagnosis.md"], &["summary.md"],
                    "Implement the minimal fix and regression test described in `diagnosis.md`. Run verification and summarize results in `summary.md`.", None),
                agent("review", "Review Agent", &["fix"], "high", ReadonlyArtifacts, &["diagnose:diagnosis.md", "fix:summary.md"], &["review.md", "verdict.json"],
                    "Audit the fix against `diagnosis.md` for regressions, missing edge cases, and test quality. Write `review.md` and `verdict.json`.",
                    Some(&["fix"])),
                human(Signoff, "signoff", "Human Sign-off", &["review"], &["review:review.md"],
                    "Review the final audit report and complete the bugfix run."),
            ],
        ),
        builtin_tpl(
            "tpl_code_audit",
            "Multi-Angle Code Audit",
            "Parallel read-only security, architecture, and reliability audits synthesized into a single actionable report.",
            now,
            vec![
                agent("security", "Security Auditor", &[], "high", ReadonlyArtifacts, &[], &["security.md"],
                    "Perform a read-only security audit of the target scope (auth, injection, path traversal, secrets, command execution). Write findings to `security.md`.", None),
                agent("architecture", "Architecture Auditor", &[], "high", ReadonlyArtifacts, &[], &["architecture.md"],
                    "Perform a read-only architecture and maintainability audit (coupling, invariants, error handling, state races). Write findings to `architecture.md`.", None),
                agent("synthesis", "Synthesis Agent", &["security", "architecture"], "high", ReadonlyArtifacts,
                    &["security:security.md", "architecture:architecture.md"], &["report.md"],
                    "Combine `security.md` and `architecture.md`, deduplicate overlapping issues, prioritize by impact/effort, and write an executive summary to `report.md`.", None),
                human(Signoff, "signoff", "Review Report", &["synthesis"], &["synthesis:report.md"],
                    "Read the synthesized audit report and close the run."),
            ],
        ),
    ]
}
