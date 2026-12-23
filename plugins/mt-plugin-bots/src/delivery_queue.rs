//! Persistent per-session delivery queue, owner-held answer batching, coalescing,
//! and atomic `<user_data>/bots/runtime_state.json` persistence.

use std::collections::HashSet;
use std::path::Path;

use mt_host::json_store::JsonStore;
use serde::{Deserialize, Serialize};

use super::types::{BotAttachmentKind, BotItemAttachment, BOTS_STORE_VERSION};
use super::usage_limit::UsageLimitStop;

pub const RUNTIME_STATE_FILE: &str = "runtime_state.json";

fn default_runtime_version() -> u32 { BOTS_STORE_VERSION }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotDeliveryKind {
    ItemAnswer,
    Handoff,
    Takeover,
    GroupRelay,
    Recovery,
}

impl BotDeliveryKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ItemAnswer => "Owner Answer",
            Self::Handoff => "Peer Handoff",
            Self::Takeover => "Worktree Takeover",
            Self::GroupRelay => "Group Relay",
            Self::Recovery => "Recovery",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotQueuedDelivery {
    pub id: String,
    pub bot_id: String,
    pub session_id: String,
    pub kind: BotDeliveryKind,
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub attachments: Vec<BotItemAttachment>,
    #[serde(default)]
    pub held_by_owner: bool,
    pub created_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotRuntimeStateFile {
    #[serde(default = "default_runtime_version")]
    pub version: u32,
    #[serde(default)]
    pub queued_deliveries: Vec<BotQueuedDelivery>,
    #[serde(default)]
    pub usage_limits: Vec<UsageLimitStop>,
}

impl Default for BotRuntimeStateFile {
    fn default() -> Self {
        Self { version: BOTS_STORE_VERSION, queued_deliveries: Vec::new(), usage_limits: Vec::new() }
    }
}

fn runtime_state_store(bots_dir: &Path) -> JsonStore<BotRuntimeStateFile> {
    JsonStore::new(bots_dir.join(RUNTIME_STATE_FILE), "bots")
}

pub fn load_runtime_state(bots_dir: &Path) -> BotRuntimeStateFile {
    runtime_state_store(bots_dir).load()
}

pub fn save_runtime_state(bots_dir: &Path, state: &BotRuntimeStateFile) -> Result<(), String> {
    runtime_state_store(bots_dir).save(state)
}

#[derive(Debug, Default)]
pub struct DeliveryQueue {
    entries: Vec<BotQueuedDelivery>,
    optimistic_busy: HashSet<String>,
}

impl DeliveryQueue {
    pub fn new(entries: Vec<BotQueuedDelivery>) -> Self {
        Self { entries, optimistic_busy: HashSet::new() }
    }

    pub fn entries(&self) -> &[BotQueuedDelivery] { &self.entries }

    pub fn enqueue(&mut self, delivery: BotQueuedDelivery) -> BotQueuedDelivery {
        if delivery.request_id.is_some() {
            if let Some(existing) = self.entries.iter().find(|e| {
                e.bot_id == delivery.bot_id
                    && e.item_id == delivery.item_id
                    && e.request_id == delivery.request_id
            }) {
                return existing.clone();
            }
        }
        self.entries.push(delivery.clone());
        delivery
    }

    pub fn release_held_for_bot(&mut self, bot_id: &str) -> (usize, Vec<String>) {
        let (mut count, mut sessions, mut seen) = (0usize, Vec::new(), HashSet::new());
        for entry in &mut self.entries {
            if entry.bot_id == bot_id && entry.held_by_owner {
                entry.held_by_owner = false;
                count += 1;
                if seen.insert(entry.session_id.clone()) {
                    sessions.push(entry.session_id.clone());
                }
            }
        }
        (count, sessions)
    }

    pub fn clear_held_for_bot(&mut self, bot_id: &str) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| !(e.bot_id == bot_id && e.held_by_owner));
        before - self.entries.len()
    }

    pub fn take_ready_for_session(&mut self, session_id: &str) -> Vec<BotQueuedDelivery> {
        let (mut taken, mut kept) = (Vec::new(), Vec::with_capacity(self.entries.len()));
        for entry in self.entries.drain(..) {
            if entry.session_id == session_id && !entry.held_by_owner {
                taken.push(entry);
            } else {
                kept.push(entry);
            }
        }
        self.entries = kept;
        taken
    }

    pub fn requeue_front(&mut self, mut deliveries: Vec<BotQueuedDelivery>) {
        if !deliveries.is_empty() {
            deliveries.append(&mut self.entries);
            self.entries = deliveries;
        }
    }

    pub fn has_ready_for_session(&self, session_id: &str) -> bool {
        self.entries.iter().any(|e| e.session_id == session_id && !e.held_by_owner)
    }

    #[allow(dead_code)]
    pub fn held_count_for_bot(&self, bot_id: &str) -> usize {
        self.entries.iter().filter(|e| e.bot_id == bot_id && e.held_by_owner).count()
    }

    pub fn is_optimistic_busy(&self, session_id: &str) -> bool { self.optimistic_busy.contains(session_id) }
    pub fn mark_optimistic_busy(&mut self, session_id: &str) { self.optimistic_busy.insert(session_id.to_string()); }
    pub fn clear_optimistic_busy(&mut self, session_id: &str) -> bool { self.optimistic_busy.remove(session_id) }

    pub fn remove_for_bot(&mut self, bot_id: &str) -> usize {
        let before = self.entries.len();
        let mut removed_sessions = Vec::new();
        self.entries.retain(|e| {
            if e.bot_id == bot_id {
                removed_sessions.push(e.session_id.clone());
                false
            } else {
                true
            }
        });
        for sid in removed_sessions {
            self.optimistic_busy.remove(&sid);
        }
        before - self.entries.len()
    }

    pub fn remove_entry(&mut self, entry_id: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != entry_id);
        before != self.entries.len()
    }

    pub fn reassign(&mut self, entry_id: &str, session_id: &str) -> bool {
        self.entries.iter_mut().find(|e| e.id == entry_id).map(|e| { e.session_id = session_id.to_string(); }).is_some()
    }

    pub fn reassign_session(&mut self, bot_id: &str, from_ids: &[&str], to_session_id: &str) -> usize {
        let mut moved = 0;
        for entry in &mut self.entries {
            if entry.bot_id == bot_id && from_ids.iter().any(|id| !id.is_empty() && entry.session_id == *id) {
                entry.session_id = to_session_id.to_string();
                moved += 1;
            }
        }
        moved
    }

    pub fn remove_for_item(&mut self, item_id: &str) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| e.item_id.as_deref() != Some(item_id));
        before - self.entries.len()
    }

    pub fn remove_for_item_bot(&mut self, bot_id: &str, item_id: &str) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| {
            !(e.bot_id == bot_id && e.item_id.as_deref() == Some(item_id))
        });
        before - self.entries.len()
    }
}

