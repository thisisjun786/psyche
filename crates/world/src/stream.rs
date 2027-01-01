// SPDX-License-Identifier: AGPL-3.0-only
//! Follows one stream of records in the commit seat. Every worker of this crate reads its past
//! through here. A wake pays for what is new and not for how long the past is.
use crate::life::ledger::Seq;
use psys_outlets::{
    Owner,
    commit::{Record, RecordReader, Unsure},
    outlets::SourceRef,
    run::WorkerError,
};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

// A file seat reads its whole file for every page.
const PAGE: usize = 4096;

/// The record with this number, as a source.
pub(crate) fn source(seq: Seq) -> SourceRef {
    SourceRef {
        id: format!("record:{seq}"),
        revision: 1,
    }
}

/// The number of a record. `None` for a source outside of the seat.
pub(crate) fn number(source: &SourceRef) -> Option<Seq> {
    source.id.strip_prefix("record:")?.parse().ok()
}

/// What the records of a stream add up to.
pub(crate) trait Fold: Clone {
    /// Takes in the next standing record. A refused one leaves no trace.
    fn add(&mut self, record: Record) -> Result<(), WorkerError>;

    /// Sources that the records name themselves, checked besides what the seat hides.
    fn sources(&self) -> &[SourceRef] {
        &[]
    }
}

/// A stream as it stood at one moment.
#[derive(Clone, Debug)]
pub(crate) struct Seen<T> {
    pub state: Arc<T>,
    /// Keys of every finished step, also of those whose record was withdrawn.
    pub finished: Arc<BTreeSet<String>>,
    /// The number of the last finished step.
    pub last: u64,
}

struct Reading<T> {
    seen: Seen<T>,
    /// The numbers of the records in `state`, in order.
    records: Vec<u64>,
    /// The last withdrawal taken into account.
    fallen: u64,
    /// Whether the sources that `state` names were asked for since it last changed.
    checked: bool,
}

pub(crate) struct Stream<T> {
    engine: String,
    owner: Owner,
    start: T,
    // Taken out while reading. A cancelled read drops it, and the next one starts over.
    reading: Mutex<Option<Reading<T>>>,
}

fn unsure(error: Unsure) -> WorkerError {
    WorkerError(error.0)
}

impl<T: Fold> Stream<T> {
    /// `start` is what stands before the first record.
    pub(crate) fn new(engine: String, owner: Owner, start: T) -> Self {
        Self {
            engine,
            owner,
            start,
            reading: Mutex::new(None),
        }
    }

    fn held(&self) -> MutexGuard<'_, Option<Reading<T>>> {
        self.reading.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fresh(&self, fallen: u64) -> Reading<T> {
        Reading {
            seen: Seen {
                state: Arc::new(self.start.clone()),
                finished: Arc::default(),
                last: 0,
            },
            records: Vec::new(),
            fallen,
            checked: true,
        }
    }

    /// The stream as it stands. The same as reading all of it from the start.
    pub(crate) async fn read(&self, seat: &dyn RecordReader) -> Result<Seen<T>, WorkerError> {
        let held = self.held().take();
        let mut reading = held.unwrap_or_else(|| self.fresh(0));
        let result = self.follow(seat, &mut reading).await;
        let seen = result.map(|()| reading.seen.clone());
        *self.held() = Some(reading);
        seen
    }

    async fn follow(
        &self,
        seat: &dyn RecordReader,
        reading: &mut Reading<T>,
    ) -> Result<(), WorkerError> {
        let mut again = false;
        loop {
            let read = self.advance(seat, reading).await;
            // Look for withdrawals after paging, so that one during the read counts too. A record
            // may also be refused only because of something before it that is gone by now.
            if self.forget(seat, reading).await? {
                continue;
            }
            read?;
            let sources = reading.seen.state.sources();
            if reading.checked
                || sources.is_empty()
                || seat.fallen(sources).await.map_err(unsure)?.is_empty()
            {
                reading.checked = true;
                return Ok(());
            }
            *reading = self.fresh(reading.fallen);
            // The second pass started clean. A source that has still fallen then was left in a
            // standing record, and reading again would never end.
            if again {
                return Err(WorkerError(
                    "a standing record rests on a withdrawn source".into(),
                ));
            }
            again = true;
        }
    }

    /// Starts over once something that was read here is withdrawn. What fell in another stream
    /// costs this one nothing. Tells whether it started over.
    async fn forget(
        &self,
        seat: &dyn RecordReader,
        reading: &mut Reading<T>,
    ) -> Result<bool, WorkerError> {
        let mut again = false;
        loop {
            let page = seat.fallen_since(reading.fallen, PAGE).await;
            let page = page.map_err(unsure)?;
            let Some(&(last, _)) = page.last() else {
                return Ok(again);
            };
            let ours = |source: &SourceRef| {
                number(source).is_some_and(|seq| reading.records.binary_search(&seq).is_ok())
                    || reading
                        .seen
                        .state
                        .sources()
                        .iter()
                        .any(|s| s.id == source.id)
            };
            if page.iter().any(|(_, source)| ours(source)) {
                *reading = self.fresh(last);
                again = true;
            }
            reading.fallen = last;
        }
    }

    /// Reads what was finished since the last look.
    async fn advance(
        &self,
        seat: &dyn RecordReader,
        reading: &mut Reading<T>,
    ) -> Result<(), WorkerError> {
        let disorder = || WorkerError(format!("unordered records of {}", self.engine));
        let (engine, owner) = (self.engine.as_str(), &self.owner);
        let Reading { seen, records, .. } = reading;
        let mut through = seen.last;
        loop {
            let page = seat.done(engine, owner, through, PAGE).await;
            let page = page.map_err(unsure)?;
            if page.is_empty() {
                break;
            }
            for (seq, key) in page {
                if seq <= through {
                    return Err(disorder());
                }
                through = seq;
                Arc::make_mut(&mut seen.finished).insert(key.0);
            }
        }
        if through == seen.last {
            return Ok(());
        }
        reading.checked = false;
        'pages: while seen.last < through {
            let page = seat.read(engine, owner, seen.last, PAGE).await;
            let page = page.map_err(unsure)?;
            if page.is_empty() {
                break;
            }
            for record in page {
                let seq = record.seq;
                if record.engine != self.engine || record.owner != self.owner {
                    return Err(WorkerError("wrong record owner or engine".into()));
                }
                if seq <= seen.last {
                    return Err(disorder());
                }
                // One committed meanwhile belongs to the next look.
                if seq > through {
                    break 'pages;
                }
                Arc::make_mut(&mut seen.state).add(record)?;
                records.push(seq);
                seen.last = seq;
            }
        }
        seen.last = through;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
