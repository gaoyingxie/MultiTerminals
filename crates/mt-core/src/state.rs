//! The app's live state, and the two things that happen to it — ported from the
//! Electron main process at the Tauri cutover.
//!
//! The TypeScript version had one `let state` at module scope and a `setTimeout`
//! for the debounce, because there is one main process and one event loop. Here the
//! same facts are behind a lock, because a `#[tauri::command]` runs on a worker
//! thread and the debounced writer runs on a thread of its own. The discipline is
//! unchanged: **nothing outside this module writes `workspace.json`**, and every
//! mutation announces itself through `schedule_save`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::events::{EventSink, HostEvent};
use crate::git::read_project_git_structure;
use crate::lock::LockOrRecover;
use crate::log;
use crate::paths;
use crate::state_file::{load_state_from, save_state_to};
use crate::types::{
    PersistedState, Project, ProjectRecord, PtyDataEvent, Settings, Theme, WindowBounds,
};
use crate::which::is_dir;

/// Coalesce rapid state changes into one write, at most a few per second.
const SAVE_DEBOUNCE_MS: u64 = 400;

/// The window's label. `window.rs` creates it under this name.
pub const MAIN_WINDOW: &str = "main";

/// Geometry of the main window as the UI shell sees it, in physical pixels.
///
/// The shell reports what the OS window manager says; `App` keeps the CSS-pixel
/// conversion and the maximized/minimized rule in one place so both the Tauri and
/// GPUI shells persist bounds identically.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WindowMetrics {
    Normal {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        scale_factor: f64,
    },
    Maximized,
    Minimized,
}

/// Everything `App` needs from the UI shell, replacing the old `AppHandle` field.
///
/// Events go through [`EventSink`] (`state:error`, `projects:gitProject`,
/// `pty:exit`); the remaining methods cover what used to be direct Tauri calls:
/// delivering `pty:data` onto the page's channel, reading the window geometry,
/// and painting the OS-drawn window background.
pub trait ShellBridge: EventSink {
    /// Deliver pty output to the page. `false` means no channel or subscription
    /// accepted it, so `pty_sink` must ack the daemon on the page's behalf.
    fn send_pty_data(&self, payload: PtyDataEvent) -> bool;

    /// Current window geometry, or `None` when no window exists.
    fn window_metrics(&self) -> Option<WindowMetrics>;

    /// Repaint the window background from the theme's `#rrggbb` canvas colour.
    fn set_window_background(&self, hex: &str);
}

/// Shell bridge for headless runs and tests: drops events, no window, no page.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopShellBridge;

impl EventSink for NoopShellBridge {
    fn emit(&self, _event: HostEvent) {}
}

impl ShellBridge for NoopShellBridge {
    fn send_pty_data(&self, _payload: PtyDataEvent) -> bool {
        false
    }

    fn window_metrics(&self) -> Option<WindowMetrics> {
        None
    }

    fn set_window_background(&self, _hex: &str) {}
}

pub struct App {
    state: Mutex<PersistedState>,
    /// Non-null while the last workspace write failed, so the window can say so.
    state_error: Mutex<Option<String>>,
    /// Set once the shell exists. Held rather than passed in, because the
    /// debounced writer runs on a thread that is nobody's command.
    bridge: OnceLock<Arc<dyn ShellBridge>>,
    save_pending: AtomicBool,
    sweep: Mutex<SweepState>,
    /// The daemon client, once the shell has one. `None` before `main` builds it and
    /// after a build where there was no daemon binary to point at.
    pty: Mutex<Option<Arc<crate::pty_client::PtyClient>>>,
    /// Set once the close was agreed to (the page answered, or the user pressed X a
    /// second time): the next request closes instead of asking. See `claim_close`.
    closing: AtomicBool,
    /// When the question was last put to the page.
    ///
    /// Tauri delivers ONE press of the X as TWO `CloseRequested` events — measured
    /// 2 ms apart in `app.log` — so a request that arrives this soon after the last
    /// one is the same press and must not be treated as an answer. Without that
    /// distinction the duplicate found `closing` set and closed the window the
    /// prompt was just opened on.
    asked_at: Mutex<Option<Instant>>,
}

