use super::*;

use gpui::{px, ListOffset};

use crate::model::timeline::ChatToolState;
use crate::view::state::{ChatMessage, ChatState, DisplayRow, MessageStatus, Role};

fn conversation(count: usize, prefix: &str) -> Vec<ChatMessage> {
    (0..count)
        .map(|index| {
            let role = if index % 2 == 0 {
                Role::User
            } else {
                Role::Assistant
            };
            ChatMessage::new(role, format!("{prefix} message {index}\nsecond line"))
        })
        .collect()
}

fn loaded_state(count: usize) -> ChatState {
    let mut state = ChatState::new();
    state.set_messages(conversation(count, "question"));
    state
}

fn loaded_scroll(state: &ChatState) -> TimelineScroll {
    let mut scroll = TimelineScroll::new();
    let outcome = scroll.sync_replace(state);
    assert_eq!(outcome, SyncOutcome::ResetToBottom);
    assert!(scroll.is_following());
    scroll
}

fn top(scroll: &TimelineScroll) -> (usize, f32) {
    let offset = scroll.list.logical_scroll_top();
    (offset.item_ix, offset.offset_in_item.as_f32())
}

fn place_at(scroll: &TimelineScroll, row: usize, offset: f32) {
    scroll.list.scroll_to(ListOffset {
        item_ix: row,
        offset_in_item: px(offset),
    });
    assert!(!scroll.is_following());
    assert_eq!(top(scroll), (row, offset));
}

#[test]
fn off_bottom_streaming_delta_preserves_anchor() {
    let mut state = loaded_state(12);
    state.push_text("streaming");
    let mut scroll = loaded_scroll(&state);

    place_at(&scroll, 5, 24.0);
    state.push_text(" more text");
    let outcome = scroll.sync_streaming(&state);
    assert_eq!(outcome, SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (5, 24.0));
    assert!(!scroll.is_following());

    // Even when the reader's top row is the streaming tail item, the old
    // splice(last.., 1) reset offset_in_item to 0; remeasure must keep it.
    let last = state.display_rows().len() - 1;
    place_at(&scroll, last, 37.0);
    state.push_text(" and more");
    let outcome = scroll.sync_streaming(&state);
    assert_eq!(outcome, SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (last, 37.0));
    assert!(!scroll.is_following());
}

#[test]
fn off_bottom_new_message_does_not_jump_to_bottom() {
    let mut state = loaded_state(11); // ends with a user row so push_text appends a row
    let mut scroll = loaded_scroll(&state);
    let old_len = state.display_rows().len();
    place_at(&scroll, 3, 18.0);

    state.push_text("new answer");
    let outcome = scroll.sync_streaming(&state);
    assert!(state.display_rows().len() > old_len);
    assert_eq!(outcome, SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (3, 18.0));
    assert!(!scroll.is_following());
}

#[test]
fn off_bottom_prefix_insert_remaps_to_same_message() {
    let mut state = loaded_state(10);
    let mut scroll = loaded_scroll(&state);
    place_at(&scroll, 4, 22.0);

    let mut messages = vec![
        ChatMessage::new(Role::System, "older transcript 0"),
        ChatMessage::new(Role::System, "older transcript 1"),
        ChatMessage::new(Role::System, "older transcript 2"),
    ];
    messages.extend(conversation(10, "question"));
    state.set_messages(messages);

    let outcome = scroll.sync_replace(&state);
    assert_eq!(outcome, SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (7, 22.0));
    assert!(!scroll.is_following());
}

#[test]
fn off_bottom_same_structure_height_change_keeps_anchor() {
    let mut messages = conversation(8, "question");
    let mut state = ChatState::new();
    state.set_messages(messages.clone());
    let mut scroll = loaded_scroll(&state);
    place_at(&scroll, 7, 19.0);

    let prefix_len = 7;
    let mut tail = messages.split_off(prefix_len);
    tail[0].text.push_str("\nmore wrapped lines\nmore height");
    state.patch_messages(prefix_len, tail);
    let outcome = scroll.sync_patch(&state, prefix_len);
    assert_eq!(outcome, SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (7, 19.0));
    assert!(!scroll.is_following());

    // A mid-list tail patch remeasures from the affected row but keeps a later
    // reading anchor untouched.
    place_at(&scroll, 5, 11.0);
    let mut messages = state.messages().to_vec();
    messages[3].text.push_str("\nedited height");
    state.set_messages(messages.clone());
    // Simulate the earlier snapshot still having old row 3 text: patch_messages
    // is exercised from a fresh scroll anchored on row 5 below the edit.
    let mut scroll = loaded_scroll(&state);
    place_at(&scroll, 5, 11.0);
    let mut tail = state.messages()[4..].to_vec();
    tail[0].text.push_str("\nchanged");
    state.patch_messages(4, tail);
    let outcome = scroll.sync_patch(&state, 4);
    assert_eq!(outcome, SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (5, 11.0));
}

