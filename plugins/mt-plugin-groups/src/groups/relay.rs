use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use mt_plugin_bots::types::BotStatus;

use super::store::read_all_group_messages_from;
use super::types::{
    BotGroup, BotGroupMember, BotGroupMessage, BotGroupMessageAuthor, BotGroupReplyMode,
    BotGroupTurn, BotGroupTurnState, GroupDeltaContext, GroupError, GroupMemberStatus,
};
use super::{DEFAULT_DELTA_CONTEXT_BUDGET_BYTES, GROUP_MD_FILE, MAX_GROUP_MD_BYTES};

/// Parse `@BotName` mentions in `text` against `(bot_id, display_name)` pairs.
pub fn parse_mentions<S1: AsRef<str>, S2: AsRef<str>>(
    text: &str,
    members_with_names: &[(S1, S2)],
) -> Vec<String> {
    let mut candidates: Vec<(&str, Vec<char>, usize)> = members_with_names
        .iter()
        .enumerate()
        .filter_map(|(idx, (bot_id, name))| {
            let lower: Vec<char> = name.as_ref().trim().chars().flat_map(char::to_lowercase).collect();
            (!lower.is_empty()).then_some((bot_id.as_ref(), lower, idx))
        })
        .collect();
    if candidates.is_empty() || !text.contains('@') {
        return Vec::new();
    }
    candidates.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.2.cmp(&b.2)));

    let chars: Vec<char> = text.chars().collect();
    let (mut result, mut seen, mut i) = (Vec::new(), HashSet::new(), 0);
    while i < chars.len() {
        if chars[i] != '@' || (i > 0 && is_mention_prefix_blocker(chars[i - 1])) {
            i += 1;
            continue;
        }
        let after_at = i + 1;
        if after_at >= chars.len() {
            break;
        }
        let quoted = chars[after_at] == '"';
        let name_start = after_at + usize::from(quoted);
        let matched = candidates.iter().find_map(|(bot_id, lower, _)| {
            let end_idx = match_candidate_chars(&chars, name_start, lower)?;
            if quoted {
                (chars.get(end_idx) == Some(&'"')).then_some((*bot_id, end_idx + 1))
            } else {
                chars.get(end_idx).is_none_or(|&c| !is_mention_suffix_blocker(c)).then_some((*bot_id, end_idx))
            }
        });
        if let Some((bot_id, next_i)) = matched {
            if seen.insert(bot_id) {
                result.push(bot_id.to_string());
            }
            i = next_i;
        } else {
            i += 1;
        }
    }
    result
}

fn is_mention_prefix_blocker(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '+' | '-')
}

fn is_mention_suffix_blocker(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')
}

fn match_candidate_chars(chars: &[char], start: usize, lower_target: &[char]) -> Option<usize> {
    let (mut ci, mut ti) = (start, 0);
    while ti < lower_target.len() {
        for lc in chars.get(ci)?.to_lowercase() {
            if lower_target.get(ti) != Some(&lc) {
                return None;
            }
            ti += 1;
        }
        ci += 1;
    }
    Some(ci)
}

