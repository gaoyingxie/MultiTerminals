//! Phase 5 perf harness: 1000-message ChatView timeline scrolled every frame
//! in a real GPUI window.
//!
//! Seeds 1000 mixed markdown/code messages through `ChatView::set_messages`,
//! then scrolls the timeline by a small pixel delta on each rendered frame via
//! `ChatView::scroll_timeline_by`, driven by `window.request_animation_frame()`.
//! The root view counts its own `Render` calls as frames.
//!
//! Prints:
//!   [perf] chat_scroll messages=1000 frames=<n> elapsed_ms=<ms> fps=<fps>

use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    div, px, size, Bounds, Context, Entity, Render, Window, WindowBounds,
};
use mt_gpui_chat::view::{ChatMessage, ChatView, Role};
use mt_gpui_theme::gpui_compat::{
    open_root_window, run_app, titlebar_window_options, TitlebarWindowSpec,
};
use mt_gpui_theme::{apply_theme, DARK};

const MESSAGE_COUNT: usize = 1000;
const RUN_MS: u128 = 3_000;
const WARMUP_FRAMES: u64 = 12;
const SCROLL_DELTA: f32 = -32.0;

fn seed_messages() -> Vec<ChatMessage> {
    let mut messages = Vec::with_capacity(MESSAGE_COUNT);
    for i in 0..MESSAGE_COUNT {
        if i % 2 == 0 {
            messages.push(ChatMessage::new(
                Role::User,
                format!(
                    "Question #{i}: how does the **timeline** scroll with {i} messages and `code` highlights?"
                ),
            ));
        } else {
            let text = format!(
                "## Answer #{i}\n\n\
                 Here is a **bold** summary with `inline code` for message {i}.\n\n\
                 ```rust\n\
                 fn answer_{i}(n: usize) -> usize {{\n    let total = n + {i};\n    total * 2\n}}\n\
                 ```\n\n\
                 - first item for {i}\n\
                 - second item with [link](https://example.com/{i})\n\
                 - final item\n"
            );
            messages.push(ChatMessage::new(Role::Assistant, text));
        }
    }
    messages
}

struct PerfChat {
    chat: Entity<ChatView>,
    messages: usize,
    frames: u64,
    scrolled_frames: u64,
    started: Option<Instant>,
    warmup_frames: u64,
    warmup_done: bool,
    finished: bool,
    last_frame_at: Option<Instant>,
    slow_frames: u64,
    max_delta_ms: f64,
}

impl Render for PerfChat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames += 1;

        if !self.warmup_done {
            // First frame lays out the seeded timeline; the following warm-up
            // frames scroll it and fill the markdown/highlight caches before
            // the timed run starts.
            self.warmup_frames += 1;
            if self.warmup_frames > 1 {
                self.chat
                    .update(cx, |chat, cx| chat.scroll_timeline_by(SCROLL_DELTA, cx));
            }
            if self.warmup_frames >= WARMUP_FRAMES {
                self.warmup_done = true;
            }
            window.request_animation_frame();
        } else if !self.finished {
            let frame_start = Instant::now();
            if self.started.is_none() {
                self.started = Some(frame_start);
            } else if let Some(last) = self.last_frame_at {
                let delta_ms = frame_start.saturating_duration_since(last).as_secs_f64() * 1000.0;
                if delta_ms > self.max_delta_ms {
                    self.max_delta_ms = delta_ms;
                }
                if delta_ms > 20.0 {
                    self.slow_frames += 1;
                }
            }
            self.last_frame_at = Some(frame_start);
            self.scrolled_frames += 1;
            self.chat
                .update(cx, |chat, cx| chat.scroll_timeline_by(SCROLL_DELTA, cx));

            let elapsed = self.started.map(|s| s.elapsed()).unwrap_or_default();
            if elapsed.as_millis() >= RUN_MS {
                self.finished = true;
                let elapsed_ms = elapsed.as_millis().max(1);
                let fps = self.scrolled_frames as f64 * 1000.0 / elapsed_ms as f64;
                println!(
                    "[perf] chat_scroll messages={} frames={} elapsed_ms={} fps={:.1}",
                    self.messages, self.scrolled_frames, elapsed_ms, fps
                );
                println!(
                    "[perf] chat_deltas warmup_frames={} slow_frames={} max_delta_ms={:.1}",
                    self.warmup_frames, self.slow_frames, self.max_delta_ms
                );
                cx.spawn(async move |_this, cx| {
                    cx.background_executor().timer(Duration::from_millis(200)).await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
            } else {
                window.request_animation_frame();
            }
        }

        div().size_full().child(self.chat.clone())
    }
}

fn main() {
    run_app(gpui_kit::assets::Assets, move |cx| {
        apply_theme(cx, &DARK);

        let window_options = titlebar_window_options(
            TitlebarWindowSpec::new("MultiTerminals perf chat scroll")
                .bounds(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1280.), px(820.)),
                    cx,
                )))
                .min_size(size(px(760.), px(480.))),
        );

        open_root_window(window_options, cx, move |window, cx| {
                let chat = cx.new(|cx| ChatView::new(window, cx));
                let messages = seed_messages();
                let count = messages.len();
                chat.update(cx, |view, cx| {
                    view.set_theme(DARK, cx);
                    view.set_messages(messages, cx);
                });
                cx.new(|_| PerfChat {
                    chat,
                    messages: count,
                    frames: 0,
                    scrolled_frames: 0,
                    started: None,
                    warmup_frames: 0,
                    warmup_done: false,
                    finished: false,
                    last_frame_at: None,
                    slow_frames: 0,
                    max_delta_ms: 0.0,
                })
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
