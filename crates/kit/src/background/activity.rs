// SPDX-License-Identifier: AGPL-3.0-only
//! What each worker is doing now, for a status view. It decides nothing and is never stored.
use psys_types::At;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Doing {
    /// Selecting or carrying out a step.
    Working,
    /// Nothing is due.
    #[default]
    Idle,
    /// Work is left and the worker will ask again.
    Waiting(&'static str),
    /// It starts no more work in this process.
    Stopped,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    pub doing: Doing,
    /// Steps committed since this process opened.
    pub steps: u64,
    /// Attempts in a row that did not finish a step. A finished one resets it.
    pub failures: u32,
    /// The start of the last scan that found nothing due.
    pub caught_up: Option<At>,
}

/// A view of every worker of one `Background`, by engine name. Copies share it.
#[derive(Clone, Debug, Default)]
pub struct Activities(Arc<Mutex<BTreeMap<String, Activity>>>);

impl Activities {
    /// The named engine, or none if no worker runs for it.
    pub fn of(&self, engine: &str) -> Option<Activity> {
        self.0.lock().ok()?.get(engine).copied()
    }

    pub(super) fn update(&self, engine: &str, change: impl FnOnce(&mut Activity)) {
        // A view must never stop the work it describes.
        if let Ok(mut all) = self.0.lock() {
            change(all.entry(engine.into()).or_default());
        }
    }
}
