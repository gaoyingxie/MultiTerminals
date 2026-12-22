//! Pure domain helpers for Multi-Bot Group Chat (mention autocomplete,
//! responder previews, reverse-page merging, round grouping, activity copy
//! and artifact path validation). Wire types come from `mt-plugin-groups`.

use std::collections::{HashMap, HashSet};

pub use mt_gpui_ui::format::format_bytes as format_artifact_size;
use mt_plugin_bots::types::{BotAccentColor, BotRecord, BotStatus};
use mt_plugin_groups::groups::{
    parse_mentions, BotGroup, BotGroupArtifactEntry, BotGroupMessage, BotGroupMessageAuthor,
    BotGroupReplyMode, BotGroupTurn, BotGroupTurnState, MAX_GROUP_MD_BYTES,
};

/// Display & routing metadata supplied by the UI / bot registry for a member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberMeta {
    pub bot_id: String,
    pub name: String,
    pub status: BotStatus,
    pub role: String,
    pub avatar: String,
    pub accent_color: Option<BotAccentColor>,
}

impl MemberMeta {
    pub fn new(bot_id: impl Into<String>, name: impl Into<String>, status: BotStatus) -> Self {
        Self {
            bot_id: bot_id.into(),
            name: name.into(),
            status,
            role: String::new(),
            avatar: String::new(),
            accent_color: None,
        }
    }

    pub fn from_bot(bot: &BotRecord) -> Self {
        Self {
            bot_id: bot.id.clone(),
            name: bot.name.clone(),
            status: bot.status,
            role: bot.role.clone(),
            avatar: bot.avatar.clone(),
            accent_color: Some(bot.accent_color),
        }
    }

    pub fn paused(&self) -> bool {
        self.status == BotStatus::Paused
    }
}

/// Member metadata for a group; unknown bots fall back to `(bot_id, Active)`.
pub fn member_metas_for_group(group: &BotGroup, bots: &[BotRecord]) -> Vec<MemberMeta> {
    group
        .members
        .iter()
        .map(|m| {
            bots.iter()
                .find(|b| b.id == m.bot_id)
                .map(MemberMeta::from_bot)
                .unwrap_or_else(|| MemberMeta::new(m.bot_id.clone(), m.bot_id.clone(), BotStatus::Active))
        })
        .collect()
}

pub fn bot_name_for<'a>(bots: &'a [BotRecord], bot_id: &str) -> Option<&'a str> {
    bots.iter().find(|b| b.id == bot_id).map(|b| b.name.as_str())
}

pub fn format_reply_mode_label(mode: BotGroupReplyMode) -> &'static str {
    match mode {
        BotGroupReplyMode::Bot => "Single bot",
        BotGroupReplyMode::All => "All bots",
        BotGroupReplyMode::Mentions => "Mentions only",
    }
}

pub fn reply_mode_short_label(mode: BotGroupReplyMode) -> &'static str {
    match mode {
        BotGroupReplyMode::Bot => "Bot",
        BotGroupReplyMode::All => "All",
        BotGroupReplyMode::Mentions => "Mentions",
    }
}

pub fn reply_mode_description(mode: BotGroupReplyMode) -> &'static str {
    match mode {
        BotGroupReplyMode::Bot => "Default bot replies unless you @mention specific members.",
        BotGroupReplyMode::All => "All group members reply to every message.",
        BotGroupReplyMode::Mentions => "Only explicitly @mentioned bots reply.",
    }
}

pub fn format_turn_state_label(state: BotGroupTurnState) -> &'static str {
    match state {
        BotGroupTurnState::Queued => "Queued",
        BotGroupTurnState::Running => "Replying…",
        BotGroupTurnState::Completed => "Completed",
        BotGroupTurnState::Stopped => "Stopped",
        BotGroupTurnState::Failed => "Failed",
    }
}

pub fn format_message_author_label(msg: &BotGroupMessage) -> &'static str {
    match msg.author {
        BotGroupMessageAuthor::Owner => "You",
        BotGroupMessageAuthor::Bot => "Bot",
        BotGroupMessageAuthor::System => "System",
    }
}

pub fn is_turn_active(state: BotGroupTurnState) -> bool {
    matches!(state, BotGroupTurnState::Queued | BotGroupTurnState::Running)
}

/// Active `@prefix` query at the caret (Unicode scalar `char` indices).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionQueryMatch {
    pub start: usize,
    pub end: usize,
    pub query: String,
    pub quoted: bool,
}

fn is_mention_prefix_blocker(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '+' | '-')
}

const UNQUOTED_QUERY_BOUNDARIES: &str = "@\"'`.,;:!?()[]{}<>/\\|，。！？；：（）【】《》、";

fn is_unquoted_query_boundary(ch: char) -> bool {
    ch.is_whitespace() || UNQUOTED_QUERY_BOUNDARIES.contains(ch)
}

