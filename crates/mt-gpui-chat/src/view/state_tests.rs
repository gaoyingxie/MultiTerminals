use super::*;
use crate::model::approval::{TuiPermissionMode, TuiPermissionOption, TuiPermissionPrompt};
use crate::model::types::SubagentRun;

fn prompt_arrow() -> TuiPermissionPrompt {
    TuiPermissionPrompt {
        title: "Permission required".into(),
        options: vec![
            TuiPermissionOption { label: "Yes".into(), index: 0, digit: None },
            TuiPermissionOption { label: "No".into(), index: 1, digit: None },
        ],
        selected: 1,
        mode: TuiPermissionMode::Arrow,
    }
}

fn prompt_digit() -> TuiPermissionPrompt {
    TuiPermissionPrompt {
        title: "Permission required".into(),
        options: vec![
            TuiPermissionOption { label: "Yes".into(), index: 0, digit: Some(1) },
            TuiPermissionOption {
                label: "Yes, and don't ask again".into(),
                index: 1,
                digit: Some(2),
            },
            TuiPermissionOption { label: "No".into(), index: 2, digit: Some(3) },
        ],
        selected: 0,
        mode: TuiPermissionMode::Digit,
    }
}

#[test]
fn role_and_status_labels() {
    assert_eq!(Role::User.label(), "You");
    assert_eq!(Role::Assistant.label(), "Assistant");
    assert!(Role::Assistant.is_markdown());
    assert!(!Role::User.is_markdown());
    assert!(Role::Tool.is_monospace());
    assert_eq!(MessageStatus::Streaming.label(), "streaming");
    assert_eq!(MessageStatus::Complete.label(), "");
}

#[test]
fn timestamp_formats_hh_mm_utc() {
    assert_eq!(format_timestamp(0), "00:00");
    assert_eq!(format_timestamp(1_795_568_400_000), "01:00");
    assert_eq!(format_timestamp(-60_000), "23:59");
    let message = ChatMessage::new(Role::User, "hi").with_timestamp_ms(3_660_000);
    assert_eq!(message.timestamp_label().as_deref(), Some("01:01"));
}

#[test]
fn assistant_footer_model_label_resolves_catalog_and_falls_back() {
    use crate::model::types::{ChatRowModel, ModelChoice};
    let catalog = vec![
        ModelChoice { provider: "claude".into(), id: "sonnet".into(), name: "Sonnet".into(), context_window: None, effort_levels: None },
        ModelChoice { provider: "custom".into(), id: "deepseek".into(), name: "DeepSeek Flash".into(), context_window: None, effort_levels: None },
    ];
    assert_eq!(ChatRowModel::new(Some("claude"), "sonnet").label(&catalog), "Sonnet");
    assert_eq!(ChatRowModel::new(Some("pi"), "deepseek").label(&catalog), "DeepSeek Flash");
    assert_eq!(ChatRowModel::new(Some("pi"), "retired").label(&catalog), "retired");
    assert_eq!(ChatRowModel::clean(Some("  "), "  "), None);
    assert_eq!(ChatRowModel::clean(Some(" claude "), " sonnet "), Some(ChatRowModel::new(Some("claude"), "sonnet")));
}

#[test]
fn footer_model_shows_on_assistant_replies_only_and_tracks_merged_chunks() {
    use crate::model::types::{ChatRowModel, ModelChoice};
    let catalog = vec![ModelChoice { provider: "codex".into(), id: "gpt-5".into(), name: "GPT-5".into(), context_window: None, effort_levels: Some(vec!["high".into()]) }];
    let messages = vec![
        ChatMessage::new(Role::User, "q").with_model(ChatRowModel::new(Some("codex"), "gpt-5")),
        ChatMessage::new(Role::Assistant, "a").with_model(ChatRowModel::new(Some("codex"), "gpt-5")),
        ChatMessage::new(Role::Assistant, "b"),
    ];
    let items = build_timeline(&messages);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].model_label(&catalog), None);
    assert_eq!(items[1].model_label(&catalog).as_deref(), Some("GPT-5"));
    assert_eq!(items[1].model.as_ref().map(|m| m.id.as_str()), Some("gpt-5"));
}

#[test]
fn timeline_groups_consecutive_assistant_chunks_only() {
    let messages = vec![
        ChatMessage::new(Role::User, "question").with_timestamp_ms(0),
        ChatMessage::new(Role::Assistant, "part one"),
        ChatMessage::new(Role::Assistant, "part two"),
        ChatMessage::new(Role::Tool, "tool output"),
        ChatMessage::new(Role::Assistant, "final"),
    ];
    let items = build_timeline(&messages);
    assert_eq!(items.len(), 4);
    assert_eq!(items[0].role, Role::User);
    assert_eq!(items[1].role, Role::Assistant);
    assert_eq!(items[1].indices, vec![1, 2]);
    assert_eq!(items[1].text, "part one\n\npart two");
    assert_eq!(items[2].role, Role::Tool);
    assert_eq!(items[3].text, "final");
}

#[test]
fn timeline_merges_timestamps_and_takes_last_status() {
    let messages = vec![
        ChatMessage::new(Role::Assistant, "a")
            .with_timestamp_ms(0)
            .with_status(MessageStatus::Streaming),
        ChatMessage::new(Role::Assistant, "b")
            .with_timestamp_ms(60_000)
            .with_status(MessageStatus::Complete),
    ];
    let items = build_timeline(&messages);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].timestamp_ms, Some(0));
    assert_eq!(items[0].status, MessageStatus::Complete);
    assert!(!items[0].is_streaming());
}

#[test]
fn empty_message_list_builds_empty_timeline() {
    assert!(build_timeline(&[]).is_empty());
    let metrics = TimelineMetrics::from_items(&[]);
    assert_eq!(metrics.total_height(), 0.0);
    assert_eq!(metrics.visible_range(0.0, 500.0, 2), 0..0);
}

#[test]
fn estimates_lines_and_code_padding() {
    assert_eq!(estimate_text_lines(""), 1);
    assert_eq!(estimate_text_lines("one line"), 1);
    assert_eq!(estimate_text_lines("a\nb\nc"), 3);
    assert_eq!(estimate_text_lines(&"x".repeat(161)), 3);
    let plain = TimelineItem {
        indices: vec![0],
        role: Role::Assistant,
        text: "hello".into(),
        timestamp_ms: None,
        status: MessageStatus::Complete,
        images: Vec::new(),
        tool: None,
        model: None,
    };
    let code = TimelineItem {
        text: "```rust\nfn a() {}\n```".into(),
        ..plain.clone()
    };
    assert!(estimate_item_height(&code) > estimate_item_height(&plain));
}

