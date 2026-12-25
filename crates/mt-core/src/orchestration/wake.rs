//! Coordinator wake queue, manual notice fallback, and prompt formatting.

use super::types::{
    OrchEvent, ParentNoticeSnapshot, ParentSessionState, Registry, WakeItem, WakeKind, WorkerStatus,
};
use super::OrchestrationService;
use crate::lock::LockOrRecover;

const IMPLICIT_SUMMARY_MAX_CHARS: usize = 4000;

impl OrchestrationService {
    #[cfg(test)]
    pub fn peek_manual_notices(&self, pid: &str) -> Vec<WakeItem> {
        self.registry.lock_or_recover().manual_notices.get(pid).cloned().unwrap_or_default()
    }

    pub fn take_manual_notices(&self, pid: &str) -> Vec<WakeItem> {
        self.registry.lock_or_recover().manual_notices.remove(pid).unwrap_or_default()
    }

    pub fn list_manual_notices(&self) -> Vec<ParentNoticeSnapshot> {
        let reg = self.registry.lock_or_recover();
        reg.manual_notices.iter().filter(|(_, items)| !items.is_empty()).map(|(pid, items)| {
            let (running, waiting) = count_remaining_active(&reg, pid);
            ParentNoticeSnapshot {
                parent_session_id: pid.clone(), items: items.clone(),
                formatted_prompt: format_wake_prompt(items, running, waiting),
            }
        }).collect()
    }

    pub fn enqueue_wake(&self, parent_session_id: &str, item: WakeItem) {
        {
            let mut reg = self.registry.lock_or_recover();
            let queue = reg.pending_wakes.entry(parent_session_id.to_string()).or_default();
            if !matches!(item.kind, WakeKind::Ask) { queue.retain(|e| e.worker_id != item.worker_id); }
            queue.push(item);
        }
        self.try_flush_wakes(parent_session_id);
    }

    pub fn on_session_idle(&self, session_id: &str) {
        self.registry.lock_or_recover().optimistic_busy.remove(session_id);
        self.try_flush_wakes(session_id);
    }

    pub fn on_parent_exit(&self, session_id: &str) {
        self.drain_pending_to_manual_notice(session_id, true);
    }

    fn emit_manual_notice(&self, parent_session_id: &str, items: Vec<WakeItem>, formatted_prompt: String) {
        self.runtime.emit_event(OrchEvent::ParentNotice {
            parent_session_id: parent_session_id.to_string(), items, formatted_prompt,
        });
    }

    fn drain_pending_to_manual_notice(&self, parent_session_id: &str, clear_busy: bool) {
        let (items, running, waiting) = {
            let mut reg = self.registry.lock_or_recover();
            if clear_busy { reg.optimistic_busy.remove(parent_session_id); }
            let Some(pending) = reg.pending_wakes.remove(parent_session_id).filter(|v| !v.is_empty()) else { return };
            reg.manual_notices.entry(parent_session_id.to_string()).or_default().extend(pending.iter().cloned());
            let (r, w) = count_remaining_active(&reg, parent_session_id);
            (pending, r, w)
        };
        self.emit_manual_notice(parent_session_id, items.clone(), format_wake_prompt(&items, running, waiting));
    }

    fn try_flush_wakes(&self, parent_session_id: &str) {
        match self.runtime.parent_session_state(parent_session_id) {
            ParentSessionState::RpcBusy { .. } => {}
            ParentSessionState::TerminalOrOffline => self.drain_pending_to_manual_notice(parent_session_id, false),
            ParentSessionState::RpcIdle { tab_id, agent } => {
                let (items, running, waiting) = {
                    let mut reg = self.registry.lock_or_recover();
                    if reg.optimistic_busy.get(parent_session_id).copied().unwrap_or(false) { return; }
                    let Some(pending) = reg.pending_wakes.remove(parent_session_id).filter(|v| !v.is_empty()) else { return };
                    reg.optimistic_busy.insert(parent_session_id.to_string(), true);
                    let (r, w) = count_remaining_active(&reg, parent_session_id);
                    (pending, r, w)
                };
                let formatted = format_wake_prompt(&items, running, waiting);
                match self.runtime.send_prompt(&tab_id, &agent, &formatted) {
                    Ok(()) => self.runtime.emit_event(OrchEvent::ParentWoken {
                        parent_session_id: parent_session_id.to_string(), item_count: items.len(),
                    }),
                    Err(err) => {
                        crate::log::log(
                            "orch", "auto-wake prompt failed, falling back to manual notice",
                            Some(&format!("parent={parent_session_id} err={err}")),
                        );
                        {
                            let mut reg = self.registry.lock_or_recover();
                            reg.optimistic_busy.remove(parent_session_id);
                            reg.manual_notices.entry(parent_session_id.to_string()).or_default().extend(items.iter().cloned());
                        }
                        self.emit_manual_notice(parent_session_id, items, formatted);
                    }
                }
            }
        }
    }
}

pub(super) fn count_remaining_active(reg: &Registry, parent_session_id: &str) -> (usize, usize) {
    let (mut running, mut waiting) = (0, 0);
    for w in reg.workers.values().filter(|w| w.parent_session_id == parent_session_id) {
        match w.status {
            WorkerStatus::Running => running += 1,
            WorkerStatus::WaitingAnswer => waiting += 1,
            _ => {}
        }
    }
    (running, waiting)
}

