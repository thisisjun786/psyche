// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_outlets::{BoxFuture, commit::Commit};
use psyche_runtime::{
    SessionSeat,
    drive::{DriverSeat, seat::FileSeat},
};
use psyche_types::{SourceRef, Unsure};
use std::path::PathBuf;

/// A completed key can return Already before claim checks its source revision.
/// Check and register the line even when replaying a memory action.
pub(crate) trait MemorySeat: Commit {
    fn register_source<'a>(&'a self, source: &'a SourceRef) -> BoxFuture<'a, Result<(), Unsure>>;
}

impl MemorySeat for FileSeat {
    fn register_source<'a>(&'a self, source: &'a SourceRef) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move { self.put(source) })
    }
}

pub(crate) fn open(path: PathBuf) -> Result<impl MemorySeat + DriverSeat + SessionSeat, Unsure> {
    Ok(
        FileSeat::open(path)?.with_kind_policy(|engine, _, kind| match engine {
            "world" => kind.starts_with("world_") || kind.starts_with("life_"),
            "moirai" => {
                // Keep the current journal and correction records until Moirai is replaced.
                kind.starts_with("mind_")
                    || matches!(
                        kind,
                        "memory" | "draft" | "give_up" | "selection" | "replace"
                    )
            }
            _ => false,
        }),
    )
}

#[cfg(test)]
pub(crate) mod alternate;
#[cfg(test)]
mod kinds;