/// What to do with a `CloseRequested` — the shell's answer to `App::claim_close`.
#[derive(Debug)]
pub enum CloseAsk {
    /// Nothing has been asked yet: prevent the close and put the question to the page.
    Ask,
    /// The other half of a press already asked about: prevent it, ask nothing.
    AlreadyAsking,
    /// Let the window close.
    Close,
}

/// How soon after the question a `CloseRequested` still counts as the same press.
///
/// Generous on purpose: the measured duplicate is 2 ms, the cost of treating a
/// genuine second press as a duplicate is one more click, and the cost of the
/// reverse is a window that closes with the prompt open on it.
const DUPLICATE_CLOSE: Duration = Duration::from_millis(500);

#[derive(Default)]
struct SweepState {
    running: bool,
    queued: bool,
}

impl SweepState {
    fn request(&mut self) -> bool {
        if self.running {
            self.queued = true;
            false
        } else {
            self.running = true;
            true
        }
    }

    fn finish_pass(&mut self) -> bool {
        if self.queued {
            self.queued = false;
            true
        } else {
            self.running = false;
            false
        }
    }
}

impl App {
    /// Build the app state, reading `workspace.json` the way `config.ts` did:
    /// load, log a problem, then repair anything this build cannot use.
    pub fn load() -> App {
        App::load_with(Arc::new(NoopShellBridge))
    }

    /// Build the app state with the shell's bridge already installed, so no
    /// early event (or the debounced writer) can run before the window exists.
    pub fn load_with(bridge: Arc<dyn ShellBridge>) -> App {
        let outcome = load_state_from(&paths::state_path());
        if let Some(problem) = &outcome.problem {
            let kept = match &outcome.kept_as {
                Some(p) => format!("kept as {}", p.display()),
                None => "could not be set aside".to_string(),
            };
            log::log(
                "config",
                &format!("workspace.json unreadable, {kept}"),
                Some(problem),
            );
        }

        let bridge_cell = OnceLock::new();
        let _ = bridge_cell.set(bridge);
        App {
            state: Mutex::new(outcome.state),
            state_error: Mutex::new(None),
            bridge: bridge_cell,
            save_pending: AtomicBool::new(false),
            sweep: Mutex::new(SweepState::default()),
            pty: Mutex::new(None),
            closing: AtomicBool::new(false),
            asked_at: Mutex::new(None),
        }
    }

    fn emit_host(&self, event: HostEvent) {
        if let Some(bridge) = self.bridge.get() {
            bridge.emit(event);
        }
    }

    /// Hand the shell its daemon client. Called once, from `main`'s setup.
    pub fn set_pty_client(&self, client: Arc<crate::pty_client::PtyClient>) {
        *self.pty.lock_or_recover() = Some(client);
    }

    /// The daemon client, for the pty commands. `None` only before setup or when the
    /// build has no daemon binary to start.
    pub fn pty(&self) -> Option<Arc<crate::pty_client::PtyClient>> {
        self.pty.lock_or_recover().clone()
    }

    /// Where the daemon client hands terminal traffic: output onto the page's
    /// `Channel`, exits onto the `pty:exit` event the shim already listens for.
    ///
    /// Built here rather than in `pty_client.rs` so that module stays what it is — a
    /// protocol client — and this stays the one place that knows how this app talks to
    /// its window.
    pub fn pty_sink(self: &Arc<Self>) -> crate::pty_client::Sink {
        use crate::pty_client::PtyEvent;
        let app = Arc::clone(self);
        Arc::new(move |event: PtyEvent| match event {
            PtyEvent::Data(payload) => {
                let id = payload.id.clone();
                let chars = payload.data.encode_utf16().count() as u32;
                let delivered = app
                    .bridge
                    .get()
                    .is_some_and(|bridge| bridge.send_pty_data(payload));
                if !delivered {
                    if let Some(client) = app.pty() {
                        client.ack(&id, chars);
                    }
                }
            }
            PtyEvent::Exit(payload) => {
                app.emit_host(HostEvent::PtyExit(payload));
            }
        })
    }

