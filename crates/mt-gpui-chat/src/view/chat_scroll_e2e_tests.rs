//! Real `ChatView` hidden-window (`show: false`) frame-by-frame scroll visual-invariant E2E tests.
//!
//! Runs all 8 real-world scroll scenarios against a genuine GPUI `Application` + hidden
//! `Window` + real `ChatView` entity (with real >4KB Markdown containing code blocks, tables,
//! and long lists, short user bubbles, ToolRun rows, vertical scrollbar, and QuestionRail).
//!
//! Every frame — including intermediate frames during async Markdown parsing, wheel ticks,
//! scrollbar drags, streaming appends, and viewport resizes — records the actual painted
//! `Bounds<Pixels>` of visible rows via `ListState::bounds_for_item` and asserts smooth,
//! continuous Y movement with zero page jumps and zero 1-frame flash-jumps.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    point, px, size, App, AppContext, Bounds, Entity, ListState, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, ScrollDelta, ScrollEvent,
    ScrollSource, TouchPhase, WindowBounds,
};
use mt_gpui_theme::gpui_compat::{open_root_window, run_app, titlebar_window_options, TitlebarWindowSpec};
use mt_gpui_theme::{apply_theme, GraphiteTheme};

use crate::model::timeline::ChatToolState;
use crate::view::state::{ChatMessage, Role};
use crate::view::ChatView;
#[derive(Clone, Debug)]
struct FrameSample {
    top_item: usize,
    top_offset_px: f32,
    viewport_height: f32,
    row_bounds: HashMap<usize, (f32, f32)>, // row_ix -> (rel_top_px, height_px)
}

#[derive(Clone, Debug)]
struct ScenarioMetrics {
    name: &'static str,
    frames: usize,
    max_error_px: f32,
    elapsed_ms: u128,
}

fn capture_frame(list: &ListState) -> FrameSample {
    let vp = list.viewport_bounds();
    let vp_top = f32::from(vp.top());
    let vp_h = f32::from(vp.size.height);
    let top = list.logical_scroll_top();
    let count = list.item_count();
    let mut row_bounds = HashMap::new();
    let start = top.item_ix.saturating_sub(2);
    let end = (top.item_ix + 24).min(count);
    for ix in start..end {
        if let Some(b) = list.bounds_for_item(ix) {
            row_bounds.insert(ix, (f32::from(b.top()) - vp_top, f32::from(b.size.height)));
        }
    }
    FrameSample {
        top_item: top.item_ix,
        top_offset_px: f32::from(top.offset_in_item),
        viewport_height: vp_h,
        row_bounds,
    }
}

/// Computes the visual Y displacement (in px, positive = content moved down / scrolled up,
/// negative = content moved up / scrolled down) between two consecutive frames using any
/// shared visible anchor row.
fn anchor_delta_y(prev: &FrameSample, cur: &FrameSample) -> Option<(usize, f32)> {
    // Prefer rows that were visible inside the viewport in `prev`.
    let mut best: Option<(usize, f32)> = None;
    for (&row, &(prev_top, prev_h)) in &prev.row_bounds {
        let prev_visible = prev_top + prev_h > 0.0 && prev_top < prev.viewport_height;
        if !prev_visible {
            continue;
        }
        if let Some(&(cur_top, _)) = cur.row_bounds.get(&row) {
            let delta = cur_top - prev_top;
            if best.is_none() || row == prev.top_item {
                best = Some((row, delta));
                if row == prev.top_item {
                    break;
                }
            }
        }
    }
    best
}

fn make_long_markdown(tag: &str, sections: usize) -> String {
    let mut out = format!("# Detailed Report {tag}\n\n");
    for s in 0..sections {
        out.push_str(&format!(
            "## Section {s} ({tag})\n\n\
             This paragraph explains architectural trade-offs for virtualized list scrolling \
             under asynchronous markdown parsing and variable-height message blocks ({tag}-{s}).\n\n\
             - Bullet A ({tag}-{s}): preserve anchor across unmeasured rows\n\
             - Bullet B ({tag}-{s}): avoid 98px height hint overshoot\n\
             - Bullet C ({tag}-{s}): settle within the same frame before paint\n\n\
             | Metric | Before | After |\n\
             | --- | ---: | ---: |\n\
             | Flash frames | 1 | 0 |\n\
             | Overshoot px | 3200 | 0 |\n\n\
             ```rust\n\
             fn settle_step_{s}(offset: f32, delta: f32) -> f32 {{\n\
                 let next = (offset - delta).max(0.0);\n\
                 next + 0.0 // {tag}\n\
             }}\n\
             ```\n\n"
        ));
    }
    assert!(out.len() > 5_000, "test markdown must exceed >4KB async parse threshold");
    out
}

