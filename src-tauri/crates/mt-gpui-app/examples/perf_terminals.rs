//! Phase 5 perf harness: 14 idle `TerminalView` entities in a real GPUI window.
//!
//! Prints `PERF_TERMINALS_READY pid=<pid> frames=<n>` once the first frame has
//! painted (printed on the second render, after the first frame was presented)
//! and stays alive for a few seconds so `scripts/gpui-perf.ps1` can read
//! `PrivateMemorySize64` / `WorkingSet64` from `Get-Process`.
//!
//! Run from the workspace with a release build:
//!   cargo build --release -p mt-gpui-app --example perf_terminals --locked --offline
//!   src-tauri/target/release/examples/perf_terminals.exe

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

const TERMINAL_COUNT: usize = 14;
const KEEP_ALIVE: Duration = Duration::from_secs(5);

struct PerfTerminals {
    terminals: Vec<Entity<TerminalView>>,
    frames: u64,
    reported: bool,
    started: Instant,
}

impl Render for PerfTerminals {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames += 1;
        if !self.reported {
            if self.frames >= 2 {
                self.reported = true;
                println!(
                    "PERF_TERMINALS_READY pid={} frames={} started_ms={}",
                    std::process::id(),
                    self.frames,
                    self.started.elapsed().as_millis()
                );
                cx.spawn(async move |_this, cx| {
                    cx.background_executor().timer(KEEP_ALIVE).await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
            } else {
                window.request_animation_frame();
            }
        }

        let mut grid = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(DARK.canvas.to_hsla());
        for chunk in self.terminals.chunks(2) {
            let mut row = div().flex_1().min_h_0().flex().flex_row();
            for terminal in chunk {
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .child(terminal.clone()),
                );
            }
            grid = grid.child(row);
        }
        grid
    }
}

fn main() {
    let started = Instant::now();
    run_app(gpui_kit::assets::Assets, move |cx| {
        apply_theme(cx, &DARK);

        let window_options = titlebar_window_options(
            TitlebarWindowSpec::new("MultiTerminals perf terminals")
                .bounds(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1280.), px(820.)),
                    cx,
                )))
                .min_size(size(px(760.), px(480.))),
        );

        open_root_window(window_options, cx, move |_window, cx| {
                let mut terminals = Vec::with_capacity(TERMINAL_COUNT);
                for i in 0..TERMINAL_COUNT {
                    let terminal = cx.new(|cx| {
                        let mut view = TerminalView::new(DARK, cx);
                        let banner = format!(
                            "\x1b[32mterm {i}\x1b[0m ~ $ echo idle\r\n\
                             idle shell banner {i}\r\n\
                             line two for terminal {i}\r\n\
                             line three for terminal {i}\r\n\
                             \x1b[36mterm {i}\x1b[0m ~ $ "
                        );
                        view.feed(banner.as_bytes(), cx);
                        view
                    });
                    terminals.push(terminal);
                }
                cx.new(|_| PerfTerminals {
                    terminals,
                    frames: 0,
                    reported: false,
                    started,
                })
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