    /// Let go of the daemon without touching its terminals: the exit path.
    ///
    /// The app going away is a detach. Every running `claude`, build and watcher stays
    /// alive in the daemon, which is the entire reason the daemon is a separate process.
    pub fn disconnect_pty(&self) {
        if let Some(client) = self.pty() {
            client.disconnect();
        }
    }

    /// Decide what this `CloseRequested` is, and say who handles it.
    ///
    /// The window's X does not mean one thing here: closing can leave every shell
    /// running for the next launch or end them, and only the page knows what is
    /// running. So the first request is answered with `Ask` — the caller prevents
    /// the close and puts the question to the page — and the page's answer comes
    /// back through `close_decision`.
    ///
    /// Three cases have to be told apart, and this is the only place that can:
    /// a press nobody has asked about yet (`Ask`), the second half of a press
    /// already asked about (`AlreadyAsking` — Tauri delivers one click as two
    /// events), and a press that arrives while the question is still unanswered
    /// (`Close` — the user insisting, or a page that will never answer; a wedged
    /// webview must not leave a window that cannot be closed).
    pub fn claim_close(&self) -> CloseAsk {
        if self.closing.load(Ordering::SeqCst) {
            return CloseAsk::Close;
        }
        let mut asked = self.asked_at.lock_or_recover();
        match *asked {
            None => {
                *asked = Some(Instant::now());
                CloseAsk::Ask
            }
            Some(at) if at.elapsed() < DUPLICATE_CLOSE => CloseAsk::AlreadyAsking,
            Some(_) => CloseAsk::Close,
        }
    }

    /// Record that the close was agreed to, so the request it is about to make
    /// closes instead of asking — the answer to the question, from either side.
    ///
    /// Needed because the answer arrives while `asked_at` is still recent enough to
    /// look like a duplicate press: without this, answering instantly would have the
    /// window's own close request swallowed as "already asking".
    pub fn allow_close(&self) {
        self.closing.store(true, Ordering::SeqCst);
    }

    /// Put the question back after it was backed out of, so the next X asks again.
    pub fn release_close(&self) {
        self.closing.store(false, Ordering::SeqCst);
        *self.asked_at.lock_or_recover() = None;
    }

    /// End every terminal, then let go of the daemon: the close prompt's other answer.
    ///
    /// `disconnect_pty` is the same sequence minus the ending, which is the whole
    /// difference between the two answers. Order matters: the daemon answers the
    /// shutdown before it exits, so the sessions are already gone by the time the
    /// pipe closes — nothing here is a race against the window disappearing.
    pub fn kill_all_terminals(&self) {
        if let Some(client) = self.pty() {
            client.shutdown();
            client.disconnect();
        }
    }


    /// A copy of the whole state, for a command that needs to read several fields
    /// and must not hold the lock while it does.
    pub fn snapshot(&self) -> PersistedState {
        self.state.lock_or_recover().clone()
    }

    pub fn state_error(&self) -> Option<String> {
        self.state_error.lock_or_recover().clone()
    }

    pub fn settings(&self) -> Settings {
        self.state.lock_or_recover().settings.clone()
    }

    /// Mutate the state under the lock, then ask for a save.
    ///
    /// Every mutation in `commands.rs` goes through here, which is what keeps "the
    /// file is written after a change" a property of the type rather than a rule
    /// each handler has to remember.
    pub fn update<R>(self: &Arc<Self>, f: impl FnOnce(&mut PersistedState) -> R) -> R {
        let out = {
            let mut guard = self.state.lock_or_recover();
            f(&mut guard)
        };
        self.schedule_save();
        out
    }

    /// Read the state under the lock without asking for a save.
    pub fn read<R>(&self, f: impl FnOnce(&PersistedState) -> R) -> R {
        let guard = self.state.lock_or_recover();
        f(&guard)
    }