#[test]
fn visible_range_finds_window_and_overscan() {
    let items: Vec<TimelineItem> = (0..100)
        .map(|i| TimelineItem {
            indices: vec![i],
            role: Role::User,
            text: "x".into(),
            timestamp_ms: None,
            status: MessageStatus::Complete,
            images: Vec::new(),
            tool: None,
            model: None,
        })
        .collect();
    let metrics = TimelineMetrics::from_items(&items);
    let item_h = metrics.heights[0];
    let top = item_h * 10.0;
    let range = metrics.visible_range(top, item_h * 5.0, 0);
    assert_eq!(range, 10..15);
    let expanded = metrics.visible_range(top, item_h * 5.0, 2);
    assert_eq!(expanded, 8..17);
    // Past the end clamps to the item count.
    let tail = metrics.visible_range(item_h * 99.0, item_h * 0.5, 3);
    assert!(tail.end <= 100);
    assert_eq!(tail.end, 100);
}

#[test]
fn visible_range_scrolls_into_middle_and_handles_tiny_viewport() {
    let items: Vec<TimelineItem> = (0..5)
        .map(|i| TimelineItem {
            indices: vec![i],
            role: Role::Assistant,
            text: format!("line {i}"),
            timestamp_ms: None,
            status: MessageStatus::Complete,
            images: Vec::new(),
            tool: None,
            model: None,
        })
        .collect();
    let metrics = TimelineMetrics::from_items(&items);
    assert_eq!(metrics.visible_range(0.0, 0.0, 0), 0..0);
    let first = metrics.offsets[1];
    assert_eq!(metrics.visible_range(first + 0.5, 1.0, 0), 1..2);
    assert_eq!(metrics.offset_of(2), Some(metrics.offsets[2]));
    assert_eq!(metrics.offset_of(99), None);
}

#[test]
fn send_requires_non_empty_draft_when_idle() {
    let mut state = ChatState::new();
    assert!(!state.can_send());
    assert_eq!(state.send(), None);
    state.set_composer_text("   \n  ");
    assert!(!state.can_send());
    assert_eq!(state.send(), None);
    state.set_composer_text("  hello world  ");
    assert!(state.can_send());
    assert_eq!(state.send().as_deref(), Some("hello world"));
    assert_eq!(state.composer(), "");
    assert!(!state.can_send());
}

#[test]
fn busy_allows_sending_into_queue() {
    let mut state = ChatState::new();
    state.set_composer_text("queued text");
    state.set_busy(true);
    assert!(state.is_busy());
    assert!(state.can_send(), "busy turns still accept a queued send");
    assert_eq!(state.send().as_deref(), Some("queued text"));
    assert_eq!(state.composer(), "");
    state.set_composer_text("queued submission");
    assert!(state.take_submission().is_some(), "busy turns accept submissions too");
}

#[test]
fn push_text_creates_assistant_row_then_appends() {
    let mut state = ChatState::new();
    let index = state.push_text("Hel");
    assert_eq!(index, 0);
    assert_eq!(state.messages().len(), 1);
    assert_eq!(state.messages()[0].role, Role::Assistant);
    assert_eq!(state.messages()[0].status, MessageStatus::Streaming);
    assert!(state.timeline()[0].is_streaming());

    let index = state.push_text("lo");
    assert_eq!(index, 0);
    assert_eq!(state.messages()[0].text, "Hello");
    assert_eq!(state.timeline().len(), 1);

    state.set_messages(vec![ChatMessage::new(Role::User, "next")]);
    let index = state.push_text("answer");
    assert_eq!(index, 1);
    assert_eq!(state.messages().len(), 2);
    assert_eq!(state.timeline().len(), 2);
}

#[test]
fn set_messages_rebuilds_timeline_and_metrics() {
    let mut state = ChatState::new();
    state.push_text("old");
    state.set_messages(vec![
        ChatMessage::new(Role::User, "hello"),
        ChatMessage::new(Role::Assistant, "world"),
    ]);
    assert_eq!(state.timeline().len(), 2);
    assert_eq!(state.metrics().heights.len(), 2);
    assert!(state.metrics().total_height() > 0.0);
}

#[test]
fn approval_choice_uses_model_option_keys_and_clears_prompt() {
    let mut state = ChatState::new();
    assert_eq!(state.choose_approval(0), None);
    state.set_approval(Some(prompt_arrow()));
    assert!(state.approval().is_some());
    let action = state.choose_approval(1).unwrap();
    assert_eq!(
        action,
        ApprovalAction::Choose {
            index: 1,
            keys: String::new()
        }
    );
    assert!(state.approval().is_none());
}

#[test]
fn approval_digit_prompt_emits_digit_key() {
    let mut state = ChatState::new();
    state.set_approval(Some(prompt_digit()));
    let action = state.choose_approval(2).unwrap();
    assert_eq!(
        action,
        ApprovalAction::Choose {
            index: 2,
            keys: "3".to_string()
        }
    );
}

#[test]
fn approval_invalid_index_keeps_prompt() {
    let mut state = ChatState::new();
    state.set_approval(Some(prompt_arrow()));
    assert_eq!(state.choose_approval(9), None);
    assert!(state.approval().is_some());
}

#[test]
fn approval_custom_text_path_trims_and_ignores_empty() {
    let mut state = ChatState::new();
    assert_eq!(state.submit_approval_custom(), None);
    state.set_approval(Some(prompt_arrow()));
    state.set_approval_custom_text("   ");
    assert_eq!(state.submit_approval_custom(), None);
    assert!(state.approval().is_some());
    state.set_approval_custom_text("  use pnpm instead ");
    assert_eq!(
        state.submit_approval_custom(),
        Some(ApprovalAction::Custom("use pnpm instead".into()))
    );
    assert!(state.approval().is_none());
    assert_eq!(state.approval_custom(), "");
}

#[test]
fn approval_cancel_and_prompt_replacement() {
    let mut state = ChatState::new();
    assert_eq!(state.cancel_approval(), None);
    state.set_approval(Some(prompt_arrow()));
    state.set_approval_custom_text("draft");
    state.set_approval(Some(prompt_digit()));
    assert_eq!(state.approval_custom(), "");
    assert_eq!(state.approval().unwrap().mode, TuiPermissionMode::Digit);
    assert_eq!(state.cancel_approval(), Some(ApprovalAction::Cancel));
    assert!(state.approval().is_none());
}

const PNG_BYTES: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];

