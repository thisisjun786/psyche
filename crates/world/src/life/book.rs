// SPDX-License-Identifier: AGPL-3.0-only
//! The committed records of a village as a `Life`.
use super::{KIND, body, ledger::*};
use crate::stream::Fold;
use psys_outlets::{commit::Record, outlets::SourceRef, run::WorkerError};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub(super) struct Book {
    setting: Arc<Setting>,
    pub life: Life,
    /// Where the words from outside came from.
    sources: Vec<SourceRef>,
}

impl Book {
    pub(super) fn new(setting: Arc<Setting>) -> Self {
        Self {
            life: Life::start(&setting),
            setting,
            sources: Vec::new(),
        }
    }
}

impl Fold for Book {
    fn add(&mut self, record: Record) -> Result<(), WorkerError> {
        self.life.apply(&self.setting, &record)?;
        if record.proposal.kind.strip_prefix(KIND) == Some("in")
            && let Some(Body::In(words)) = body(&record)?
        {
            self.sources.push(SourceRef {
                id: words.source,
                revision: words.revision,
            });
        }
        Ok(())
    }

    fn sources(&self) -> &[SourceRef] {
        &self.sources
    }
}

#[cfg(test)]
pub(super) mod tests;
