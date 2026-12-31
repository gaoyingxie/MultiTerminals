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
fn viewport_sync_replaces_stale_scroll_handler_and_rail_active() {
    let source = include_str!("mod.rs");
    assert!(!source.contains("set_scroll_handler"), "must not rely on stale 1-frame-lag scroll_handler");
    assert!(!source.contains("rail_active"), "stale rail_active must not override computed active_mark");
    let snap_pos = source.find("viewport_snapshot(&list_for_canvas)").expect("canvas viewport snapshot");
    let hint_pos = source.find("apply_height_hints(&list_for_canvas)").expect("width-change hint recovery");
    assert!(snap_pos < hint_pos, "snapshot must read measured bounds before width-change hint downgrade");
    assert!(source.contains("sync_viewport_snapshot"), "canvas prepaint must defer viewport sync");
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
    let scroll_src = include_str!("timeline_scroll.rs");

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

    // 3. Only true height-changing mutations remeasure, and always with Absolute (never Proportional).
    assert!(thinking.contains("toggle_reasoning") && thinking.contains("remeasure_row"));
    assert!(!paths.contains("remeasure_all"), "async path probe linkification must not trigger remeasure_all");
    assert!(!find_bar.contains("remeasure_all"), "find case highlight toggle must not trigger remeasure_all");
    assert!(!scroll_src.contains("self.list.remeasure()"), "must never call ListState::remeasure() (Proportional)");
    assert!(scroll_src.contains("self.list.remeasure_items(0..count)"));
    for method in ["fn close_find", "fn set_find_query"] {
        let start = view_mod.find(method).expect(method);
        let snippet = &view_mod[start..(start + 260).min(view_mod.len())];
        assert!(!snippet.contains("remeasure_all"), "{method} highlight change must not remeasure timeline rows");
    }
    for method in ["fn toggle_code_wrap", "fn toggle_visual_source", "fn set_chat_width", "fn set_zoom", "fn collapse_tool_expansions"] {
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

#[test]
fn paths_probe_only_bumps_rev_on_found_and_skips_unchanged_text_views() {
    let paths = include_str!("paths.rs");
    let row = include_str!("timeline_row.rs");
    let probe_fn = &paths[paths.find("fn pump_path_probes").expect("pump_path_probes")..];
    let found_guard = probe_fn.find("if found").expect("found guard");
    let rev_bump = probe_fn.find("path_probe_rev = this.path_probe_rev.wrapping_add(1)").expect("rev bump");
    assert!(found_guard < rev_bump, "path_probe_rev must only increment when a probe actually found an existing path");
    assert!(!probe_fn.contains("remeasure_all"), "path probe completion must never call remeasure_all");
    assert!(row.contains("source.contains('/') || source.contains('\\\\')"), "rows without path separators must ignore path_probe_rev");
    assert!(row.contains("row_linked_sig"), "TextViewState::set_text must be skipped when linked markdown did not change");
}

#[test]
fn tool_run_append_updates_in_place_without_reset_and_preserves_anchor() {
    let mut state = ChatState::new();
    let mut t1 = ChatToolState::new("t1", "read");
    t1.running = false;
    let mut t2 = ChatToolState::new("t2", "grep");
    t2.running = false;
    let mut messages = vec![
        ChatMessage::new(Role::User, "first question").with_id("u1"),
        ChatMessage::new(Role::Assistant, "first answer").with_id("a1"),
        ChatMessage::new(Role::User, "second question").with_id("u2"),
        ChatMessage::new(Role::Tool, "Tool: read").with_tool(t1).with_id("m-t1"),
        ChatMessage::new(Role::Tool, "Tool: grep").with_tool(t2).with_id("m-t2"),
    ];
    state.set_messages(messages.clone());
    state.set_busy(true);
    let mut scroll = loaded_scroll(&state);
    let baseline_resets = scroll.reset_count.get();
    place_at(&scroll, 1, 18.0);
    let row_count_before = state.display_rows().len();

    // Appending a 3rd tool to the same folded ToolRun changes `item_indices` but keeps `id`.
    let mut t3 = ChatToolState::new("t3", "bash");
    t3.running = true;
    messages.push(ChatMessage::new(Role::Tool, "Tool: bash").with_tool(t3).with_id("m-t3"));
    let prefix = messages.len() - 1;
    state.patch_messages(prefix, messages[prefix..].to_vec());
    assert_eq!(state.display_rows().len(), row_count_before);
    assert_eq!(scroll.sync_patch(&state, prefix), SyncOutcome::Preserved);
    assert_eq!(scroll.reset_count.get(), baseline_resets, "ToolRun append must update in place, never reset_items");
    assert_eq!(top(&scroll), (1, 18.0));
    assert!(!scroll.is_following());

    // Appending a 4th tool via full set_messages/sync_replace also stays in place with 0 resets.
    let mut t4 = ChatToolState::new("t4", "edit");
    t4.running = false;
    messages.push(ChatMessage::new(Role::Tool, "Tool: edit").with_tool(t4).with_id("m-t4"));
    state.set_messages(messages);
    assert_eq!(scroll.sync_replace(&state), SyncOutcome::Preserved);
    assert_eq!(scroll.reset_count.get(), baseline_resets, "sync_replace on ToolRun append must not reset_items");
    assert_eq!(top(&scroll), (1, 18.0));
}

#[test]
fn set_busy_false_collapses_tail_via_splice_without_reset_or_hint_downgrade() {
    let mut state = ChatState::new();
    let mut t1 = ChatToolState::new("t1", "bash");
    t1.running = false;
    state.set_messages(vec![
        ChatMessage::new(Role::User, "q1").with_id("q1"),
        ChatMessage::new(Role::Assistant, "a1").with_id("a1"),
        ChatMessage::new(Role::User, "q2").with_id("q2"),
        ChatMessage::new(Role::Reasoning, "thinking step").with_id("r1"),
        ChatMessage::new(Role::Tool, "Tool: bash").with_tool(t1).with_id("t1"),
        ChatMessage::new(Role::Assistant, "final answer").with_id("a2"),
    ]);
    state.set_busy(true);
    let mut scroll = loaded_scroll(&state);
    let baseline_resets = scroll.reset_count.get();
    let rows_before = state.display_rows().len();

    // Off-bottom reading above the collapsing tail preserves anchor with 0 resets.
    place_at(&scroll, 1, 27.0);
    let anchor = capture(&scroll.list);
    assert!(!scroll.needs_height_hints_after_splice(&(3..5), 0, &anchor), "collapse must not downgrade Measured rows");
    state.set_busy(false);
    assert!(state.display_rows().len() < rows_before);
    assert_eq!(scroll.sync_general(&state), SyncOutcome::Preserved);
    assert_eq!(scroll.reset_count.get(), baseline_resets, "set_busy(false) tail collapse must splice, not reset_items");
    assert_eq!(top(&scroll), (1, 27.0));
    assert!(!scroll.is_following());

    // While following tail, set_busy(false) collapse also uses splice (0 resets) and stays pinned.
    state.set_busy(true);
    let _ = scroll.sync_general(&state);
    scroll.follow_tail();
    let resets_before_tail_collapse = scroll.reset_count.get();
    state.set_busy(false);
    assert_eq!(scroll.sync_general(&state), SyncOutcome::Following);
    assert_eq!(scroll.reset_count.get(), resets_before_tail_collapse, "following-tail collapse must splice, not reset_items");
    assert!(scroll.is_following());
    assert_eq!(scroll.list.logical_scroll_top().item_ix, state.display_rows().len());
}

#[test]
fn prefix_insert_and_turn_fold_use_splice_without_reset() {
    let mut state = loaded_state(10);
    let mut scroll = loaded_scroll(&state);
    let baseline_resets = scroll.reset_count.get();
    place_at(&scroll, 4, 22.0);

    let mut messages = vec![
        ChatMessage::new(Role::System, "older 0"),
        ChatMessage::new(Role::System, "older 1"),
        ChatMessage::new(Role::System, "older 2"),
    ];
    messages.extend(conversation(10, "question"));
    state.set_messages(messages);
    assert_eq!(scroll.sync_replace(&state), SyncOutcome::Preserved);
    assert_eq!(scroll.reset_count.get(), baseline_resets, "prefix insert must splice via common suffix, not reset_items");
    assert_eq!(top(&scroll), (7, 22.0));

    // Folding an earlier turn shrinks rows via splice and keeps surviving anchor offset.
    let mut fold_state = ChatState::new();
    fold_state.set_messages(vec![
        ChatMessage::new(Role::User, "turn 1 q").with_id("u1"),
        ChatMessage::new(Role::Assistant, "turn 1 a").with_id("a1"),
        ChatMessage::new(Role::User, "turn 2 q").with_id("u2"),
        ChatMessage::new(Role::Assistant, "turn 2 a").with_id("a2"),
    ]);
    let mut fold_scroll = loaded_scroll(&fold_state);
    let fold_resets = fold_scroll.reset_count.get();
    place_at(&fold_scroll, 2, 14.0);
    fold_state.toggle_turn_fold(0);
    assert_eq!(fold_scroll.sync_general(&fold_state), SyncOutcome::Preserved);
    assert_eq!(fold_scroll.reset_count.get(), fold_resets, "turn fold must splice, not reset_items");
    assert_eq!(top(&fold_scroll), (1, 14.0));
}

#[test]
fn cross_row_remap_zeroes_offset_in_item_while_exact_match_keeps_it() {
    let mut state = ChatState::new();
    state.set_messages(vec![
        ChatMessage::new(Role::User, "turn 1 question").with_id("u1"),
        ChatMessage::new(Role::Assistant, "very tall turn 1 answer\n".repeat(30)).with_id("a1"),
        ChatMessage::new(Role::User, "turn 2 question").with_id("u2"),
        ChatMessage::new(Role::Assistant, "turn 2 answer").with_id("a2"),
    ]);
    let mut scroll = loaded_scroll(&state);
    // Anchor deep inside row 1 (a1), which disappears when turn 1 is folded.
    place_at(&scroll, 1, 240.0);
    state.toggle_turn_fold(0);
    assert_eq!(scroll.sync_general(&state), SyncOutcome::Preserved);
    assert_eq!(
        top(&scroll),
        (0, 0.0),
        "when the anchored row disappears and remaps to a neighbor, offset_in_item must reset to 0"
    );

    // Fallback full-replacement path (prefix=0, suffix=0) also zeroes offset when anchor key disappears.
    let mut fallback = ChatState::new();
    fallback.set_messages(vec![
        ChatMessage::new(Role::User, "old head").with_id("h-old"),
        ChatMessage::new(Role::Assistant, "surviving middle").with_id("mid"),
        ChatMessage::new(Role::User, "old tail").with_id("t-old"),
    ]);
    let mut fb_scroll = loaded_scroll(&fallback);
    place_at(&fb_scroll, 0, 190.0);
    fallback.set_messages(vec![
        ChatMessage::new(Role::User, "new head").with_id("h-new"),
        ChatMessage::new(Role::Assistant, "surviving middle").with_id("mid"),
        ChatMessage::new(Role::User, "new tail").with_id("t-new"),
    ]);
    assert_eq!(fb_scroll.sync_replace(&fallback), SyncOutcome::Preserved);
    assert_eq!(top(&fb_scroll), (1, 0.0));
}

#[test]
fn question_rail_tracks_real_viewport_and_survives_height_resampling() {
    use crate::view::question_rail::{
        active_mark_for_row, collect_display_questions, next_question_after_row, rail_model,
    };
    let state = loaded_state(24); // 12 user prompts at rows 0, 2, 4, ..., 22
    let scroll = loaded_scroll(&state);
    let questions = collect_display_questions(state.timeline(), state.display_rows());
    assert_eq!(questions.len(), 12);

    // Tall window shows all 12 marks; scrolling/jumping updates viewport_snapshot & active_mark monotonically.
    let tall = rail_model(&questions, 480.0);
    assert_eq!(tall.marks.len(), 12);
    let mut prev_mark = 0usize;
    for target in [0, 3, 6, 11, 16, 20, 22] {
        scroll.jump_to_row(target);
        let snap = viewport_snapshot(&scroll.handle());
        assert_eq!(snap.top_item, target);
        assert_eq!(snap.reading_row, target);
        assert!(!snap.following_tail);
        let active = active_mark_for_row(&tall.marks, snap.reading_row, false).expect("active mark");
        assert!(active >= prev_mark, "active mark must advance monotonically: {prev_mark} -> {active}");
        assert!(tall.marks.iter().any(|m| m.row_index == active));
        let next = next_question_after_row(&questions, snap.reading_row);
        if target < 22 { assert!(next.is_some_and(|n| n > active)); } else { assert_eq!(next, None); }
        prev_mark = active;
    }

    // Shrinking window height resamples marks (step > 1); previously active row 6 is no longer a mark,
    // yet active_mark_for_row must still match the nearest visible mark (never all dots dark).
    let short = rail_model(&questions, 64.0);
    assert!(short.step > 1);
    assert!(!short.marks.iter().any(|m| m.row_index == 6));
    let resampled_active = active_mark_for_row(&short.marks, 6, false).expect("resampled active mark");
    assert!(short.marks.iter().any(|m| m.row_index == resampled_active), "active dot must always exist in resampled marks");
    // Protecting the active question row guarantees the exact active dot is drawn even when height shrinks.
    let protected = crate::view::question_rail::rail_model_with_protected(&questions, 64.0, &[6]);
    assert_eq!(protected.marks.len(), short.fit);
    assert_eq!(active_mark_for_row(&protected.marks, 6, false), Some(6));
}

#[test]
fn jump_to_row_enters_normal_mode_and_manual_follow_restores_tail() {
    let state = loaded_state(20);
    let scroll = loaded_scroll(&state);
    assert!(scroll.is_following());

    // Jumping to a question near the bottom switches FollowMode::Normal so layout backfill
    // never snaps back to FollowMode::Tail or the last rail dot.
    scroll.jump_to_row(18);
    assert!(!scroll.is_following());
    assert_eq!(top(&scroll), (18, 0.0));
    let src = include_str!("timeline_scroll.rs");
    let jump_body = &src[src.find("pub fn jump_to_row").expect("jump_to_row")..src.find("pub fn reset_session").expect("reset_session")];
    assert!(jump_body.contains("FollowMode::Normal"), "jump_to_row must enter FollowMode::Normal");
    assert!(!jump_body.contains("pause_following_tail"), "pause_following_tail gets re-captured by GPUI layout_items");

    // Clicking Back to bottom or manually scrolling back to bottom restores FollowMode::Tail cleanly.
    scroll.follow_tail();
    assert!(scroll.is_following());
    assert_eq!(top(&scroll), (20, 0.0));
}

#[test]
fn programmatic_jump_suppresses_stale_wheel_until_next_paint() {
    let view_mod = include_str!("mod.rs");
    let panels = include_str!("panels.rs");

    // Every programmatic jump entry must arm one-shot wheel suppression.
    let jump_q = &panels[panels.find("fn jump_to_question").expect("jump_to_question")..panels.find("fn render_status_bars").expect("status bars")];
    assert!(jump_q.contains("begin_programmatic_jump("));
    let reveal = &view_mod[view_mod.find("fn reveal_find_row").expect("reveal_find_row")..view_mod.find("fn sync_viewport_snapshot").expect("sync_viewport_snapshot")];
    assert!(reveal.contains("begin_programmatic_jump("));
    let back = &view_mod[view_mod.find("fn back_to_bottom_and_follow").expect("back_to_bottom")..view_mod.find("fn effective_reading_row").expect("effective_reading_row")];
    assert!(back.contains("begin_programmatic_jump("));

    // Canvas paint clears suppression once the new List::paint has run, and intercepts stale ScrollEvents in Capture phase.
    assert!(view_mod.contains("suppress_wheel_until_paint: Rc::new(Cell::new(false))"), "normal scrolling starts unsuppressed");
    assert!(view_mod.contains("suppress_wheel.set(false);"));
    assert!(view_mod.contains("DispatchPhase::Capture && suppress.get() && bounds.contains(&event.position)"));
    assert!(view_mod.contains("cx.stop_propagation();"));
}

#[test]
fn overdraw_1600px_supports_large_upward_scroll_without_jumping() {
    assert_eq!(TIMELINE_OVERDRAW_PX, 1600.0);
    let mut messages = Vec::new();
    for i in 0..60 {
        let role = if i % 2 == 0 { Role::User } else { Role::Assistant };
        let body = if i % 2 == 1 { format!("long reply {i}\n{}", "detailed line of output\n".repeat(16)) } else { format!("prompt {i}") };
        messages.push(ChatMessage::new(role, body).with_id(format!("m-{i}")));
    }
    let mut state = ChatState::new();
    state.set_messages(messages);
    let scroll = loaded_scroll(&state);
    place_at(&scroll, 55, 0.0);

    // Large single-step upward scrolls exceeding the old 400px overdraw step smoothly without jumping to 0 or tail.
    let mut prev_ix = 55usize;
    for step in [-500.0_f32, -800.0, -1200.0] {
        scroll.scroll_by(step);
        let cur = scroll.handle().logical_scroll_top().item_ix;
        assert!(cur < prev_ix, "large upward scroll {step}px must move upward: {prev_ix} -> {cur}");
        assert!(cur > 0, "large upward scroll {step}px must not jump straight to row 0");
        prev_ix = cur;
    }
}

#[test]
fn follow_intent_dual_thresholds_and_last_mark_policy() {
    let detached = FollowIntent::DetachedByReader;
    let settling = FollowIntent::JumpSettling { target: JumpTarget::Row(18), arrived: false, generation: 1 };
    // Back-to-bottom button uses the 48px threshold; narrow 4px band controls last-mark & rearm.
    assert!(!show_back_to_bottom(FollowIntent::Following, Some(200.0), 0));
    assert!(show_back_to_bottom(FollowIntent::Following, Some(0.0), 1));
    assert!(!show_back_to_bottom(detached, Some(BACK_TO_BOTTOM_THRESHOLD_PX), 0));
    assert!(show_back_to_bottom(detached, Some(BACK_TO_BOTTOM_THRESHOLD_PX + 0.5), 0));

    // Last rail dot highlights on Following or <= 4px narrow band (never while JumpSettling or rail-latched).
    assert!(should_highlight_last_mark(FollowIntent::Following, Some(100.0), false));
    assert!(should_highlight_last_mark(detached, Some(BOTTOM_REARM_THRESHOLD_PX), false));
    assert!(!should_highlight_last_mark(detached, Some(BOTTOM_REARM_THRESHOLD_PX + 1.0), false));
    assert!(!should_highlight_last_mark(detached, Some(0.0), true));
    assert!(!should_highlight_last_mark(settling, Some(0.0), false));
}

#[test]
fn upward_scroll_into_long_unmeasured_message_reproduces_top_jump_and_fix_lands_at_bottom() {
    // Build a 30-row list where row 10 is a 4500px long message (still Unmeasured at 98px hint).
    let raw = ListState::new(30, gpui::ListAlignment::Top, px(TIMELINE_OVERDRAW_PX))
        .with_uniform_item_height(px(ROW_HEIGHT_HINT));
    raw.scroll_to(ListOffset { item_ix: 11, offset_in_item: px(20.) });
    let pre = (11usize, 20.0_f32, -f32::from(raw.scroll_px_offset_for_scrollbar().y));

    // One 60px upward wheel tick enters unmeasured row 10: GPUI computes offset against 98px hint -> 58px (near TOP!).
    raw.scroll_by(px(-60.));
    let raw_after = raw.logical_scroll_top();
    assert_eq!(raw_after.item_ix, 10);
    assert!(f32::from(raw_after.offset_in_item) < ROW_HEIGHT_HINT, "old behavior lands near top of 4500px message");

    // Fix: detect_unmeasured_upward_entry captures exact used_height & from_bottom, then compensates once 4500px is measured.
    let pending = detect_unmeasured_upward_entry(&raw, Some(pre), None).expect("unmeasured upward entry detected");
    assert_eq!(pending.row, 10);
    assert!((pending.used_height - ROW_HEIGHT_HINT).abs() < 0.01);
    assert!((pending.from_bottom - 40.0).abs() < 0.01);

    let real_h = 4500.0_f32;
    let compensated = compensate_upward_unmeasured(pending, real_h).expect("must compensate 98px -> 4500px inflation");
    assert!((compensated - (real_h - 40.0)).abs() < 0.01, "must enter 4500px message 40px from its bottom, got {compensated}");
    // Short rows near the hint need no compensation.
    assert_eq!(compensate_upward_unmeasured(pending, ROW_HEIGHT_HINT + 1.0), None);

    // Once row 10 is measured at 4500px, smooth upward wheel steps from the compensated bottom never jump to offset 0.
    let measured = ListState::new(30, gpui::ListAlignment::Top, px(TIMELINE_OVERDRAW_PX))
        .with_uniform_item_height(px(real_h));
    measured.scroll_to(ListOffset { item_ix: 10, offset_in_item: px(compensated) });
    let mut prev_off = compensated;
    for _ in 0..10 {
        measured.scroll_by(px(-120.));
        let cur = measured.logical_scroll_top();
        assert_eq!(cur.item_ix, 10);
        let cur_off = f32::from(cur.offset_in_item);
        assert!(cur_off > 3000.0 && cur_off < prev_off, "must step smoothly upward inside long message: {prev_off} -> {cur_off}");
        prev_off = cur_off;
    }

    // Fast upward flick (> 1600px) landing inside a never-measured 6000px message also compensates to its bottom.
    raw.scroll_to(ListOffset { item_ix: 28, offset_in_item: px(0.) });
    let pre_flick = (28usize, 0.0_f32, -f32::from(raw.scroll_px_offset_for_scrollbar().y));
    raw.scroll_by(px(-1800.));
    let flick_pending = detect_unmeasured_upward_entry(&raw, Some(pre_flick), None).expect("fast flick detects unmeasured row");
    assert_eq!(flick_pending.row, 27);
    let flick_off = compensate_upward_unmeasured(flick_pending, 6000.0).expect("must compensate 6000px row");
    assert!((flick_off - (6000.0 - 1800.0)).abs() < 1.0, "fast flick into 6000px message must land 1800px from its bottom, got {flick_off}");
}

#[test]
fn async_markdown_parse_readiness_and_upward_compensation_wiring_invariants() {
    // A >4KB long message gets a large provisional height estimate (never collapsing to ~40px during async parse).
    let long_body = format!("# Long Report\n\n{}", "Detailed analysis line with code and context.\n".repeat(160));
    assert!(long_body.len() > 4096, "must exceed gpui-base MAX_SYNC_FULL_REPLACE_BYTES (4KB)");
    let mut state = ChatState::new();
    state.set_messages(vec![ChatMessage::new(Role::Assistant, long_body)]);
    let est = crate::view::state::estimate_item_height(&state.timeline()[0]);
    assert!(est > 2500.0, "provisional min_h estimate must reflect tall message, got {est}");

    // Wiring invariants across mod.rs and timeline_row.rs.
    let view_mod = include_str!("mod.rs");
    let row_src = include_str!("timeline_row.rs");
    assert!(view_mod.contains("set_item_measurement_readiness"), "ChatView::new must wire GPUI List measurement readiness");
    assert!(view_mod.contains("display_row_measurement_ready"), "readiness predicate must inspect row TextViewState::is_parsing");
    assert!(view_mod.contains("resolve_pending_upward_anchor"), "canvas prepaint must resolve pending upward anchor");
    assert!(view_mod.contains("detect_unmeasured_upward_entry"), "upward scroll must detect unmeasured entry");
    assert!(row_src.contains(".is_parsing()"), "render_text_view_part must detect >4KB async markdown parse");
    assert!(row_src.contains("cx.observe(&entity"), "parse completion must trigger ChatView re-measurement");
    assert!(row_src.contains("estimate_item_height(item)"), "provisional min_h must guard height during async parse");
}

#[test]
fn jump_settling_geometric_arrival_and_generation_preemption() {
    // Exact top landing within ±2px arrives only once target measurement is ready.
    let exact = ViewportSnapshot { visible_range: 10..14, reading_row: 10, top_item: 10, top_offset_px: 2, following_tail: false };
    assert!(!jump_has_arrived(JumpTarget::Row(10), &exact, Some(500.0), false), "must stay JumpSettling while target is unready");
    assert!(jump_has_arrived(JumpTarget::Row(10), &exact, Some(500.0), true));
    let drifted = ViewportSnapshot { top_offset_px: 3, ..exact.clone() };
    assert!(!jump_has_arrived(JumpTarget::Row(10), &drifted, Some(500.0), true), "offset > 2px must keep settling");

    // Near-bottom target clamped at max_scroll arrives when distance <= 2px and target row is visible.
    let clamped = ViewportSnapshot { visible_range: 15..20, reading_row: 16, top_item: 15, top_offset_px: 120, following_tail: false };
    assert!(jump_has_arrived(JumpTarget::Row(18), &clamped, Some(1.5), true));
    assert!(!jump_has_arrived(JumpTarget::Row(18), &clamped, Some(5.0), true));
    assert!(!jump_has_arrived(JumpTarget::Row(12), &clamped, Some(0.0), true), "invisible row must not count as clamped arrival");

    // Tail jump arrives within ±2px of bottom once tail row is ready.
    assert!(jump_has_arrived(JumpTarget::Tail, &clamped, Some(2.0), true));
    assert!(!jump_has_arrived(JumpTarget::Tail, &clamped, Some(2.5), true));
    assert!(!jump_has_arrived(JumpTarget::Tail, &clamped, Some(0.0), false));

    // User wheel / drag / key input increments scroll_generation and sync checks generation == sent_gen.
    let view_mod = include_str!("mod.rs");
    assert!(view_mod.contains("generation == sent_gen && generation == self.scroll_generation"));
    assert!(view_mod.contains("self.timeline_scroll.detach_follow()"), "DetachedByReader must put ListState in FollowMode::Normal");
}

#[test]
fn local_row_ids_stay_monotonic_and_preserve_offset_during_streaming_without_server_id() {
    let mut state = ChatState::new();
    state.set_messages(vec![
        ChatMessage::new(Role::User, "turn 1"),
        ChatMessage::new(Role::Assistant, "turn 1 reply"),
        ChatMessage::new(Role::User, "turn 2"),
    ]);
    state.push_text("long streaming reply\n".repeat(40).as_str());
    let streaming_id = state.message_local_id(3).expect("local id for streaming row");
    let mut scroll = loaded_scroll(&state);

    // Anchor deep inside the streaming row (row 3, offset 320px), then grow text AND fold turn 1 simultaneously.
    // With old RowKey::MessageText { role, len, hash }, text growth broke exact match and zeroed offset_in_item!
    place_at(&scroll, 3, 320.0);
    state.push_text("more streamed tokens");
    assert_eq!(state.message_local_id(3), Some(streaming_id), "streaming push_text must keep stable local u64 ID");
    state.toggle_turn_fold(0);
    assert_eq!(scroll.sync_general(&state), SyncOutcome::Preserved);
    assert_eq!(top(&scroll), (2, 320.0), "stable local ID must preserve offset_in_item across structural remap + text growth");

    // History prefix prepend preserves existing local IDs for suffix messages.
    let mut with_prefix = vec![ChatMessage::new(Role::System, "older history")];
    with_prefix.extend(state.messages().iter().cloned());
    state.set_messages(with_prefix);
    assert_eq!(state.message_local_id(4), Some(streaming_id));

    // Unrelated conversation allocates strictly greater monotonic IDs and resets to bottom.
    let prev_max_id = (0..state.messages().len()).filter_map(|i| state.message_local_id(i)).max().unwrap();
    state.set_messages(conversation(4, "brand new session"));
    let new_min_id = (0..state.messages().len()).filter_map(|i| state.message_local_id(i)).min().unwrap();
    assert!(new_min_id > prev_max_id, "local IDs must be strictly monotonic across sessions");
    assert_eq!(scroll.sync_replace(&state), SyncOutcome::ResetToBottom);
}

#[test]
fn windows_120px_wheel_crossing_unmeasured_long_row_does_not_skip_row() {
    // Repro Root Cause A: from row 11 offset 10px, a single 120px upward Windows wheel tick
    // crosses unmeasured row 10 (hint ~98px) and lands in row 9. The old code anchored row 9
    // and completely skipped 4500px row 10!
    let raw = ListState::new(20, gpui::ListAlignment::Top, px(TIMELINE_OVERDRAW_PX))
        .with_uniform_item_height(px(ROW_HEIGHT_HINT));
    raw.scroll_to(ListOffset { item_ix: 11, offset_in_item: px(10.) });
    let pre = (11usize, 10.0_f32, -f32::from(raw.scroll_px_offset_for_scrollbar().y));

    raw.scroll_by(px(-120.));
    let after = raw.logical_scroll_top();
    assert_eq!(after.item_ix, 9, "120px step skips 98px hint of row 10 into row 9");

    let pending = detect_unmeasured_upward_entry(&raw, Some(pre), None)
        .expect("must anchor crossed unmeasured row 10");
    assert_eq!(pending.row, 10, "must anchor crossed row 10, not overshot row 9");
    assert!((pending.from_bottom - 110.0).abs() < 0.05, "remaining upward distance inside row 10 is 120 - 10 = 110px");

    // On next prepaint, row 10 is unmeasured while scroll_top is at row 9: resolve pulls back to row 10 to force measurement.
    let slot = std::cell::Cell::new(Some(pending));
    assert!(resolve_pending_upward_anchor(&raw, &slot, |_| true));
    assert_eq!(raw.logical_scroll_top(), ListOffset { item_ix: 10, offset_in_item: px(0.) });
    assert_eq!(slot.get(), Some(pending), "pending anchor must survive until row 10 has real measured bounds");

    // Once row 10 resolves to 4500px, compensation lands 110px above row 10's bottom (4390px).
    let off = compensate_upward_unmeasured(pending, 4500.0).expect("must compensate 4500px row");
    assert!((off - 4390.0).abs() < 0.1, "expected 4390px, got {off}");
}

#[test]
fn rapid_multi_tick_and_downward_nudge_during_async_parse_preserve_pending_anchor() {
    // Repro Root Causes B & C: while row 10 is still unmeasured (async >4KB markdown parse),
    // consecutive upward ticks and minor downward nudges must accumulate from_bottom instead
    // of wiping PendingUpwardAnchor.
    let raw = ListState::new(20, gpui::ListAlignment::Top, px(TIMELINE_OVERDRAW_PX))
        .with_uniform_item_height(px(ROW_HEIGHT_HINT));
    raw.scroll_to(ListOffset { item_ix: 11, offset_in_item: px(20.) });

    // Tick 1: -60px enters unmeasured row 10 (from_bottom = 40px).
    let pre1 = (11usize, 20.0_f32, -f32::from(raw.scroll_px_offset_for_scrollbar().y));
    raw.scroll_by(px(-60.));
    let p1 = detect_unmeasured_upward_entry(&raw, Some(pre1), None).expect("tick 1");
    assert_eq!(p1.row, 10);
    assert!((p1.from_bottom - 40.0).abs() < 0.05);

    // Tick 2 (same frame or before parse finishes): -30px stays inside row 10 (after.item_ix == pre_item).
    let top2 = raw.logical_scroll_top();
    let pre2 = (top2.item_ix, f32::from(top2.offset_in_item), -f32::from(raw.scroll_px_offset_for_scrollbar().y));
    raw.scroll_by(px(-30.));
    let p2 = detect_unmeasured_upward_entry(&raw, Some(pre2), Some(p1)).expect("tick 2 must accumulate, not wipe");
    assert_eq!(p2.row, 10);
    assert!((p2.from_bottom - 70.0).abs() < 0.05);

    // Tick 3: rapid upward -120px crosses row 10's small hint into row 9 before row 10 finishes parsing.
    let top3 = raw.logical_scroll_top();
    let pre3 = (top3.item_ix, f32::from(top3.offset_in_item), -f32::from(raw.scroll_px_offset_for_scrollbar().y));
    raw.scroll_by(px(-120.));
    let p3 = detect_unmeasured_upward_entry(&raw, Some(pre3), Some(p2)).expect("tick 3 must keep row 10 pending");
    assert_eq!(p3.row, 10);
    assert!((p3.from_bottom - 190.0).abs() < 0.05);

    // Downward nudge while anchored at row 10 subtracts from_bottom without wiping pending.
    raw.scroll_to(ListOffset { item_ix: 10, offset_in_item: px(10.) });
    let p4 = update_pending_upward_on_downward(&raw, Some(p3), 40.0).expect("downward nudge preserves pending");
    assert_eq!(p4.row, 10);
    assert!((p4.from_bottom - 150.0).abs() < 0.05);

    // Final real height = 3600px (overestimated/underestimated placeholder resolved): lands at 3600 - 150 = 3450px.
    let off = compensate_upward_unmeasured(p4, 3600.0).expect("compensates to real height");
    assert!((off - 3450.0).abs() < 0.1, "expected 3450px, got {off}");
}

#[test]
fn first_paint_does_not_wipe_measured_items_with_uniform_height_hints() {
    // Repro Root Cause D: canvas::prepaint used `w > 0.0 && prev_w != w` which fired on the very
    // first paint (prev_w == 0.0) and downgraded every freshly measured item back to Unmeasured.
    let view_mod = include_str!("mod.rs");
    assert!(
        view_mod.contains("if w > 0.0 && prev_w > 0.0 && prev_w != w { timeline_scroll::TimelineScroll::apply_height_hints(&list_for_canvas); }"),
        "apply_height_hints must only run on genuine width resize (prev_w > 0.0), never on first paint"
    );
    assert!(
        view_mod.contains("pre_wheel.set(None);"),
        "canvas paint must clear stale pre_wheel snapshot at frame boundary"
    );
}

#[test]
fn upward_scroll_crossing_measured_short_row_and_unmeasured_long_row_anchors_long_row() {
    // Repro Review Bug #2: row 12 is at offset 10px, row 11 is a MEASURED short user row (40px),
    // and row 10 is an UNMEASURED long assistant row (hint 98px, real 4500px).
    // A 160px upward scroll crosses row 12 (10px) + row 11 (40px) + row 10's 98px hint into row 9.
    // The downward scan from pre_item - 1 must subtract row 11's measured 40px and anchor row 10
    // with from_bottom = 160 - 10 - 40 = 110px (NOT skip row 10 and anchor row 9!).
    let pending = scan_crossed_upward_rows(9, 12, 160.0 - 10.0, |row| match row {
        11 => Some(40.0), // short measured user row
        10 => None,       // unmeasured 4500px long assistant row
        _ => None,
    })
    .expect("must anchor first unmeasured row 10 behind measured short row 11");
    assert_eq!(pending.row, 10, "must anchor row 10, not overshot row 9");
    assert!(
        (pending.from_bottom - 110.0).abs() < 0.05,
        "expected from_bottom = 110px (160 - 10 - 40), got {}",
        pending.from_bottom
    );

    // If multiple short measured rows sit above pre_item (e.g. row 11 = 40px, row 10 = 50px)
    // and remain (80px) is fully absorbed inside row 10, no unmeasured row was crossed -> None.
    assert_eq!(
        scan_crossed_upward_rows(9, 12, 80.0, |row| match row {
            11 => Some(40.0),
            10 => Some(50.0),
            _ => None,
        }),
        None
    );

    // Once row 10 is measured at 4500px, compensation lands at 4500 - 110 = 4390px.
    let off = compensate_upward_unmeasured(pending, 4500.0).expect("must compensate 4500px row");
    assert!((off - 4390.0).abs() < 0.1, "expected 4390px, got {off}");
}

#[test]
fn resolve_pending_upward_anchor_waits_for_row_readiness_before_consuming() {
    // Repro Review Bug #1: while async >4KB markdown parsing is still in flight
    // (`is_row_ready(10) == false`), resolve_pending_upward_anchor must NEVER consume the
    // pending anchor, and if scroll_top overshot above pending.row it pulls back to row 10
    // while keeping the anchor armed until parsing finishes.
    let raw = ListState::new(20, gpui::ListAlignment::Top, px(TIMELINE_OVERDRAW_PX))
        .with_uniform_item_height(px(ROW_HEIGHT_HINT));
    raw.scroll_to(ListOffset { item_ix: 9, offset_in_item: px(20.) });

    let pending = PendingUpwardAnchor {
        row: 10,
        used_height: ROW_HEIGHT_HINT,
        from_bottom: 110.0,
    };
    let slot = std::cell::Cell::new(Some(pending));

    // Not ready while overshot at row 9 -> pulls scroll_top back to row 10 and keeps slot armed.
    assert!(resolve_pending_upward_anchor(&raw, &slot, |ix| ix != 10));
    assert_eq!(raw.logical_scroll_top(), ListOffset { item_ix: 10, offset_in_item: px(0.) });
    assert_eq!(slot.get(), Some(pending), "must not consume pending anchor before row 10 is ready");

    // Still not ready while parked at row 10 -> no-op, keeps slot armed.
    assert!(!resolve_pending_upward_anchor(&raw, &slot, |ix| ix != 10));
    assert_eq!(slot.get(), Some(pending), "must remain armed until display_row_measurement_ready returns true");

    // Verify mod.rs wires display_row_measurement_ready into resolve_pending_upward_anchor.
    let view_mod = include_str!("mod.rs");
    assert!(
        view_mod.contains("this.display_row_measurement_ready(row, cx)"),
        "canvas::prepaint must pass display_row_measurement_ready to resolve_pending_upward_anchor"
    );
}