#[test]
fn attaches_images_from_bytes_and_removes_them() {
    let mut state = ChatState::new();
    state.attach_image_bytes("a.png", Some("image/png"), PNG_BYTES).unwrap();
    state.attach_image_path("C:\\shots\\b.png", PNG_BYTES).unwrap();
    assert_eq!(state.image_count(), 2);
    assert_eq!(state.image_bytes(), PNG_BYTES.len() * 2);
    assert_eq!(state.images()[1].name, "b.png");
    let removed = state.remove_image(0).unwrap();
    assert_eq!(removed.name, "a.png");
    assert_eq!(state.image_count(), 1);
    assert_eq!(state.remove_image(9), None);
    state.clear_images();
    assert!(state.images().is_empty());
}

#[test]
fn rejected_image_keeps_state_untouched_and_returns_message() {
    let mut state = ChatState::new();
    let error = state
        .attach_image_bytes("notes.txt", None, b"plain text")
        .unwrap_err();
    assert_eq!(error.message(), "Only PNG / JPEG / GIF / WebP images are supported.");
    assert_eq!(state.image_count(), 0);
    assert!(!state.can_send());
    state.set_notice(error.message());
    assert_eq!(state.notice(), Some(error.message()));
    state.clear_notice();
    assert_eq!(state.notice(), None);
}

#[test]
fn image_count_limit_matches_ts_twenty() {
    let mut state = ChatState::new();
    for index in 0..attachment::MAX_IMAGE_COUNT {
        state
            .attach_image_bytes(format!("{index}.png"), None, PNG_BYTES)
            .unwrap();
    }
    let error = state.attach_image_bytes("extra.png", None, PNG_BYTES).unwrap_err();
    assert_eq!(error.message(), "At most 20 images per message.");
    assert_eq!(state.image_count(), attachment::MAX_IMAGE_COUNT);
}

#[test]
fn image_total_size_limit_is_enforced() {
    let mut state = ChatState::new();
    let mut big = vec![0u8; attachment::MAX_IMAGE_BYTES];
    big[..PNG_BYTES.len()].copy_from_slice(PNG_BYTES);
    state.attach_image_bytes("big.png", None, &big).unwrap();
    let error = state.attach_image_bytes("one.png", None, PNG_BYTES).unwrap_err();
    assert_eq!(error.message(), "Total image size cannot exceed 20 MB.");
    assert_eq!(state.image_count(), 1);
}

#[test]
fn image_only_draft_can_send_with_images_event() {
    let mut state = ChatState::new();
    state.attach_image_bytes("shot.png", None, PNG_BYTES).unwrap();
    assert!(state.can_send());
    let event = state.submit_event().unwrap();
    let ChatViewEvent::SendWithImages { text, images } = event else {
        panic!("expected SendWithImages");
    };
    assert_eq!(text, "");
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].mime_type, "image/png");
    assert_eq!(images[0].data, attachment::encode_base64(PNG_BYTES));
    assert_eq!(state.composer(), "");
    assert_eq!(state.image_count(), 0);
}

#[test]
fn text_with_images_trims_text_and_emits_combined_event() {
    let mut state = ChatState::new();
    state.set_composer_text("  describe this  ");
    state.attach_image_bytes("shot.png", None, PNG_BYTES).unwrap();
    let submission = state.take_submission().unwrap();
    assert_eq!(submission.text, "describe this");
    assert_eq!(submission.images.len(), 1);
    assert!(matches!(
        submission.into_event(),
        ChatViewEvent::SendWithImages { ref text, .. } if text == "describe this"
    ));
}

#[test]
fn text_only_submission_keeps_original_send_event() {
    let mut state = ChatState::new();
    state.set_composer_text("  hello  ");
    let event = state.submit_event().unwrap();
    assert_eq!(event, ChatViewEvent::Send("hello".into()));
}

#[test]
fn busy_allows_image_submission_for_queueing() {
    let mut state = ChatState::new();
    state.set_composer_text("wait");
    state.attach_image_bytes("shot.png", None, PNG_BYTES).unwrap();
    state.set_busy(true);
    assert!(state.can_send());
    let submission = state.take_submission().expect("busy drafts queue");
    assert_eq!(submission.text, "wait");
    assert_eq!(submission.images.len(), 1);
    assert_eq!(state.image_count(), 0);
    assert_eq!(state.composer(), "");
}

#[test]
fn send_text_only_clears_staged_images_and_notice() {
    let mut state = ChatState::new();
    state.set_composer_text("hello");
    state.attach_image_bytes("shot.png", None, PNG_BYTES).unwrap();
    state.set_notice("note");
    assert_eq!(state.send().as_deref(), Some("hello"));
    assert_eq!(state.image_count(), 0);
    assert_eq!(state.notice(), None);
}

#[test]
fn timeline_user_row_keeps_images_labels_and_height() {
    let image = ChatImage::new("aGk=", "image/png");
    let messages = vec![
        ChatMessage::new(Role::User, "look").with_image(image.clone()),
        ChatMessage::new(Role::Assistant, "ok"),
    ];
    let mut state = ChatState::new();
    state.set_messages(messages);
    let items = state.timeline();
    assert_eq!(items.len(), 2);
    assert!(items[0].has_images());
    assert_eq!(items[0].image_count(), 1);
    assert_eq!(items[0].images_label().as_deref(), Some("1 image"));
    assert_eq!(items[0].image_labels(), vec!["image (image/png)".to_string()]);
    assert_eq!(items[0].images, vec![image]);
    assert!(!items[1].has_images());
    assert_eq!(items[1].images_label(), None);
    let mut with_two = items[0].clone();
    with_two.images.push(ChatImage::new("aGk=", "image/jpeg"));
    assert_eq!(with_two.images_label().as_deref(), Some("2 images"));
    assert!(estimate_item_height(&with_two) > estimate_item_height(&items[0]));
    assert!(estimate_item_height(&items[0]) > estimate_item_height(&items[1]));
}

#[test]
fn assistant_chunks_merge_images_and_user_rows_do_not_merge() {
    let image = ChatImage::new("aGk=", "image/png");
    let messages = vec![
        ChatMessage::new(Role::User, "one").with_image(image.clone()),
        ChatMessage::new(Role::User, "two"),
        ChatMessage::new(Role::Assistant, "a").with_image(image.clone()),
        ChatMessage::new(Role::Assistant, "b").with_image(image),
    ];
    let items = build_timeline(&messages);
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].images.len(), 1);
    assert!(items[1].images.is_empty());
    assert_eq!(items[2].indices, vec![2, 3]);
    assert_eq!(items[2].images.len(), 2);
}

