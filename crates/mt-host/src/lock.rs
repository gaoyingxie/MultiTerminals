//! Taking a lock without letting a panic elsewhere take the state with it.
//!
//! A panic in one connection thread must not make a terminal permanently
//! unreachable. The state behind a poisoned lock is still the last thing that
//! happened, and refusing to read it turns a bug in one thread into a stuck
//! window — so poisoning is ignored, everywhere, by one helper.
//!
//! The daemon keeps the same rule for its own locks (`sessions::lock`), for the
//! same reason: terminals outlive the things talking to them.

use std::sync::{Mutex, MutexGuard};

pub trait LockOrRecover<T> {
    fn lock_or_recover(&self) -> MutexGuard<'_, T>;
}

impl<T> LockOrRecover<T> for Mutex<T> {
    fn lock_or_recover(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|e| e.into_inner())
    }
}
