// SPDX-License-Identifier: AGPL-3.0-only
//! Reads the committed records into a `Life` and keeps it current.
use super::{body, ledger::*};
use psys_outlets::{commit::Commit, outlets::SourceRef, run::WorkerError};
use std::{collections::BTreeSet, sync::Arc};

// A file seat reads its whole file for every page.
const PAGE: usize = 4096;

pub(super) struct Book {
    setting: Arc<Setting>,
    life: Life,
    seen: Seq,
    sources: Vec<SourceRef>,
    /// Keys of every finished step, also of those whose record was withdrawn.
    finished: Arc<BTreeSet<String>>,
    /// The last withdrawal taken into account.
    fallen: u64,
}

impl Book {
    pub(super) fn new(setting: Arc<Setting>) -> Self {
        Self {
            life: Life::start(&setting),
            setting,
            seen: 0,
            sources: Vec::new(),
            finished: Arc::default(),
            fallen: 0,
        }
    }

    pub(super) fn finished(&self) -> Arc<BTreeSet<String>> {
        self.finished.clone()
    }

    fn start_over(&mut self) {
        *self = Self {
            fallen: self.fallen,
            ..Self::new(self.setting.clone())
        };
    }

    /// Whether something was withdrawn since the last look, so that reading starts over.
    /// Records can be withdrawn themselves, and `done` still lists their steps.
    async fn forget(&mut self, seat: &dyn Commit) -> Result<bool, WorkerError> {
        let mut through = self.fallen;
        while let Some((last, _)) = seat
            .fallen_since(through, PAGE)
            .await
            .map_err(|e| WorkerError(e.0))?
            .last()
        {
            through = *last;
        }
        let new = through > self.fallen;
        if new {
            self.fallen = through;
            self.start_over();
        }
        Ok(new)
    }

    pub(super) async fn read(&mut self, seat: &dyn Commit) -> Result<(Life, Seq), WorkerError> {
        self.forget(seat).await?;
        let mut again = false;
        loop {
            self.advance(seat).await?;
            // Look after paging too, so a withdrawal during the read also counts.
            if self.forget(seat).await? {
                continue;
            }
            if self.sources.is_empty()
                || seat
                    .fallen(&self.sources)
                    .await
                    .map_err(|e| WorkerError(e.0))?
                    .is_empty()
            {
                return Ok((self.life.clone(), self.seen));
            }
            // The second pass starts clean. A source that has still fallen then was
            // left in a standing record, and reading again would never end.
            if again {
                return Err(WorkerError(
                    "a standing record rests on a withdrawn source".into(),
                ));
            }
            again = true;
            self.start_over();
        }
    }

    async fn advance(&mut self, seat: &dyn Commit) -> Result<(), WorkerError> {
        let owner = &self.setting.owner;
        let mut through = self.seen;
        loop {
            let page = seat
                .done("world", owner, through, PAGE)
                .await
                .map_err(|e| WorkerError(e.0))?;
            if page.is_empty() {
                break;
            }
            for (seq, key) in page {
                if seq <= through {
                    return Err(WorkerError("unordered world progress".into()));
                }
                through = seq;
                Arc::make_mut(&mut self.finished).insert(key.0);
            }
        }

        while self.seen < through {
            let page = seat
                .read("world", owner, self.seen, PAGE)
                .await
                .map_err(|e| WorkerError(e.0))?;
            if page.is_empty() {
                break;
            }
            let mut after = self.seen;
            for record in &page {
                if record.engine != "world" || record.owner != *owner {
                    return Err(WorkerError("wrong world record owner or engine".into()));
                }
                if record.seq <= after {
                    return Err(WorkerError("unordered world records".into()));
                }
                after = record.seq;
            }
            // A concurrent commit belongs to the next read.
            for record in page.into_iter().take_while(|r| r.seq <= through) {
                self.life.apply(&self.setting, &record)?;
                if let Some(Body::In(words)) = body(&record)? {
                    self.sources.push(SourceRef {
                        id: words.source,
                        revision: words.revision,
                    });
                }
                // No await between applying a record and advancing its cursor.
                self.seen = record.seq;
            }
            if after >= through {
                break;
            }
        }
        self.seen = through;
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests;