#[test]
fn following_tail_stays_pinned_across_updates_and_collapse() {
    let mut state = loaded_state(8);
    let mut scroll = loaded_scroll(&state);
    assert_eq!(
        scroll.list.logical_scroll_top().item_ix,
        state.display_rows().len()
    );

    state.push_text("delta");
    let outcome = scroll.sync_streaming(&state);
    assert_eq!(outcome, SyncOutcome::Following);
    assert!(scroll.is_following());
    assert_eq!(
        scroll.list.logical_scroll_top().item_ix,
        state.display_rows().len()
    );

    let mut state = ChatState::new();
    let mut tool = ChatToolState::new("t1", "bash");
    tool.running = false;
    state.set_messages(vec![
        ChatMessage::new(Role::User, "question"),
        ChatMessage::new(Role::Tool, "Tool: bash").with_tool(tool),
        ChatMessage::new(Role::Assistant, "answer"),
    ]);
    state.set_busy(true);
    let mut scroll = loaded_scroll(&state);
    let before = state.display_rows().len();
    state.set_busy(false);
    assert!(state.display_rows().len() < before);
    let outcome = scroll.sync_general(&state);
    assert_eq!(outcome, SyncOutcome::Following);
    assert!(scroll.is_following());
    assert_eq!(
        scroll.list.logical_scroll_top().item_ix,
        state.display_rows().len()
    );
}

#[test]
fn back_to_bottom_and_jump_place_exact_rows() {
    let state = loaded_state(16);
    let scroll = loaded_scroll(&state);

    place_at(&scroll, 4, 10.0);
    scroll.follow_tail();
    assert!(scroll.is_following());
    assert_eq!(top(&scroll), (16, 0.0));

    scroll.jump_to_row(3);
    assert_eq!(top(&scroll), (3, 0.0));
    assert!(!scroll.is_following());

    scroll.jump_to_row(12);
    assert_eq!(top(&scroll), (12, 0.0));
    assert!(!scroll.is_following());

    scroll.jump_to_row(999);
    assert_eq!(top(&scroll), (15, 0.0));
    assert!(!scroll.is_following());
}

#[test]
fn turn_fold_remaps_reading_anchor() {
    let mut state = ChatState::new();
    state.set_messages(vec![
        ChatMessage::new(Role::User, "turn 1 question"),
        ChatMessage::new(Role::Assistant, "turn 1 answer"),
        ChatMessage::new(Role::User, "turn 2 question"),
        ChatMessage::new(Role::Assistant, "turn 2 answer"),
    ]);
    let mut scroll = loaded_scroll(&state);
    place_at(&scroll, 2, 14.0);

    state.toggle_turn_fold(0);
    assert_eq!(state.display_rows().len(), 3);
    let outcome = scroll.sync_general(&state);
    assert_eq!(outcome, SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (1, 14.0));
    assert!(!scroll.is_following());
}

#[test]
fn tool_run_toggle_keeps_anchor_without_reset() {
    let mut state = ChatState::new();
    let mut first = ChatToolState::new("t1", "read");
    first.running = false;
    let mut second = ChatToolState::new("t2", "grep");
    second.running = false;
    state.set_messages(vec![
        ChatMessage::new(Role::User, "question"),
        ChatMessage::new(Role::Tool, "Tool: read").with_tool(first),
        ChatMessage::new(Role::Tool, "Tool: grep").with_tool(second),
    ]);
    state.set_busy(true);
    let mut scroll = loaded_scroll(&state);
    let run_id = state
        .display_rows()
        .iter()
        .find_map(|row| match row {
            DisplayRow::ToolRun { id, .. } => Some(id.clone()),
            _ => None,
        })
        .expect("folded tool run");
    place_at(&scroll, 1, 9.0);

    state.toggle_tool_run(&run_id);
    let outcome = scroll.sync_general(&state);
    assert_eq!(outcome, SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (1, 9.0));
    assert!(!scroll.is_following());
}