#[test]
fn chat_image_serializes_in_ts_wire_shape_and_data_url() {
    let image = ChatImage::new("aGk=", "image/png");
    let value = serde_json::to_value(&image).unwrap();
    assert_eq!(
        value,
        serde_json::json!({"type": "image", "data": "aGk=", "mimeType": "image/png"})
    );
    assert_eq!(image.data_url(), "data:image/png;base64,aGk=");
    assert_eq!(image.label(), "image (image/png)");
    assert!(ChatMessage::new(Role::User, "x").with_image(image).has_images());
}
#[test]
fn subagent_sheet_targets_messages_and_background_rosters() {
    let mut state = ChatState::new();
    let mut message = ChatMessage::new(Role::Tool, "Tool: agent")
        .with_subagent(SubagentRun::new("Explore", "find files", SubagentStatus::Running));
    message.subagent.as_mut().unwrap().set_reply("partial", false);
    state.set_messages(vec![message]);
    assert!(!state.open_subagent_message(1));
    assert!(state.open_subagent_message(0));
    assert_eq!(state.subagent_sheet(), Some(&SubagentTarget::Message(0)));
    let detail = state.subagent_detail().unwrap();
    assert_eq!(detail.label, "Explore");
    assert_eq!(detail.prompt, "find files");
    assert_eq!(detail.reply, "partial");
    assert!(!detail.background);
    assert!(detail.is_running());

    state.set_background_tasks(vec![ChatBackgroundTask {
        id: "b1".into(),
        description: "Run the build".into(),
        kind: "local_bash".into(),
        model: None,
        started_at: 12.0,
    }]);
    assert!(state.open_background_subagent("b1"));
    let detail = state.subagent_detail().unwrap();
    assert!(detail.background);
    assert_eq!(detail.id.as_deref(), Some("b1"));
    assert_eq!(detail.label, "Run the build");
    assert_eq!(detail.started_at, Some(12.0));
    assert!(detail.is_running());

    state.set_background_tasks(Vec::new());
    assert!(state.subagent_sheet().is_none());
    assert!(state.subagent_detail().is_none());
}

#[test]
fn subagent_message_builder_and_timeline_do_not_merge_tool_rows() {
    let subagent = SubagentRun::new("Plan", "draft a plan", SubagentStatus::Done);
    let message = ChatMessage::new(Role::Tool, "Tool: Task").with_subagent(subagent.clone());
    assert!(message.has_subagent());
    assert_eq!(message.subagent, Some(subagent));
    let items = build_timeline(&[message, ChatMessage::new(Role::Tool, "Tool: bash")]);
    assert_eq!(items.len(), 2);
}


#[test]
fn view_find_searches_decoded_user_text_and_navigates() {
    let mut state = ChatState::new();
    let reference = crate::model::reply::make_reply_ref(
        crate::model::reply::ChatReplyRole::User,
        "quoted words",
        None,
    )
    .unwrap();
    let wire = crate::model::reply::with_reply("visible needle", Some(&reference));
    state.set_messages(vec![
        ChatMessage::new(Role::User, wire),
        ChatMessage::new(Role::Assistant, "another needle here"),
    ]);
    state.open_find();
    state.set_find_query("needle");
    assert_eq!(state.find().count_label(), "1 / 2");
    assert_eq!(state.find().current_row(), Some(0));
    assert_eq!(state.step_find(1), Some(1));
    assert_eq!(state.find().count_label(), "2 / 2");
    let segments = state.find_segments(1).unwrap();
    assert!(segments.iter().any(|s| s.matched && s.active));
    state.set_find_query("quoted words");
    assert_eq!(state.find().count_label(), "0 / 0");
    state.close_find();
    assert!(!state.find().is_open());
}

#[test]
fn view_find_case_toggle_recomputes_matches() {
    let mut state = ChatState::new();
    state.set_messages(vec![
        ChatMessage::new(Role::User, "Needle in a haystack"),
        ChatMessage::new(Role::Assistant, "another needle here"),
    ]);
    state.open_find();
    state.set_find_query("Needle");
    assert_eq!(state.find().count_label(), "1 / 2");
    state.set_find_case_sensitive(true);
    assert!(state.find().is_case_sensitive());
    assert_eq!(state.find().count_label(), "1 / 1");
    assert_eq!(state.find().current_row(), Some(0));
    state.set_find_case_sensitive(false);
    assert_eq!(state.find().count_label(), "1 / 2");
}

#[test]
fn view_reply_target_wraps_submission_and_clears() {
    let mut state = ChatState::new();
    state.set_messages(vec![ChatMessage::new(Role::Assistant, "the answer")]);
    assert!(state.reply_to_message(0));
    let target = state.reply_target().cloned().unwrap();
    assert_eq!(target.text, "the answer");
    state.set_composer_text("follow up");
    let submission = state.take_submission().unwrap();
    assert!(submission.text.starts_with("<mt-reply "));
    assert!(submission.text.ends_with("follow up"));
    let decoded = crate::model::reply::decode_reply(&submission.text);
    assert_eq!(decoded.reply, Some(target));
    assert_eq!(decoded.text, "follow up");
    assert!(state.reply_target().is_none());
}

#[test]
fn view_quote_adds_pending_cards_without_touching_composer() {
    let mut state = ChatState::new();
    state.set_messages(vec![
        ChatMessage::new(Role::Assistant, "line one\nline two").with_timestamp_ms(1_795_568_400_000),
        ChatMessage::new(Role::User, "question words"),
    ]);
    state.set_composer_text("please explain");
    let first = state.quote_message(0).unwrap();
    assert_eq!(first.id, 1);
    assert_eq!(first.text, "line one\nline two");
    assert!(first.source.starts_with("Assistant reply · "));
    assert_eq!(state.composer(), "please explain");
    let second = state.quote_message(1).unwrap();
    assert_eq!(second.source, "Your message");
    assert_eq!(second.text, "question words");
    assert_eq!(state.pending_quotes().len(), 2);
    assert_ne!(first.id, second.id);
    let draft = state.draft_storage_text();
    assert!(draft.contains("> line one\n> line two\n\n— Assistant reply · "));
    assert!(draft.ends_with("please explain"));
    assert!(state.remove_pending_quote(first.id));
    assert_eq!(state.pending_quotes().len(), 1);
    assert_eq!(state.pending_quotes()[0].id, second.id);
    assert!(!state.remove_pending_quote(999));
    state.set_messages(vec![]);
    assert!(state.quote_message(0).is_none());
}

