// SPDX-License-Identifier: AGPL-3.0-only
//! Receipts of embedding, reranking and other requests that are no text. They
//! have no claim and no model answer, so they stand beside the engine receipts.
use super::file::{FileReceipts, parsed};
use psys_outlets::{
    Owner,
    commit::Unsure,
    receipt::{LaneReceipt, SavingReceipt},
};
use std::{io, path::PathBuf};

#[derive(Default, Debug)]
pub struct LaneReport {
    pub sends: Vec<LaneReceipt>,
    pub damaged: usize,
}

/// One JSON line for each send, in a file for each owner below `lane-receipts`.
/// Use the same root as [`FileReceipts::at`].
pub struct FileLanes(FileReceipts);

impl FileLanes {
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self(FileReceipts::below(root.into().join("lane-receipts")))
    }

    /// # Errors
    /// The receipt could not be written.
    pub fn append(&self, owner: &Owner, receipt: &LaneReceipt) -> Result<(), Unsure> {
        self.0
            .write(owner, receipt)
            .map_err(|e| Unsure(format!("lane receipt: {e}")))
    }

    /// # Errors
    /// The file exists and cannot be read.
    pub fn read(&self, owner: &Owner) -> io::Result<LaneReport> {
        let (sends, damaged) = parsed(&self.0, owner)?;
        Ok(LaneReport { sends, damaged })
    }
}

#[derive(Default, Debug)]
pub struct SavingReport {
    pub savings: Vec<SavingReceipt>,
    pub damaged: usize,
}

/// What shortening tool results spared, in the same form below
/// `saving-receipts`.
pub struct FileSavings(FileReceipts);

impl FileSavings {
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self(FileReceipts::below(root.into().join("saving-receipts")))
    }

    /// # Errors
    /// The receipt could not be written.
    pub fn append(&self, owner: &Owner, receipt: &SavingReceipt) -> Result<(), Unsure> {
        self.0
            .write(owner, receipt)
            .map_err(|e| Unsure(format!("saving receipt: {e}")))
    }

    /// # Errors
    /// The file exists and cannot be read.
    pub fn read(&self, owner: &Owner) -> io::Result<SavingReport> {
        let (savings, damaged) = parsed(&self.0, owner)?;
        Ok(SavingReport { savings, damaged })
    }
}