pub(super) fn format_implicit_summary(last_assistant_text: &str, is_error: bool) -> String {
    let trimmed = last_assistant_text.trim();
    if trimmed.is_empty() {
        if is_error {
            "Worker turn ended with an error without calling done.".to_string()
        } else {
            "Worker finished its turn without calling done.".to_string()
        }
    } else {
        truncate_tail(trimmed, IMPLICIT_SUMMARY_MAX_CHARS)
    }
}

pub(super) fn truncate_tail(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars { return text.to_string(); }
    let tail: String = text.chars().skip(total - max_chars).collect();
    format!("…(truncated)…\n{tail}")
}

pub const MAX_WAKE_SUMMARY_CHARS: usize = 2_400;
fn truncate_summary(text: &str, max_chars: usize) -> String { if text.chars().count() <= max_chars { text.to_string() } else { format!("{}... [truncated]", text.chars().take(max_chars).collect::<String>()) } }

pub fn format_wake_prompt(items: &[WakeItem], running: usize, waiting: usize) -> String {
    let mut out = String::new();
    if items.len() == 1 {
        out.push_str("[MultiTerminals Orchestration Update]\n");
        append_wake_item(&mut out, &items[0], None);
    } else {
        out.push_str(&format!("[MultiTerminals Orchestration Updates ({})]\n", items.len()));
        for (idx, item) in items.iter().enumerate() {
            out.push('\n');
            append_wake_item(&mut out, item, Some(idx + 1));
        }
    }
    out.push_str(&format!("\n(Remaining active workers: {running} running, {waiting} waiting)"));
    out
}

fn append_wake_item(out: &mut String, item: &WakeItem, index: Option<usize>) {
    let p = index.map(|n| format!("{n}. ")).unwrap_or_default();
    match item.kind {
        WakeKind::Ask => {
            out.push_str(&format!(
                "{p}Worker `{}` (\"{}\", agent={}) is waiting for your answer.\nQuestion: {}\n",
                item.worker_id, item.worker_title, item.agent, item.text
            ));
            if !item.options.is_empty() { out.push_str(&format!("Options: {}\n", item.options.join(", "))); }
            out.push_str(&format!("Reply using `$MT_ORCH_CMD send --to {} --message \"<your answer>\"`.\n", item.worker_id));
        }
        WakeKind::Stalled => {
            out.push_str(&format!(
                "{p}Worker `{}` (\"{}\", agent={}) appears stalled (still running, not killed).\n",
                item.worker_id, item.worker_title, item.agent
            ));
            if !item.text.is_empty() { out.push_str(&format!("Details: {}\n", item.text)); }
            out.push_str(&format!("Inspect or cancel using `$MT_ORCH_CMD stop --worker {}` if needed.\n", item.worker_id));
        }
        WakeKind::GateApproved | WakeKind::GateRejected => out.push_str(&format!("{p}{}\n", item.text)),
        WakeKind::Done | WakeKind::ImplicitDone | WakeKind::Failed => {
            let verb = match item.kind {
                WakeKind::ImplicitDone => "completed (implicit on turn end)",
                WakeKind::Failed => "failed",
                _ => "completed",
            };
            out.push_str(&format!("{p}Worker `{}` (\"{}\", agent={}) {verb}.\n", item.worker_id, item.worker_title, item.agent));
            if !item.text.is_empty() { out.push_str(&format!("Summary:\n{}\n", truncate_summary(&item.text, MAX_WAKE_SUMMARY_CHARS))); }
            if !item.artifacts.is_empty() { out.push_str(&format!("Artifacts: {}\n", item.artifacts.join(", "))); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done_item(text: String) -> WakeItem {
        WakeItem {
            worker_id: "w1".into(),
            worker_title: "Worker".into(),
            agent: "pi".into(),
            kind: WakeKind::Done,
            status: WorkerStatus::Completed,
            text,
            options: Vec::new(),
            artifacts: Vec::new(),
            created_at: 1,
        }
    }

    #[test]
    fn wake_prompt_truncates_oversized_done_summary_with_notice() {
        let long = "x".repeat(MAX_WAKE_SUMMARY_CHARS + 500);
        let prompt = format_wake_prompt(&[done_item(long)], 0, 0);
        assert!(prompt.contains("... [truncated]"));
        let start = prompt.find("Summary:\n").expect("summary") + "Summary:\n".len();
        let end = prompt.find("\n\n(Remaining active workers:").expect("footer");
        let body = &prompt[start..end];
        assert_eq!(body, format!("{}... [truncated]", "x".repeat(MAX_WAKE_SUMMARY_CHARS)));

        let exact = format_wake_prompt(&[done_item("y".repeat(MAX_WAKE_SUMMARY_CHARS))], 0, 0);
        assert!(!exact.contains("... [truncated]"));

        let unicode = format_wake_prompt(&[done_item("é".repeat(MAX_WAKE_SUMMARY_CHARS + 3))], 0, 0);
        assert!(unicode.contains("... [truncated]"));
        assert!(unicode.contains(&"é".repeat(MAX_WAKE_SUMMARY_CHARS)));
    }
}