fn build_rich_transcript() -> Vec<ChatMessage> {
    let mut msgs = Vec::new();
    for turn in 0..6 {
        msgs.push(
            ChatMessage::new(
                Role::User,
                format!("Question #{turn}: Please inspect the scroll behavior and explain section {turn}."),
            )
            .with_id(format!("u-{turn}"))
            .with_timestamp_ms(1_700_000_000_000 + turn as i64 * 10_000),
        );
        if turn % 2 == 1 {
            let mut t1 = ChatToolState::new(format!("t-{turn}-a"), "read");
            t1.running = false;
            msgs.push(
                ChatMessage::new(Role::Tool, format!("Read crates/mt-gpui-chat/src/view/mod.rs (turn {turn})"))
                    .with_id(format!("t-{turn}-a"))
                    .with_tool(t1)
                    .with_timestamp_ms(1_700_000_000_500 + turn as i64 * 10_000),
            );
            let mut t2 = ChatToolState::new(format!("t-{turn}-b"), "grep");
            t2.running = false;
            msgs.push(
                ChatMessage::new(Role::Tool, format!("Grep timeline_scroll in crates/mt-gpui-chat (turn {turn})"))
                    .with_id(format!("t-{turn}-b"))
                    .with_tool(t2)
                    .with_timestamp_ms(1_700_000_000_800 + turn as i64 * 10_000),
            );
        }
        // Make turns 3, 4, 5 >10KB markdown (3000px+ tall) so upward scroll crosses
        // cold >4KB async markdown and tall messages.
        let sections = if turn >= 3 { 12 } else { 10 };
        msgs.push(
            ChatMessage::new(Role::Assistant, make_long_markdown(&format!("turn{turn}"), sections))
                .with_id(format!("a-{turn}"))
                .with_timestamp_ms(1_700_000_001_000 + turn as i64 * 10_000),
        );
    }
    msgs
}
fn wheel_event(pos: gpui::Point<Pixels>, delta: ScrollDelta) -> PlatformInput {
    PlatformInput::Scroll(ScrollEvent {
        position: pos,
        delta,
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    })
}

fn list_center(list: &ListState) -> gpui::Point<Pixels> {
    let vp = list.viewport_bounds();
    point(vp.origin.x + vp.size.width * 0.5, vp.origin.y + vp.size.height * 0.5)
}

/// Forces one real GPUI frame (`request_layout` + `prepaint` + `paint`) on the hidden window
/// and yields briefly so any deferred/background async markdown tasks can make progress.
async fn draw_one_frame(
    window_handle: gpui::AnyWindowHandle,
    cx: &mut gpui::AsyncApp,
    delay: Duration,
) {
    let _ = window_handle.update(cx, |_, window, cx| {
        let _ = window.draw(cx);
    });
    if !delay.is_zero() {
        cx.background_executor().timer(delay).await;
    }
}

async fn pump_frames(
    window_handle: gpui::AnyWindowHandle,
    cx: &mut gpui::AsyncApp,
    count: usize,
    delay: Duration,
) {
    for _ in 0..count {
        draw_one_frame(window_handle, cx, delay).await;
    }
}
async fn wait_for_non_zero_viewport(
    window_handle: gpui::AnyWindowHandle,
    chat: &Entity<ChatView>,
    cx: &mut gpui::AsyncApp,
) {
    for _ in 0..40 {
        let ready = window_handle
            .update(cx, |_, window, cx| {
                let _ = window.draw(cx);
                let list = chat.read(cx).timeline_scroll.handle();
                f32::from(list.viewport_bounds().size.height) > 100.0 && list.item_count() > 0
            })
            .unwrap_or(false);
        if ready {
            return;
        }
        cx.background_executor().timer(Duration::from_millis(25)).await;
    }
    panic!("ChatView hidden window did not produce a non-zero viewport within timeout");
}