#[test]
fn status_clock_changes_preserve_anchor_without_row_churn() {
    let mut state = ChatState::new();
    state.set_messages(vec![
        ChatMessage::new(Role::User, "question").with_timestamp_ms(1_000),
        ChatMessage::new(Role::Assistant, "answer").with_timestamp_ms(2_000),
    ]);
    let rows_before = state.display_rows().to_vec();
    let mut scroll = loaded_scroll(&state);
    place_at(&scroll, 1, 12.0);

    state.set_busy(true);
    assert_eq!(scroll.sync_general(&state), SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (1, 12.0));

    let mut messages = state.messages().to_vec();
    messages[0].duration_ms = Some(5_000);
    state.set_messages(messages);
    assert_eq!(state.display_rows(), rows_before.as_slice());
    assert_eq!(scroll.handle().item_count(), rows_before.len());
    assert_eq!(scroll.sync_general(&state), SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (1, 12.0));
    assert!(!scroll.is_following());
}

#[test]
fn thread_switch_and_session_reset_start_at_bottom() {
    let mut state = loaded_state(12);
    state.set_pinned_to_bottom(false);
    state.note_new_message();
    state.note_new_message();
    let mut scroll = loaded_scroll(&state);
    place_at(&scroll, 5, 20.0);

    scroll.reset_session();
    assert!(scroll.is_following());
    assert_eq!(top(&scroll), (0, 0.0));

    let mut fresh = ChatState::new();
    fresh.set_messages(conversation(6, "new conversation"));
    let outcome = scroll.sync_replace(&fresh);
    assert_eq!(outcome, SyncOutcome::ResetToBottom);
    assert!(outcome.reset_to_bottom());
    assert!(scroll.is_following());
    assert_eq!(top(&scroll), (6, 0.0));

    fresh.back_to_bottom();
    assert!(fresh.is_pinned_to_bottom());
    assert_eq!(fresh.new_messages(), 0);

    // Replacing a populated transcript with an unrelated conversation in the
    // same view must also land at the new tail instead of reusing the offset.
    let mut old_state = loaded_state(10);
    let mut scroll = loaded_scroll(&old_state);
    place_at(&scroll, 4, 30.0);
    old_state.set_messages(conversation(7, "completely different topic"));
    let outcome = scroll.sync_replace(&old_state);
    assert_eq!(outcome, SyncOutcome::ResetToBottom);
    assert!(scroll.is_following());
    assert_eq!(top(&scroll), (7, 0.0));
}

#[test]
fn streaming_new_assistant_marks_back_to_bottom_state() {
    let mut state = loaded_state(6);
    state.set_messages(conversation(6, "question"));
    state.set_pinned_to_bottom(false);
    state.push_text("hello");
    assert_eq!(state.new_messages(), 1);
    state.back_to_bottom();
    assert_eq!(state.new_messages(), 0);
    assert!(state.is_pinned_to_bottom());
    assert!(state
        .messages()
        .last()
        .is_some_and(|message| message.status == MessageStatus::Streaming));
}

#[test]
fn scroll_handler_does_not_touch_scroll_state() {
    let source = include_str!("mod.rs");
    let start = source.find("set_scroll_handler").expect("handler installed");
    let open = source[start..].find('{').expect("closure body") + start;
    let mut depth = 0usize;
    let mut end = open;
    for (offset, ch) in source[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = open + offset;
                    break;
                }
            }
            _ => {}
        }
    }
    let body = &source[open..=end];
    assert!(!body.contains("list_state"), "scroll handler would re-borrow");
    assert!(
        !body.contains("timeline_scroll"),
        "scroll handler would re-borrow the scroll state"
    );
}

#[test]
fn off_bottom_replace_same_rows_preserves_tail_anchor() {
    let mut state = loaded_state(8);
    let mut scroll = loaded_scroll(&state);
    place_at(&scroll, 7, 15.0);

    let mut messages = state.messages().to_vec();
    messages[7].text.push_str("\nreplaced streaming text");
    state.set_messages(messages);
    let outcome = scroll.sync_replace(&state);
    assert_eq!(outcome, SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (7, 15.0));
    assert!(!scroll.is_following());
}

#[test]
fn unrelated_same_length_conversation_resets_to_bottom() {
    let mut state = loaded_state(10);
    let mut scroll = loaded_scroll(&state);
    place_at(&scroll, 4, 30.0);

    state.set_messages(conversation(10, "unrelated topic"));
    let outcome = scroll.sync_replace(&state);
    assert_eq!(outcome, SyncOutcome::ResetToBottom);
    assert!(scroll.is_following());
    assert_eq!(top(&scroll), (10, 0.0));
}