/// Detect whether the caret at `cursor_pos` is inside an active `@prefix` query.
pub fn extract_mention_query(text: &str, cursor_pos: usize) -> Option<MentionQueryMatch> {
    let chars: Vec<char> = text.chars().collect();
    let end = cursor_pos.min(chars.len());
    if end == 0 {
        return None;
    }

    for idx in (0..end).rev() {
        let ch = chars[idx];
        if ch == '@' {
            if idx > 0 && is_mention_prefix_blocker(chars[idx - 1]) {
                return None;
            }
            return Some(MentionQueryMatch {
                start: idx,
                end,
                query: chars[idx + 1..end].iter().collect(),
                quoted: false,
            });
        }
        if is_unquoted_query_boundary(ch) {
            break;
        }
    }

    // Fallback: quoted mention containing spaces (`@"Code Rev`) until newline or closing `"`.
    for q_idx in (0..end).rev() {
        match chars[q_idx] {
            '\n' | '\r' => return None,
            '"' => {
                if q_idx >= 1 && chars[q_idx - 1] == '@' {
                    let at_index = q_idx - 1;
                    if at_index > 0 && is_mention_prefix_blocker(chars[at_index - 1]) {
                        return None;
                    }
                    return Some(MentionQueryMatch {
                        start: at_index,
                        end,
                        query: chars[q_idx + 1..end].iter().collect(),
                        quoted: true,
                    });
                }
                return None;
            }
            _ => {}
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionMatchKind {
    All,
    Exact,
    Prefix,
    WordPrefix,
    Substring,
}

impl MentionMatchKind {
    fn rank(self) -> u8 {
        match self {
            MentionMatchKind::All | MentionMatchKind::Exact => 0,
            MentionMatchKind::Prefix => 1,
            MentionMatchKind::WordPrefix => 2,
            MentionMatchKind::Substring => 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionCandidate {
    pub bot_id: String,
    pub name: String,
    pub status: BotStatus,
    pub paused: bool,
    pub role: String,
    pub avatar: String,
    pub accent_color: Option<BotAccentColor>,
    pub match_kind: MentionMatchKind,
}

fn classify_mention_match(name: &str, normalized_query: &str) -> Option<MentionMatchKind> {
    if normalized_query.is_empty() {
        return Some(MentionMatchKind::All);
    }
    let lower = name.to_lowercase();
    if lower == normalized_query {
        Some(MentionMatchKind::Exact)
    } else if lower.starts_with(normalized_query) {
        Some(MentionMatchKind::Prefix)
    } else if lower
        .split(|c: char| c.is_whitespace() || c == '_' || c == '-')
        .any(|w| !w.is_empty() && w.starts_with(normalized_query))
    {
        Some(MentionMatchKind::WordPrefix)
    } else if lower.contains(normalized_query) {
        Some(MentionMatchKind::Substring)
    } else {
        None
    }
}

/// Filter and rank `@` autocomplete candidates by display name (active first).
pub fn filter_mention_candidates(members: &[MemberMeta], query: &str) -> Vec<MentionCandidate> {
    let q = query.trim().to_lowercase();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut matches: Vec<MentionCandidate> = members
        .iter()
        .filter_map(|m| {
            let name = m.name.trim();
            if name.is_empty() || !seen.insert(m.bot_id.as_str()) {
                return None;
            }
            let match_kind = classify_mention_match(name, &q)?;
            Some(MentionCandidate {
                bot_id: m.bot_id.clone(),
                name: name.to_string(),
                status: m.status,
                paused: m.paused(),
                role: m.role.clone(),
                avatar: m.avatar.clone(),
                accent_color: m.accent_color,
                match_kind,
            })
        })
        .collect();

    matches.sort_by(|a, b| {
        a.paused
            .cmp(&b.paused)
            .then_with(|| a.match_kind.rank().cmp(&b.match_kind.rank()))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.bot_id.cmp(&b.bot_id))
    });
    matches
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertMentionResult {
    pub text: String,
    pub cursor_pos: usize,
}

pub fn insert_mention(text: &str, start: usize, end: usize, bot_name: &str) -> InsertMentionResult {
    insert_mention_impl(text, start, end, bot_name, false)
}

pub fn insert_mention_quoted(
    text: &str,
    start: usize,
    end: usize,
    bot_name: &str,
) -> InsertMentionResult {
    insert_mention_impl(text, start, end, bot_name, true)
}

fn insert_mention_impl(
    text: &str,
    start: usize,
    end: usize,
    bot_name: &str,
    quote_multiword: bool,
) -> InsertMentionResult {
    let chars: Vec<char> = text.chars().collect();
    let start = start.min(chars.len());
    let end = end.max(start).min(chars.len());
    let clean_name = bot_name.trim();
    if clean_name.is_empty() {
        return InsertMentionResult { text: text.to_string(), cursor_pos: end };
    }
    let before: String = chars[..start].iter().collect();
    let mut after: String = chars[end..].iter().collect();
    if chars.get(start) == Some(&'@') && chars.get(start + 1) == Some(&'"') && after.starts_with('"') {
        after.remove(0);
    }
    let mention = if quote_multiword && clean_name.chars().any(char::is_whitespace) {
        format!("@\"{clean_name}\"")
    } else {
        format!("@{clean_name}")
    };
    let cursor_pos = before.chars().count() + mention.chars().count() + 1;
    let sep = if after.starts_with(' ') { "" } else { " " };
    InsertMentionResult { text: format!("{before}{mention}{sep}{after}"), cursor_pos }
}

pub fn parse_group_mentions(text: &str, members: &[MemberMeta]) -> Vec<String> {
    let pairs: Vec<(&str, &str)> = members.iter().map(|m| (m.bot_id.as_str(), m.name.as_str())).collect();
    parse_mentions(text, &pairs)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedRespondersResult {
    pub mode: BotGroupReplyMode,
    pub responders: Vec<MemberMeta>,
    pub skipped_paused: Vec<MemberMeta>,
    pub mentioned_bot_ids: Vec<String>,
    pub summary: String,
}

fn format_name_list(members: &[MemberMeta], max_visible: usize) -> String {
    let names: Vec<&str> = members.iter().map(|m| m.name.as_str()).collect();
    if names.len() <= max_visible {
        names.join(", ")
    } else {
        format!("{} +{} more", names[..max_visible].join(", "), names.len() - max_visible)
    }
}

/// Preview which bots will reply before sending, mirroring `groups.rs::resolve_target_members`.
pub fn resolve_expected_responders(
    group: &BotGroup,
    text: &str,
    members: &[MemberMeta],
    last_responder_bot_id: Option<&str>,
) -> ExpectedRespondersResult {
    let mut meta_by_id: HashMap<&str, &MemberMeta> = HashMap::new();
    for meta in members {
        meta_by_id.entry(meta.bot_id.as_str()).or_insert(meta);
    }
    let group_metas: Vec<MemberMeta> = group
        .members
        .iter()
        .filter_map(|m| meta_by_id.get(m.bot_id.as_str()).map(|meta| (*meta).clone()))
        .collect();
    let mentioned_bot_ids = parse_group_mentions(text, &group_metas);
    let (mut responders, mut skipped_paused) = (Vec::new(), Vec::new());

    let summary = match group.reply_mode {
        BotGroupReplyMode::All => {
            for meta in group_metas {
                if meta.paused() { skipped_paused.push(meta); } else { responders.push(meta); }
            }
            if !responders.is_empty() && !skipped_paused.is_empty() {
                format!("Will reply: {} ({} paused skipped)", format_name_list(&responders, 3), skipped_paused.len())
            } else if !responders.is_empty() {
                format!("Will reply: {}", format_name_list(&responders, 3))
            } else if !skipped_paused.is_empty() {
                format!("No active bots in this group ({} paused)", skipped_paused.len())
            } else {
                "No active bots in this group".to_string()
            }
        }
        BotGroupReplyMode::Mentions => {
            for bot_id in &mentioned_bot_ids {
                if let Some(&meta) = meta_by_id.get(bot_id.as_str()) {
                    if meta.paused() { skipped_paused.push(meta.clone()); } else { responders.push(meta.clone()); }
                }
            }
            if !responders.is_empty() && !skipped_paused.is_empty() {
                format!("Will reply: {} (paused: {})", format_name_list(&responders, 3), format_name_list(&skipped_paused, 3))
            } else if !responders.is_empty() {
                format!("Will reply: {}", format_name_list(&responders, 3))
            } else if skipped_paused.len() == 1 {
                format!("Mentioned bot is paused: {}", skipped_paused[0].name)
            } else if skipped_paused.len() > 1 {
                format!("Mentioned bots are paused: {}", format_name_list(&skipped_paused, 3))
            } else {
                "Mention a @bot to trigger a reply".to_string()
            }
        }
        BotGroupReplyMode::Bot => {
            let explicit_default = group.default_bot_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
            if let Some(default_id) = explicit_default {
                if let Some(meta) = group_metas.iter().find(|m| m.bot_id == default_id) {
                    if meta.paused() { skipped_paused.push(meta.clone()); } else { responders.push(meta.clone()); }
                }
                if !responders.is_empty() {
                    format!("Will reply: {}", responders[0].name)
                } else if !skipped_paused.is_empty() {
                    format!("Default bot is paused: {}", skipped_paused[0].name)
                } else {
                    "No active bots in this group".to_string()
                }
            } else {
                let last_id = last_responder_bot_id.map(str::trim).filter(|s| !s.is_empty());
                let chosen = last_id
                    .and_then(|id| group_metas.iter().find(|m| m.bot_id == id && !m.paused()))
                    .or_else(|| group_metas.iter().find(|m| !m.paused()))
                    .cloned();
                if let Some(meta) = chosen {
                    let name = meta.name.clone();
                    responders.push(meta);
                    format!("Will reply: {name}")
                } else {
                    skipped_paused.extend(group_metas.into_iter().filter(MemberMeta::paused));
                    if !skipped_paused.is_empty() {
                        format!("No active bots in this group ({} paused)", skipped_paused.len())
                    } else {
                        "No active bots in this group".to_string()
                    }
                }
            }
        }
    };

    ExpectedRespondersResult {
        mode: group.reply_mode,
        responders,
        skipped_paused,
        mentioned_bot_ids,
        summary,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotGroupReplyCard {
    pub key: String,
    pub bot_id: String,
    pub bot_name: Option<String>,
    pub state: BotGroupTurnState,
    pub status_label: String,
    pub hop_count: u8,
    pub message: Option<BotGroupMessage>,
    pub turn: Option<BotGroupTurn>,
    pub created_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundKind {
    Round,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotGroupRound {
    pub id: String,
    pub kind: RoundKind,
    pub sequence: u64,
    pub owner_message: Option<BotGroupMessage>,
    pub system_message: Option<BotGroupMessage>,
    pub replies: Vec<BotGroupReplyCard>,
    pub has_active_turns: bool,
    pub has_stopped_turns: bool,
    pub has_failed_turns: bool,
}

/// Deduplicate and chronologically sort group messages across reverse-paginated pages.
pub fn merge_group_messages(
    existing: &[BotGroupMessage],
    incoming: &[BotGroupMessage],
) -> Vec<BotGroupMessage> {
    let mut by_id: HashMap<&str, &BotGroupMessage> = HashMap::new();
    for msg in existing.iter().chain(incoming.iter()) {
        by_id.insert(msg.id.as_str(), msg);
    }
    let mut merged: Vec<BotGroupMessage> = by_id.into_values().cloned().collect();
    merged.sort_by(|a, b| {
        a.sequence
            .cmp(&b.sequence)
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    merged
}

struct InternalRound {
    kind: RoundKind,
    id: String,
    sequence: u64,
    owner_message: Option<BotGroupMessage>,
    system_message: Option<BotGroupMessage>,
    bot_messages: Vec<BotGroupMessage>,
    turns: Vec<BotGroupTurn>,
}

/// Group a flat message list and turn list into render-ready rounds.
pub fn group_messages_into_rounds(
    messages: &[BotGroupMessage],
    turns: &[BotGroupTurn],
    members: Option<&[MemberMeta]>,
) -> Vec<BotGroupRound> {
    let member_name_by_id: HashMap<&str, &str> = members
        .unwrap_or(&[])
        .iter()
        .filter_map(|m| {
            let trimmed = m.name.trim();
            (!trimmed.is_empty()).then_some((m.bot_id.as_str(), trimmed))
        })
        .collect();

    let mut timeline: Vec<InternalRound> = Vec::new();
    let mut active_round: Option<usize> = None;
    for msg in merge_group_messages(messages, &[]) {
        match msg.author {
            BotGroupMessageAuthor::Owner => {
                timeline.push(InternalRound {
                    kind: RoundKind::Round,
                    id: format!("round-{}", msg.id),
                    sequence: msg.sequence,
                    owner_message: Some(msg),
                    system_message: None,
                    bot_messages: Vec::new(),
                    turns: Vec::new(),
                });
                active_round = Some(timeline.len() - 1);
            }
            BotGroupMessageAuthor::System => {
                timeline.push(InternalRound {
                    kind: RoundKind::System,
                    id: format!("system-{}", msg.id),
                    sequence: msg.sequence,
                    owner_message: None,
                    system_message: Some(msg),
                    bot_messages: Vec::new(),
                    turns: Vec::new(),
                });
            }
            BotGroupMessageAuthor::Bot => match active_round {
                Some(idx) => timeline[idx].bot_messages.push(msg),
                None => {
                    timeline.push(InternalRound {
                        kind: RoundKind::Round,
                        id: format!("orphan-{}-{}", msg.sequence, msg.id),
                        sequence: msg.sequence,
                        owner_message: None,
                        system_message: None,
                        bot_messages: vec![msg],
                        turns: Vec::new(),
                    });
                    active_round = Some(timeline.len() - 1);
                }
            },
        }
    }

    let mut dedup_turns: Vec<BotGroupTurn> = Vec::new();
    let mut turn_idx_by_id: HashMap<&str, usize> = HashMap::new();
    for turn in turns {
        if let Some(&idx) = turn_idx_by_id.get(turn.operation_id.as_str()) {
            dedup_turns[idx] = turn.clone();
        } else {
            turn_idx_by_id.insert(turn.operation_id.as_str(), dedup_turns.len());
            dedup_turns.push(turn.clone());
        }
    }

    let owner_indices: Vec<usize> = timeline
        .iter()
        .enumerate()
        .filter(|(_, r)| r.kind == RoundKind::Round && r.owner_message.is_some())
        .map(|(i, _)| i)
        .collect();
    let leading_orphan = timeline
        .iter()
        .position(|r| r.kind == RoundKind::Round && r.owner_message.is_none());
    let mut orphan_turns: Vec<InternalRound> = Vec::new();

    for turn in dedup_turns {
        if let Some(&idx) = owner_indices.iter().rev().find(|&&i| timeline[i].sequence <= turn.sequence) {
            timeline[idx].turns.push(turn);
        } else if let Some(orphan_idx) = leading_orphan {
            timeline[orphan_idx].sequence = timeline[orphan_idx].sequence.min(turn.sequence);
            timeline[orphan_idx].turns.push(turn);
        } else if let Some(orphan) = orphan_turns.iter_mut().find(|r| r.sequence == turn.sequence) {
            orphan.turns.push(turn);
        } else {
            orphan_turns.push(InternalRound {
                kind: RoundKind::Round,
                id: format!("orphan-turn-{}", turn.sequence),
                sequence: turn.sequence,
                owner_message: None,
                system_message: None,
                bot_messages: Vec::new(),
                turns: vec![turn],
            });
        }
    }

    if !orphan_turns.is_empty() {
        timeline.extend(orphan_turns);
        timeline.sort_by_key(|r| r.sequence);
    }

    timeline
        .into_iter()
        .map(|entry| build_round_output(entry, &member_name_by_id))
        .collect()
}

fn build_round_output(entry: InternalRound, member_name_by_id: &HashMap<&str, &str>) -> BotGroupRound {
    if entry.kind == RoundKind::System {
        return BotGroupRound {
            id: entry.id,
            kind: RoundKind::System,
            sequence: entry.sequence,
            owner_message: None,
            system_message: entry.system_message,
            replies: Vec::new(),
            has_active_turns: false,
            has_stopped_turns: false,
            has_failed_turns: false,
        };
    }

    let mut unmatched = entry.bot_messages;
    let mut paired: HashMap<String, BotGroupMessage> = HashMap::new();

    // First pass: pair completed turns by (bot_id, hop_count); second pass: fallback to bot_id.
    for match_hop in [true, false] {
        for turn in &entry.turns {
            if turn.state != BotGroupTurnState::Completed || paired.contains_key(&turn.operation_id) {
                continue;
            }
            if let Some(idx) = unmatched.iter().position(|m| {
                m.bot_id.as_deref().unwrap_or("") == turn.bot_id
                    && (!match_hop || m.hop_count == turn.hop_count)
            }) {
                paired.insert(turn.operation_id.clone(), unmatched.remove(idx));
            }
        }
    }

    let mut ranked: Vec<(BotGroupReplyCard, u64, usize, u64)> = Vec::new();
    for (turn_idx, turn) in entry.turns.iter().enumerate() {
        let msg = paired.remove(&turn.operation_id);
        let bot_name = msg
            .as_ref()
            .and_then(|m| m.bot_name.clone())
            .or_else(|| member_name_by_id.get(turn.bot_id.as_str()).map(|n| (*n).to_string()));
        let msg_seq = msg.as_ref().map(|m| m.sequence).unwrap_or(u64::MAX);
        ranked.push((
            BotGroupReplyCard {
                key: turn.operation_id.clone(),
                bot_id: turn.bot_id.clone(),
                bot_name,
                state: turn.state,
                status_label: format_turn_state_label(turn.state).to_string(),
                hop_count: turn.hop_count,
                message: msg,
                turn: Some(turn.clone()),
                created_at: turn.created_at,
            },
            turn.created_at,
            turn_idx,
            msg_seq,
        ));
    }

    for msg in unmatched {
        let bot_id = msg.bot_id.clone().unwrap_or_default();
        let bot_name = msg
            .bot_name
            .clone()
            .or_else(|| member_name_by_id.get(bot_id.as_str()).map(|n| (*n).to_string()));
        let (created_at, seq) = (msg.created_at, msg.sequence);
        ranked.push((
            BotGroupReplyCard {
                key: msg.id.clone(),
                bot_id,
                bot_name,
                state: BotGroupTurnState::Completed,
                status_label: format_turn_state_label(BotGroupTurnState::Completed).to_string(),
                hop_count: msg.hop_count,
                created_at,
                message: Some(msg),
                turn: None,
            },
            created_at,
            usize::MAX,
            seq,
        ));
    }

    ranked.sort_by(|a, b| {
        a.0.hop_count
            .cmp(&b.0.hop_count)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.0.key.cmp(&b.0.key))
    });

    let replies: Vec<BotGroupReplyCard> = ranked.into_iter().map(|r| r.0).collect();
    let has_active_turns = replies.iter().any(|r| is_turn_active(r.state));
    let has_stopped_turns = !has_active_turns && replies.iter().any(|r| r.state == BotGroupTurnState::Stopped);
    let has_failed_turns = replies.iter().any(|r| r.state == BotGroupTurnState::Failed);

    BotGroupRound {
        id: entry.id,
        kind: RoundKind::Round,
        sequence: entry.sequence,
        owner_message: entry.owner_message,
        system_message: None,
        replies,
        has_active_turns,
        has_stopped_turns,
        has_failed_turns,
    }
}

/// Concise English summary of a group's live execution activity.
pub fn describe_group_activity(group: &BotGroup, turns: &[BotGroupTurn]) -> String {
    let group_turns: Vec<&BotGroupTurn> = turns.iter().filter(|t| t.group_id == group.id).collect();
    let running = group_turns.iter().filter(|t| t.state == BotGroupTurnState::Running).count();
    let queued = group_turns.iter().filter(|t| t.state == BotGroupTurnState::Queued).count();
    match (running, queued) {
        (r, q) if r > 0 && q > 0 => return format!("{r} replying, {q} queued…"),
        (r, _) if r > 0 => return format!("{r} replying…"),
        (_, q) if q > 0 => return format!("{q} queued…"),
        _ => {}
    }
    if group.last_sequence > 0 && group.stopped_through_sequence >= group.last_sequence {
        return "Stopped".to_string();
    }
    if let Some(latest_seq) = group_turns.iter().map(|t| t.sequence).max() {
        let latest = |state| {
            group_turns
                .iter()
                .filter(|t| t.sequence == latest_seq && t.state == state)
                .count()
        };
        match latest(BotGroupTurnState::Failed) {
            1 => return "Failed".to_string(),
            n if n > 1 => return format!("{n} failed"),
            _ => {}
        }
        if latest(BotGroupTurnState::Stopped) > 0 {
            return "Stopped".to_string();
        }
    }
    if group.members.is_empty() { "No members" } else { "Idle" }.to_string()
}

pub fn validate_group_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Err("Please enter a name for this group.".to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

pub fn validate_group_message(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Err("Type a message to send.".to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

pub fn validate_new_group(
    name: &str,
    selected_member_ids: &[String],
) -> Result<(String, Vec<String>), String> {
    let clean_name = validate_group_name(name)?;
    let mut seen: HashSet<&str> = HashSet::new();
    let members: Vec<String> = selected_member_ids
        .iter()
        .map(|s| s.trim())
        .filter(|id| !id.is_empty() && seen.insert(id))
        .map(str::to_string)
        .collect();
    if members.is_empty() {
        return Err("Select at least one bot member.".to_string());
    }
    Ok((clean_name, members))
}

pub fn validate_group_md(content: &str) -> Result<(), String> {
    if content.len() > MAX_GROUP_MD_BYTES {
        return Err(format!(
            "GROUP.md is too large ({} bytes; max {} bytes).",
            content.len(),
            MAX_GROUP_MD_BYTES
        ));
    }
    Ok(())
}

pub fn make_client_message_id(now_ms: u64, counter: u64) -> String {
    format!("cmsg-{now_ms}-{counter}")
}

pub fn sort_group_artifact_entries(entries: &[BotGroupArtifactEntry]) -> Vec<BotGroupArtifactEntry> {
    let mut sorted = entries.to_vec();
    sorted.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    sorted
}

pub fn join_artifact_path(dir: &str, name: &str) -> String {
    match (dir.trim_matches('/'), name.trim_matches('/')) {
        ("", n) => n.to_string(),
        (d, "") => d.to_string(),
        (d, n) => format!("{d}/{n}"),
    }
}

pub fn parent_artifact_dir(rel_path: &str) -> String {
    let normalized = rel_path.replace('\\', "/");
    let trimmed = normalized.trim_matches('/');
    trimmed.rfind('/').map_or_else(String::new, |idx| trimmed[..idx].to_string())
}

const RESERVED_WINDOWS_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

pub fn validate_group_artifact_rel_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return Err("Enter a relative file path (e.g. notes/plan.md).".to_string());
    }
    if trimmed.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
        return Err("Artifact path cannot contain control characters.".to_string());
    }
    let bytes = trimmed.as_bytes();
    if trimmed.starts_with('/') || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':') {
        return Err("Use a relative path inside artifacts/.".to_string());
    }
    let segments: Vec<&str> = trimmed.split('/').collect();
    for &seg in &segments {
        if seg.is_empty() {
            return Err("Path contains an empty segment.".to_string());
        }
        if seg == "." || seg == ".." {
            return Err("Path cannot contain '.' or '..'.".to_string());
        }
        if seg.chars().any(|c| matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*')) {
            return Err(format!("Invalid character in \"{seg}\"."));
        }
        if seg.ends_with(' ') || seg.ends_with('.') {
            return Err(format!("Segment \"{seg}\" cannot end with a space or dot."));
        }
        let stem = seg.split('.').next().unwrap_or_default().to_lowercase();
        if RESERVED_WINDOWS_NAMES.contains(&stem.as_str()) {
            return Err(format!("\"{seg}\" is a reserved filename."));
        }
    }
    Ok(segments.join("/"))
}
#[cfg(test)]
mod tests {
    use super::*;
    use mt_plugin_groups::groups::{group_member_session_id, BotGroupMember};

    fn group(overrides: GroupOverrides) -> BotGroup {
        let member_ids = overrides
            .member_ids
            .unwrap_or_else(|| vec!["bot-a".into(), "bot-b".into(), "bot-c".into()]);
        let members = member_ids
            .into_iter()
            .enumerate()
            .map(|(i, bot_id)| BotGroupMember {
                session_id: group_member_session_id("grp-1", &bot_id),
                bot_id,
                joined_at: 1000 + i as u64,
                last_seen_sequence: 0,
                extra: serde_json::Map::new(),
            })
            .collect();
        BotGroup {
            id: overrides.id.unwrap_or_else(|| "grp-1".into()),
            name: "Core Engineering".into(),
            home_path: "C:/data/bots/groups/grp-1".into(),
            reply_mode: overrides.reply_mode.unwrap_or(BotGroupReplyMode::All),
            default_bot_id: overrides.default_bot_id,
            members,
            revision: 1,
            last_sequence: overrides.last_sequence,
            stopped_through_sequence: overrides.stopped_through_sequence,
            allow_peer_mentions: false,
            created_at: 1000,
            updated_at: 1000,
            extra: serde_json::Map::new(),
        }
    }

    #[derive(Default)]
    struct GroupOverrides {
        id: Option<String>,
        reply_mode: Option<BotGroupReplyMode>,
        default_bot_id: Option<String>,
        member_ids: Option<Vec<String>>,
        last_sequence: u64,
        stopped_through_sequence: u64,
    }

    

    fn make_message(
        id: &str,
        sequence: u64,
        author: BotGroupMessageAuthor,
        text: &str,
    ) -> BotGroupMessage {
        BotGroupMessage {
            id: id.to_string(),
            client_message_id: None,
            sequence,
            author,
            bot_id: None,
            bot_name: None,
            text: text.to_string(),
            hop_count: 0,
            created_at: sequence * 1000,
            extra: serde_json::Map::new(),
        }
    }

    struct TurnOverrides {
        operation_id: String,
        bot_id: String,
        sequence: u64,
        group_id: String,
        hop_count: u8,
        state: BotGroupTurnState,
        created_at: u64,
        updated_at: u64,
    }

    fn make_turn(
        operation_id: &str,
        bot_id: &str,
        sequence: u64,
        state: BotGroupTurnState,
    ) -> BotGroupTurn {
        let overrides = TurnOverrides {
            operation_id: operation_id.to_string(),
            bot_id: bot_id.to_string(),
            sequence,
            group_id: "grp-1".to_string(),
            hop_count: 0,
            state,
            created_at: sequence * 1000,
            updated_at: sequence * 1000,
        };
        turn_from(overrides)
    }

    fn turn_from(o: TurnOverrides) -> BotGroupTurn {
        BotGroupTurn {
            session_id: format!("bgrp-{}-{}", o.group_id, o.bot_id),
            operation_id: o.operation_id,
            group_id: o.group_id,
            bot_id: o.bot_id,
            sequence: o.sequence,
            revision: 1,
            hop_count: o.hop_count,
            state: o.state,
            created_at: o.created_at,
            updated_at: o.updated_at,
        }
    }

    fn sample_members() -> Vec<MemberMeta> {
        vec![
            {
                let mut m = MemberMeta::new("bot-a", "Alpha", BotStatus::Active);
                m.role = "Architect".into();
                m.accent_color = Some(BotAccentColor::Blue);
                m
            },
            {
                let mut m = MemberMeta::new("bot-b", "Code Reviewer", BotStatus::Active);
                m.role = "Review".into();
                m.accent_color = Some(BotAccentColor::Green);
                m
            },
            {
                let mut m = MemberMeta::new("bot-c", "QA-Bot", BotStatus::Paused);
                m.role = "QA".into();
                m.accent_color = Some(BotAccentColor::Amber);
                m
            },
        ]
    }

    fn mq(start: usize, end: usize, query: &str, quoted: bool) -> MentionQueryMatch {
        MentionQueryMatch {
            start,
            end,
            query: query.to_string(),
            quoted,
        }
    }

    #[test]
    fn extract_mention_query_triggers_at_start_with_empty_or_partial_prefix() {
        assert_eq!(extract_mention_query("@", 1), Some(mq(0, 1, "", false)));
        assert_eq!(extract_mention_query("@Al", 3), Some(mq(0, 3, "Al", false)));
        assert_eq!(
            extract_mention_query("@QA-Bot", 7),
            Some(mq(0, 7, "QA-Bot", false))
        );
    }

    #[test]
    fn extract_mention_query_triggers_after_whitespace_newline_and_punctuation() {
        assert_eq!(
            extract_mention_query("hello @co", 9),
            Some(mq(6, 9, "co", false))
        );
        assert_eq!(
            extract_mention_query("line1\n@qa", 9),
            Some(mq(6, 9, "qa", false))
        );
        assert_eq!(
            extract_mention_query("(@al", 4),
            Some(mq(1, 4, "al", false))
        );
    }

    #[test]
    fn extract_mention_query_ignores_email_and_identifier_interiors() {
        assert_eq!(extract_mention_query("foo@bar", 7), None);
        assert_eq!(extract_mention_query("foo@", 4), None);
        assert_eq!(extract_mention_query("alice.smith@alpha", 17), None);
        assert_eq!(extract_mention_query("dev_1@bot", 9), None);
        assert_eq!(extract_mention_query("tag+1@bot", 9), None);
        assert_eq!(extract_mention_query("my-user@bot", 11), None);
        assert_eq!(
            extract_mention_query("contact user@example.com for details", 20),
            None
        );
    }

    #[test]
    fn extract_mention_query_handles_cjk_and_english_boundaries() {
        assert_eq!(
            extract_mention_query("请@alpha", 7),
            Some(mq(1, 7, "alpha", false))
        );
        assert_eq!(
            extract_mention_query("请@代码助手", 6),
            Some(mq(1, 6, "代码助手", false))
        );
        assert_eq!(
            extract_mention_query("你好，@bot", 7),
            Some(mq(3, 7, "bot", false))
        );
        assert_eq!(
            extract_mention_query("中文@", 3),
            Some(mq(2, 3, "", false))
        );
        assert_eq!(extract_mention_query("请@alpha，看看", 8), None);
    }

    #[test]
    fn extract_mention_query_closes_after_space_or_punctuation() {
        assert_eq!(extract_mention_query("@Alpha ", 7), None);
        assert_eq!(extract_mention_query("@Alpha,", 7), None);
        assert_eq!(extract_mention_query("@Alpha.", 7), None);
        assert_eq!(extract_mention_query("Ask @Alpha please review", 24), None);
    }

    #[test]
    fn extract_mention_query_supports_quoted_queries_and_rejects_closed_quotes() {
        assert_eq!(
            extract_mention_query("hello @\"Code Rev", 16),
            Some(mq(6, 16, "Code Rev", true))
        );
        assert_eq!(extract_mention_query("@\"", 2), Some(mq(0, 2, "", true)));
        assert_eq!(extract_mention_query("@\"Code Reviewer\"", 16), None);
        assert_eq!(extract_mention_query("foo@\"Code Rev", 13), None);
        assert_eq!(extract_mention_query("@\"Code\nRev", 10), None);
    }

    #[test]
    fn extract_mention_query_handles_mid_text_and_out_of_range_carets() {
        assert_eq!(
            extract_mention_query("hello @al world", 9),
            Some(mq(6, 9, "al", false))
        );
        assert_eq!(extract_mention_query("hello @al world", 0), None);
        assert_eq!(
            extract_mention_query("hello @al", 999),
            Some(mq(6, 9, "al", false))
        );
    }

    #[test]
    fn filter_mention_candidates_lists_active_before_paused_on_empty_query() {
        let members = vec![
            MemberMeta::new("b-paused", "Aaron", BotStatus::Paused),
            MemberMeta::new("b-zara", "Zara", BotStatus::Active),
            MemberMeta::new("b-alpha", "Alpha", BotStatus::Active),
        ];
        let res = filter_mention_candidates(&members, "");
        let summary: Vec<(&str, bool, MentionMatchKind)> = res
            .iter()
            .map(|c| (c.bot_id.as_str(), c.paused, c.match_kind))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("b-alpha", false, MentionMatchKind::All),
                ("b-zara", false, MentionMatchKind::All),
                ("b-paused", true, MentionMatchKind::All),
            ]
        );
    }

    #[test]
    fn filter_mention_candidates_ranks_exact_prefix_word_substring_with_active_priority() {
        let members = vec![
            MemberMeta::new("b-paused-exact", "Code", BotStatus::Paused),
            MemberMeta::new("b-sub", "Decode Helper", BotStatus::Active),
            MemberMeta::new("b-word", "Senior Code Lead", BotStatus::Active),
            MemberMeta::new("b-prefix", "Code Reviewer", BotStatus::Active),
            MemberMeta::new("b-exact", "code", BotStatus::Active),
        ];
        let res = filter_mention_candidates(&members, "code");
        let summary: Vec<(&str, bool, MentionMatchKind)> = res
            .iter()
            .map(|c| (c.bot_id.as_str(), c.paused, c.match_kind))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("b-exact", false, MentionMatchKind::Exact),
                ("b-prefix", false, MentionMatchKind::Prefix),
                ("b-word", false, MentionMatchKind::WordPrefix),
                ("b-sub", false, MentionMatchKind::Substring),
                ("b-paused-exact", true, MentionMatchKind::Exact),
            ]
        );
    }

    #[test]
    fn filter_mention_candidates_deduplicates_skips_blank_and_ignores_bot_id() {
        let members = vec![
            MemberMeta::new("b1", "  ", BotStatus::Active),
            MemberMeta::new("b2", "代码助手", BotStatus::Active),
            MemberMeta::new("b2", "Duplicate Entry", BotStatus::Paused),
        ];
        let ids: Vec<String> = filter_mention_candidates(&members, "助手")
            .into_iter()
            .map(|c| c.bot_id)
            .collect();
        assert_eq!(ids, vec!["b2".to_string()]);
        assert!(filter_mention_candidates(&members, "nonexistent").is_empty());
        assert!(filter_mention_candidates(&sample_members(), "bot-a").is_empty());
    }

    #[test]
    fn insert_mention_handles_multiword_names_and_closes_query() {
        let r1 = insert_mention("hello @co", 6, 9, "Code Reviewer");
        assert_eq!(
            r1,
            InsertMentionResult {
                text: "hello @Code Reviewer ".into(),
                cursor_pos: 21
            }
        );
        assert_eq!(extract_mention_query(&r1.text, r1.cursor_pos), None);
        assert_eq!(
            parse_group_mentions(&r1.text, &sample_members()),
            vec!["bot-b".to_string()]
        );
    }

    #[test]
    fn insert_mention_avoids_double_spaces_and_strips_closed_quote() {
        let r1 = insert_mention("hello @al world", 6, 9, "Alpha");
        assert_eq!(
            r1,
            InsertMentionResult {
                text: "hello @Alpha world".into(),
                cursor_pos: 13
            }
        );
        let r2 = insert_mention("请@co看看", 1, 4, "Code Reviewer");
        assert_eq!(
            r2,
            InsertMentionResult {
                text: "请@Code Reviewer 看看".into(),
                cursor_pos: 16
            }
        );
        let r3 = insert_mention("hi @\"Co\" next", 3, 7, "Code Reviewer");
        assert_eq!(
            r3,
            InsertMentionResult {
                text: "hi @Code Reviewer next".into(),
                cursor_pos: 18
            }
        );
        let r4 = insert_mention("hi @", 3, 4, "   ");
        assert_eq!(
            r4,
            InsertMentionResult {
                text: "hi @".into(),
                cursor_pos: 4
            }
        );
    }

    #[test]
    fn parse_group_mentions_matches_backend_vector() {
        let members = vec![
            MemberMeta::new("b1", "Alpha", BotStatus::Active),
            MemberMeta::new("b2", "Code Reviewer", BotStatus::Active),
            MemberMeta::new("b3", "QA-Bot", BotStatus::Active),
        ];
        let text = "Hey @QA-Bot and @code reviewer, also please check with @ALPHA and @qa-bot! \
                    Ignore email test@alpha.com and quoted @\"CODE REVIEWER\". 请@alpha看看";
        assert_eq!(parse_group_mentions(text, &members), vec!["b3", "b2", "b1"]);
    }

    #[test]
    fn parse_group_mentions_enforces_longest_match_and_boundaries() {
        let members = vec![
            MemberMeta::new("b_short", "Code", BotStatus::Active),
            MemberMeta::new("b_long", "Code Reviewer", BotStatus::Active),
            MemberMeta::new("b_bot", "Bot", BotStatus::Active),
        ];
        assert_eq!(
            parse_group_mentions(
                "Ask @Code Reviewer to audit @Botanist and @Bot-v2",
                &members
            ),
            vec!["b_long"]
        );
        assert_eq!(
            parse_group_mentions("Ping @Code, then @Bot!", &members),
            vec!["b_short", "b_bot"]
        );
        assert!(parse_group_mentions(
            "Contact admin@bot.example or dev_1@code or a+b@bot",
            &members
        )
        .is_empty());
    }

    #[test]
    fn parse_group_mentions_requires_closing_quote_and_preserves_tie_break() {
        let members = vec![
            MemberMeta::new("b_first", "Bot", BotStatus::Active),
            MemberMeta::new("b_second", "Bot", BotStatus::Active),
            MemberMeta::new("b_cn", "代码助手", BotStatus::Active),
        ];
        assert!(parse_group_mentions("Unclosed @\"Bot", &members).is_empty());
        assert_eq!(
            parse_group_mentions("Closed @\"Bot\"", &members),
            vec!["b_first"]
        );
        assert_eq!(
            parse_group_mentions("请@代码助手，帮我看下", &members),
            vec!["b_cn"]
        );
        assert!(parse_group_mentions("No mentions here", &members).is_empty());
        assert!(parse_group_mentions("Trailing @", &members).is_empty());
    }

    #[test]
    fn resolve_expected_responders_all_mode_skips_paused_and_truncates_summary() {
        let g = group(GroupOverrides {
            reply_mode: Some(BotGroupReplyMode::All),
            ..Default::default()
        });
        let mut members = sample_members();
        members.push(MemberMeta::new("bot-outside", "Outsider", BotStatus::Active));
        let res = resolve_expected_responders(&g, "Status update?", &members, None);
        assert_eq!(res.mode, BotGroupReplyMode::All);
        let responder_ids: Vec<&str> = res.responders.iter().map(|m| m.bot_id.as_str()).collect();
        assert_eq!(responder_ids, vec!["bot-a", "bot-b"]);
        let skipped_ids: Vec<&str> = res
            .skipped_paused
            .iter()
            .map(|m| m.bot_id.as_str())
            .collect();
        assert_eq!(skipped_ids, vec!["bot-c"]);
        assert_eq!(
            res.summary,
            "Will reply: Alpha, Code Reviewer (1 paused skipped)"
        );

        let many: Vec<MemberMeta> = (1..=5)
            .map(|i| {
                MemberMeta::new(
                    format!("b{i}"),
                    ["Alpha", "Beta", "Gamma", "Delta", "Epsilon"][i - 1],
                    BotStatus::Active,
                )
            })
            .collect();
        let ids: Vec<String> = many.iter().map(|m| m.bot_id.clone()).collect();
        let g_many = group(GroupOverrides {
            reply_mode: Some(BotGroupReplyMode::All),
            member_ids: Some(ids),
            ..Default::default()
        });
        let res = resolve_expected_responders(&g_many, "Roll call", &many, None);
        assert_eq!(res.responders.len(), 5);
        assert_eq!(res.summary, "Will reply: Alpha, Beta, Gamma +2 more");
    }

    #[test]
    fn resolve_expected_responders_mentions_mode_handles_active_paused_and_none() {
        let g = group(GroupOverrides {
            reply_mode: Some(BotGroupReplyMode::Mentions),
            ..Default::default()
        });
        let members = sample_members();
        let res = resolve_expected_responders(
            &g,
            "Hey @Code Reviewer and @QA-Bot please check",
            &members,
            None,
        );
        assert_eq!(res.mentioned_bot_ids, vec!["bot-b", "bot-c"]);
        assert_eq!(res.responders.len(), 1);
        assert_eq!(res.responders[0].bot_id, "bot-b");
        assert_eq!(res.skipped_paused.len(), 1);
        assert_eq!(res.skipped_paused[0].bot_id, "bot-c");
        assert_eq!(res.summary, "Will reply: Code Reviewer (paused: QA-Bot)");

        let paused_only = resolve_expected_responders(&g, "Ping @QA-Bot", &members, None);
        assert!(paused_only.responders.is_empty());
        assert_eq!(paused_only.summary, "Mentioned bot is paused: QA-Bot");

        let none = resolve_expected_responders(&g, "Hello everyone", &members, None);
        assert!(none.responders.is_empty());
        assert_eq!(none.summary, "Mention a @bot to trigger a reply");
    }

    #[test]
    fn resolve_expected_responders_bot_mode_explicit_default_active_and_paused() {
        let g_active = group(GroupOverrides {
            reply_mode: Some(BotGroupReplyMode::Bot),
            default_bot_id: Some("bot-b".into()),
            ..Default::default()
        });
        let r1 = resolve_expected_responders(&g_active, "Hi", &sample_members(), None);
        assert_eq!(r1.responders.len(), 1);
        assert_eq!(r1.responders[0].bot_id, "bot-b");
        assert_eq!(r1.summary, "Will reply: Code Reviewer");

        let g_paused = group(GroupOverrides {
            reply_mode: Some(BotGroupReplyMode::Bot),
            default_bot_id: Some("bot-c".into()),
            ..Default::default()
        });
        let r2 = resolve_expected_responders(&g_paused, "Hi", &sample_members(), None);
        assert!(r2.responders.is_empty());
        assert_eq!(r2.skipped_paused.len(), 1);
        assert_eq!(r2.skipped_paused[0].bot_id, "bot-c");
        assert_eq!(r2.summary, "Default bot is paused: QA-Bot");
    }

    #[test]
    fn resolve_expected_responders_bot_mode_falls_back_last_responder_then_first_active() {
        let g = group(GroupOverrides {
            reply_mode: Some(BotGroupReplyMode::Bot),
            ..Default::default()
        });
        let members = sample_members();
        let r_last = resolve_expected_responders(&g, "Follow-up", &members, Some("bot-b"));
        assert_eq!(r_last.responders[0].bot_id, "bot-b");
        assert_eq!(r_last.summary, "Will reply: Code Reviewer");

        let r_fallback = resolve_expected_responders(&g, "Follow-up", &members, Some("bot-c"));
        assert_eq!(r_fallback.responders[0].bot_id, "bot-a");
        assert_eq!(r_fallback.summary, "Will reply: Alpha");

        let all_paused: Vec<MemberMeta> = members
            .iter()
            .map(|m| MemberMeta::new(m.bot_id.clone(), m.name.clone(), BotStatus::Paused))
            .collect();
        let r_none = resolve_expected_responders(&g, "Anyone there?", &all_paused, None);
        assert!(r_none.responders.is_empty());
        assert_eq!(r_none.skipped_paused.len(), 3);
        assert_eq!(r_none.summary, "No active bots in this group (3 paused)");
    }

    #[test]
    fn group_messages_into_rounds_groups_parallel_replies_in_turn_order_while_streaming() {
        let owner = make_message("m1", 1, BotGroupMessageAuthor::Owner, "Review PR #42");
        let mut bot_b = make_message("m2", 2, BotGroupMessageAuthor::Bot, "Looks good!");
        bot_b.bot_id = Some("bot-b".into());
        bot_b.bot_name = Some("Code Reviewer".into());
        bot_b.created_at = 1500;
        let turns = vec![
            make_turn("t1", "bot-a", 1, BotGroupTurnState::Running),
            make_turn("t2", "bot-b", 1, BotGroupTurnState::Completed),
            make_turn("t3", "bot-c", 1, BotGroupTurnState::Queued),
        ];
        let rounds = group_messages_into_rounds(
            &[owner, bot_b],
            &turns,
            Some(&sample_members()),
        );
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0].kind, RoundKind::Round);
        assert_eq!(rounds[0].owner_message.as_ref().unwrap().id, "m1");
        assert!(rounds[0].has_active_turns);
        assert!(!rounds[0].has_stopped_turns);
        assert!(!rounds[0].has_failed_turns);
        type ReplySummary<'a> = (&'a str, Option<&'a str>, BotGroupTurnState, &'a str, Option<&'a str>);
        let summary: Vec<ReplySummary<'_>> = rounds[0]
            .replies
            .iter()
            .map(|r| {
                (
                    r.bot_id.as_str(),
                    r.bot_name.as_deref(),
                    r.state,
                    r.status_label.as_str(),
                    r.message.as_ref().map(|m| m.id.as_str()),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("bot-a", Some("Alpha"), BotGroupTurnState::Running, "Replying…", None),
                (
                    "bot-b",
                    Some("Code Reviewer"),
                    BotGroupTurnState::Completed,
                    "Completed",
                    Some("m2")
                ),
                ("bot-c", Some("QA-Bot"), BotGroupTurnState::Queued, "Queued", None),
            ]
        );
    }

    #[test]
    fn group_messages_into_rounds_associates_stopped_failed_and_queued_turns() {
        let messages = vec![
            make_message("m1", 1, BotGroupMessageAuthor::Owner, "Round 1"),
            make_message("m2", 2, BotGroupMessageAuthor::Owner, "Round 2"),
        ];
        let turns = vec![
            make_turn("t-stop", "bot-a", 1, BotGroupTurnState::Stopped),
            make_turn("t-fail", "bot-b", 1, BotGroupTurnState::Failed),
            make_turn("t-q", "bot-a", 2, BotGroupTurnState::Queued),
        ];
        let rounds = group_messages_into_rounds(&messages, &turns, Some(&sample_members()));
        assert_eq!(rounds.len(), 2);
        assert!(!rounds[0].has_active_turns);
        assert!(rounds[0].has_stopped_turns);
        assert!(rounds[0].has_failed_turns);
        let first: Vec<(&str, BotGroupTurnState, &str)> = rounds[0]
            .replies
            .iter()
            .map(|r| (r.bot_id.as_str(), r.state, r.status_label.as_str()))
            .collect();
        assert_eq!(
            first,
            vec![
                ("bot-a", BotGroupTurnState::Stopped, "Stopped"),
                ("bot-b", BotGroupTurnState::Failed, "Failed"),
            ]
        );
        assert!(rounds[1].has_active_turns);
        assert!(!rounds[1].has_stopped_turns);
        assert_eq!(rounds[1].replies.len(), 1);
        assert_eq!(rounds[1].replies[0].state, BotGroupTurnState::Queued);
    }

    #[test]
    fn group_messages_into_rounds_attaches_peer_relay_turns_to_same_round() {
        let owner = make_message("m1", 1, BotGroupMessageAuthor::Owner, "Investigate bug");
        let mut a = make_message("m2", 2, BotGroupMessageAuthor::Bot, "Found root cause");
        a.bot_id = Some("bot-a".into());
        a.bot_name = Some("Alpha".into());
        let turns = vec![
            make_turn("t1", "bot-a", 1, BotGroupTurnState::Completed),
            turn_from(TurnOverrides {
                operation_id: "t2".into(),
                bot_id: "bot-b".into(),
                sequence: 2,
                group_id: "grp-1".into(),
                hop_count: 1,
                state: BotGroupTurnState::Running,
                created_at: 2100,
                updated_at: 2100,
            }),
        ];
        let rounds =
            group_messages_into_rounds(&[owner, a], &turns, Some(&sample_members()));
        assert_eq!(rounds.len(), 1);
        let summary: Vec<(&str, u8, BotGroupTurnState)> = rounds[0]
            .replies
            .iter()
            .map(|r| (r.bot_id.as_str(), r.hop_count, r.state))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("bot-a", 0, BotGroupTurnState::Completed),
                ("bot-b", 1, BotGroupTurnState::Running),
            ]
        );
    }

    #[test]
    fn group_messages_into_rounds_stitches_reverse_paginated_pages() {
        let mut m5 = make_message("m5", 5, BotGroupMessageAuthor::Bot, "Second round reply");
        m5.bot_id = Some("bot-a".into());
        m5.bot_name = Some("Alpha".into());
        let m4 = make_message("m4", 4, BotGroupMessageAuthor::Owner, "Second question");
        let mut m3 = make_message("m3", 3, BotGroupMessageAuthor::Bot, "First round reply B");
        m3.bot_id = Some("bot-b".into());
        m3.bot_name = Some("Code Reviewer".into());
        let page1 = vec![m5, m4, m3.clone()];

        let partial = group_messages_into_rounds(&page1, &[], None);
        assert_eq!(partial.len(), 2);
        assert!(partial[0].owner_message.is_none());
        assert_eq!(partial[0].replies[0].message.as_ref().unwrap().id, "m3");
        assert_eq!(partial[1].owner_message.as_ref().unwrap().id, "m4");
        assert_eq!(partial[1].replies[0].message.as_ref().unwrap().id, "m5");

        let mut m2 = make_message("m2", 2, BotGroupMessageAuthor::Bot, "First round reply A");
        m2.bot_id = Some("bot-a".into());
        m2.bot_name = Some("Alpha".into());
        let m1 = make_message("m1", 1, BotGroupMessageAuthor::Owner, "First question");
        let page2 = vec![m3, m2, m1];
        let merged = merge_group_messages(&page1, &page2);
        let seqs: Vec<u64> = merged.iter().map(|m| m.sequence).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4, 5]);

        let stitched = group_messages_into_rounds(&merged, &[], None);
        assert_eq!(stitched.len(), 2);
        assert_eq!(stitched[0].owner_message.as_ref().unwrap().id, "m1");
        let reply_ids: Vec<&str> = stitched[0]
            .replies
            .iter()
            .map(|r| r.message.as_ref().unwrap().id.as_str())
            .collect();
        assert_eq!(reply_ids, vec!["m2", "m3"]);
        assert_eq!(stitched[1].owner_message.as_ref().unwrap().id, "m4");
        assert_eq!(stitched[1].replies[0].message.as_ref().unwrap().id, "m5");
    }

    #[test]
    fn group_messages_into_rounds_preserves_system_notices_and_dedups_turns() {
        let messages = vec![
            make_message("m1", 1, BotGroupMessageAuthor::Owner, "Hello"),
            make_message("m2", 2, BotGroupMessageAuthor::System, "QA-Bot joined the group"),
            make_message("m3", 3, BotGroupMessageAuthor::Owner, "Next"),
        ];
        let turns = vec![
            make_turn("t1", "bot-a", 1, BotGroupTurnState::Queued),
            make_turn("t1", "bot-a", 1, BotGroupTurnState::Stopped),
        ];
        let rounds = group_messages_into_rounds(&messages, &turns, Some(&sample_members()));
        let kinds: Vec<(RoundKind, u64)> = rounds.iter().map(|r| (r.kind, r.sequence)).collect();
        assert_eq!(
            kinds,
            vec![
                (RoundKind::Round, 1),
                (RoundKind::System, 2),
                (RoundKind::Round, 3),
            ]
        );
        assert_eq!(rounds[0].replies.len(), 1);
        assert_eq!(rounds[0].replies[0].state, BotGroupTurnState::Stopped);
        assert_eq!(
            rounds[1].system_message.as_ref().unwrap().text,
            "QA-Bot joined the group"
        );
    }

    #[test]
    fn group_messages_into_rounds_keeps_turn_only_entries_visible() {
        let turns = vec![
            make_turn("t1", "bot-a", 10, BotGroupTurnState::Running),
            make_turn("t2", "bot-b", 10, BotGroupTurnState::Queued),
        ];
        let rounds = group_messages_into_rounds(&[], &turns, Some(&sample_members()));
        assert_eq!(rounds.len(), 1);
        assert!(rounds[0].owner_message.is_none());
        assert_eq!(rounds[0].sequence, 10);
        assert!(rounds[0].has_active_turns);
        assert_eq!(rounds[0].replies.len(), 2);
    }

    #[test]
    fn labels_return_expected_english_copy() {
        assert_eq!(format_reply_mode_label(BotGroupReplyMode::Bot), "Single bot");
        assert_eq!(format_reply_mode_label(BotGroupReplyMode::All), "All bots");
        assert_eq!(
            format_reply_mode_label(BotGroupReplyMode::Mentions),
            "Mentions only"
        );
        assert_eq!(reply_mode_short_label(BotGroupReplyMode::Bot), "Bot");
        assert_eq!(reply_mode_short_label(BotGroupReplyMode::All), "All");
        assert_eq!(reply_mode_short_label(BotGroupReplyMode::Mentions), "Mentions");
        assert_eq!(format_turn_state_label(BotGroupTurnState::Queued), "Queued");
        assert_eq!(
            format_turn_state_label(BotGroupTurnState::Running),
            "Replying…"
        );
        assert_eq!(
            format_turn_state_label(BotGroupTurnState::Completed),
            "Completed"
        );
        assert_eq!(
            format_turn_state_label(BotGroupTurnState::Stopped),
            "Stopped"
        );
        assert_eq!(format_turn_state_label(BotGroupTurnState::Failed), "Failed");
    }

    #[test]
    fn describe_group_activity_summarizes_running_queued_and_mixed() {
        let g = group(GroupOverrides {
            last_sequence: 1,
            ..Default::default()
        });
        let two_running = vec![
            make_turn("t1", "bot-a", 1, BotGroupTurnState::Running),
            make_turn("t2", "bot-b", 1, BotGroupTurnState::Running),
            turn_from(TurnOverrides {
                operation_id: "t-other".into(),
                bot_id: "bot-a".into(),
                sequence: 1,
                group_id: "grp-other".into(),
                hop_count: 0,
                state: BotGroupTurnState::Queued,
                created_at: 1000,
                updated_at: 1000,
            }),
        ];
        assert_eq!(describe_group_activity(&g, &two_running), "2 replying…");

        let mixed = vec![
            make_turn("t1", "bot-a", 1, BotGroupTurnState::Running),
            make_turn("t2", "bot-b", 1, BotGroupTurnState::Queued),
            make_turn("t3", "bot-c", 1, BotGroupTurnState::Queued),
        ];
        assert_eq!(
            describe_group_activity(&g, &mixed),
            "1 replying, 2 queued…"
        );

        let queued_only = vec![
            make_turn("t1", "bot-a", 1, BotGroupTurnState::Queued),
            make_turn("t2", "bot-b", 1, BotGroupTurnState::Queued),
        ];
        assert_eq!(describe_group_activity(&g, &queued_only), "2 queued…");
    }

    #[test]
    fn describe_group_activity_summarizes_stopped_failed_idle_and_empty() {
        let full_stopped = group(GroupOverrides {
            last_sequence: 4,
            stopped_through_sequence: 4,
            ..Default::default()
        });
        assert_eq!(describe_group_activity(&full_stopped, &[]), "Stopped");

        let single_stop = group(GroupOverrides {
            last_sequence: 4,
            stopped_through_sequence: 0,
            ..Default::default()
        });
        assert_eq!(
            describe_group_activity(
                &single_stop,
                &[make_turn("t1", "bot-a", 3, BotGroupTurnState::Stopped)]
            ),
            "Stopped"
        );
        assert_eq!(
            describe_group_activity(
                &single_stop,
                &[make_turn("t1", "bot-a", 3, BotGroupTurnState::Failed)]
            ),
            "Failed"
        );
        assert_eq!(
            describe_group_activity(
                &single_stop,
                &[
                    make_turn("t1", "bot-a", 3, BotGroupTurnState::Failed),
                    make_turn("t2", "bot-b", 3, BotGroupTurnState::Failed),
                ]
            ),
            "2 failed"
        );

        let resumed = group(GroupOverrides {
            last_sequence: 6,
            stopped_through_sequence: 2,
            ..Default::default()
        });
        assert_eq!(
            describe_group_activity(
                &resumed,
                &[
                    make_turn("t-old", "bot-a", 1, BotGroupTurnState::Stopped),
                    make_turn("t-new", "bot-a", 5, BotGroupTurnState::Completed),
                ]
            ),
            "Idle"
        );

        let empty = group(GroupOverrides {
            member_ids: Some(Vec::new()),
            ..Default::default()
        });
        assert_eq!(describe_group_activity(&empty, &[]), "No members");
    }

    #[test]
    fn artifact_helpers_sort_join_parent_validate_and_format() {
        let entry = |name: &str, is_dir: bool, size: u64| BotGroupArtifactEntry {
            name: name.to_string(),
            rel_path: name.to_string(),
            is_dir,
            size,
            modified_at: None,
        };
        let sorted = sort_group_artifact_entries(&[
            entry("zebra.md", false, 120),
            entry("reports", true, 0),
            entry("alpha.md", false, 64),
            entry("assets", true, 0),
        ]);
        let names: Vec<&str> = sorted.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["assets", "reports", "alpha.md", "zebra.md"]);

        assert_eq!(join_artifact_path("", "plan.md"), "plan.md");
        assert_eq!(join_artifact_path("notes/", "/plan.md"), "notes/plan.md");
        assert_eq!(parent_artifact_dir("notes/sub/plan.md"), "notes/sub");
        assert_eq!(parent_artifact_dir("plan.md"), "");

        assert_eq!(
            validate_group_artifact_rel_path("notes\\plan.md"),
            Ok("notes/plan.md".to_string())
        );
        for invalid in [
            "",
            "  ",
            "../secret.md",
            "notes/../up.md",
            "./dot.md",
            "/abs/path.md",
            "C:/drive/path.md",
            "CON.txt",
            "notes/aux.md",
            "bad:file.md",
            "trailing.",
            "notes/trailing /file.md",
            "a//b.md",
        ] {
            assert!(
                validate_group_artifact_rel_path(invalid).is_err(),
                "expected invalid path: {invalid:?}"
            );
        }

        assert_eq!(format_artifact_size(0), "0 B");
        assert_eq!(format_artifact_size(500), "500 B");
        assert_eq!(format_artifact_size(2048), "2.0 KB");
        assert_eq!(format_artifact_size(3 * 1024 * 1024), "3.0 MB");
    }

    #[test]
    fn draft_validation_helpers_enforce_name_members_message_and_md_cap() {
        assert_eq!(
            validate_group_name("  Release Crew  "),
            Ok("Release Crew".to_string())
        );
        assert_eq!(
            validate_group_name("   "),
            Err("Please enter a name for this group.".to_string())
        );
        assert_eq!(
            validate_new_group("Room", &[]),
            Err("Select at least one bot member.".to_string())
        );
        assert_eq!(
            validate_new_group(" Room ", &[" b1 ".into(), "b1".into(), "b2".into()]),
            Ok(("Room".to_string(), vec!["b1".to_string(), "b2".to_string()]))
        );
        assert_eq!(
            validate_group_message("  hello  "),
            Ok("hello".to_string())
        );
        assert!(validate_group_message("  ").is_err());
        assert!(validate_group_md("# Charter").is_ok());
        assert!(validate_group_md(&"x".repeat(MAX_GROUP_MD_BYTES + 1)).is_err());
        assert_eq!(make_client_message_id(1000, 7), "cmsg-1000-7");
    }
}

#[cfg(test)]
mod mention_parity_tests {
    use super::*;
    use mt_plugin_bots::types::BotStatus;

    fn members() -> Vec<MemberMeta> {
        vec![
            MemberMeta::new("b1", "Alpha", BotStatus::Active),
            MemberMeta::new("b2", "Code Reviewer", BotStatus::Active),
        ]
    }

    #[test]
    fn quoted_insertion_wraps_multiword_names_and_parses_back() {
        let res = insert_mention_quoted("Please ask @co about it", 11, 14, "Code Reviewer");
        assert_eq!(res.text, "Please ask @\"Code Reviewer\" about it");
        assert_eq!(res.cursor_pos, 28);
        assert_eq!(extract_mention_query(&res.text, res.cursor_pos), None);
        assert_eq!(parse_group_mentions(&res.text, &members()), vec!["b2".to_string()]);
    }

    #[test]
    fn quoted_insertion_keeps_single_word_unquoted_and_handles_end() {
        let res = insert_mention_quoted("hi @Al", 3, 6, "Alpha");
        assert_eq!(res.text, "hi @Alpha ");
        assert_eq!(res.cursor_pos, 10);
        let res = insert_mention_quoted("ping @\"Co\"", 5, 10, "Code Reviewer");
        assert_eq!(res.text, "ping @\"Code Reviewer\" ");
        assert_eq!(parse_group_mentions(&res.text, &members()), vec!["b2".to_string()]);
    }

    #[test]
    fn original_insert_mention_keeps_legacy_unquoted_shape() {
        let res = insert_mention("go @co", 3, 6, "Code Reviewer");
        assert_eq!(res.text, "go @Code Reviewer ");
        assert_eq!(parse_group_mentions(&res.text, &members()), vec!["b2".to_string()]);
    }
}
