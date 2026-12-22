//! Phase 5 perf harness: full-speed ANSI stream through one 160x40
//! `TerminalView` in a real GPUI window.
//!
//! Each rendered frame feeds one chunk of colored text with CJK glyphs into the
//! terminal, driven by `window.request_animation_frame()`. After a fixed byte
//! budget the stream ends with a clear-screen + unique marker; the marker is
//! verified against the terminal grid (`Terminal::screen_text`) so a dropped
//! tail cannot pass.
//!
//! Prints:
//!   [perf] ansi_frames bytes=<total> frames=<n> elapsed_ms=<ms> fps=<fps> marker=<ok>

use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    div, px, size, Bounds, Context, Entity, Render, Window, WindowBounds,
};
use mt_gpui_terminal::TerminalView;
use mt_gpui_theme::gpui_compat::{
    open_root_window, run_app, titlebar_window_options, TitlebarWindowSpec,
};
use mt_gpui_theme::{apply_theme, DARK};

const CHUNK_BYTES: usize = 64 * 1024;
const TARGET_BYTES: usize = 24 * 1024 * 1024;
const MIN_ELAPSED_MS: u128 = 3_000;
const WARMUP_FRAMES: u64 = 12;
const MARKER: &str = "PERF_ANSI_MARKER_7c1f9a2e";

fn make_chunk(seed: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(CHUNK_BYTES + 512);
    let mut line = 0usize;
    while out.len() < CHUNK_BYTES {
        let fg = 31 + ((seed + line) % 6);
        let bg = if line.is_multiple_of(3) { "" } else { "\x1b[48;5;236m" };
        let text = format!(
            "\x1b[{fg}m{seed:02}:{line:06}\x1b[0m {bg}\x1b[1;33m中文日本語テスト\x1b[0m \
             abcdefghijklmnopqrstuvwxyz 0123456789 ~!@#$%^&*()_+-=[]{{}}|;:',.<>/?\r\n"
        );
        out.extend_from_slice(text.as_bytes());
        line += 1;
    }
    out
}

struct PerfAnsi {
    view: Entity<TerminalView>,
    chunks: Vec<Vec<u8>>,
    chunk_index: usize,
    bytes_total: usize,
    frames: u64,
    stream_frames: u64,
    started: Option<Instant>,
    warmup_frames: u64,
    warmup_done: bool,
    finished: bool,
    last_frame_at: Option<Instant>,
    slow_frames: u64,
    max_delta_ms: f64,
}

impl Render for PerfAnsi {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames += 1;

        if !self.warmup_done {
            // First frame lets layout/prepaint resize the terminal to 200x50;
            // the following warm-up frames fill the glyph atlas and shader
            // caches before the timed stream starts.
            self.warmup_frames += 1;
            if self.warmup_frames > 1 {
                let chunk = &self.chunks[(self.warmup_frames as usize) % self.chunks.len()];
                let chunk = chunk.clone();
                self.view.update(cx, |view, cx| view.feed(&chunk, cx));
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
            self.stream_frames += 1;
            let chunk = &self.chunks[self.chunk_index % self.chunks.len()];
            let chunk = chunk.clone();
            self.view.update(cx, |view, cx| view.feed(&chunk, cx));
            self.bytes_total += chunk.len();
            self.chunk_index += 1;

            let elapsed = self.started.map(|s| s.elapsed()).unwrap_or_default();
            let tail = format!(
                "\x1b[0m\x1b[2J\x1b[H\x1b[1;32m{MARKER}\x1b[0m\r\nfull-speed stream complete\r\n"
            );
            if (self.bytes_total >= TARGET_BYTES && elapsed.as_millis() >= MIN_ELAPSED_MS)
                || elapsed > Duration::from_secs(30)
            {
                self.view.update(cx, |view, cx| view.feed(tail.as_bytes(), cx));
                self.bytes_total += tail.len();
                self.finished = true;
                let marker_ok = self
                    .view
                    .read(cx)
                    .terminal()
                    .screen_text()
                    .contains(MARKER);
                let elapsed_ms = elapsed.as_millis().max(1);
                let fps = self.stream_frames as f64 * 1000.0 / elapsed_ms as f64;
                println!(
                    "[perf] ansi_frames bytes={} frames={} elapsed_ms={} fps={:.1} marker={}",
                    self.bytes_total,
                    self.stream_frames,
                    elapsed_ms,
                    fps,
                    marker_ok
                );
                println!(
                    "[perf] ansi_deltas warmup_frames={} slow_frames={} max_delta_ms={:.1}",
                    self.warmup_frames, self.slow_frames, self.max_delta_ms
                );
                // Let the final frame present before quitting.
                cx.spawn(async move |_this, cx| {
                    cx.background_executor().timer(Duration::from_millis(200)).await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
            } else {
                window.request_animation_frame();
            }
        }

        div().size_full().child(self.view.clone())
    }
}

fn main() {
    run_app(gpui_kit::assets::Assets, move |cx| {
        apply_theme(cx, &DARK);

        let window_options = titlebar_window_options(
            TitlebarWindowSpec::new("MultiTerminals perf ANSI")
                .bounds(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1360.), px(820.)),
                    cx,
                )))
                .min_size(size(px(760.), px(480.))),
        );

        open_root_window(window_options, cx, move |_window, cx| {
                let view = cx.new(|cx| {
                    let mut view = TerminalView::new(DARK, cx);
                    view.terminal_mut().resize(160, 40);
                    view
                });
                let chunks = (0..4).map(make_chunk).collect();
                cx.new(|_| PerfAnsi {
                    view,
                    chunks,
                    chunk_index: 0,
                    bytes_total: 0,
                    frames: 0,
                    stream_frames: 0,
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
