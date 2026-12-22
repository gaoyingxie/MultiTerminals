//! Host-facing events emitted by the Workflows workspace and host updates fed back into it.

use mt_plugin_workflows::types::{WorkflowRun, WorkflowSnapshot, WorkflowStepRun, WorkflowStepSpec};

use crate::model::{extract_step_transcript, StepTranscriptLine};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkflowsViewEvent {
    OpenPath(String),
    RevealPath(String),
    OpenStepChat {
        run_id: String,
        step_id: String,
        session_id: Option<String>,
        agent: String,
        cwd: String,
        provider: Option<String>,
        model: Option<String>,
        effort: Option<String>,
        permission: String,
        resume: bool,
    },
    ShowWorkspace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepChatRequest {
    pub run_id: String,
    pub step_id: String,
    pub project_id: String,
    pub title: String,
    pub session_id: Option<String>,
    pub active_tab_id: Option<String>,
    pub agent: String,
    pub cwd: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: String,
    pub resume: bool,
    pub transcript: Vec<StepTranscriptLine>,
}

impl StepChatRequest {
    pub fn from_step(run: &WorkflowRun, spec: &WorkflowStepSpec, sr: &WorkflowStepRun) -> Self {
        let agent = match spec.agent.trim() { "claude" => "claude", "codex" => "codex", _ => "pi" };
        let cwd = sr.worktree.as_ref().filter(|wt| !wt.cleaned).map(|wt| wt.path.clone()).unwrap_or_else(|| run.cwd.clone());
        let permission = mt_host::agent_policy::normalize_permission(&spec.permission);
        Self {
            run_id: run.id.clone(),
            step_id: spec.id.clone(),
            project_id: run.project_id.clone(),
            title: format!("{} — {}", run.title, spec.title),
            session_id: sr.session_id.clone(),
            active_tab_id: sr.active_tab_id.clone(),
            agent: agent.into(),
            cwd,
            provider: spec.provider.clone(),
            model: spec.model.clone(),
            effort: spec.effort.clone(),
            permission: permission.into(),
            resume: sr.session_id.is_some(),
            transcript: extract_step_transcript(sr),
        }
    }

    pub fn is_live(&self) -> bool { self.active_tab_id.is_some() }

    pub fn to_view_event(&self) -> WorkflowsViewEvent {
        WorkflowsViewEvent::OpenStepChat {
            run_id: self.run_id.clone(), step_id: self.step_id.clone(), session_id: self.session_id.clone(),
            agent: self.agent.clone(), cwd: self.cwd.clone(), provider: self.provider.clone(),
            model: self.model.clone(), effort: self.effort.clone(), permission: self.permission.clone(),
            resume: self.resume,
        }
    }

    pub fn from_view_event(event: &WorkflowsViewEvent) -> Option<Self> {
        let WorkflowsViewEvent::OpenStepChat {
            run_id, step_id, session_id, agent, cwd, provider, model, effort, permission, resume,
        } = event else { return None };
        Some(Self {
            run_id: run_id.clone(), step_id: step_id.clone(), project_id: String::new(), title: String::new(),
            session_id: session_id.clone(), active_tab_id: None, agent: agent.clone(), cwd: cwd.clone(),
            provider: provider.clone(), model: model.clone(), effort: effort.clone(),
            permission: permission.clone(), resume: *resume, transcript: Vec::new(),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkflowsHostUpdate {
    Snapshot(WorkflowSnapshot),
    Run(Box<WorkflowRun>),
    StepChatLaunched {
        run_id: String,
        step_id: String,
        session_id: Option<String>,
        tab_id: Option<String>,
        agent: Option<String>,
        cwd: Option<String>,
    },
    Refresh,
}

pub fn parse_workflow_attention_event(payload: &serde_json::Value) -> Option<mt_plugin_workflows::types::WorkflowAttentionEvent> {
    serde_json::from_value(payload.clone()).ok()
}

pub fn workflow_attention_key(run_id: &str, step_id: &str) -> String { format!("workflow:{run_id}:{step_id}") }

pub fn parse_workflow_attention_key(key: &str) -> Option<(&str, Option<&str>)> {
    let mut parts = key.strip_prefix("workflow:")?.splitn(2, ':');
    let run_id = parts.next()?.trim();
    if run_id.is_empty() { return None; }
    Some((run_id, parts.next().map(str::trim).filter(|s| !s.is_empty())))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_event_round_trips_to_step_chat_request() {
        let event = WorkflowsViewEvent::OpenStepChat {
            run_id: "wfr_1".into(),
            step_id: "plan".into(),
            session_id: Some("sess-1".into()),
            agent: "claude".into(),
            cwd: "/work".into(),
            provider: Some("anthropic".into()),
            model: Some("opus".into()),
            effort: Some("high".into()),
            permission: "plan".into(),
            resume: true,
        };
        let request = StepChatRequest::from_view_event(&event).unwrap();
        assert_eq!(request.run_id, "wfr_1");
        assert_eq!(request.step_id, "plan");
        assert_eq!(request.session_id.as_deref(), Some("sess-1"));
        assert_eq!(request.provider.as_deref(), Some("anthropic"));
        assert_eq!(request.model.as_deref(), Some("opus"));
        assert_eq!(request.effort.as_deref(), Some("high"));
        assert_eq!(request.permission, "plan");
        assert!(request.resume);
        assert!(request.transcript.is_empty());
        assert!(request.active_tab_id.is_none());
        assert_eq!(request.to_view_event(), event);
        assert!(StepChatRequest::from_view_event(&WorkflowsViewEvent::RevealPath("x".into())).is_none());
    }

    #[test]
    fn regression_p1_3_workflow_attention_event_and_key_round_trip() {
        let payload = serde_json::json!({
            "runId": "wfr_42",
            "stepId": "gate_review",
            "kind": "needs-input",
            "title": "Feature Pipeline · Gate",
            "body": "Waiting for approval"
        });
        let ev = parse_workflow_attention_event(&payload).expect("parsed attention event");
        assert_eq!(ev.run_id, "wfr_42");
        assert_eq!(ev.step_id, "gate_review");
        assert_eq!(ev.kind, "needs-input");

        let key = workflow_attention_key(&ev.run_id, &ev.step_id);
        assert_eq!(key, "workflow:wfr_42:gate_review");
        assert_eq!(
            parse_workflow_attention_key(&key),
            Some(("wfr_42", Some("gate_review")))
        );
        assert_eq!(
            parse_workflow_attention_key("workflow:wfr_42:"),
            Some(("wfr_42", None))
        );
        assert_eq!(
            parse_workflow_attention_key("workflow:wfr_42"),
            Some(("wfr_42", None))
        );
        assert_eq!(parse_workflow_attention_key("bot:alpha"), None);
    }
}