#[test]
fn row_height_hint_and_estimated_height_reserve_fixed_meta_slot() {
    use crate::view::state::{
        estimate_item_height, ITEM_HEADER_HEIGHT, ITEM_PADDING, LINE_HEIGHT, META_SLOT_HEIGHT,
        META_SLOT_TOP_GAP,
    };
    assert_eq!(
        ROW_HEIGHT_HINT,
        ITEM_HEADER_HEIGHT + ITEM_PADDING + LINE_HEIGHT * 2.0 + META_SLOT_HEIGHT + META_SLOT_TOP_GAP
    );
    let mut state = ChatState::new();
    state.set_messages(vec![ChatMessage::new(Role::User, "好").with_timestamp_ms(1_000)]);
    let item = state.timeline()[0].clone();
    assert_eq!(
        estimate_item_height(&item),
        ITEM_HEADER_HEIGHT + ITEM_PADDING + LINE_HEIGHT + META_SLOT_HEIGHT + META_SLOT_TOP_GAP
    );
    let mut scroll = loaded_scroll(&state);
    place_at(&scroll, 0, 7.0);
    let offsets_before = state.metrics().offsets.clone();
    let rows_before = state.display_rows().to_vec();
    assert_eq!(scroll.sync_general(&state), SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (0, 7.0));
    assert_eq!(state.metrics().offsets, offsets_before);
    assert_eq!(state.display_rows(), rows_before.as_slice());
}

#[test]
fn unmeasured_zero_height_items_jump_to_top_and_apply_height_hints_prevents_it() {
    // Reproduce GPUI List's first-layout / width-change state where off-screen
    // items are rebuilt as `ListItem::Unmeasured { size_hint: None }` (0px).
    let raw = ListState::new(80, gpui::ListAlignment::Top, px(400.));
    raw.scroll_to(ListOffset { item_ix: 75, offset_in_item: px(0.) });
    assert_eq!(raw.max_offset_for_scrollbar().y, px(0.));
    raw.scroll_by(px(-60.));
    assert_eq!(
        raw.logical_scroll_top().item_ix,
        80,
        "without height hints, Bias::Right skips all 0px unmeasured items and jumps to the end (80)"
    );

    // After applying height hints (as ChatView's post-list canvas prepaint does
    // on first layout and every width change), upward scroll never jumps to 0
    // and scrollbar extent reflects the full transcript.
    raw.reset(80);
    TimelineScroll::apply_height_hints(&raw);
    assert!((raw.max_offset_for_scrollbar().y.as_f32() - 80.0 * ROW_HEIGHT_HINT).abs() < 0.01);
    raw.scroll_to(ListOffset { item_ix: 75, offset_in_item: px(0.) });
    raw.scroll_by(px(-60.));
    let after_tick = raw.logical_scroll_top();
    assert_eq!(after_tick.item_ix, 74);
    assert!((after_tick.offset_in_item.as_f32() - (ROW_HEIGHT_HINT - 60.0)).abs() < 0.01);

    // Even a large upward flick exceeding the 400px overdraw lands proportionally.
    raw.scroll_by(px(-1000.));
    let after_flick = raw.logical_scroll_top();
    assert!(
        (60..70).contains(&after_flick.item_ix),
        "expected smooth mid-list landing after -1000px flick, got item {}",
        after_flick.item_ix
    );

    // Monotonic upward scroll all the way to item 0 without jumping.
    let mut prev = after_flick.item_ix;
    for _ in 0..80 {
        raw.scroll_by(px(-ROW_HEIGHT_HINT));
        let cur = raw.logical_scroll_top().item_ix;
        assert!(cur <= prev, "upward scroll must move monotonically: {prev} -> {cur}");
        if prev > 0 {
            assert!(prev - cur <= 2, "must not skip large ranges: {prev} -> {cur}");
        }
        prev = cur;
        if cur == 0 { break; }
    }
    assert_eq!(prev, 0);
}

#[test]
fn splice_append_populates_height_hints_for_scrollbar_and_scroll() {
    let mut messages = conversation(20, "turn");
    let mut state = ChatState::new();
    state.set_messages(messages.clone());
    let mut scroll = loaded_scroll(&state);
    assert!((scroll.handle().max_offset_for_scrollbar().y.as_f32() - 20.0 * ROW_HEIGHT_HINT).abs() < 0.01);

    // Off-bottom append hits the `splice` fast path and must keep non-zero hints.
    place_at(&scroll, 5, 10.0);
    for i in 20..30 {
        let role = if i % 2 == 0 { Role::User } else { Role::Assistant };
        messages.push(ChatMessage::new(role, format!("turn #{i}")).with_id(format!("turn-{i}")));
    }
    state.set_messages(messages.clone());
    assert_eq!(scroll.sync_replace(&state), SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (5, 10.0));
    assert!((scroll.handle().max_offset_for_scrollbar().y.as_f32() - 30.0 * ROW_HEIGHT_HINT).abs() < 0.01);

    // Following-tail append via `splice` also keeps hints so upward scroll never jumps to 0.
    scroll.follow_tail();
    for i in 30..40 {
        let role = if i % 2 == 0 { Role::User } else { Role::Assistant };
        messages.push(ChatMessage::new(role, format!("turn #{i}")).with_id(format!("turn-{i}")));
    }
    state.set_messages(messages);
    assert_eq!(scroll.sync_replace(&state), SyncOutcome::Following);
    assert!((scroll.handle().max_offset_for_scrollbar().y.as_f32() - 40.0 * ROW_HEIGHT_HINT).abs() < 0.01);
    place_at(&scroll, 38, 0.0);
    scroll.scroll_by(-80.0);
    assert_eq!(scroll.handle().logical_scroll_top().item_ix, 37);
}