/// Build a member's bounded incremental context (`GROUP.md` + unseen messages through `trigger_seq`).
pub fn build_group_delta_context(
    group_home: &Path,
    member_last_seen_seq: u64,
    trigger_seq: u64,
    budget_bytes: usize,
) -> Result<GroupDeltaContext, GroupError> {
    let budget = if budget_bytes == 0 { DEFAULT_DELTA_CONTEXT_BUDGET_BYTES } else { budget_bytes };
    let (all_messages, _) = read_all_group_messages_from(group_home)?;
    let mut delta: Vec<BotGroupMessage> = all_messages
        .into_iter()
        .filter(|m| (m.sequence > member_last_seen_seq && m.sequence <= trigger_seq) || m.sequence == trigger_seq)
        .collect();
    delta.sort_by_key(|m| m.sequence);

    let trigger_pos = delta
        .iter()
        .rposition(|m| m.sequence == trigger_seq)
        .or_else(|| (!delta.is_empty()).then_some(delta.len() - 1));
    let trigger_msg = trigger_pos.map(|idx| delta.remove(idx));
    let trigger_formatted = trigger_msg.as_ref().map(format_group_message_line).unwrap_or_default();

    const MESSAGES_HEADER: &str = "## Recent Group Messages\n";
    let trigger_min = if trigger_msg.is_some() { MESSAGES_HEADER.len() + trigger_formatted.len() } else { 0 };

    let md_path = group_home.join(GROUP_MD_FILE);
    let raw_md = match fs::read_to_string(&md_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(GroupError::Io(format!("failed to read '{}': {e}", md_path.display()))),
    };
    let (group_md_section, group_md_truncated) =
        build_group_md_section(raw_md.trim(), budget.saturating_sub(trigger_min));

    let header_len = if trigger_msg.is_some() || !delta.is_empty() { MESSAGES_HEADER.len() } else { 0 };
    let base_bytes = group_md_section.len() + header_len + trigger_formatted.len();
    let formatted_older: Vec<(u64, String)> =
        delta.iter().map(|m| (m.sequence, format_group_message_line(m))).collect();
    let total_older_bytes: usize = formatted_older.iter().map(|(_, s)| s.len()).sum();

    let (mut kept_older_rev, mut older_bytes) = (Vec::new(), 0usize);
    if base_bytes.saturating_add(total_older_bytes) <= budget {
        kept_older_rev = formatted_older.into_iter().rev().collect();
        older_bytes = total_older_bytes;
    } else {
        let total_older_count = formatted_older.len();
        for (idx_from_end, (seq, line)) in formatted_older.into_iter().rev().enumerate() {
            let dropped_if_added = total_older_count.saturating_sub(idx_from_end + 1);
            let notice_len = if dropped_if_added > 0 { format_omitted_notice(dropped_if_added).len() } else { 0 };
            if base_bytes.saturating_add(notice_len).saturating_add(older_bytes).saturating_add(line.len()) <= budget {
                older_bytes += line.len();
                kept_older_rev.push((seq, line));
            } else {
                break;
            }
        }
    }

    let dropped_messages = delta.len().saturating_sub(kept_older_rev.len());
    kept_older_rev.reverse();

    let mut text = group_md_section;
    let mut included_sequences = Vec::with_capacity(kept_older_rev.len() + usize::from(trigger_msg.is_some()));
    if trigger_msg.is_some() || !kept_older_rev.is_empty() || dropped_messages > 0 {
        text.push_str(MESSAGES_HEADER);
        if dropped_messages > 0 {
            let notice = format_omitted_notice(dropped_messages);
            if text.len() + notice.len() + older_bytes + trigger_formatted.len() <= budget {
                text.push_str(&notice);
            }
        }
        for (seq, line) in kept_older_rev {
            included_sequences.push(seq);
            text.push_str(&line);
        }
        if let Some(trigger) = trigger_msg {
            included_sequences.push(trigger.sequence);
            text.push_str(&trigger_formatted);
        }
    }

    let total_bytes = text.len();
    Ok(GroupDeltaContext { text, included_sequences, dropped_messages, group_md_truncated, total_bytes })
}

fn build_group_md_section(trimmed_md: &str, remaining_after_trigger: usize) -> (String, bool) {
    if trimmed_md.is_empty() {
        return (String::new(), false);
    }
    const HEADER: &str = "## Group Guidelines (GROUP.md)\n";
    const FOOTER: &str = "\n\n";
    const TRUNC: &str = "\n...[GROUP.md truncated]";

    let max_section = remaining_after_trigger.min(HEADER.len() + MAX_GROUP_MD_BYTES + FOOTER.len());
    if HEADER.len() + trimmed_md.len() + FOOTER.len() <= max_section {
        return (format!("{HEADER}{trimmed_md}{FOOTER}"), false);
    }
    let overhead = HEADER.len() + TRUNC.len() + FOOTER.len();
    if max_section > overhead {
        let snippet = truncate_utf8_bytes(trimmed_md, max_section - overhead);
        (format!("{HEADER}{snippet}{TRUNC}{FOOTER}"), true)
    } else {
        (String::new(), true)
    }
}

