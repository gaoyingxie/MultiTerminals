//! One app per data directory — `index.ts:909`'s `requestSingleInstanceLock`, with the one
//! change the test harness needs.
//!
//! Two instances sharing a `workspace.json` take turns overwriting each other's state: the
//! second one reads it, both write it, and whichever saves last wins with an arrangement
//! that omits whatever the other did. That is the behaviour this module restores — phase 2
//! shipped without it, and it was the only place the Tauri shell did LESS than the Electron
//! one.
//!
//! # Why not `tauri-plugin-single-instance`
//!
//! It keys on the app's identifier, which is a constant — so the suites could not run while
//! the developer had the app open: `scripts/ui-check.ps1` and `tests/test-daemon.mjs`
//! launch the shell with `MT_USER_DATA_DIR` pointing at a throwaway fixture, the plugin
//! would hand that launch to the real instance, the fixture launch would exit immediately,
//! and every suite would fail for a reason that has nothing to do with the code under test.
//! (That is exactly why phase 2 left this out.)
//!
//! Keyed by the DATA DIRECTORY instead, the problem does not exist: the fixture launches
//! claim a name of their own, the developer's instance keeps its own, and the two never
//! meet. It also happens to be the honest key — "two windows on one workspace" is the
//! failure being prevented, and the data directory is what names a workspace.
//!
//! # The shape
//!
//! A named mutex holds the claim; a named event is how a second launch says "come to the
//! front". The first instance waits on the event in a thread of its own and focuses its
//! window when it fires — the Tauri equivalent of Electron's `second-instance` event.

use std::path::Path;

#[cfg(windows)]
mod platform {
    use super::*;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
        INFINITE,
    };

    pub struct Guard {
        mutex: HANDLE,
        event: HANDLE,
    }

    unsafe impl Send for Guard {}
    unsafe impl Sync for Guard {}

    impl Drop for Guard {
        fn drop(&mut self) {
            // Closing the mutex handle is what releases the claim, and destroying the last
            // handle is what removes the object — so a crash needs no cleanup either.
            unsafe {
                CloseHandle(self.event);
                CloseHandle(self.mutex);
            }
        }
    }

    pub enum Instance {
        /// This process owns the data directory's claim. Hold the guard for as long as the
        /// app runs: dropping it lets another instance in.
        First(Box<Guard>),
        AlreadyRunning,
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The kernel object names for a data directory.
    ///
    /// `Local\` rather than `Global\`: two users on one machine may each run their own copy
    /// against their own `%APPDATA%`, and a global name would make the second one exit.
    /// The directory itself cannot go in the name — a kernel object name is 260 characters
    /// and may not contain a backslash — so it is hashed, and the hash is stable because it
    /// only has to be the same between two launches of the same build.
    pub(super) fn names(data_dir: &Path) -> (String, String) {
        // Flattened before hashing, for the reason `agent_process::normalize_dir` exists:
        // Windows does not care about case or about which separator a path was written
        // with, so a name that did would call one directory two.
        let flattened = data_dir.to_string_lossy().to_lowercase().replace('\\', "/");
        let flattened = flattened.trim_end_matches('/');

        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in flattened.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        let base = format!("Local\\MultiTerminals-{hash:016x}");
        (base.clone(), format!("{base}-second"))
    }

    /// Claim the data directory, or report that somebody holds it.
    pub fn claim(data_dir: &Path) -> Instance {
        let (mutex_name, event_name) = names(data_dir);
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, wide(&mutex_name).as_ptr()) };
        if mutex.is_null() {
            // No claim could be made at all: running is better than refusing to start, and
            // the alternative is an app that will not open because a kernel object name was
            // rejected.
            crate::log::log("boot", "could not create the single-instance mutex", None);
            return Instance::First(Box::new(Guard {
                mutex,
                event: std::ptr::null_mut(),
            }));
        }
        let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if already {
            unsafe { CloseHandle(mutex) };
            return Instance::AlreadyRunning;
        }

        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, wide(&event_name).as_ptr()) };
        Instance::First(Box::new(Guard { mutex, event }))
    }

    /// Ask the instance that holds the claim to come to the front. `false` when there is
    /// nobody to ask — a crash between its claim and its exit — in which case the caller
    /// still exits, because the mutex says the workspace is taken.
    pub fn signal_existing(data_dir: &Path) -> bool {
        let (_, event_name) = names(data_dir);
        let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, wide(&event_name).as_ptr()) };
        if event.is_null() {
            return false;
        }
        let signalled = unsafe { SetEvent(event) } != 0;
        unsafe { CloseHandle(event) };
        signalled
    }

    /// Call `on_second` every time another launch asks this instance to show itself.
    ///
    /// The event is auto-reset, so each `SetEvent` wakes this thread exactly once and the
    /// next launch is a new wake — no queue to drain, and no way for a burst of launches to
    /// leave a stale signal behind.
    ///
    /// The guard is `'static` because that is what the claim is: `Box::leak`ed in `main`,
    /// where it lives until the process exits and the kernel closes its handle. Dropping it
    /// earlier would let a second instance in while this one is still running.
    pub fn watch_for_second_instance(guard: &'static Guard, on_second: impl Fn() + Send + 'static) {
        if guard.event.is_null() {
            return;
        }
        // Through `usize`, because a `HANDLE` is a raw pointer and raw pointers are not
        // `Send` — the kernel object behind it is process-wide and safe to wait on from any
        // thread, and the guard (which owns it) lives as long as the process does.
        let event = guard.event as usize;
        std::thread::spawn(move || loop {
            let event = event as HANDLE;
            if unsafe { WaitForSingleObject(event, INFINITE) } != WAIT_OBJECT_0 {
                return;
            }
            on_second();
        });
    }
}

