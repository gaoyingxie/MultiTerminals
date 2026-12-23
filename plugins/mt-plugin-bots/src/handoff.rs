//! Cross-bot peer resolution, roster formatting, wake prompt building, and atomic handoff persistence.

use std::path::Path;

use super::store::{load_handoffs_from, save_handoffs_to};
use super::types::{BotHandoffRecord, BotHandoffsFile, BotItemPriority, BotRecord, BotStatus};

const HANDOFFS_FILE: &str = "handoffs.json";
pub const MAX_HANDOFFS_HISTORY: usize = 200;

pub fn load_handoffs(root: &Path) -> BotHandoffsFile { load_handoffs_from(&root.join(HANDOFFS_FILE)) }
pub fn save_handoffs(root: &Path, file: &BotHandoffsFile) -> Result<(), String> { save_handoffs_to(&root.join(HANDOFFS_FILE), file) }

pub fn trim_handoffs(handoffs: &mut Vec<BotHandoffRecord>, max: usize) {
    handoffs.sort_by_key(|h| std::cmp::Reverse(h.created_at));
    handoffs.truncate(max);
}

pub fn resolve_target_bot<'a>(bots: &'a [BotRecord], query: &str) -> Result<&'a BotRecord, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err("target bot query cannot be empty".to_string());
    }
    let check = |matches: Vec<&'a BotRecord>, label: &str, detail: fn(&BotRecord) -> String, suffix: &str| {
        match matches.len() {
            0 => Ok(None),
            1 => Ok(Some(matches[0])),
            _ => {
                let list = matches.iter().map(|b| detail(b)).collect::<Vec<_>>().join(", ");
                Err(format!("ambiguous target bot {label} '{trimmed}': matches {list}{suffix}"))
            }
        }
    };
    let by_id: Vec<_> = bots.iter().filter(|b| b.id == trimmed).collect();
    if by_id.len() == 1 { return Ok(by_id[0]); }
    if by_id.len() > 1 { return Err(format!("ambiguous target bot id: '{trimmed}'")); }
    if let Some(bot) = check(
        bots.iter().filter(|b| b.folder.eq_ignore_ascii_case(trimmed)).collect(),
        "folder", |b| format!("{} ({})", b.name, b.id), "",
    )? {
        return Ok(bot);
    }
    if let Some(bot) = check(
        bots.iter().filter(|b| b.name.eq_ignore_ascii_case(trimmed)).collect(),
        "name", |b| format!("{} (folder: {}, id: {})", b.name, b.folder, b.id), " — specify id or folder",
    )? {
        return Ok(bot);
    }
    Err(format!("target bot not found: '{trimmed}'"))
}

pub fn format_roster_section(bots: &[BotRecord], self_bot_id: &str) -> String {
    let peers: Vec<&BotRecord> = bots.iter().filter(|b| b.status == BotStatus::Active && b.id != self_bot_id).collect();
    if peers.is_empty() {
        return String::new();
    }
    let mut out = String::from("## Local Peer Bots (Roster)\n");
    for peer in peers {
        let role = peer.role.trim();
        let role_sep = if role.is_empty() { String::new() } else { format!(" — {role}") };
        out.push_str(&format!(
            "- **{}** (folder: `{}`, id: `{}`){role_sep} [agent: {}]\n",
            peer.name, peer.folder, peer.id, peer.agent.as_str()
        ));
    }
    out.push_str("Use `mt-bot handoff --to <id|folder|name> --kind handoff|question|status --title <title> --message <text>` to coordinate with a peer bot.\n");
    out
}