#[test]
fn remeasure_row_and_remeasure_all_preserve_anchor_and_height_hints() {
    let state = loaded_state(30);
    let scroll = loaded_scroll(&state);
    place_at(&scroll, 15, 24.0);

    assert_eq!(scroll.remeasure_row(15), Some(15..16));
    assert_eq!(top(&scroll), (15, 24.0));
    assert!(!scroll.is_following());
    assert!((scroll.handle().max_offset_for_scrollbar().y.as_f32() - 30.0 * ROW_HEIGHT_HINT).abs() < 0.01);

    scroll.remeasure_all();
    assert_eq!(top(&scroll), (15, 24.0));
    assert!(!scroll.is_following());
    assert!((scroll.handle().max_offset_for_scrollbar().y.as_f32() - 30.0 * ROW_HEIGHT_HINT).abs() < 0.01);
}

#[test]
fn chat_view_scrollbar_overlay_and_remeasure_wiring_invariants() {
    let view_mod = include_str!("mod.rs");
    let panels = include_str!("panels.rs");
    let thinking = include_str!("thinking.rs");
    let paths = include_str!("paths.rs");
    let find_bar = include_str!("find_bar.rs");

    // 1. Scrollbar attached to ChatView's list wrapper; post-list canvas restores hints before scrollbar.
    let child_list = view_mod.find(".child(list)").expect("list child");
    let canvas_pos = view_mod.find("apply_height_hints(&list_for_canvas)").expect("width-change hint recovery");
    let scrollbar_pos = view_mod.find(".vertical_scrollbar(&list_state)").expect("vertical scrollbar");
    let rail_pos = view_mod.find(".children(rail)").expect("question rail child");
    let overlay_pos = view_mod.find(".children(overlay)").expect("back-to-bottom overlay child");
    assert!(child_list < canvas_pos && canvas_pos < scrollbar_pos);
    assert!(scrollbar_pos < rail_pos && rail_pos < overlay_pos);

    // 2. Question rail stays on the left edge, horizontally disjoint from the right-edge scrollbar.
    assert!(panels.contains(".left(px(1.))"), "question rail must stay on the left edge");

    // 3. In-place row height changes remeasure without shifting DisplayRow count.
    assert!(thinking.contains("toggle_reasoning") && thinking.contains("remeasure_row"));
    assert!(paths.contains("path_probe_rev") && paths.contains("remeasure_all"));
    assert!(find_bar.contains("toggle_find_case") && find_bar.contains("remeasure_all"));
    for method in ["fn toggle_code_wrap", "fn toggle_visual_source", "fn set_chat_width", "fn set_zoom", "fn close_find", "fn set_find_query"] {
        let start = view_mod.find(method).expect(method);
        let snippet = &view_mod[start..(start + 360).min(view_mod.len())];
        assert!(snippet.contains("remeasure_all"), "{method} must remeasure timeline rows");
    }
    assert!(panels.contains("this.toggle_code_wrap(cx)"));
    assert!(panels.contains("this.toggle_visual_source(cx)"));

    // 4. Back-to-bottom moved out of flow status_bars into an absolute bottom overlay.
    let status_start = panels.find("fn render_status_bars").expect("render_status_bars");
    let overlay_start = panels.find("fn render_timeline_overlay").expect("render_timeline_overlay");
    let status_body = &panels[status_start..overlay_start];
    let overlay_body = &panels[overlay_start..panels.find("fn render_background_strip").expect("next fn")];
    assert!(status_body.contains("Following terminal"));
    assert!(status_body.contains("Chat connection closed"));
    assert!(!status_body.contains("Back to bottom"), "Back to bottom must not live in flow status_bars");
    assert!(overlay_body.contains("Back to bottom"));
    assert!(overlay_body.contains(".absolute()") && overlay_body.contains(".bottom(px(12.))"));
}
