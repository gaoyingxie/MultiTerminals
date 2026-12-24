//! Pure target ranking, filtering and default-selection rules for `listTargets`.

use serde::{Deserialize, Serialize};

use super::model::{ReviewTarget, ReviewTargetKind};

/// Candidate chat session belonging to the resolved project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatTargetCandidate {
    pub id: String,
    pub title: String,
    pub agent: String,
    pub busy: bool,
    pub active: bool,
    pub hydrated: bool,
    /// Stable workspace order index (lower = earlier in workspace tab order).
    pub order: usize,
    pub group_label: String,
}

/// Candidate started terminal belonging to the resolved project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalTargetCandidate {
    pub id: String,
    pub title: String,
    pub agent: Option<String>,
    /// Live state string (`"working"`, `"waiting"`, `"idle"`, or `None`).
    pub state: Option<String>,
    pub working: bool,
}

/// Installed agent CLI available for creating a fresh chat session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAgentOption {
    pub id: String,
    pub title: String,
}

/// Wire response for `listTargets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetListResult {
    pub workspace_id: Option<String>,
    pub workspace_path: Option<String>,
    pub targets: Vec<ReviewTarget>,
}

/// Order chat candidates: busy first → active chat → hydrated → persisted (workspace order).
pub fn order_chat_targets(candidates: &[ChatTargetCandidate]) -> Vec<ReviewTarget> {
    let mut indexed: Vec<&ChatTargetCandidate> = candidates.iter().collect();
    indexed.sort_by(|a, b| {
        (!a.busy)
            .cmp(&(!b.busy))
            .then_with(|| (!a.active).cmp(&(!b.active)))
            .then_with(|| (!a.hydrated).cmp(&(!b.hydrated)))
            .then_with(|| a.order.cmp(&b.order))
            .then_with(|| a.title.cmp(&b.title))
    });
    indexed
        .into_iter()
        .map(|chat| ReviewTarget {
            target_key: format!("chat:{}", chat.id),
            kind: ReviewTargetKind::Chat,
            id: chat.id.clone(),
            terminal_id: None,
            title: if chat.title.trim().is_empty() {
                chat.agent.clone()
            } else {
                chat.title.clone()
            },
            agent: Some(chat.agent.clone()),
            state: Some(if chat.busy {
                "working".to_string()
            } else if chat.hydrated {
                "idle".to_string()
            } else {
                "saved".to_string()
            }),
            group_label: if chat.group_label.trim().is_empty() {
                "Chat".to_string()
            } else {
                chat.group_label.clone()
            },
            detail: String::new(),
        })
        .collect()
}

/// Order terminal candidates: agent terminals first → working first → title.
pub fn order_terminal_targets(candidates: &[TerminalTargetCandidate]) -> Vec<ReviewTarget> {
    let mut indexed: Vec<&TerminalTargetCandidate> = candidates.iter().collect();
    indexed.sort_by(|a, b| {
        a.agent
            .is_none()
            .cmp(&b.agent.is_none())
            .then_with(|| (!a.working).cmp(&(!b.working)))
            .then_with(|| a.title.cmp(&b.title))
    });
    indexed
        .into_iter()
        .map(|term| ReviewTarget {
            target_key: format!("terminal:{}", term.id),
            kind: ReviewTargetKind::Terminal,
            id: term.id.clone(),
            terminal_id: Some(term.id.clone()),
            title: if term.title.trim().is_empty() {
                "Terminal".to_string()
            } else {
                term.title.clone()
            },
            agent: term.agent.clone(),
            state: term.state.clone(),
            group_label: "Terminal".to_string(),
            detail: String::new(),
        })
        .collect()
}

