// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_outlets::commit::Commit;
use psyche_runtime::{
    SessionSeat,
    drive::{DriverSeat, seat::FileSeat},
};
use psyche_types::{SourceRef, Unsure};
use std::path::PathBuf;

/// A completed key can return Already before claim checks its source revision.
/// Check and register the line even when replaying a memory action.
pub(crate) trait MemorySeat: Commit {
    fn register_source(&self, source: &SourceRef) -> Result<(), Unsure>;
}

impl MemorySeat for FileSeat {
    fn register_source(&self, source: &SourceRef) -> Result<(), Unsure> {
        self.put(source)
    }
}

pub(crate) fn open(path: PathBuf) -> Result<impl MemorySeat + DriverSeat + SessionSeat, Unsure> {
    FileSeat::open(path)
}

#[cfg(test)]
pub(crate) mod alternate;
