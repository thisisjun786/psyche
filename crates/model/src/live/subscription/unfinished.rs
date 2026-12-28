// SPDX-License-Identifier: MIT
//! Work that must finish even though its caller has gone. It runs on threads
//! of its own, because a runtime drops its tasks when it shuts down.
use std::{
    sync::{Condvar, Mutex, PoisonError},
    time::Duration,
};

static COUNT: Mutex<usize> = Mutex::new(0);
static CHANGED: Condvar = Condvar::new();

/// Counts as unfinished until it is dropped.
pub(super) struct Unfinished(());

impl Unfinished {
    pub fn new() -> Self {
        *COUNT.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Self(())
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        *COUNT.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        CHANGED.notify_all();
    }
}

/// Wait until stopped clients have ended and renewed sign-ins are saved.
///
/// Call this before the program exits. It blocks for at most `limit` and
/// returns whether everything finished.
pub fn settle(limit: Duration) -> bool {
    let count = COUNT.lock().unwrap_or_else(PoisonError::into_inner);
    let waited = CHANGED.wait_timeout_while(count, limit, |count| *count > 0);
    *waited.unwrap_or_else(PoisonError::into_inner).0 == 0
}