#[test]
fn view_pending_quotes_compose_on_send_and_clear() {
    let mut state = ChatState::new();
    state.set_messages(vec![ChatMessage::new(Role::Assistant, "quoted answer")]);
    state.quote_message(0).unwrap();
    state.set_composer_text("follow up");
    let submission = state.take_submission().unwrap();
    let (body, quotes) = crate::model::quote::parse_quotes(&submission.text);
    assert_eq!(body, "follow up");
    assert_eq!(quotes.len(), 1);
    assert_eq!(quotes[0].text, "quoted answer");
    assert_eq!(quotes[0].source, "Assistant reply");
    assert!(state.pending_quotes().is_empty());
    assert_eq!(state.composer(), "");

    state.quote_message(0).unwrap();
    assert!(state.can_send());
    let only = state.take_submission().unwrap();
    let (body, quotes) = crate::model::quote::parse_quotes(&only.text);
    assert!(body.is_empty());
    assert_eq!(quotes.len(), 1);
}

#[test]
fn view_draft_round_trip_restores_pending_quotes() {
    let mut state = ChatState::new();
    state.set_messages(vec![
        ChatMessage::new(Role::Assistant, "answer one").with_timestamp_ms(1_795_568_400_000),
        ChatMessage::new(Role::User, "answer two"),
    ]);
    state.quote_message(0).unwrap();
    state.quote_message(1).unwrap();
    state.set_composer_text("my reply");
    let stored = state.draft_storage_text();
    let mut restored = ChatState::new();
    assert_eq!(restored.load_draft(&stored), "my reply");
    assert_eq!(restored.composer(), "my reply");
    assert_eq!(restored.pending_quotes().len(), 2);
    assert_eq!(restored.pending_quotes()[0].text, "answer one");
    assert_eq!(restored.pending_quotes()[1].text, "answer two");
    assert_eq!(restored.draft_storage_text(), stored);
}

#[test]
fn view_completion_accepts_slash_and_file_tokens() {
    let mut state = ChatState::new();
    let commands = vec![crate::model::types::ChatCommand {
        name: "compact".into(),
        description: "Compact context".into(),
        source: "builtin".into(),
        argument_hint: Some("[instructions]".into()),
    }];
    let files = vec!["src/main.rs".to_string()];
    state.set_composer_text("/co");
    let update = state.refresh_completion("/co", 3, Some(&files), Some(&commands), true);
    assert!(matches!(update, crate::model::session::CompletionUpdate::Show(_)));
    assert!(state.completion().is_some());
    let (accepted, caret) = state.accept_completion().unwrap();
    assert_eq!(accepted, "/compact ");
    assert_eq!(caret, accepted.len());
    assert!(state.completion().is_none());

    state.set_composer_text("see @src");
    let update = state.refresh_completion("see @src", 8, Some(&files), Some(&commands), true);
    assert!(matches!(update, crate::model::session::CompletionUpdate::Show(_)));
    state.move_completion(1);
    let (accepted, caret) = state.accept_completion().unwrap();
    assert_eq!(accepted, "see @src/main.rs ");
    assert_eq!(caret, accepted.len());

    state.set_composer_text("see @src");
    let update = state.refresh_completion("see @src", 8, None, Some(&commands), true);
    assert_eq!(update, crate::model::session::CompletionUpdate::NeedFiles);
    assert!(state.completion().is_none());
}

#[test]
fn view_history_recalls_visible_prompts_and_skill_insert() {
    let mut state = ChatState::new();
    state.set_messages(vec![
        ChatMessage::new(Role::User, "first"),
        ChatMessage::new(Role::Assistant, "answer"),
    ]);
    assert_eq!(state.recall_history(-1).as_deref(), Some("first"));
    assert_eq!(state.composer(), "first");
    assert_eq!(state.recall_history(1).as_deref(), Some(""));
    assert_eq!(state.composer(), "");
    assert_eq!(state.insert_skill_command("/deploy "), "/deploy ");
    state.set_composer_text("run");
    assert_eq!(state.insert_skill_command("/deploy "), "run /deploy ");
}

#[test]
fn view_context_meter_and_bars_state() {
    let mut state = ChatState::new();
    assert!(state.context_meter().is_none());
    state.set_context_meter(12_300, 200_000, 6, false, None);
    let estimated = state.context_meter().unwrap();
    assert_eq!((estimated.tokens, estimated.window, estimated.percent, estimated.measured), (12_300, 200_000, 6, false));
    let popover = estimated.popover(None);
    assert_eq!(popover.percent_label, "6%");
    assert!(!popover.percent_label.contains("left"));
    assert_eq!(popover.used_label, "12,300 used");
    assert_eq!(popover.max_label, "Max 200,000");
    assert_eq!((popover.output_speed_label, popover.cache_hit_label), (None, None));
    state.set_context_meter(150_000, 200_000, 75, true, Some(83.3));
    assert_eq!(state.context_meter().map(|m| m.percent), Some(75));
    assert!(!state.set_context_meter(150_000, 200_000, 75, true, Some(83.3)));
    assert!(state.tps().is_none());
    state.set_tps(Some(24.55));
    assert_eq!(state.tps(), Some(24.55));
    state.set_tps(Some(f64::NAN));
    assert_eq!(state.tps(), Some(24.55));
    assert!(!state.following_terminal());
    state.set_following_terminal(true);
    assert!(state.following_terminal());
    state.set_connection_closed(true);
    assert!(state.connection_closed());
    state.set_following_terminal(true);
    assert!(!state.connection_closed());
    assert!(state.is_pinned_to_bottom());
    state.set_pinned_to_bottom(false);
    state.note_new_message();
    state.note_new_message();
    assert_eq!(state.new_messages(), 2);
    state.back_to_bottom();
    assert!(state.is_pinned_to_bottom());
    assert_eq!(state.new_messages(), 0);
    state.set_jump_target(Some(3));
    assert_eq!(state.jump_target(), Some(3));
}

#[test]
fn view_code_wrap_and_visual_source_toggle() {
    let mut state = ChatState::new();
    assert!(state.code_wrap());
    state.toggle_code_wrap();
    assert!(!state.code_wrap());
    state.toggle_code_wrap();
    assert!(state.code_wrap());
    assert!(!state.show_visual_source());
    state.toggle_visual_source();
    assert!(state.show_visual_source());
}

#[test]
fn view_selection_quote_chip_adds_pending_card() {
    let mut state = ChatState::new();
    state.set_composer_text("explain this");
    state.set_selection_quote(Some("   ".into()));
    assert!(state.selection_quote().is_none());
    state.set_selection_quote(Some("picked words".into()));
    assert_eq!(state.selection_quote(), Some("picked words"));
    let quote = state.commit_selection_quote("Terminal").unwrap();
    assert_eq!(quote.source, "Terminal");
    assert_eq!(quote.text, "picked words");
    assert_eq!(state.composer(), "explain this");
    assert_eq!(state.pending_quotes().len(), 1);
    assert!(state.selection_quote().is_none());
    assert!(state.commit_selection_quote("Terminal").is_none());
    assert!(state.quote_selection("   ", "Terminal").is_none());
}

