// SPDX-License-Identifier: AGPL-3.0-only
use std::{collections::VecDeque, fs, path::Path};
use tokio::sync::watch;

pub const AFTER_APPEND: i32 = 86;

/// The control run and recovery write freely. During fault injection repeat
/// only the order of the two writers, so neither can sync past the crash
/// boundary while the other is recording it. The tests compare actual batches.
#[derive(Clone)]
pub struct WriteOrder(Option<watch::Sender<VecDeque<bool>>>);

impl WriteOrder {
    pub fn new(dir: &Path, kill: Option<usize>) -> Self {
        Self(kill.map(|point| {
            // A deliberate exit at the permission gate can split a run.
            let done = fs::read_to_string(dir.join("trace"))
                .unwrap_or_default()
                .lines()
                .count();
            let order = fs::read_to_string(dir.join("order")).unwrap();
            let turns = order
                .lines()
                .take(point)
                .skip(done)
                .map(|batch| batch.starts_with("parent:"))
                .collect();
            watch::channel(turns).0
        }))
    }

    pub async fn before(&self, parent: bool) {
        if let Some(turns) = &self.0 {
            turns
                .subscribe()
                .wait_for(|queue| queue.front() == Some(&parent))
                .await
                .unwrap();
        }
    }

    pub fn after(&self, parent: bool) {
        if let Some(turns) = &self.0 {
            turns.send_modify(|queue| {
                assert_eq!(queue.pop_front(), Some(parent));
                if queue.is_empty() {
                    std::process::exit(AFTER_APPEND);
                }
            });
        }
    }
}