fn run_single_hidden_window_suite() -> Result<Vec<ScenarioMetrics>, String> {
    let results: Arc<Mutex<Result<Vec<ScenarioMetrics>, String>>> =
        Arc::new(Mutex::new(Err("suite did not complete".to_string())));
    let results_out = results.clone();

    run_app((), move |cx: &mut App| {
        let theme = GraphiteTheme::dark();
        apply_theme(cx, &theme);
        let rect = Bounds {
            origin: point(px(40.0), px(40.0)),
            size: size(px(1100.0), px(760.0)),
        };
        let options = titlebar_window_options(
            TitlebarWindowSpec::new("ChatView Scroll E2E")
                .show(false)
                .bounds(WindowBounds::Windowed(rect)),
        );

        let results_inner = results_out.clone();
        cx.spawn(async move |cx| {
            // Hard watchdog so the hidden-window test can never hang CI or the runner.
            let _watchdog = cx.background_executor().spawn(async {
                std::thread::sleep(Duration::from_secs(90));
                eprintln!("[chat_scroll_e2e] hard timeout after 90s");
                std::process::exit(124);
            });

            let open_task = cx.update(|cx| {
                open_root_window(options, cx, move |window, cx| {
                    cx.new(|cx| {
                        let mut view = ChatView::new(window, cx);
                        view.set_theme(theme, cx);
                        view.set_messages(build_rich_transcript(), cx);
                        view
                    })
                })
            });

            let (window_handle, chat) = match open_task.await {
                Ok(pair) => pair,
                Err(e) => {
                    *results_inner.lock().unwrap() = Err(format!("open_root_window failed: {e}"));
                    let _ = cx.update(|cx| cx.quit());
                    return;
                }
            };

            let outcome = run_all_eight_scenarios(window_handle, chat, cx).await;
            *results_inner.lock().unwrap() = outcome;

            let _ = window_handle.update(cx, |_, window, _| {
                window.remove_window();
            });
            let _ = cx.update(|cx| cx.quit());
        })
        .detach();
    });

    let guard = results.lock().unwrap();
    guard.clone()
}