fn format_omitted_notice(dropped: usize) -> String {
    format!("[... {dropped} earlier group message(s) omitted to fit context budget ...]\n")
}

fn format_group_message_line(msg: &BotGroupMessage) -> String {
    let speaker = match msg.author {
        BotGroupMessageAuthor::Owner => "Owner".to_string(),
        BotGroupMessageAuthor::System => "System".to_string(),
        BotGroupMessageAuthor::Bot => match (&msg.bot_name, &msg.bot_id) {
            (Some(name), Some(id)) if !name.trim().is_empty() => format!("{name} ({id})"),
            (Some(name), None) if !name.trim().is_empty() => name.clone(),
            (_, Some(id)) => id.clone(),
            _ => "Bot".to_string(),
        },
    };
    format!("[#{}] {}: {}\n", msg.sequence, speaker, msg.text)
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Secondary pre-dispatch check blocking stale queued turns after a Stop or revision bump.
pub fn can_dispatch_turn(group: &BotGroup, turn: &BotGroupTurn) -> bool {
    turn.group_id == group.id
        && turn.sequence > group.stopped_through_sequence
        && turn.revision == group.revision
        && turn.state == BotGroupTurnState::Queued
}

pub(super) fn active_mentioned_members<'a>(
    group: &'a BotGroup,
    text: &str,
    member_statuses: &[GroupMemberStatus],
    exclude_bot_id: Option<&str>,
) -> Vec<&'a BotGroupMember> {
    let status_map: HashMap<&str, &GroupMemberStatus> =
        member_statuses.iter().map(|s| (s.bot_id.as_str(), s)).collect();
    let member_by_id: HashMap<&str, &BotGroupMember> =
        group.members.iter().map(|m| (m.bot_id.as_str(), m)).collect();
    let pairs: Vec<(&str, &str)> = group
        .members
        .iter()
        .filter_map(|m| status_map.get(m.bot_id.as_str()).map(|s| (m.bot_id.as_str(), s.name.as_str())))
        .collect();

    parse_mentions(text, &pairs)
        .into_iter()
        .filter(|id| exclude_bot_id != Some(id.as_str()))
        .filter(|id| status_map.get(id.as_str()).is_some_and(|s| s.status == BotStatus::Active))
        .filter_map(|id| member_by_id.get(id.as_str()).copied())
        .collect()
}

/// Resolve which active group members should receive turns for an owner message.
pub fn resolve_target_members<'a>(
    group: &'a BotGroup,
    text: &str,
    member_statuses: &[GroupMemberStatus],
    last_responder_bot_id: Option<&str>,
) -> Vec<&'a BotGroupMember> {
    let is_active = |id: &str| member_statuses.iter().any(|s| s.bot_id == id && s.status == BotStatus::Active);
    match group.reply_mode {
        BotGroupReplyMode::All => group.members.iter().filter(|m| is_active(&m.bot_id)).collect(),
        BotGroupReplyMode::Mentions => active_mentioned_members(group, text, member_statuses, None),
        BotGroupReplyMode::Bot => {
            if let Some(default_id) = group.default_bot_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return group
                    .members
                    .iter()
                    .find(|m| m.bot_id == default_id && is_active(&m.bot_id))
                    .into_iter()
                    .collect();
            }
            if let Some(member) = last_responder_bot_id
                .and_then(|last| group.members.iter().find(|m| m.bot_id == last && is_active(&m.bot_id)))
            {
                return vec![member];
            }
            group.members.iter().find(|m| is_active(&m.bot_id)).into_iter().collect()
        }
    }
}
