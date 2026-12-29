// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Pieria's rows in the core's commit seat. Every write compares the last row
//! it read, so two processes can never spend the same allowance.
use crate::live::Wall;
use psyche_kit::seat::CoreSeat;
use psyche_model::Clock;
use psyche_outlets::commit::{Claimed, Committed, Proposal, Refusal, Step, StepKey};
use psyche_types::{Json, Owner, Record, SourceRef};
use serde::Serialize;
use std::{sync::Arc, time::Duration};

pub(crate) const ENGINE: &str = "pieria";
pub(super) const UNAVAILABLE: &str = "Engine storage is unavailable.";
const PAGE: usize = 128;

#[derive(Clone)]
pub(super) struct Log {
    pub seat: Arc<dyn CoreSeat>,
    pub owner: Owner,
}

/// Standing rows only. A withdrawn message takes the rows made from it.
pub(super) struct Rows {
    pub latest: u64,
    pub rows: Vec<Record>,
}

pub(super) fn record(seq: u64) -> SourceRef {
    SourceRef {
        id: format!("record:{seq}"),
        revision: 1,
    }
}

impl Log {
    pub async fn read(&self) -> Result<Rows, &'static str> {
        self.read_after(async || {}).await
    }

    /// `between` marks where another process can still change the log.
    async fn read_after(&self, between: impl AsyncFn()) -> Result<Rows, &'static str> {
        for _ in 0..ATTEMPTS {
            let latest = self.latest().await?;
            between().await;
            let mut rows: Vec<Record> = Vec::new();
            loop {
                let after = rows.last().map_or(0, |row| row.seq);
                let page = self
                    .seat
                    .read(ENGINE, &self.owner, after, PAGE)
                    .await
                    .map_err(|_| UNAVAILABLE)?;
                if page.is_empty() {
                    break;
                }
                rows.extend(page);
            }
            // A later row may replace one that was erased during this read.
            // Dropping either would make standing rows look abandoned.
            if rows.last().is_none_or(|row| row.seq <= latest) {
                return Ok(Rows { latest, rows });
            }
        }
        Err(BUSY)
    }

    pub(super) async fn latest(&self) -> Result<u64, &'static str> {
        let mut latest = 0;
        loop {
            let page = self
                .seat
                .done(ENGINE, &self.owner, latest, PAGE)
                .await
                .map_err(|_| UNAVAILABLE)?;
            let Some((seq, _)) = page.last() else {
                return Ok(latest);
            };
            latest = *seq;
        }
    }

    /// Returns `None` if another writer came first. Read again and decide anew.
    pub async fn append(
        &self,
        latest: u64,
        rows: Vec<Row>,
    ) -> Result<Option<Vec<u64>>, &'static str> {
        let now = Wall.now();
        let step = Step {
            engine: ENGINE.into(),
            owner: self.owner.clone(),
            key: StepKey(format!("after/{latest}")),
            basis: rows.iter().filter_map(|row| row.source.clone()).collect(),
            seen: Some(latest),
        };
        let claim = match self
            .seat
            .claim(step, now, 5_000, u8::MAX)
            .await
            .map_err(|_| UNAVAILABLE)?
        {
            Claimed::Yours(claim) | Claimed::GiveUp(claim) => claim,
            Claimed::Already => return Ok(None),
            Claimed::Held(_) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                return Ok(None);
            }
            Claimed::No(Refusal::Withdrawn) => return Err("The message was withdrawn."),
            Claimed::No(_) => return Err("Engine storage refused the change."),
        };
        let rows = rows
            .into_iter()
            .map(|row| Proposal {
                kind: row.kind.into(),
                at: now,
                body: Json(row.body),
                made_from: row.source.into_iter().collect(),
            })
            .collect();
        let result = claim
            .commit_with(self.seat.as_ref(), |seat, claim| seat.commit(claim, rows))
            .await
            .map_err(|_| "The change is unconfirmed. Check the list before retrying.")?;
        match result {
            Committed::Written(seqs) => Ok(Some(seqs)),
            Committed::Already(_) | Committed::Refused(Refusal::Changed) => Ok(None),
            Committed::Refused(Refusal::Withdrawn) => Err("The message was withdrawn."),
            Committed::Refused(_) => Err("Engine storage refused the change."),
        }
    }

    /// Erase a superseded row. Any note that cites it leaves later requests.
    pub async fn retire(&self, seq: u64) -> Result<(), &'static str> {
        self.seat
            .withdraw_source(&record(seq).id)
            .await
            .map_err(|_| UNAVAILABLE)
    }
}

/// One new row. Forgetting its source erases it.
pub(super) struct Row {
    kind: &'static str,
    body: String,
    source: Option<SourceRef>,
}

impl Row {
    pub fn new(kind: &'static str, value: &impl Serialize) -> Self {
        Self {
            kind,
            body: serde_json::to_string(value).expect("plain row"),
            source: None,
        }
    }

    pub fn from(self, source: SourceRef) -> Self {
        Self {
            source: Some(source),
            ..self
        }
    }
}

/// Bound the comparison loop. Reaching it means constant contention.
pub(super) const ATTEMPTS: usize = 64;
pub(super) const BUSY: &str = "Another session is changing the same records. Retry.";

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn a_row_replaced_during_the_read_is_never_missing() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log {
            seat: Arc::new(crate::seat::open(dir.path().join("seat")).unwrap()),
            owner: Owner::new("desk", "sam", "ada").unwrap(),
        };
        log.seat.start(ENGINE).await.unwrap();
        let row = |text| vec![Row::new("pieria_rule", &text)];
        let old = log.append(0, row("old")).await.unwrap().unwrap()[0];
        let replaced = AtomicBool::new(false);
        let read = log
            .read_after(async || {
                if !replaced.swap(true, Ordering::Relaxed) {
                    log.append(old, row("new")).await.unwrap().unwrap();
                    log.retire(old).await.unwrap();
                }
            })
            .await
            .unwrap();
        let bodies: Vec<_> = read.rows.iter().map(|r| &*r.proposal.body.0).collect();
        assert_eq!(bodies, [r#""new""#]);
        assert_eq!(read.latest, read.rows[0].seq);
    }
}
