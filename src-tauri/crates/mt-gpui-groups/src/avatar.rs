//! Bot avatar resolution for Groups, delegating shared mascot/avatar parsing
//! and resolution to [`mt_gpui_ui::avatar`] while keeping group-face stacking.

use mt_plugin_bots::types::BotRecord;
use mt_plugin_groups::groups::BotGroup;

pub use mt_gpui_ui::avatar::{
    avatar_face_text, bot_fallback_initials, hash_mascot_id, is_bot_mascot_id, mascot_avatar,
    parse_bot_avatar, pickable_mascot_ids, resolve_avatar as resolve_group_avatar,
    template_default_mascot, ParsedBotAvatar, ResolvedAvatar as ResolvedGroupAvatar,
    BOT_MASCOT_IDS, RETIRED_MASCOTS,
};

pub fn resolve_bot_avatar(bot: Option<&BotRecord>, id: &str, name: &str) -> ResolvedGroupAvatar {
    match bot {
        Some(bot) => {
            let template = bot
                .extra
                .get("templateId")
                .or_else(|| bot.extra.get("template_id"))
                .and_then(|v| v.as_str());
            resolve_group_avatar(
                Some(&bot.id),
                &bot.name,
                Some(&bot.avatar),
                template,
            )
        }
        None => resolve_group_avatar(Some(id), name, None, None),
    }
}

/// One face in the overlapping group sidebar avatar stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupFace {
    pub key: String,
    pub name: String,
    pub avatar: ResolvedGroupAvatar,
    /// Set on the last slot when the group has more than three members.
    pub more_count: Option<usize>,
}