#[test]
fn view_selection_quote_recorded_source_is_used_by_chip() {
    let mut state = ChatState::new();
    state.set_composer_text("base");
    let source = QuoteSource::new("Assistant reply", Some(1_700_000_000_000));
    state.set_selection_quote_with_source(Some("picked words".into()), Some(source));
    assert_eq!(state.selection_quote(), Some("picked words"));
    let quote = state.commit_selection_quote_recorded().unwrap();
    assert_eq!(quote.text, "picked words");
    assert!(quote.source.starts_with("Assistant reply · "));
    assert_eq!(state.composer(), "base");
    assert_eq!(state.pending_quotes().len(), 1);
    assert!(state.selection_quote().is_none());
    assert!(state.selection_quote_source().is_none());
    assert!(state.commit_selection_quote_recorded().is_none());

    state.set_selection_quote_with_source(Some("   ".into()), None);
    assert!(state.selection_quote().is_none());
    assert!(state.selection_quote_source().is_none());
}

#[test]
fn view_find_row_matches_marks_rows_while_find_is_open() {
    let mut state = ChatState::new();
    state.set_messages(vec![
        ChatMessage::new(Role::Assistant, "**bold** needle"),
        ChatMessage::new(Role::User, "nothing here"),
    ]);
    assert!(!state.find_row_has_match(0));
    state.open_find();
    state.set_find_query("needle");
    assert!(state.find_row_has_match(0));
    assert!(!state.find_row_has_match(1));
    state.close_find();
    assert!(!state.find_row_has_match(0));
}

fn tool_message(id: &str, name: &str, running: bool) -> ChatMessage {
    let mut tool = ChatToolState::new(id, name);
    tool.running = running;
    if !running {
        tool.output = "done".into();
    }
    ChatMessage::new(Role::Tool, format!("Tool: {name}")).with_tool(tool)
}

#[test]
fn display_rows_group_tool_runs_with_intervening_reasoning() {
    let mut state = ChatState::new();
    state.set_messages(vec![
        ChatMessage::new(Role::User, "do work"),
        tool_message("t1", "Bash", false),
        ChatMessage::new(Role::Reasoning, "thinking between calls"),
        tool_message("t2", "Read", false),
        ChatMessage::new(Role::Assistant, "finished"),
    ]);
    state.set_busy(true);
    assert_eq!(state.display_rows().len(), 3, "user, run, answer");
    match &state.display_rows()[1] {
        DisplayRow::ToolRun { id, item_indices } => {
            assert_eq!(id, "run:t1");
            assert_eq!(item_indices.len(), 3, "two tools plus reasoning between");
            assert!(!state.is_tool_run_open(id));
            assert!(state.display_rows().iter().all(|row| !matches!(row, DisplayRow::Item { item_index: 2 })));
        }
        other => panic!("expected tool run, got {other:?}"),
    }
    state.toggle_tool_run("run:t1");
    assert!(state.is_tool_run_open("run:t1"));
    state.toggle_tool_run("run:t1");
    assert!(!state.is_tool_run_open("run:t1"));
}

#[test]
fn completed_turn_collapses_working_rows_and_user_fold_hides_turn() {
    let mut state = ChatState::new();
    state.set_messages(vec![
        ChatMessage::new(Role::User, "do work"),
        tool_message("t1", "Bash", false),
        ChatMessage::new(Role::Reasoning, "private thinking"),
        ChatMessage::new(Role::Assistant, "finished"),
    ]);
    state.set_busy(false);
    // Finished turn keeps the prompt and answer; reasoning/tool collapse away.
    assert_eq!(state.display_rows().len(), 2);
    // Expanding the turn shows the working rows again (folded into one run).
    state.toggle_turn_fold(0);
    state.toggle_turn_fold(0);
    assert!(state.is_turn_opened(0));
    // A single tool call keeps its own row alongside the reasoning/answer.
    assert_eq!(state.display_rows().len(), 4);
    // The user fold hides everything after the prompt.
    state.toggle_turn_fold(0);
    assert!(state.is_turn_folded(0));
    assert_eq!(state.display_rows().len(), 1);
    state.toggle_turn_fold(0);
    assert!(!state.is_turn_folded(0));
}

#[test]
fn working_turn_reasoning_opens_until_answer_arrives() {
    let mut state = ChatState::new();
    state.set_messages(vec![
        ChatMessage::new(Role::User, "question"),
        ChatMessage::new(Role::Reasoning, "thinking"),
    ]);
    state.set_busy(true);
    assert!(state.reasoning_open(1));
    state.toggle_reasoning(1);
    assert!(!state.reasoning_open(1));
    state.toggle_reasoning(1);
    assert!(state.reasoning_open(1));
    // Adding an answer flips the default closed for the completed turn.
    state.set_messages(vec![
        ChatMessage::new(Role::User, "question"),
        ChatMessage::new(Role::Reasoning, "thinking"),
        ChatMessage::new(Role::Assistant, "answer"),
    ]);
    state.set_busy(false);
    // override from earlier stays in place; a fresh state defaults closed.
    let mut fresh = ChatState::new();
    fresh.set_messages(vec![
        ChatMessage::new(Role::User, "question"),
        ChatMessage::new(Role::Reasoning, "thinking"),
        ChatMessage::new(Role::Assistant, "answer"),
    ]);
    fresh.set_busy(false);
    // Completed turn hides reasoning row entirely until opened.
    assert_eq!(fresh.display_rows().len(), 2);
}

#[test]
fn text_attachments_embed_content_and_enforce_limits() {
    let mut state = ChatState::new();
    state
        .attach_text_bytes("notes.txt", b"hello\nworld")
        .unwrap();
    assert_eq!(state.text_attachments().len(), 1);
    assert!(state.can_send(), "text attachment alone can send");
    state.set_composer_text("check this");
    let submission = state.take_submission().unwrap();
    assert!(submission.text.starts_with("check this\n\n[attachment] notes.txt\nhello\nworld"));
    assert!(state.text_attachments().is_empty());

    let mut empty = ChatState::new();
    assert!(empty.attach_text_bytes("empty.txt", b"").is_err());
    let big = vec![b'a'; attachment::MAX_TEXT_ATTACHMENT_BYTES + 1];
    assert!(empty.attach_text_bytes("big.txt", &big).is_err());
    assert!(empty.attach_text_bytes("bin.dat", &[0xff, 0x00, 0x01]).is_err());
}