pub fn format_windows_at_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.chars().any(char::is_whitespace) { format!("@\"{trimmed}\"") } else { format!("@{trimmed}") }
}

pub fn format_delivery_with_attachments(prompt: &str, attachments: &[BotItemAttachment]) -> String {
    if attachments.is_empty() {
        return prompt.to_string();
    }
    let (mut image_notes, mut file_refs) = (Vec::new(), Vec::new());
    for att in attachments {
        let path = att.path.trim();
        if path.is_empty() {
            continue;
        }
        match att.kind {
            BotAttachmentKind::Image => {
                let display = if path.chars().any(char::is_whitespace) { format!("\"{path}\"") } else { path.to_string() };
                image_notes.push(format!("- [Image attachment: {}] {display}", att.name));
            }
            BotAttachmentKind::File | BotAttachmentKind::Unknown => file_refs.push(format_windows_at_path(path)),
        }
    }
    if image_notes.is_empty() && file_refs.is_empty() {
        return prompt.to_string();
    }
    let mut out = prompt.trim_end().to_string();
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str("Attachments:");
    for line in image_notes.into_iter().chain(file_refs) {
        out.push('\n');
        out.push_str(&line);
    }
    out
}

pub fn coalesce_deliveries(deliveries: &[BotQueuedDelivery]) -> String {
    match deliveries.len() {
        0 => String::new(),
        1 => format_delivery_with_attachments(&deliveries[0].prompt, &deliveries[0].attachments),
        n => {
            let mut out = format!("[{n} updates arrived while you were busy]\n");
            for (idx, item) in deliveries.iter().enumerate() {
                let num = idx + 1;
                match item.item_id.as_deref().filter(|s| !s.is_empty()) {
                    Some(iid) => out.push_str(&format!("\n--- Update {num}/{n} ({} · {iid}) ---\n", item.kind.label())),
                    None => out.push_str(&format!("\n--- Update {num}/{n} ({}) ---\n", item.kind.label())),
                }
                out.push_str(&format_delivery_with_attachments(item.prompt.trim(), &item.attachments));
                out.push('\n');
            }
            out.trim_end().to_string()
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-dq-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_delivery(
        id: &str,
        (bot_id, session_id): (&str, &str),
        kind: BotDeliveryKind,
        item_id: Option<&str>,
        prompt: &str,
        held: bool,
        created_at: u64,
    ) -> BotQueuedDelivery {
        BotQueuedDelivery {
            id: id.into(),
            bot_id: bot_id.into(),
            session_id: session_id.into(),
            kind,
            item_id: item_id.map(str::to_string),
            request_id: None,
            prompt: prompt.into(),
            attachments: Vec::new(),
            held_by_owner: held,
            created_at,
        }
    }

    #[test]
    fn coalesce_single_is_verbatim_and_multi_is_structured() {
        assert_eq!(coalesce_deliveries(&[]), "");

        let one = vec![sample_delivery(
            "d1",
            ("bot1", "s1"),
            BotDeliveryKind::ItemAnswer,
            Some("item1"),
            "Use option A",
            false,
            100,
        )];
        assert_eq!(coalesce_deliveries(&one), "Use option A");

        let many = vec![
            sample_delivery(
                "d1",
                ("bot1", "s1"),
                BotDeliveryKind::ItemAnswer,
                Some("item1"),
                "First answer",
                false,
                100,
            ),
            sample_delivery(
                "d2",
                ("bot1", "s1"),
                BotDeliveryKind::Handoff,
                Some("item2"),
                "Second handoff",
                false,
                200,
            ),
            sample_delivery(
                "d3",
                ("bot1", "s1"),
                BotDeliveryKind::Takeover,
                None,
                "Takeover note",
                false,
                300,
            ),
        ];
        let prompt = coalesce_deliveries(&many);
        assert!(prompt.starts_with("[3 updates arrived while you were busy]"));
        assert!(prompt.contains("--- Update 1/3 (Owner Answer · item1) ---"));
        assert!(prompt.contains("First answer"));
        assert!(prompt.contains("--- Update 2/3 (Peer Handoff · item2) ---"));
        assert!(prompt.contains("Second handoff"));
        assert!(prompt.contains("--- Update 3/3 (Worktree Takeover) ---"));
        assert!(prompt.contains("Takeover note"));
    }

    #[test]
    fn held_release_clear_and_take_ready_respect_session_and_hold_flags() {
        let mut q = DeliveryQueue::default();
        q.enqueue(sample_delivery(
            "d1",
            ("botA", "sA1"),
            BotDeliveryKind::ItemAnswer,
            Some("i1"),
            "held 1",
            true,
            10,
        ));
        q.enqueue(sample_delivery(
            "d2",
            ("botA", "sA1"),
            BotDeliveryKind::ItemAnswer,
            Some("i2"),
            "ready 1",
            false,
            20,
        ));
        q.enqueue(sample_delivery(
            "d3",
            ("botA", "sA2"),
            BotDeliveryKind::ItemAnswer,
            Some("i3"),
            "held 2",
            true,
            30,
        ));
        q.enqueue(sample_delivery(
            "d4",
            ("botB", "sB1"),
            BotDeliveryKind::ItemAnswer,
            Some("i4"),
            "botB held",
            true,
            40,
        ));

        // Taking ready for sA1 leaves held entries untouched.
        let ready = q.take_ready_for_session("sA1");
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].id, "d2");
        assert_eq!(q.held_count_for_bot("botA"), 2);
        assert_eq!(q.held_count_for_bot("botB"), 1);

        // Release held for botA unlocks d1 and d3, returning distinct affected sessions.
        let (released, sessions) = q.release_held_for_bot("botA");
        assert_eq!(released, 2);
        assert_eq!(sessions, vec!["sA1".to_string(), "sA2".to_string()]);
        assert_eq!(q.held_count_for_bot("botA"), 0);
        assert_eq!(q.held_count_for_bot("botB"), 1);

        // Now sA1 has d1 ready.
        let ready_after = q.take_ready_for_session("sA1");
        assert_eq!(ready_after.len(), 1);
        assert_eq!(ready_after[0].id, "d1");

        // Clear held for botB removes d4.
        assert_eq!(q.clear_held_for_bot("botB"), 1);
        assert_eq!(q.held_count_for_bot("botB"), 0);
    }

    #[test]
    fn optimistic_busy_and_requeue_front_preserve_order() {
        let mut q = DeliveryQueue::default();
        assert!(!q.is_optimistic_busy("s1"));
        q.mark_optimistic_busy("s1");
        assert!(q.is_optimistic_busy("s1"));
        assert!(q.clear_optimistic_busy("s1"));
        assert!(!q.is_optimistic_busy("s1"));

        q.enqueue(sample_delivery(
            "d1",
            ("b1", "s1"),
            BotDeliveryKind::ItemAnswer,
            None,
            "first",
            false,
            1,
        ));
        q.enqueue(sample_delivery(
            "d2",
            ("b1", "s1"),
            BotDeliveryKind::ItemAnswer,
            None,
            "second",
            false,
            2,
        ));
        let taken = q.take_ready_for_session("s1");
        q.enqueue(sample_delivery(
            "d3",
            ("b1", "s1"),
            BotDeliveryKind::ItemAnswer,
            None,
            "third",
            false,
            3,
        ));
        q.requeue_front(taken);
        let all = q.take_ready_for_session("s1");
        let ids: Vec<&str> = all.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, vec!["d1", "d2", "d3"]);
    }

    #[test]
    fn runtime_state_round_trip_and_corrupt_fallback() {
        let dir = temp_dir("persist");
        let state = BotRuntimeStateFile {
            version: BOTS_STORE_VERSION,
            queued_deliveries: vec![sample_delivery(
                "d1",
                ("bot1", "s1"),
                BotDeliveryKind::Handoff,
                Some("item1"),
                "hello",
                true,
                1_700_000_000_000,
            )],
            usage_limits: Vec::new(),
        };
        save_runtime_state(&dir, &state).unwrap();
        let loaded = load_runtime_state(&dir);
        assert_eq!(loaded, state);

        // Corrupt JSON falls back cleanly to empty state and sets aside `.bad-*`.
        fs::write(dir.join(RUNTIME_STATE_FILE), "{not valid json").unwrap();
        let fallback = load_runtime_state(&dir);
        assert!(fallback.queued_deliveries.is_empty());
        assert!(fallback.usage_limits.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_delivery_with_attachments_quotes_windows_spaces_and_images() {
        assert_eq!(
            format_windows_at_path(r"C:\repo\notes.md"),
            r"@C:\repo\notes.md"
        );
        assert_eq!(
            format_windows_at_path(r"C:\My Docs\spec v1.md"),
            r#"@"C:\My Docs\spec v1.md""#
        );

        let mut d = sample_delivery(
            "d_att",
            ("bot1", "s1"),
            BotDeliveryKind::ItemAnswer,
            Some("item1"),
            "Please inspect these.",
            false,
            1_700_000_000_000,
        );
        d.attachments = vec![
            BotItemAttachment {
                kind: BotAttachmentKind::Image,
                name: "shot.png".to_string(),
                path: r"C:\My Shots\shot.png".to_string(),
                size: 1234,
            },
            BotItemAttachment {
                kind: BotAttachmentKind::File,
                name: "log.txt".to_string(),
                path: r"C:\logs\log.txt".to_string(),
                size: 56,
            },
            BotItemAttachment {
                kind: BotAttachmentKind::File,
                name: "my spec.md".to_string(),
                path: r"C:\My Docs\my spec.md".to_string(),
                size: 78,
            },
        ];

        let rendered = coalesce_deliveries(&[d]);
        assert!(rendered.starts_with("Please inspect these."));
        assert!(rendered.contains(r#"- [Image attachment: shot.png] "C:\My Shots\shot.png""#));
        assert!(rendered.contains(r"@C:\logs\log.txt"));
        assert!(rendered.contains(r#"@"C:\My Docs\my spec.md""#));
    }
}