/// Build up to three overlapping faces for a group row (same slot rules as the
/// old `botGroupFaces`: 1 member = solo, 2 = pair, 3 = trio, 4+ = trio with
/// `more` badge on the third slot).
pub fn group_faces(group: &BotGroup, bots: &[BotRecord]) -> Vec<GroupFace> {
    let members = &group.members;
    if members.is_empty() {
        return Vec::new();
    }
    let resolved: Vec<(String, String, ResolvedGroupAvatar)> = members
        .iter()
        .map(|member| {
            let bot = bots.iter().find(|b| b.id == member.bot_id);
            let name = bot
                .map(|b| b.name.clone())
                .unwrap_or_else(|| member.bot_id.clone());
            let avatar = resolve_bot_avatar(bot, &member.bot_id, &name);
            (member.bot_id.clone(), name, avatar)
        })
        .collect();
    let mut faces = Vec::new();
    if resolved.len() == 1 {
        let (id, name, avatar) = resolved[0].clone();
        faces.push(GroupFace {
            key: id,
            name,
            avatar,
            more_count: None,
        });
        return faces;
    }
    // Order matches old botGroupFaces: second placed first (back), then first.
    let order: Vec<usize> = if resolved.len() == 2 {
        vec![1, 0]
    } else if resolved.len() == 3 {
        vec![1, 0, 2]
    } else {
        vec![1, 0]
    };
    for idx in order {
        let (id, name, avatar) = resolved[idx].clone();
        faces.push(GroupFace {
            key: id,
            name,
            avatar,
            more_count: None,
        });
    }
    if resolved.len() > 3 {
        let key = "more".to_string();
        faces.push(GroupFace {
            key,
            name: String::new(),
            avatar: ResolvedGroupAvatar {
                kind: "initials",
                mascot_id: None,
                data_url: None,
                emoji: None,
                fallback: format!("+{}", resolved.len() - 2),
            },
            more_count: Some(resolved.len() - 2),
        });
    }
    faces
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_plugin_groups::groups::BotGroupReplyMode;

    fn bot(id: &str, name: &str, avatar: &str) -> BotRecord {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": name,
            "folder": id,
            "homePath": "C:/tmp",
            "avatar": avatar,
            "accentColor": "blue",
            "status": "active",
            "agent": "pi",
            "permission": "acceptEdits",
            "sessions": [],
            "linkedProjects": [],
            "createdAt": 1,
            "updatedAt": 1
        }))
        .unwrap()
    }

    fn group_with(ids: &[&str]) -> BotGroup {
        serde_json::from_value(serde_json::json!({
            "id": "g1",
            "name": "Group",
            "homePath": "C:/tmp",
            "replyMode": BotGroupReplyMode::Bot,
            "members": ids.iter().map(|id| serde_json::json!({ "botId": id, "sessionId": "s", "joinedAt": 1 })).collect::<Vec<_>>(),
            "allowPeerMentions": false,
            "lastSequence": 0,
            "stoppedThroughSequence": 0,
            "createdAt": 1,
            "updatedAt": 1
        }))
        .unwrap()
    }

    #[test]
    fn parse_avatar_recognizes_all_four_forms() {
        assert_eq!(
            parse_bot_avatar("mascot:E1"),
            Some(ParsedBotAvatar::Mascot("E1".into()))
        );
        assert_eq!(parse_bot_avatar("mascot:INVALID"), None);
        assert_eq!(
            parse_bot_avatar("data:image/png;base64,AAAA"),
            Some(ParsedBotAvatar::Upload("data:image/png;base64,AAAA".into()))
        );
        assert_eq!(
            parse_bot_avatar("🤖"),
            Some(ParsedBotAvatar::Emoji("🤖".into()))
        );
        assert_eq!(parse_bot_avatar("CR"), None);
        assert_eq!(
            parse_bot_avatar("text:ab"),
            Some(ParsedBotAvatar::Initials("AB".into()))
        );
        assert_eq!(parse_bot_avatar("  "), None);
    }

    #[test]
    fn resolve_avatar_prefers_explicit_then_template_then_seed() {
        let mascot = resolve_group_avatar(Some("b1"), "Reviewer", Some("mascot:E1"), None);
        assert_eq!(mascot.kind, "mascot");
        assert_eq!(mascot.mascot_id.as_deref(), Some("E1"));

        let uploaded = resolve_group_avatar(
            Some("b2"),
            "Helper",
            Some("data:image/png;base64,AAAA"),
            None,
        );
        assert_eq!(uploaded.kind, "upload");
        assert_eq!(uploaded.data_url.as_deref(), Some("data:image/png;base64,AAAA"));

        let emoji = resolve_group_avatar(Some("b3"), "Helper", Some("🚀"), None);
        assert_eq!(emoji.kind, "emoji");
        assert_eq!(emoji.emoji.as_deref(), Some("🚀"));

        let initials = resolve_group_avatar(Some("b4"), "Helper", Some("text:xy"), None);
        assert_eq!(initials.kind, "initials");
        assert_eq!(initials.fallback, "XY");

        let tmpl = resolve_group_avatar(Some("b5"), "Name", None, Some("release-shepherd"));
        assert_eq!(tmpl.kind, "mascot");
        assert_eq!(tmpl.mascot_id.as_deref(), Some("E1"));

        let seeded = resolve_group_avatar(Some("b6"), "Name", None, None);
        assert_eq!(seeded.kind, "mascot");
        assert!(seeded.mascot_id.is_some());
        assert_eq!(
            resolve_group_avatar(Some("b6"), "Name", None, None),
            seeded
        );
    }

    #[test]
    fn avatar_face_text_exposes_emoji_initials_mascot_and_upload() {
        assert_eq!(
            avatar_face_text(&resolve_group_avatar(None, "Alpha", Some("🤖"), None)),
            "🤖"
        );
        assert_eq!(
            avatar_face_text(&resolve_group_avatar(None, "Code Reviewer", Some("text:cr"), None)),
            "CR"
        );
        assert_eq!(
            avatar_face_text(&resolve_group_avatar(None, "Alpha", Some("mascot:B1"), None)),
            "B1"
        );
        assert_eq!(
            avatar_face_text(&resolve_group_avatar(
                None,
                "Alpha",
                Some("data:image/png;base64,AAAA"),
                None
            )),
            "IMG"
        );
        assert_eq!(bot_fallback_initials("Code Reviewer", None), "CR");
        assert_eq!(bot_fallback_initials("", None), "B");
    }

    #[test]
    fn group_faces_follow_old_slot_count_and_more_badge() {
        let bots = vec![
            bot("b1", "Alpha", "text:AL"),
            bot("b2", "Beta", "🤖"),
            bot("b3", "Gamma", "mascot:C1".replace("C1", "E1").as_str()),
            bot("b4", "Delta", "mascot:B1"),
        ];
        assert!(group_faces(&group_with(&[]), &bots).is_empty());

        let one = group_faces(&group_with(&["b1"]), &bots);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].key, "b1");
        assert_eq!(avatar_face_text(&one[0].avatar), "AL");

        let two = group_faces(&group_with(&["b1", "b2"]), &bots);
        assert_eq!(two.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(), vec!["b2", "b1"]);
        assert_eq!(avatar_face_text(&two[0].avatar), "🤖");

        let three = group_faces(&group_with(&["b1", "b2", "b3"]), &bots);
        assert_eq!(
            three.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(),
            vec!["b2", "b1", "b3"]
        );
        assert_eq!(avatar_face_text(&three[2].avatar), "E1");

        let four = group_faces(&group_with(&["b1", "b2", "b3", "b4"]), &bots);
        assert_eq!(four.len(), 3);
        assert_eq!(four[2].more_count, Some(2));
        assert_eq!(avatar_face_text(&four[2].avatar), "+2");
    }

    #[test]
    fn oracle_group_faces_five_members_overflow_more_three() {
        let bots = vec![
            bot("a", "A", "mascot:A1"),
            bot("b", "B", "mascot:B1"),
            bot("c", "C", "mascot:D1"),
            bot("d", "D", "mascot:E1"),
            bot("e", "E", "mascot:F1"),
        ];
        let five = group_faces(&group_with(&["a", "b", "c", "d", "e"]), &bots);
        assert_eq!(five.len(), 3);
        assert_eq!(five[2].more_count, Some(3));
        assert_eq!(avatar_face_text(&five[2].avatar), "+3");
    }

    #[test]
    fn group_faces_handle_unknown_member_bots_and_template_avatars() {
        let mut record = bot("b1", "Reviewer", "");
        record.avatar = String::new();
        record
            .extra
            .insert("templateId".into(), serde_json::json!("code-reviewer"));
        let bots = vec![record];
        let group = group_with(&["b1", "ghost"]);
        let faces = group_faces(&group, &bots);
        assert_eq!(faces.len(), 2);
        let known = faces.iter().find(|f| f.key == "b1").unwrap();
        assert_eq!(avatar_face_text(&known.avatar), "A1");
        let ghost = faces.iter().find(|f| f.key == "ghost").unwrap();
        assert_eq!(ghost.name, "ghost");
        assert!(!avatar_face_text(&ghost.avatar).is_empty());
    }
}