#[test]
fn text_attachment_total_message_budget_truncates_and_notifies() {
    let mut state = ChatState::new();
    let chunk = vec![b'a'; 60_000];
    for i in 0..6 {
        state
            .attach_text_bytes(&format!("f{i}.txt"), &chunk)
            .unwrap();
    }
    let submission = state.take_submission().unwrap();
    assert!(submission.text.contains("[attachment] f0.txt"));
    assert!(submission.text.contains(attachment::TEXT_ATTACHMENT_TRUNCATION_NOTE));
    assert!(!submission.text.contains("[attachment] f5.txt"));
    assert!(
        submission.text.len() <= attachment::MAX_TOTAL_TEXT_ATTACHMENT_BYTES + 500,
        "message attachment bundle must stay near 256 KiB (got {})",
        submission.text.len()
    );
}


#[test]
fn consecutive_subagent_calls_group_into_roster() {
    let mut state = ChatState::new();
    let mut a = ChatToolState::new("a1", "agent");
    a.args = Some(serde_json::json!({"description": "one"}));
    a.running = true;
    let mut b = ChatToolState::new("a2", "Task");
    b.args = Some(serde_json::json!({"description": "two"}));
    b.running = false;
    b.output = "done".into();
    state.set_messages(vec![
        ChatMessage::new(Role::User, "research"),
        ChatMessage::new(Role::Tool, "Tool: agent").with_tool(a),
        ChatMessage::new(Role::Tool, "Tool: Task").with_tool(b),
    ]);
    state.set_busy(true);
    assert_eq!(state.display_rows().len(), 2);
    let row = state.display_rows()[1].clone();
    match row {
        DisplayRow::SubagentRun { id, item_indices } => {
            assert_eq!(id, "subagents:a1");
            assert_eq!(item_indices.len(), 2);
            assert!(!state.is_tool_run_open(&id));
            state.toggle_tool_run(&id);
            assert!(state.is_tool_run_open(&id));
        }
        other => panic!("expected subagent roster, got {other:?}"),
    }
}

#[test]
fn timeline_revision_and_patch_messages_preserve_prefix() {
    let mut state = ChatState::new();
    let r0 = state.timeline_revision();
    state.set_messages(vec![
        ChatMessage::new(Role::User, "first"),
        ChatMessage::new(Role::Assistant, "reply 1"),
    ]);
    let r1 = state.timeline_revision();
    assert!(r1 > r0);

    state.patch_messages(
        2,
        vec![ChatMessage::new(Role::System, "Connected to Pi")],
    );
    let r2 = state.timeline_revision();
    assert!(r2 > r1);
    assert_eq!(state.messages().len(), 3);
    assert_eq!(state.messages()[0].text, "first");
    assert_eq!(state.messages()[2].text, "Connected to Pi");

    state.push_text("more");
    assert!(state.timeline_revision() > r2);
}

#[test]
fn long_conversation_scroll_windows_stay_bounded() {
    let messages: Vec<ChatMessage> = (0..4000)
        .map(|i| {
            let role = if i % 2 == 0 { Role::User } else { Role::Assistant };
            ChatMessage::new(role, format!("message {i}\nsecond line with some text"))
        })
        .collect();
    let mut state = ChatState::new();
    state.set_messages(messages);
    let items = state.timeline();
    assert_eq!(items.len(), 4000);
    let metrics = TimelineMetrics::from_items(items);
    let viewport = 700.0;
    let last_top = metrics.total_height() - viewport;
    let tail = metrics.visible_range(last_top.max(0.0), viewport, 2);
    assert!(tail.end == items.len());
    assert!(tail.len() <= 32, "overscan window must stay bounded: {:?}", tail);
    let middle = metrics.visible_range(metrics.total_height() / 2.0, viewport, 2);
    assert!(middle.len() <= 32, "middle window must stay bounded: {:?}", middle);
    state.set_pinned_to_bottom(true);
    assert!(state.is_pinned_to_bottom());
}


#[test]
fn view_completion_keyboard_navigation_and_actions() {
    let commands = vec![
        crate::model::types::ChatCommand { name: "alpha".into(), description: "First".into(), source: "builtin".into(), argument_hint: None },
        crate::model::types::ChatCommand { name: "beta".into(), description: "Second".into(), source: "builtin".into(), argument_hint: None },
        crate::model::types::ChatCommand { name: "gamma".into(), description: "Third".into(), source: "builtin".into(), argument_hint: None },
    ];
    let mut state = ChatState::new();
    state.set_composer_text("/");
    assert!(matches!(state.refresh_completion("/", 1, None, Some(&commands), true), CompletionUpdate::Show(_)));
    assert_eq!(state.completion().map(|s| s.index), Some(0));
    assert!(matches!(state.handle_completion_key("down"), CompletionKeyOutcome::Moved(1)));
    assert_eq!(state.completion().map(|s| s.index), Some(1));
    assert!(matches!(state.handle_completion_key("up"), CompletionKeyOutcome::Moved(0)));
    assert!(matches!(state.handle_completion_key("up"), CompletionKeyOutcome::Moved(2)));
    assert!(matches!(state.handle_completion_key("down"), CompletionKeyOutcome::Moved(0)));
    assert!(matches!(state.handle_completion_key("x"), CompletionKeyOutcome::Ignored));
    assert_eq!(state.completion().map(|s| s.index), Some(0));

    assert!(matches!(state.handle_completion_key("tab"), CompletionKeyOutcome::Accept));
    let _ = state.accept_completion();
    assert_eq!(state.composer(), "/alpha ");
    assert!(state.completion().is_none());

    state.set_composer_text("/ga");
    state.refresh_completion("/ga", 3, None, Some(&commands), true);
    assert_eq!(state.completion().map(|s| s.index), Some(0));
    assert!(matches!(state.handle_completion_key("enter"), CompletionKeyOutcome::Accept));
    let _ = state.accept_completion();
    assert_eq!(state.composer(), "/gamma ");
    assert!(state.completion().is_none());

    state.set_composer_text("/be");
    state.refresh_completion("/be", 3, None, Some(&commands), true);
    assert!(matches!(state.handle_completion_key("escape"), CompletionKeyOutcome::Closed));
    assert!(state.completion().is_none());
    assert_eq!(state.composer(), "/be");

    state.set_composer_text("/al");
    state.refresh_completion("/al", 3, None, Some(&commands), true);
    assert_eq!(state.completion().map(|s| s.items.len()), Some(1));
    assert!(matches!(state.handle_completion_key("down"), CompletionKeyOutcome::Moved(0)));
    assert!(matches!(state.handle_completion_key("up"), CompletionKeyOutcome::Moved(0)));
}

