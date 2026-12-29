// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_outlets::{BoxFuture, commit::Commit};
use psyche_runtime::{
    SessionSeat,
    drive::{DriverSeat, seat::FileSeat},
};
use psyche_seat_pg::PostgresSeat;
use psyche_types::{Owner, SourceRef, Unsure};
#[cfg(test)]
use std::path::PathBuf;

/// Say the same while a session opens and while a turn waits.
pub(crate) const WAITING: &str =
    "psyche: waiting for engine storage (a write or withdrawal may be running)";

/// Name a wait before the session exists, while a signal still ends the process.
pub(crate) async fn announced<T>(work: impl Future<Output = T>) -> T {
    tokio::pin!(work);
    tokio::select! {
        result = &mut work => result,
        () = tokio::time::sleep(std::time::Duration::from_millis(250)) => {
            eprintln!("{WAITING}");
            work.await
        }
    }
}

mod selection;
#[cfg(test)]
pub(crate) use selection::recovery;
pub(crate) use selection::{
    MARKER, PolicyLog, Selected, binding, connected, publish, select, select_for_chat,
};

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

impl MemorySeat for PostgresSeat {
    fn register_source<'a>(&'a self, source: &'a SourceRef) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(PostgresSeat::register_source(self, source))
    }
}

pub(crate) trait AppSeat: MemorySeat + DriverSeat + SessionSeat {}
impl<T: MemorySeat + DriverSeat + SessionSeat> AppSeat for T {}

fn allows(engine: &str, _: &Owner, kind: &str) -> bool {
    match engine {
        "completion" => matches!(
            kind,
            "edition" | "completed" | "plan" | "artifact" | "give_up"
        ),
        "pieria" => kind.starts_with("pieria_"),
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
    }
}

#[cfg(test)]
pub(crate) fn open(path: PathBuf) -> Result<impl AppSeat, Unsure> {
    Ok(FileSeat::open(path)?.with_kind_policy(allows))
}

#[cfg(test)]
pub(crate) mod alternate;
#[cfg(test)]
mod kinds;