    /// Coalesce rapid state changes into one write, at most a few per second.
    ///
    /// One thread per pending window, guarded by an atomic rather than a timer
    /// handle: the thread clears the flag and does the write, so a change that
    /// arrives while it sleeps is simply absorbed into that write.
    pub fn schedule_save(self: &Arc<Self>) {
        if self.save_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let app = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(SAVE_DEBOUNCE_MS));
            app.save_pending.store(false, Ordering::SeqCst);
            app.write_state();
        });
    }

    /// Write state, and tell the renderer when the write did not work.
    ///
    /// A failure here means everything the user has arranged — every project, every
    /// tab, every remembered layout — exists only in this process's memory, and in a
    /// packaged build there is no console for the error to land in. So it goes to
    /// the two places the user actually has: `app.log`, and a line in the sidebar.
    /// Only CHANGES are announced, so a disk that stays full does not send a message
    /// per save, and the recovery is announced too — a warning that never clears is
    /// a warning people learn to ignore.
    pub fn write_state(&self) {
        // The window's geometry is main's to own: the renderer's `saveState` keeps
        // whatever main last wrote (see `save_state` in commands.rs).
        if let Some(bounds) = self.capture_bounds() {
            self.state.lock_or_recover().window = bounds;
        }

        let failure = {
            let guard = self.state.lock_or_recover();
            save_state_to(&paths::state_path(), &guard)
        };
        if let Some(reason) = &failure {
            log::log("config", "failed to persist state", Some(reason));
        }

        let next = failure.map(|f| format!("could not save your workspace: {f}"));
        let mut current = self.state_error.lock_or_recover();
        if *current == next {
            return;
        }
        if next.is_none() && current.is_some() {
            log::log("config", "state writes are working again", None);
        }
        *current = next.clone();
        drop(current);

        self.emit_host(HostEvent::StateError(next));
    }

    /// Write immediately, for the exit path where a pending debounce would be lost.
    pub fn flush_save(&self) {
        self.write_state();
    }

    /// The restored geometry and its DPI, so un-maximizing looks right.
    fn capture_bounds(&self) -> Option<WindowBounds> {
        let metrics = self.bridge.get()?.window_metrics()?;

        match metrics {
            WindowMetrics::Maximized | WindowMetrics::Minimized => {
                // `getNormalBounds()` has no Tauri equivalent: `outer_position` and
                // `inner_size` report the MAXIMIZED rect, so storing those would make
                // un-maximizing restore a full-screen "floating" window. The last known
                // normal bounds are what we already have on disk, and they are the
                // honest answer.
                let mut bounds = self.state.lock_or_recover().window.clone();
                if matches!(metrics, WindowMetrics::Maximized) {
                    bounds.maximized = true;
                }
                Some(bounds)
            }
            WindowMetrics::Normal {
                x,
                y,
                width,
                height,
                scale_factor,
            } => {
                // The shell reports physical pixels; everything the app stores is CSS
                // pixels, because that is what the renderer reads back out of
                // `getBoundingClientRect` and what the drag and layout arithmetic in
                // app.ts works in.
                let scale = scale_factor;
                Some(WindowBounds {
                    x: Some(x / scale),
                    y: Some(y / scale),
                    width: width / scale,
                    height: height / scale,
                    maximized: false,
                    scale_factor: Some(scale),
                })
            }
        }
    }

    /// One project's git structure, ready to hand the renderer.
    pub fn hydrate_structure(&self, record: &ProjectRecord) -> Project {
        let base = Project {
            record: record.clone(),
            git_pending: false,
            exists: false,
            git_ok: false,
            git_error: None,
            worktrees: Vec::new(),
        };

        if !is_dir(std::path::Path::new(&record.path)) {
            return base;
        }
        let git = read_project_git_structure(&record.path);
        Project {
            record: record.clone(),
            git_pending: false,
            exists: true,
            git_ok: git.git_ok,
            git_error: git.git_error,
            worktrees: git.worktrees,
        }
    }

    /// Probe every project's git state and stream the answers back.
    ///
    /// Asking again while one runs COALESCES into one extra pass rather than being
    /// ignored, so the last request always wins and a refresh during a sweep is not
    /// lost. A project added or removed mid-sweep is picked up by the queued re-run
    /// rather than being iterated over mid-flight.
    pub fn sweep_git(self: &Arc<Self>) {
        if !self.sweep.lock_or_recover().request() {
            return;
        }

        let app = Arc::clone(self);
        std::thread::spawn(move || {
            loop {
                // Snapshot: projects added or removed while we probe must not be
                // iterated mid-flight.
                let records = app.read(|s| s.projects.clone());
                for record in records {
                    let project = app.hydrate_structure(&record);
                    // Stop streaming at a project the user deleted during the sweep.
                    let still_there =
                        app.read(|s| s.projects.iter().any(|p| p.id == project.record.id));
                    if !still_there {
                        continue;
                    }
                    app.emit_host(HostEvent::GitProject(project));
                }
                if !app.sweep.lock_or_recover().finish_pass() {
                    break;
                }
            }
        });
    }

    /// Tell the renderer the theme changed, for the two things it cannot paint: the
    /// window's own background (what the OS draws before a byte of the page runs)
    /// and the taskbar's view of the icon.
    pub fn apply_theme_to_window(&self, theme: Theme) {
        let Some(bridge) = self.bridge.get() else {
            return;
        };
        bridge.set_window_background(theme.canvas());
    }
}

