// SPDX-License-Identifier: AGPL-3.0-only
//! The speaking tests poll on one thread. Other tests keep the real clock.
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

thread_local! {
    static TIME: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub(super) fn now() -> Instant {
    TIME.get().unwrap_or_else(Instant::now)
}

pub(super) fn freeze() -> impl Drop {
    struct Restore(Option<Instant>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TIME.set(self.0);
        }
    }
    Restore(TIME.replace(Some(Instant::now())))
}

pub(super) fn advance(by: Duration) {
    TIME.set(Some(TIME.get().expect("freeze first") + by));
}
