//! Pure helper tests ported from `tests/test-chat-rpc.ts`.

use serde_json::json;

use crate::model::rpc::{
    align_fork_points, is_custom_choice, message_tps, resource_groups, ForkMessage,
};
use crate::model::types::ChatCommand;

#[test]
fn is_custom_choice_distinguishes_type_something_from_prose() {
    assert!(is_custom_choice("✎ Type something."));
    assert!(is_custom_choice("Type something"));
    assert!(!is_custom_choice(
        "keep the newest screenshot, fold the old ones into one line"
    ));
    assert!(!is_custom_choice("type something done"));
}

#[test]
fn resource_groups_from_commands_filters_builtins_and_groups_sources() {
    let groups = resource_groups(&[
        ChatCommand {
            name: "skill:agent-browser".into(),
            description: String::new(),
            source: "skill".into(),
            argument_hint: None,
        },
        ChatCommand {
            name: "skill:code-review".into(),
            description: String::new(),
            source: "skill".into(),
            argument_hint: None,
        },
        ChatCommand {
            name: "fix-tests".into(),
            description: String::new(),
            source: "prompt".into(),
            argument_hint: None,
        },
        ChatCommand {
            name: "goal".into(),
            description: String::new(),
            source: "extension".into(),
            argument_hint: None,
        },
        ChatCommand {
            name: "compact".into(),
            description: String::new(),
            source: "builtin".into(),
            argument_hint: None,
        },
        ChatCommand {
            name: "skill:agent-browser".into(),
            description: "a duplicate row".into(),
            source: "skill".into(),
            argument_hint: None,
        },
        ChatCommand {
            name: "skill:".into(),
            description: String::new(),
            source: "skill".into(),
            argument_hint: None,
        },
        ChatCommand {
            name: String::new(),
            description: String::new(),
            source: "skill".into(),
            argument_hint: None,
        },
    ]);
    let summary = groups
        .iter()
        .map(|g| format!("{}={}", g.title, g.names.join(",")))
        .collect::<Vec<_>>()
        .join("|");
    assert_eq!(
        summary,
        "Skill=agent-browser,code-review|Prompt=fix-tests|Extension command=goal"
    );

    // Shared name stays in each group it belongs to.
    let shared = resource_groups(&[
        ChatCommand {
            name: "skill:acp".into(),
            description: String::new(),
            source: "skill".into(),
            argument_hint: None,
        },
        ChatCommand {
            name: "acp".into(),
            description: String::new(),
            source: "extension".into(),
            argument_hint: None,
        },
    ]);
    assert_eq!(shared.len(), 2);
    assert_eq!(shared[0].title, "Skill");
    assert_eq!(shared[0].names, vec!["acp"]);
    assert_eq!(shared[1].title, "Extension command");
    assert_eq!(shared[1].names, vec!["acp"]);

    // Claude commands keep their own row and drop built-ins.
    let claude = resource_groups(&[
        ChatCommand {
            name: "commit".into(),
            description: String::new(),
            source: "skill".into(),
            argument_hint: None,
        },
        ChatCommand {
            name: "review".into(),
            description: String::new(),
            source: "command".into(),
            argument_hint: None,
        },
        ChatCommand {
            name: "model".into(),
            description: String::new(),
            source: "builtin".into(),
            argument_hint: None,
        },
    ]);
    assert_eq!(claude.len(), 2);
    assert_eq!(claude[1].title, "Command");
    assert_eq!(claude[1].names, vec!["review"]);

    assert!(resource_groups(&[]).is_empty());
    assert!(resource_groups(&[ChatCommand {
        name: "model".into(),
        description: String::new(),
        source: "builtin".into(),
        argument_hint: None,
    }])
    .is_empty());
}

#[test]
fn message_tps_computes_rate_and_rejects_short_zero_or_user_messages() {
    assert_eq!(
        message_tps(&json!({ "role": "assistant", "usage": { "output": 300 }, "durationMs": 1_000 })),
        Some(300.0)
    );
    assert_eq!(
        message_tps(&json!({ "role": "assistant", "usage": { "output": 300 } })),
        None
    );
    assert_eq!(
        message_tps(&json!({ "role": "assistant", "usage": { "output": 0 }, "durationMs": 1_000 })),
        None
    );
    assert_eq!(
        message_tps(&json!({ "role": "assistant", "usage": { "output": 10 }, "durationMs": 200 })),
        None
    );
    assert_eq!(
        message_tps(&json!({ "role": "user", "usage": { "output": 10 }, "durationMs": 1_000 })),
        None
    );
}

#[test]
fn align_fork_points_handles_repeats_image_only_expanded_off_branch_and_unsent() {
    let points = vec![
        ForkMessage {
            entry_id: "a".into(),
            text: "first".into(),
        },
        ForkMessage {
            entry_id: "b".into(),
            text: "second".into(),
        },
        ForkMessage {
            entry_id: "c".into(),
            text: "second".into(),
        },
    ];

    let plain = align_fork_points(&points, &[Some("first"), Some("second"), Some("second")]);
    let ids: Vec<&str> = plain
        .iter()
        .map(|o| o.as_ref().map(|m| m.entry_id.as_str()).unwrap_or(""))
        .collect();
    assert_eq!(ids, vec!["a", "b", "c"]);

    // Image-only row maps to None instead of stealing the next prompt.
    let image_only = align_fork_points(&points, &[Some("first"), Some(""), Some("second")]);
    assert!(image_only[1].is_none());
    assert_eq!(
        image_only[2].as_ref().map(|m| m.entry_id.as_str()),
        Some("b")
    );

    // Expanded `/skill:` prompt leaves None at its row without shifting later matches.
    let expanded = align_fork_points(&points, &[Some("first"), Some("/skill:review"), Some("second")]);
    assert!(expanded[1].is_none());
    assert_eq!(
        expanded[2].as_ref().map(|m| m.entry_id.as_str()),
        Some("b")
    );

    // Off-branch abandoned entry does not shift later prompts.
    let off_branch = align_fork_points(
        &[
            ForkMessage {
                entry_id: "old".into(),
                text: "dropped ask".into(),
            },
            ForkMessage {
                entry_id: "a".into(),
                text: "first".into(),
            },
            ForkMessage {
                entry_id: "b".into(),
                text: "second".into(),
            },
        ],
        &[Some("first"), Some("second")],
    );
    assert_eq!(
        off_branch[0].as_ref().map(|m| m.entry_id.as_str()),
        Some("a")
    );
    assert_eq!(
        off_branch[1].as_ref().map(|m| m.entry_id.as_str()),
        Some("b")
    );

    // Unsent prompt maps to None without shifting later prompts.
    let never_took = align_fork_points(&points, &[Some("first"), Some("not sent"), Some("second")]);
    assert!(never_took[1].is_none());
    assert_eq!(
        never_took[2].as_ref().map(|m| m.entry_id.as_str()),
        Some("b")
    );
}