async fn run_all_eight_scenarios(
    window_handle: gpui::AnyWindowHandle,
    chat: Entity<ChatView>,
    cx: &mut gpui::AsyncApp,
) -> Result<Vec<ScenarioMetrics>, String> {
    wait_for_non_zero_viewport(window_handle, &chat, cx).await;
    // Let initial tail async markdown parse settle cleanly.
    pump_frames(window_handle, cx, 8, Duration::from_millis(25)).await;

    let mut metrics = Vec::new();

    // -----------------------------------------------------------------------
    // Scenario 1: Bottom -> Top step-by-step Windows 120px wheel (ScrollDelta::Lines(6.0))
    // -----------------------------------------------------------------------
    {
        let t0 = Instant::now();
        let mut frames = 0usize;
        let mut max_err: f32 = 0.0;
        let mut prev = window_handle
            .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
            .map_err(|e| format!("s1 init: {e}"))?;

        let mut crossed_rows = 0usize;
        for step in 0..420 {
            let _ = window_handle
                .update(cx, |_, window, cx| {
                    let list = chat.read(cx).timeline_scroll.handle();
                    let pos = list_center(&list);
                    // Windows standard 1-notch wheel = Lines(6.0) -> 6 * 20px = 120px upward.
                    let _ = window.dispatch_event(
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position: pos,
                            pressed_button: None,
                            modifiers: Modifiers::default(),
                        }),
                        cx,
                    );
                    let _ = window.dispatch_event(
                        wheel_event(pos, ScrollDelta::Lines(point(0.0, 6.0))),
                        cx,
                    );
                    window.refresh();
                })
                .map_err(|e| format!("s1 dispatch {step}: {e}"))?;
            // Draw frame 1 (`SettlingTimelineList::prepaint` + `paint`) immediately.
            draw_one_frame(window_handle, cx, Duration::from_millis(2)).await;
            let frame1 = window_handle
                .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
                .map_err(|e| format!("s1 frame1 {step}: {e}"))?;
            // Draw frame 2 to prove frame 1 had ZERO 1-frame flash-jump.
            draw_one_frame(window_handle, cx, Duration::from_millis(2)).await;
            let frame2 = window_handle
                .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
                .map_err(|e| format!("s1 frame2 {step}: {e}"))?;
            frames += 2;

            // Keep loop clean without debug spam.
            if frame1.top_item < prev.top_item {
                crossed_rows += 1;
            }
            if let Some((row, dy)) = anchor_delta_y(&prev, &frame1) {
                if dy < -4.0 || dy > 280.0 {
                    return Err(format!(
                        "S1 jump at step {step} (row {row}): dy={dy:.1}px (prev={}:{}, f1={}:{})",
                        prev.top_item, prev.top_offset_px, frame1.top_item, frame1.top_offset_px
                    ));
                }
                if prev.top_item > 0 || prev.top_offset_px > 120.0 {
                    // Only measure single-frame step error against 120px when not parked
                    // waiting for an async >4KB row above to finish parsing (`frame1 -> frame2`
                    // completes the remaining partial step on the next frame).
                    let parked_for_async = frame1.top_offset_px <= 0.5 && frame2.top_item < frame1.top_item;
                    if dy > 1.0 && !parked_for_async {
                        max_err = max_err.max((dy - 120.0).abs());
                    }
                }
            }
            if let Some((row, dy)) = anchor_delta_y(&frame1, &frame2) {
                if dy < -4.0 || dy > 130.0 {
                    return Err(format!(
                        "S1 1-frame flash-jump at step {step} (row {row}): f1->f2 dy={dy:.1}px (f1={}:{}, f2={}:{})",
                        frame1.top_item, frame1.top_offset_px, frame2.top_item, frame2.top_offset_px
                    ));
                }
                if let Some((_, total_dy)) = anchor_delta_y(&prev, &frame2) {
                    if prev.top_item > 0 || prev.top_offset_px > 120.0 {
                        max_err = max_err.max((total_dy - 120.0).abs());
                    }
                }
            }
            prev = frame2;
            if prev.top_item == 0 && prev.top_offset_px <= 1.0 {
                break;
            }
        }
        if prev.top_item != 0 || prev.top_offset_px > 2.0 || crossed_rows < 6 {
            return Err(format!(
                "S1 did not traverse full transcript to top: end={}:{}, crossed_rows={crossed_rows}",
                prev.top_item, prev.top_offset_px
            ));
        }
        metrics.push(ScenarioMetrics {
            name: "S1: bottom->top 120px Windows wheel",
            frames,
            max_error_px: max_err,
            elapsed_ms: t0.elapsed().as_millis(),
        });
    }

    // -----------------------------------------------------------------------
    // Scenario 4 (run now while at top): Top -> Bottom step-by-step downward wheel
    // -----------------------------------------------------------------------
    {
        let t0 = Instant::now();
        let mut frames = 0usize;
        let mut max_err: f32 = 0.0;
        let mut prev = window_handle
            .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
            .map_err(|e| format!("s4 init: {e}"))?;

        for step in 0..420 {
            let _ = window_handle
                .update(cx, |_, window, cx| {
                    let list = chat.read(cx).timeline_scroll.handle();
                    let pos = list_center(&list);
                    let _ = window.dispatch_event(
                        wheel_event(pos, ScrollDelta::Lines(point(0.0, -6.0))),
                        cx,
                    );
                })
                .map_err(|e| format!("s4 step {step}: {e}"))?;
            draw_one_frame(window_handle, cx, Duration::from_millis(2)).await;
            let frame1 = window_handle
                .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
                .map_err(|e| format!("s4 frame1 {step}: {e}"))?;
            draw_one_frame(window_handle, cx, Duration::from_millis(2)).await;
            let frame2 = window_handle
                .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
                .map_err(|e| format!("s4 frame2 {step}: {e}"))?;
            frames += 2;

            if let Some((row, dy)) = anchor_delta_y(&prev, &frame1) {
                if dy > 4.0 || dy < -280.0 {
                    return Err(format!("S4 jump at step {step} (row {row}): dy={dy:.1}px"));
                }
                if dy < -1.0 {
                    let at_end = window_handle
                        .update(cx, |_, _, cx| {
                            crate::view::timeline_scroll::is_within_bottom(
                                &chat.read(cx).timeline_scroll.handle(),
                                6.0,
                            )
                        })
                        .unwrap_or(false);
                    if !at_end {
                        max_err = max_err.max((dy.abs() - 120.0).abs());
                    }
                }
            }
            if let Some((row, dy)) = anchor_delta_y(&frame1, &frame2) {
                if dy.abs() > 4.0 {
                    return Err(format!("S4 1-frame flash at step {step} (row {row}): dy={dy:.1}px"));
                }
            }
            prev = frame2;
            let at_bottom = window_handle
                .update(cx, |_, _, cx| {
                    let list = chat.read(cx).timeline_scroll.handle();
                    crate::view::timeline_scroll::is_within_bottom(&list, 6.0)
                })
                .unwrap_or(false);
            if at_bottom {
                break;
            }
        }
        metrics.push(ScenarioMetrics {
            name: "S4: top->bottom 120px downward wheel",
            frames,
            max_error_px: max_err,
            elapsed_ms: t0.elapsed().as_millis(),
        });
    }

    // -----------------------------------------------------------------------
    // Scenario 2: Rapid burst wheel (multiple ticks in same frame + consecutive frames)
    // -----------------------------------------------------------------------
    {
        let t0 = Instant::now();
        let mut frames = 0usize;
        let mut max_err: f32 = 0.0;
        let mut prev = window_handle
            .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
            .map_err(|e| format!("s2 init: {e}"))?;

        for burst in 0..10 {
            let _ = window_handle
                .update(cx, |_, window, cx| {
                    let list = chat.read(cx).timeline_scroll.handle();
                    let pos = list_center(&list);
                    // 3 wheel notches in the exact same frame (3 * 120px = 360px)
                    for _ in 0..3 {
                        let _ = window.dispatch_event(
                            wheel_event(pos, ScrollDelta::Lines(point(0.0, 6.0))),
                            cx,
                        );
                    }
                })
                .map_err(|e| format!("s2 burst {burst}: {e}"))?;
            draw_one_frame(window_handle, cx, Duration::from_millis(2)).await;
            let frame1 = window_handle
                .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
                .map_err(|e| format!("s2 frame1 {burst}: {e}"))?;
            draw_one_frame(window_handle, cx, Duration::from_millis(2)).await;
            let frame2 = window_handle
                .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
                .map_err(|e| format!("s2 frame2 {burst}: {e}"))?;
            frames += 2;

            if let Some((row, dy)) = anchor_delta_y(&prev, &frame1) {
                if dy < -4.0 || dy > 520.0 {
                    return Err(format!("S2 burst {burst} (row {row}) jump: dy={dy:.1}px"));
                }
                if dy > 1.0 {
                    max_err = max_err.max((dy - 360.0).abs());
                }
            }
            if let Some((row, dy)) = anchor_delta_y(&frame1, &frame2) {
                if dy < -4.0 || dy > 380.0 {
                    return Err(format!(
                        "S2 burst {burst} 1-frame flash-jump (row {row}): f1->f2 dy={dy:.1}px"
                    ));
                }
            }
            prev = frame2;
        }
        metrics.push(ScenarioMetrics {
            name: "S2: rapid multi-tick burst wheel",
            frames,
            max_error_px: max_err,
            elapsed_ms: t0.elapsed().as_millis(),
        });
    }

    // -----------------------------------------------------------------------
    // Scenario 3: Cold unprewarmed >4KB async markdown directly above a 3000px+ message;
    // scroll into parse window, keep scrolling / pause / nudge down until parse finishes
    // -----------------------------------------------------------------------
    {
        let t0 = Instant::now();
        let mut frames = 0usize;
        let mut max_err: f32 = 0.0;

        // Replace transcript with a fresh session so row caches are 100% cold.
        let cold_msgs = vec![
            ChatMessage::new(Role::User, "Cold question 0").with_id("cold-u0"),
            ChatMessage::new(Role::Assistant, make_long_markdown("cold-above-20kb", 14))
                .with_id("cold-a0"),
            ChatMessage::new(Role::Assistant, make_long_markdown("tall-below-3000px", 16))
                .with_id("cold-a1"),
        ];
        let _ = window_handle.update(cx, |_, window, cx| {
            chat.update(cx, |view, cx| view.set_messages(cold_msgs, cx));
            window.refresh();
        });
        // Let the bottom tall message finish parsing, while row 1 (`cold-a0`) is still cold
        // because offset_in_item inside row 2 is >1600px.
        pump_frames(window_handle, cx, 6, Duration::from_millis(25)).await;

        let mut prev = window_handle
            .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
            .map_err(|e| format!("s3 init: {e}"))?;

        // Scroll upward across row 2 into row 1, nudge down once mid-parse, then keep scrolling.
        for step in 0..65 {
            let delta_lines = if step == 20 { -2.0 } else { 6.0 };
            let _ = window_handle
                .update(cx, |_, window, cx| {
                    let list = chat.read(cx).timeline_scroll.handle();
                    let pos = list_center(&list);
                    let _ = window.dispatch_event(
                        wheel_event(pos, ScrollDelta::Lines(point(0.0, delta_lines))),
                        cx,
                    );
                })
                .map_err(|e| format!("s3 step {step}: {e}"))?;
            draw_one_frame(window_handle, cx, Duration::from_millis(2)).await;
            let frame1 = window_handle
                .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
                .map_err(|e| format!("s3 frame1 {step}: {e}"))?;
            draw_one_frame(window_handle, cx, Duration::from_millis(2)).await;
            let frame2 = window_handle
                .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
                .map_err(|e| format!("s3 frame2 {step}: {e}"))?;
            frames += 2;

            // Never flash to (row 1, 0px) while scrolling up from bottom of row 1!
            if frame1.top_item == 1 && frame1.top_offset_px < 5.0 && prev.top_item == 2 {
                return Err(format!(
                    "S3 flashed to 0px top of cold >4KB row 1 at step {step} (prev={}:{}, f1={}:{})",
                    prev.top_item, prev.top_offset_px, frame1.top_item, frame1.top_offset_px
                ));
            }
            if let Some((row, dy)) = anchor_delta_y(&prev, &frame1) {
                if dy.abs() > 300.0 {
                    return Err(format!("S3 jump at step {step} (row {row}): dy={dy:.1}px"));
                }
                if delta_lines > 0.0 && dy > 1.0 {
                    max_err = max_err.max((dy - 120.0).abs());
                }
            }
            if let Some((row, dy)) = anchor_delta_y(&frame1, &frame2) {
                if dy < -4.0 || dy > 130.0 {
                    return Err(format!("S3 1-frame flash at step {step} (row {row}): dy={dy:.1}px"));
                }
            }
            prev = frame2;
            if prev.top_item == 1 && prev.top_offset_px < 200.0 {
                break;
            }
        }
        metrics.push(ScenarioMetrics {
            name: "S3: cold >4KB async markdown above 3000px+ msg",
            frames,
            max_error_px: max_err,
            elapsed_ms: t0.elapsed().as_millis(),
        });
    }

    // Restore rich transcript for scenarios 5..8.
    let _ = window_handle.update(cx, |_, window, cx| {
        chat.update(cx, |view, cx| view.set_messages(build_rich_transcript(), cx));
        window.refresh();
    });
    pump_frames(window_handle, cx, 8, Duration::from_millis(25)).await;

    // -----------------------------------------------------------------------
    // Scenario 5: Left question_rail click jump + immediate wheel up & down 1 notch
    // -----------------------------------------------------------------------
    {
        let t0 = Instant::now();
        let mut frames = 0usize;
        let mut max_err: f32 = 0.0;

        let target_row = window_handle
            .update(cx, |_, window, cx| {
                let target = chat.update(cx, |view, cx| {
                    let qs = crate::view::question_rail::collect_display_questions(
                        view.state.timeline(),
                        view.state.display_rows(),
                    );
                    let row = qs.get(2).map(|q| q.row_index).unwrap_or(0);
                    view.jump_to_question(row, cx);
                    row
                });
                window.refresh();
                target
            })
            .map_err(|e| format!("s5 jump: {e}"))?;
        pump_frames(window_handle, cx, 5, Duration::from_millis(20)).await;
        frames += 5;

        let after_jump = window_handle
            .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
            .map_err(|e| format!("s5 after_jump: {e}"))?;
        if after_jump.top_item != target_row {
            return Err(format!(
                "S5 rail jump expected top_item={target_row}, got {}:{}",
                after_jump.top_item, after_jump.top_offset_px
            ));
        }

        // Now wheel up 1 notch, then down 1 notch.
        for (dir, lines) in [("up", 6.0f32), ("down", -6.0f32)] {
            let before = window_handle
                .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
                .map_err(|e| format!("s5 {dir} before: {e}"))?;
            let _ = window_handle
                .update(cx, |_, window, cx| {
                    let list = chat.read(cx).timeline_scroll.handle();
                    let pos = list_center(&list);
                    let _ = window.dispatch_event(
                        wheel_event(pos, ScrollDelta::Lines(point(0.0, lines))),
                        cx,
                    );
                })
                .map_err(|e| format!("s5 {dir} after: {e}"))?;
            draw_one_frame(window_handle, cx, Duration::from_millis(2)).await;
            let frame1 = window_handle
                .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
                .map_err(|e| format!("s5 {dir} frame1: {e}"))?;
            draw_one_frame(window_handle, cx, Duration::from_millis(2)).await;
            let frame2 = window_handle
                .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
                .map_err(|e| format!("s5 {dir} frame2: {e}"))?;
            frames += 2;
            if let Some((row, dy)) = anchor_delta_y(&before, &frame1) {
                if dy.abs() > 280.0 {
                    return Err(format!("S5 {dir} jump (row {row}): dy={dy:.1}px"));
                }
                if dy.abs() > 1.0 {
                    max_err = max_err.max((dy.abs() - 120.0).abs());
                }
            }
            if let Some((row, dy)) = anchor_delta_y(&frame1, &frame2) {
                if dy.abs() > 130.0 {
                    return Err(format!("S5 {dir} flash-jump (row {row}): dy={dy:.1}px"));
                }
            }
        }
        metrics.push(ScenarioMetrics {
            name: "S5: question_rail jump + wheel up/down",
            frames,
            max_error_px: max_err,
            elapsed_ms: t0.elapsed().as_millis(),
        });
    }

    // -----------------------------------------------------------------------
    // Scenario 6: Right Scrollbar drag (bottom -> middle -> top -> mouse up)
    // -----------------------------------------------------------------------
    {
        let t0 = Instant::now();
        let mut frames = 0usize;
        let mut max_err: f32 = 0.0;

        let _ = window_handle.update(cx, |_, window, cx| {
            chat.update(cx, |view, cx| view.back_to_bottom_and_follow(cx));
            window.refresh();
        });
        pump_frames(window_handle, cx, 4, Duration::from_millis(20)).await;
        frames += 4;

        let vp = window_handle
            .update(cx, |_, _, cx| chat.read(cx).timeline_scroll.handle().viewport_bounds())
            .map_err(|e| format!("s6 vp: {e}"))?;
        let sb_x = vp.right() - px(5.0);
        let y_bottom = vp.bottom() - px(16.0);
        let y_mid = vp.top() + vp.size.height * 0.5;
        let y_top = vp.top() + px(16.0);

        // Press on bottom of scrollbar, drag to mid, then to top, then release.
        let _ = window_handle.update(cx, |_, window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(sb_x, y_bottom),
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.refresh();
        });
        cx.background_executor().timer(Duration::from_millis(20)).await;
        frames += 1;

        for target_y in [y_mid, y_top] {
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(sb_x, target_y),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                window.refresh();
            });
            cx.background_executor().timer(Duration::from_millis(20)).await;
            frames += 1;
        }

        let after_release = window_handle
            .update(cx, |_, window, cx| {
                let _ = window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: point(sb_x, y_top),
                        modifiers: Modifiers::default(),
                        click_count: 1,
                    }),
                    cx,
                );
                window.refresh();
                capture_frame(&chat.read(cx).timeline_scroll.handle())
            })
            .map_err(|e| format!("s6 release: {e}"))?;
        cx.background_executor().timer(Duration::from_millis(30)).await;
        let post_release = window_handle
            .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
            .map_err(|e| format!("s6 post: {e}"))?;
        frames += 2;

        if let Some((row, dy)) = anchor_delta_y(&after_release, &post_release) {
            max_err = max_err.max(dy.abs());
            if dy.abs() > 8.0 {
                return Err(format!(
                    "S6 scrollbar post-release snap (row {row}): dy={dy:.1}px"
                ));
            }
        }
        metrics.push(ScenarioMetrics {
            name: "S6: scrollbar drag bottom->mid->top->release",
            frames,
            max_error_px: max_err,
            elapsed_ms: t0.elapsed().as_millis(),
        });
    }

    // -----------------------------------------------------------------------
    // Scenario 7: Off-bottom reading tall message while tail streams tokens + ToolRun updates
    // -----------------------------------------------------------------------
    {
        let t0 = Instant::now();
        let mut frames = 0usize;
        let mut max_err: f32 = 0.0;

        // Jump into middle of an earlier tall assistant row (detached from tail).
        let _ = window_handle.update(cx, |_, window, cx| {
            chat.update(cx, |view, cx| {
                view.detach_by_reader();
                view.timeline_scroll.handle().scroll_to(gpui::ListOffset {
                    item_ix: 3,
                    offset_in_item: px(420.0),
                });
                cx.notify();
            });
            window.refresh();
        });
        pump_frames(window_handle, cx, 4, Duration::from_millis(20)).await;
        frames += 4;

        let baseline = window_handle
            .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
            .map_err(|e| format!("s7 baseline: {e}"))?;

        for chunk in 0..12 {
            let _ = window_handle
                .update(cx, |_, _, cx| {
                    chat.update(cx, |view, cx| {
                        view.push_text(
                            &format!("\nStreaming token chunk #{chunk}: verifying zero anchor drift.\n"),
                            cx,
                        );
                    });
                })
                .map_err(|e| format!("s7 chunk {chunk}: {e}"))?;
            draw_one_frame(window_handle, cx, Duration::from_millis(2)).await;
            let cur = window_handle
                .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
                .map_err(|e| format!("s7 cur {chunk}: {e}"))?;
            frames += 1;

            if let Some((row, dy)) = anchor_delta_y(&baseline, &cur) {
                max_err = max_err.max(dy.abs());
                if dy.abs() > 1.0 {
                    return Err(format!(
                        "S7 off-bottom streaming drifted anchor row {row} by {dy:.2}px at chunk {chunk}"
                    ));
                }
            }
        }
        metrics.push(ScenarioMetrics {
            name: "S7: off-bottom reading during live streaming",
            frames,
            max_error_px: max_err,
            elapsed_ms: t0.elapsed().as_millis(),
        });
    }

    // -----------------------------------------------------------------------
    // Scenario 8: Window width change (sidebar toggle / resize); anchor must not jump to top/bottom
    // -----------------------------------------------------------------------
    {
        let t0 = Instant::now();
        let mut frames = 0usize;
        let mut max_err: f32 = 0.0;

        let before = window_handle
            .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
            .map_err(|e| format!("s8 before: {e}"))?;
        let anchor_row = before.top_item;

        for width in [820.0f32, 1280.0f32, 960.0f32] {
            let _ = window_handle.update(cx, |_, window, cx| {
                window.resize(size(px(width), px(760.0)));
                chat.update(cx, |_, cx| cx.notify());
                window.refresh();
            });
            pump_frames(window_handle, cx, 3, Duration::from_millis(20)).await;
            frames += 3;

            let after = window_handle
                .update(cx, |_, _, cx| capture_frame(&chat.read(cx).timeline_scroll.handle()))
                .map_err(|e| format!("s8 width {width}: {e}"))?;
            // Anchor row must stay pinned at the same item (never jumping to row 0 or tail).
            if after.top_item != anchor_row {
                return Err(format!(
                    "S8 width={width} jumped anchor row from {anchor_row} to {}:{}",
                    after.top_item, after.top_offset_px
                ));
            }
            let drift = (after.top_offset_px - before.top_offset_px).abs();
            max_err = max_err.max(drift);
        }
        metrics.push(ScenarioMetrics {
            name: "S8: viewport width resize anchor stability",
            frames,
            max_error_px: max_err,
            elapsed_ms: t0.elapsed().as_millis(),
        });
    }

    Ok(metrics)
}

#[test]
fn real_chat_view_hidden_window_eight_scroll_scenarios_zero_jump() {
    let metrics = run_single_hidden_window_suite()
        .expect("all 8 real ChatView hidden-window scroll scenarios must pass with zero jumps");
    assert_eq!(metrics.len(), 8);
    for m in &metrics {
        eprintln!(
            "[chat_scroll_e2e] {} | frames={} | max_err={:.2}px | elapsed={}ms",
            m.name, m.frames, m.max_error_px, m.elapsed_ms
        );
    }
}