pub fn format_handoff_wake_prompt(record: &BotHandoffRecord) -> String {
    let kind_label = record.kind.as_str();
    let priority_label = match record.priority {
        BotItemPriority::Low => "low",
        BotItemPriority::Normal => "normal",
        BotItemPriority::High => "high",
        BotItemPriority::Urgent => "urgent",
    };
    let (title, message) = (record.title.trim(), record.message.trim());
    let item_id = record.item_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let mut out = format!(
        "[Peer Bot {kind_label} from {from_name} (id: {from_id}, handoff: {handoff_id})]\n\
         Kind: {kind_label}\n\
         Priority: {priority_label}\n\
         Title: {title}\n",
        from_name = record.from_bot_name, from_id = record.from_bot_id, handoff_id = record.id,
    );
    if let Some(iid) = item_id {
        out.push_str(&format!("Item ID: {iid}\n"));
    }
    out.push_str(&format!(
        "\nMessage:\n{message}\n\nReply hint:\n\
         - Reply or report progress back to {from_name} with: `$MT_BOT_CMD handoff --to {from_id} --kind status --title \"Re: {title}\" --message \"<summary>\"`\n",
        from_name = record.from_bot_name, from_id = record.from_bot_id,
    ));
    if let Some(iid) = item_id {
        out.push_str(&format!(
            "- Update your linked item when done: `$MT_BOT_CMD item update --id {iid} --status done --note \"<summary>\"`\n"
        ));
    }
    out
}
#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::types::{
        BotAccentColor, BotAgent, BotHandoffKind, BOTS_STORE_VERSION,
    };

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-handoff-test-{}-{}-{}",
            std::process::id(),
            label,
            seq
        ));
        fs::create_dir_all(&dir).unwrap();
        // Redirect app.log away from the developer's real %APPDATA%.
        std::env::set_var("MT_USER_DATA_DIR", &dir);
        dir
    }

    fn sample_bot(id: &str, name: &str, folder: &str, role: &str, status: BotStatus) -> BotRecord {
        BotRecord {
            id: id.into(),
            name: name.into(),
            folder: folder.into(),
            home_path: format!("/tmp/{folder}"),
            role: role.into(),
            avatar: "BT".into(),
            accent_color: BotAccentColor::Blue,
            status,
            agent: BotAgent::Pi,
            provider: None,
            model: None,
            effort: None,
            permission: "acceptEdits".into(),
            linked_projects: Vec::new(),
            sessions: Vec::new(),
            active_session_id: None,
            main_session_id: None,
            auto_resume_on_limit: true,
            look_around: Default::default(),
            terminal_session_ids: Vec::new(),
            imported_from: None,
            disabled_skills: Vec::new(),
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_000_000,
            extra: serde_json::Map::new(),
        }
    }

    fn sample_handoff(id: &str, created_at: u64, item_id: Option<&str>) -> BotHandoffRecord {
        BotHandoffRecord {
            id: id.into(),
            from_bot_id: "bot_reviewer".into(),
            from_bot_name: "Code Reviewer".into(),
            to_bot_id: "bot_bug".into(),
            to_bot_name: "Bug Investigator".into(),
            kind: BotHandoffKind::Handoff,
            title: "Investigate race in PTY resize".into(),
            message: "Saw an intermittent panic during split resize on Windows.".into(),
            priority: BotItemPriority::High,
            item_id: item_id.map(str::to_string),
            created_at,
            extra: serde_json::Map::new(),
        }
    }

    #[test]
    fn load_save_and_corrupt_fallback_round_trip() {
        let dir = temp_dir("store");

        // Missing file returns default.
        let empty = load_handoffs(&dir);
        assert_eq!(empty.version, BOTS_STORE_VERSION);
        assert!(empty.handoffs.is_empty());

        // Atomic save + reload.
        let file = BotHandoffsFile {
            version: BOTS_STORE_VERSION,
            handoffs: vec![sample_handoff("ho_1", 1000, Some("item_1"))],
            ..Default::default()
        };
        save_handoffs(&dir, &file).unwrap();
        assert_eq!(load_handoffs(&dir), file);

        // Overwrite cleanly and tolerate UTF-8 BOM.
        let file2 = BotHandoffsFile {
            version: BOTS_STORE_VERSION,
            handoffs: vec![sample_handoff("ho_2", 2000, None)],
            ..Default::default()
        };
        let bom_json = format!("\u{feff}{}", serde_json::to_string_pretty(&file2).unwrap());
        fs::write(dir.join(HANDOFFS_FILE), bom_json).unwrap();
        assert_eq!(load_handoffs(&dir), file2);

        // Corrupt JSON sets file aside and falls back to default.
        fs::write(dir.join(HANDOFFS_FILE), "{ broken json").unwrap();
        let recovered = load_handoffs(&dir);
        assert_eq!(recovered.version, BOTS_STORE_VERSION);
        assert!(recovered.handoffs.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn trim_handoffs_keeps_newest_by_created_at_desc() {
        let mut records = vec![
            sample_handoff("ho_old", 100, None),
            sample_handoff("ho_newest", 500, None),
            sample_handoff("ho_mid", 300, None),
            sample_handoff("ho_second", 400, None),
        ];

        trim_handoffs(&mut records, 2);
        let ids: Vec<&str> = records.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["ho_newest", "ho_second"]);
    }

    #[test]
    fn resolve_target_bot_precedence_and_error_cases() {
        let bots = vec![
            sample_bot("bot_1", "Bug Investigator", "bug-investigator", "Debug", BotStatus::Active),
            sample_bot("bot_2", "Docs Curator", "docs-curator", "Docs", BotStatus::Active),
            sample_bot("bot_3", "Code Reviewer", "code-reviewer", "Review", BotStatus::Active),
            sample_bot("bot_4", "Code Reviewer", "code-reviewer-2", "Review 2", BotStatus::Active),
        ];

        // Exact ID match.
        assert_eq!(resolve_target_bot(&bots, "bot_2").unwrap().id, "bot_2");
        // Case-insensitive folder match.
        assert_eq!(
            resolve_target_bot(&bots, "BUG-INVESTIGATOR").unwrap().id,
            "bot_1"
        );
        // Case-insensitive unique name match.
        assert_eq!(
            resolve_target_bot(&bots, "docs curator").unwrap().id,
            "bot_2"
        );
        // Disambiguate duplicate names by folder.
        assert_eq!(
            resolve_target_bot(&bots, "code-reviewer-2").unwrap().id,
            "bot_4"
        );

        // Empty query rejected.
        assert!(resolve_target_bot(&bots, "   ").is_err());
        // Unknown target rejected.
        assert!(resolve_target_bot(&bots, "ghost-bot").is_err());
        // Ambiguous duplicate name rejected cleanly.
        let ambig = resolve_target_bot(&bots, "code reviewer").unwrap_err();
        assert!(ambig.contains("ambiguous"), "unexpected error: {ambig}");
    }

    #[test]
    fn format_roster_section_excludes_self_and_paused_bots() {
        let bots = vec![
            sample_bot("bot_self", "Code Reviewer", "code-reviewer", "Review", BotStatus::Active),
            sample_bot("bot_paused", "Test Guardian", "test-guardian", "Testing", BotStatus::Paused),
            sample_bot("bot_peer", "Bug Investigator", "bug-investigator", "Debugging", BotStatus::Active),
            sample_bot("bot_peer2", "Docs Curator", "docs-curator", "", BotStatus::Active),
        ];

        let roster = format_roster_section(&bots, "bot_self");
        assert!(roster.contains("## Local Peer Bots (Roster)"));
        assert!(!roster.contains("bot_self"));
        assert!(!roster.contains("bot_paused"));
        assert!(roster.contains("**Bug Investigator**"));
        assert!(roster.contains("folder: `bug-investigator`"));
        assert!(roster.contains("id: `bot_peer`"));
        assert!(roster.contains("Debugging"));
        assert!(roster.contains("**Docs Curator**"));
        assert!(roster.contains("mt-bot handoff"));

        // Empty string when no active peers exist.
        let only_self_and_paused = vec![bots[0].clone(), bots[1].clone()];
        assert_eq!(format_roster_section(&only_self_and_paused, "bot_self"), "");
    }

    #[test]
    fn format_handoff_wake_prompt_includes_all_context_and_reply_hint() {
        let rec = sample_handoff("ho_42", 1_700_000_000_000, Some("item_99"));
        let prompt = format_handoff_wake_prompt(&rec);
        assert!(prompt.contains("Code Reviewer"));
        assert!(prompt.contains("bot_reviewer"));
        assert!(prompt.contains("ho_42"));
        assert!(prompt.contains("Kind: handoff"));
        assert!(prompt.contains("Priority: high"));
        assert!(prompt.contains("Title: Investigate race in PTY resize"));
        assert!(prompt.contains("Item ID: item_99"));
        assert!(prompt.contains("Saw an intermittent panic during split resize on Windows."));
        assert!(prompt.contains("$MT_BOT_CMD handoff --to bot_reviewer"));
        assert!(prompt.contains("$MT_BOT_CMD item update --id item_99"));

        // Without linked item_id, omit item lines cleanly.
        let rec_no_item = sample_handoff("ho_43", 1_700_000_000_001, None);
        let prompt2 = format_handoff_wake_prompt(&rec_no_item);
        assert!(!prompt2.contains("Item ID:"));
        assert!(!prompt2.contains("item update --id"));
        assert!(prompt2.contains("$MT_BOT_CMD handoff --to bot_reviewer"));
    }
}