/// Build the complete ordered target list (`chats`, `terminals`, installed `new` sessions).
pub fn build_target_list(
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    chats: &[ChatTargetCandidate],
    terminals: &[TerminalTargetCandidate],
    installed_new_agents: &[NewAgentOption],
) -> TargetListResult {
    let mut targets = order_chat_targets(chats);
    targets.extend(order_terminal_targets(terminals));
    for agent in installed_new_agents {
        targets.push(ReviewTarget {
            target_key: format!("new:{}", agent.id),
            kind: ReviewTargetKind::New,
            id: agent.id.clone(),
            terminal_id: None,
            title: agent.title.clone(),
            agent: Some(agent.id.clone()),
            state: None,
            group_label: "New".to_string(),
            detail: "Create a new chat in this project with the review comments".to_string(),
        });
    }
    TargetListResult {
        workspace_id,
        workspace_path,
        targets,
    }
}

/// Pick the default target key: top chat → agent terminal → any terminal → Claude new → first new.
pub fn preferred_target_key(targets: &[ReviewTarget]) -> Option<String> {
    targets
        .iter()
        .find(|t| t.kind == ReviewTargetKind::Chat)
        .or_else(|| {
            targets
                .iter()
                .find(|t| t.kind == ReviewTargetKind::Terminal && t.agent.is_some())
        })
        .or_else(|| targets.iter().find(|t| t.kind == ReviewTargetKind::Terminal))
        .or_else(|| {
            targets
                .iter()
                .find(|t| t.kind == ReviewTargetKind::New && t.id == "claude")
        })
        .or_else(|| targets.iter().find(|t| t.kind == ReviewTargetKind::New))
        .or_else(|| targets.first())
        .map(|t| t.target_key.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_busy_then_active_then_hydrated_then_persisted_chats() {
        let chats = vec![
            ChatTargetCandidate {
                id: "saved".into(),
                title: "Saved".into(),
                agent: "claude".into(),
                busy: false,
                active: false,
                hydrated: false,
                order: 0,
                group_label: "Proj".into(),
            },
            ChatTargetCandidate {
                id: "idle_hydrated".into(),
                title: "Hydrated".into(),
                agent: "codex".into(),
                busy: false,
                active: false,
                hydrated: true,
                order: 1,
                group_label: "Proj".into(),
            },
            ChatTargetCandidate {
                id: "active_idle".into(),
                title: "Active".into(),
                agent: "claude".into(),
                busy: false,
                active: true,
                hydrated: true,
                order: 2,
                group_label: "Proj".into(),
            },
            ChatTargetCandidate {
                id: "busy".into(),
                title: "Busy".into(),
                agent: "claude".into(),
                busy: true,
                active: false,
                hydrated: true,
                order: 3,
                group_label: "Proj".into(),
            },
        ];

        let ordered = order_chat_targets(&chats);
        let ids: Vec<&str> = ordered.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["busy", "active_idle", "idle_hydrated", "saved"]);
    }

    #[test]
    fn prefers_chat_then_agent_terminal_then_new_claude() {
        let new_agents = vec![
            NewAgentOption {
                id: "codex".into(),
                title: "Codex Chat".into(),
            },
            NewAgentOption {
                id: "claude".into(),
                title: "Claude Chat".into(),
            },
        ];
        let only_new = build_target_list(None, None, &[], &[], &new_agents);
        assert_eq!(
            preferred_target_key(&only_new.targets).as_deref(),
            Some("new:claude")
        );

        let terms = vec![
            TerminalTargetCandidate {
                id: "t-shell".into(),
                title: "pwsh".into(),
                agent: None,
                state: None,
                working: false,
            },
            TerminalTargetCandidate {
                id: "t-agent".into(),
                title: "Claude".into(),
                agent: Some("claude".into()),
                state: Some("working".into()),
                working: true,
            },
        ];
        let with_terms = build_target_list(None, None, &[], &terms, &new_agents);
        assert_eq!(with_terms.targets[0].id, "t-agent");
        assert_eq!(
            preferred_target_key(&with_terms.targets).as_deref(),
            Some("terminal:t-agent")
        );
    }
}