#[cfg(windows)]
pub use platform::{claim, signal_existing, watch_for_second_instance, Guard, Instance};

/// Everything that is not Windows has no claim to make: the app is Windows-only, and a
/// build that cannot run here should still compile.
#[cfg(not(windows))]
pub struct Guard;

#[cfg(not(windows))]
pub enum Instance {
    First(Box<Guard>),
    AlreadyRunning,
}

#[cfg(not(windows))]
pub fn claim(_data_dir: &Path) -> Instance {
    Instance::First(Box::new(Guard))
}

#[cfg(not(windows))]
pub fn signal_existing(_data_dir: &Path) -> bool {
    false
}

#[cfg(not(windows))]
pub fn watch_for_second_instance(_guard: &'static Guard, _on_second: impl Fn() + Send + 'static) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn names_for(dir: &str) -> (String, String) {
        #[cfg(windows)]
        {
            platform::names(&PathBuf::from(dir))
        }
        #[cfg(not(windows))]
        {
            (String::new(), String::new())
        }
    }

    #[test]
    #[cfg(windows)]
    fn one_data_directory_means_one_name_however_it_is_spelled() {
        // The same directory, in the two spellings the app and the harness use.
        assert_eq!(
            names_for("C:\\Users\\x\\AppData\\Roaming\\MultiTerminals").0,
            names_for("c:/users/x/appdata/roaming/multiterminals").0
        );
    }

    #[test]
    #[cfg(windows)]
    fn two_data_directories_never_meet() {
        // The whole reason this module does not use the plugin: a fixture launch and the
        // developer's own instance must not claim the same name.
        let app = names_for("C:\\Users\\x\\AppData\\Roaming\\MultiTerminals").0;
        let fixture = names_for("C:\\Users\\x\\AppData\\Local\\Temp\\mt-ui-check\\userdata").0;
        assert_ne!(app, fixture);
    }

    #[test]
    #[cfg(windows)]
    fn the_name_is_a_legal_kernel_object_name() {
        let (mutex, event) = names_for("C:\\Users\\x");
        assert!(mutex.starts_with("Local\\"));
        assert!(mutex.len() < 260);
        assert_ne!(mutex, event);
        assert!(event.ends_with("-second"));
    }

    #[test]
    #[cfg(windows)]
    fn a_second_claim_on_the_same_directory_is_refused_and_the_first_is_released_on_drop() {
        // A directory of this test's own, so a developer's running app is not disturbed and
        // the two claims below cannot collide with another test.
        let dir = std::env::temp_dir().join(format!("mt-single-instance-{}", std::process::id()));
        match claim(&dir) {
            Instance::First(guard) => {
                assert!(
                    matches!(claim(&dir), Instance::AlreadyRunning),
                    "the second claim must lose"
                );
                assert!(
                    signal_existing(&dir),
                    "and it must be able to ask the first to show itself"
                );
                drop(guard);
                // With the guard gone the name is free again, which is what makes a crash
                // need no cleanup.
                assert!(matches!(claim(&dir), Instance::First(_)));
            }
            Instance::AlreadyRunning => panic!("nobody else can hold this directory"),
        }
    }
}