/// `#rrggbb` from the theme table, as RGBA bytes.
pub fn parse_hex_color(hex: &str) -> [u8; 4] {
    let raw = hex.trim_start_matches('#');
    let n = u32::from_str_radix(raw, 16).unwrap_or(0);
    [
        ((n >> 16) & 0xff) as u8,
        ((n >> 8) & 0xff) as u8,
        (n & 0xff) as u8,
        255,
    ]
}

// ---------------------------------------------------------------------------
// A note where `repairSettings` used to be
// ---------------------------------------------------------------------------
//
// The Electron main process had a `repairSettings` pass whose whole job was to catch a
// `settings.theme` this build cannot paint — a value written by a newer build and
// then downgraded from, or typed into workspace.json by hand — and put the default
// back. It existed because the Electron renderer's `THEME_COLORS[theme]` was a lookup
// that THREW on an unknown name (that table is gone — Rust owns the two canvas colours
// now, and `Theme::canvas` cannot miss), and the first thing to do that lookup was
// `createWindow`, so the app died with no window, no dialog and no way to recover.
//
// There is nothing to repair here: `Theme` is a Rust enum, so a theme this build
// does not have cannot be deserialized into the state at all, and `state_file.rs`
// falls back to the default at the point of reading. The failure mode is
// unrepresentable rather than handled — which is the better version of the fix, and
// the reason this file has one function fewer than its TypeScript twin.