#[test]
fn view_completion_keys_are_ignored_without_open_popup() {
    let mut state = ChatState::new();
    state.set_composer_text("hello");
    for key in ["up", "down", "enter", "tab", "escape"] {
        assert!(matches!(state.handle_completion_key(key), CompletionKeyOutcome::Ignored));
    }
    assert_eq!(state.composer(), "hello");
    assert!(state.completion().is_none());
}


#[test]
fn context_popover_is_compact_telemetry_without_left_and_with_usage_tiers() {
    let meter = ContextMeter {
        tokens: 96_548,
        window: 1_000_000,
        percent: 10,
        measured: true,
        cache_hit_rate: Some(92.4),
    };
    let popover = meter.popover(Some(658.41));
    assert_eq!(popover.percent_label, "10%");
    assert!(!popover.percent_label.contains("left"));
    assert_eq!(popover.used_label, "96,548 used");
    assert_eq!(popover.max_label, "Max 1,000,000");
    assert_eq!(popover.output_speed_label.as_deref(), Some("658.4 tps"));
    assert_eq!(popover.cache_hit_label.as_deref(), Some("92.4%"));
    assert_eq!(popover.tone, ContextTone::Normal);
    assert!((popover.bar_fraction - 0.10).abs() < 0.0001);

    let empty = ContextMeter { tokens: 5, window: 0, percent: 1, measured: false, cache_hit_rate: None }
        .popover(None);
    assert_eq!(empty.percent_label, "1%");
    assert!(!empty.percent_label.contains("left"));
    assert_eq!(empty.max_label, "Max —");
    assert_eq!((empty.output_speed_label, empty.cache_hit_label), (None, None));
    assert!((empty.bar_fraction - 0.03).abs() < 0.0001);

    let zero = ContextMeter { tokens: 0, window: 100, percent: 0, measured: true, cache_hit_rate: Some(0.0) };
    assert_eq!(zero.popover(Some(f64::NAN)).bar_fraction, 0.0);
    assert_eq!(zero.popover(Some(-1.0)).output_speed_label, None);

    assert_eq!(ContextTone::for_percent(0), ContextTone::Normal);
    assert_eq!(ContextTone::for_percent(69), ContextTone::Normal);
    assert_eq!(ContextTone::for_percent(70), ContextTone::Warning);
    assert_eq!(ContextTone::for_percent(84), ContextTone::Warning);
    assert_eq!(ContextTone::for_percent(85), ContextTone::Danger);
    assert_eq!(ContextTone::for_percent(150), ContextTone::Danger);

    let clamped = ContextMeter {
        tokens: 100,
        window: 100,
        percent: 150,
        measured: true,
        cache_hit_rate: Some(140.5),
    }
    .popover(Some(1.25));
    assert_eq!(clamped.percent_label, "100%");
    assert_eq!(clamped.cache_hit_label.as_deref(), Some("100.0%"));
    assert_eq!(clamped.output_speed_label.as_deref(), Some("1.2 tps"));
    assert_eq!(clamped.bar_fraction, 1.0);

    let mut state = ChatState::new();
    state.set_context_meter(10, 100, 50, true, Some(140.5));
    assert_eq!(state.context_meter().and_then(|m| m.cache_hit_rate), Some(100.0));
    state.set_context_meter(10, 100, 50, true, Some(f64::NAN));
    assert_eq!(state.context_meter().and_then(|m| m.cache_hit_rate), None);
}


#[test]
fn has_completion_trigger_fast_path_only_matches_slash_prefix_or_at_sign() {
    assert!(!has_completion_trigger(""));
    assert!(!has_completion_trigger("hello world"));
    assert!(!has_completion_trigger("中文打字测试 123"));
    assert!(!has_completion_trigger("path/to/file.rs"));
    assert!(has_completion_trigger("/help"));
    assert!(has_completion_trigger("check @src/main.rs"));
    assert!(has_completion_trigger("@"));
}

#[test]
fn apply_composer_change_skips_notify_during_ordinary_typing_and_notifies_on_transitions() {
    let files = vec!["src/main.rs".to_string(), "src/lib.rs".to_string()];
    let commands = vec![ChatCommand {
        name: "help".into(),
        description: "Show help".into(),
        source: String::new(),
        argument_hint: None,
    }];
    let mut state = ChatState::new();

    // First non-whitespace char flips can_send false -> true: notifies once, no completion.
    assert_eq!(state.apply_composer_change("h".into(), Some(&files), &commands, true), (true, false));
    assert!(state.completion().is_none());

    // Continued ordinary typing keeps can_send true and has no completion trigger: zero notifies.
    for next in ["he", "hel", "hello", "hello 你好世界", "hello 你好世界 path/a/b"] {
        assert_eq!(
            state.apply_composer_change(next.into(), Some(&files), &commands, true),
            (false, false),
            "ordinary keystroke `{next}` must not trigger full ChatView redraw"
        );
    }

    // Triggering `@` opens file completion and notifies + resets popup scroll.
    assert_eq!(state.apply_composer_change("check @src".into(), Some(&files), &commands, true), (true, true));
    assert!(state.completion().is_some());

    // Closing completion via trailing space notifies once without scrolling an absent popup.
    assert_eq!(state.apply_composer_change("check @src ".into(), Some(&files), &commands, true), (true, false));
    assert!(state.completion().is_none());

    // Typing after completion closes stays silent again.
    assert_eq!(state.apply_composer_change("check @src please".into(), Some(&files), &commands, true), (false, false));

    // Clearing back to empty flips can_send true -> false: notifies once.
    assert_eq!(state.apply_composer_change(String::new(), Some(&files), &commands, true), (true, false));

    // With a pending quote already enabling send, typing the first char does not even flip can_send.
    state.push_pending_quote("quoted", "User");
    assert!(state.can_send());
    assert_eq!(state.apply_composer_change("reply".into(), Some(&files), &commands, true), (false, false));
}

#[test]
fn selection_quote_model_equality_suppresses_redundant_empty_selection_sync() {
    use super::super::selection_model::{SelectionQuoteModel, SelectionRowKind};
    let a = SelectionQuoteModel::new();
    let b = SelectionQuoteModel::new();
    assert_eq!(a, b);

    let mut c = SelectionQuoteModel::new();
    c.set_row(0, SelectionRowKind::Assistant, Some(1000), Some("selected"));
    assert_ne!(a, c);
}