pub use mt_host::{is_uuid, mint_id, mint_uuid_v4};
#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    struct TestBridge {
        metrics: Mutex<Option<WindowMetrics>>,
        backgrounds: Mutex<Vec<String>>,
        events: Mutex<Vec<&'static str>>,
        delivers: AtomicBool,
    }

    impl EventSink for TestBridge {
        fn emit(&self, event: HostEvent) {
            self.events.lock_or_recover().push(event.wire_name());
        }
    }

    impl ShellBridge for TestBridge {
        fn send_pty_data(&self, _payload: PtyDataEvent) -> bool {
            self.delivers.load(Ordering::SeqCst)
        }

        fn window_metrics(&self) -> Option<WindowMetrics> {
            *self.metrics.lock_or_recover()
        }

        fn set_window_background(&self, hex: &str) {
            self.backgrounds.lock_or_recover().push(hex.to_string());
        }
    }

    fn test_app(metrics: Option<WindowMetrics>) -> (Arc<App>, Arc<TestBridge>) {
        let bridge = Arc::new(TestBridge {
            metrics: Mutex::new(metrics),
            backgrounds: Mutex::new(Vec::new()),
            events: Mutex::new(Vec::new()),
            delivers: AtomicBool::new(false),
        });
        let bridge_cell = OnceLock::new();
        let _ = bridge_cell.set(Arc::clone(&bridge) as Arc<dyn ShellBridge>);
        let app = Arc::new(App {
            state: Mutex::new(PersistedState::default()),
            state_error: Mutex::new(None),
            bridge: bridge_cell,
            save_pending: AtomicBool::new(false),
            sweep: Mutex::new(SweepState::default()),
            pty: Mutex::new(None),
            closing: AtomicBool::new(false),
            asked_at: Mutex::new(None),
        });
        (app, bridge)
    }
    #[test]
    fn rapidly_minted_ids_are_unique() {
        let ids: HashSet<String> = (0..10_000).map(|_| mint_id("p")).collect();
        assert_eq!(ids.len(), 10_000);
    }

    #[test]
    fn refresh_requests_coalesce_without_losing_the_last_one() {
        let mut sweep = SweepState::default();
        assert!(sweep.request());
        assert!(!sweep.request());
        assert!(!sweep.request());
        assert!(sweep.finish_pass());
        assert!(!sweep.request());
        assert!(sweep.finish_pass());
        assert!(!sweep.finish_pass());
        assert!(sweep.request());
        assert!(!sweep.finish_pass());
    }

    #[test]
    fn close_request_sequence_distinguishes_duplicate_press_and_answer() {
        let (app, _) = test_app(None);
        assert!(matches!(app.claim_close(), CloseAsk::Ask));
        assert!(matches!(app.claim_close(), CloseAsk::AlreadyAsking));
        app.release_close();
        assert!(matches!(app.claim_close(), CloseAsk::Ask));
        app.allow_close();
        assert!(matches!(app.claim_close(), CloseAsk::Close));
        app.release_close();
        assert!(matches!(app.claim_close(), CloseAsk::Ask));
    }

    #[test]
    fn capture_bounds_converts_physical_pixels_and_keeps_last_bounds_when_maximized() {
        let metrics = WindowMetrics::Normal {
            x: 200.0,
            y: 100.0,
            width: 1600.0,
            height: 900.0,
            scale_factor: 2.0,
        };
        let (app, bridge) = test_app(Some(metrics));
        let bounds = app.capture_bounds().expect("normal metrics produce bounds");
        assert_eq!(bounds.x, Some(100.0));
        assert_eq!(bounds.y, Some(50.0));
        assert_eq!(bounds.width, 800.0);
        assert_eq!(bounds.height, 450.0);
        assert!(!bounds.maximized);
        assert_eq!(bounds.scale_factor, Some(2.0));

        // Remember these as the last normal bounds, then report maximized.
        app.state.lock_or_recover().window = bounds.clone();
        *bridge.metrics.lock_or_recover() = Some(WindowMetrics::Maximized);
        let maximized = app.capture_bounds().unwrap();
        assert_eq!(maximized.x, bounds.x);
        assert_eq!(maximized.y, bounds.y);
        assert_eq!(maximized.width, bounds.width);
        assert_eq!(maximized.height, bounds.height);
        assert!(maximized.maximized);

        // `write_state` stores the captured bounds; minimized then keeps that flag.
        app.state.lock_or_recover().window = maximized;
        *bridge.metrics.lock_or_recover() = Some(WindowMetrics::Minimized);
        let minimized = app.capture_bounds().unwrap();
        assert!(minimized.maximized);
        assert_eq!(minimized.width, bounds.width);

        *bridge.metrics.lock_or_recover() = None;
        assert!(app.capture_bounds().is_none());
    }

    #[test]
    fn apply_theme_routes_canvas_colour_to_the_shell_bridge() {
        let (app, bridge) = test_app(None);
        app.apply_theme_to_window(Theme::Light);
        app.apply_theme_to_window(Theme::Dark);
        assert_eq!(
            *bridge.backgrounds.lock_or_recover(),
            vec!["#f2f2f4".to_string(), "#101114".to_string()]
        );
        assert_eq!(parse_hex_color("#f2f2f4"), [0xf2, 0xf2, 0xf4, 255]);
        assert_eq!(parse_hex_color("zz"), [0, 0, 0, 255]);
    }
}
