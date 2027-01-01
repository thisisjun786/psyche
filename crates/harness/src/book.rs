// SPDX-License-Identifier: AGPL-3.0-only
//! Keeps a [`Ledger`] in the core's own commit seat, so another session or
//! computer can go on with it. Every change is saved before its result is used.
use crate::{Event, Ledger, Plan, Refusal};
use psys_outlets::commit::{Claimed, Commit, Committed, Proposal, Step, StepKey};
use psys_types::{At, Json, Owner};
use std::sync::Arc;

/// The name under which the seat knows this module, and the one kind it writes.
pub const ENGINE: &str = "daedalus";
pub const KIND: &str = "step-event";

const PAGE: usize = 256;
const HOLD_MS: u64 = 30_000;

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum BookError {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("the work needs a name without a slash")]
    Name,
    #[error("the goal is already being worked on with another plan")]
    OtherPlan,
    #[error("there is no such work")]
    NotFound,
    /// Someone else wrote first. Open the book again to see what.
    #[error("another driver went on with this work")]
    Moved,
    #[error("the saved ledger cannot be read: {0}")]
    Damaged(String),
    #[error("the core does not let this work be recorded")]
    NotAllowed,
    /// It may have been saved. Open the book again before going on.
    #[error("it is not known whether the change was saved: {0}")]
    Unsure(String),
}

/// One goal's ledger and the place where it is kept.
pub struct Book {
    seat: Arc<dyn Commit>,
    owner: Owner,
    work: String,
    ledger: Ledger,
    saved: usize,
}

impl Book {
    /// Begin the work, or go on with it if it is there under the same plan.
    ///
    /// # Errors
    /// The plan has a fault, or the work is there with another plan.
    pub async fn begin(
        seat: Arc<dyn Commit>,
        owner: Owner,
        work: &str,
        plan: Plan,
        now: At,
    ) -> Result<Self, BookError> {
        let ledger = Ledger::new(plan)?;
        match Self::open(seat.clone(), owner.clone(), work).await {
            Ok(book) if book.ledger.plan() == ledger.plan() => return Ok(book),
            Ok(_) => return Err(BookError::OtherPlan),
            Err(BookError::NotFound) => {}
            Err(error) => return Err(error),
        }
        let mut book = Self {
            seat,
            owner,
            work: work.into(),
            ledger: ledger.clone(),
            saved: 0,
        };
        book.save(ledger, now).await?;
        Ok(book)
    }

    /// # Errors
    /// There is no such work, or its ledger cannot be read.
    pub async fn open(seat: Arc<dyn Commit>, owner: Owner, work: &str) -> Result<Self, BookError> {
        if work.trim().is_empty() || work.contains('/') {
            return Err(BookError::Name);
        }
        seat.start(ENGINE)
            .await
            .map_err(|e| BookError::Unsure(e.0))?;
        let mut events: Vec<Event> = Vec::new();
        let mut after = 0;
        loop {
            let page = seat.read(ENGINE, &owner, after, PAGE).await;
            let page = page.map_err(|e| BookError::Unsure(e.0))?;
            let Some(last) = page.last() else { break };
            after = last.seq;
            for record in page {
                let Some((of, at)) = record.key.0.rsplit_once('/') else {
                    continue;
                };
                if of != work {
                    continue;
                }
                // A batch has the number of its first event.
                if at.parse::<usize>().map_or(true, |at| at > events.len()) {
                    return Err(BookError::Damaged("an event is missing".into()));
                }
                let event = serde_json::from_str(&record.proposal.body.0);
                events.push(event.map_err(|e| BookError::Damaged(e.to_string()))?);
            }
        }
        if events.is_empty() {
            return Err(BookError::NotFound);
        }
        let saved = events.len();
        let ledger = Ledger::replay(events).map_err(|e| BookError::Damaged(e.to_string()))?;
        Ok(Self {
            seat,
            owner,
            work: work.into(),
            ledger,
            saved,
        })
    }

    #[must_use]
    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// Change the ledger and save the change. On an error the book stays as it was.
    ///
    /// # Errors
    /// The ledger refused, or the change was not saved for certain.
    pub async fn change<T>(
        &mut self,
        now: At,
        change: impl FnOnce(&mut Ledger) -> Result<T, Refusal>,
    ) -> Result<T, BookError> {
        let mut next = self.ledger.clone();
        let result = change(&mut next)?;
        self.save(next, now).await?;
        Ok(result)
    }

    async fn save(&mut self, next: Ledger, now: At) -> Result<(), BookError> {
        let fresh = &next.events()[self.saved..];
        if fresh.is_empty() {
            return Ok(());
        }
        let proposals = fresh.iter().map(|event| {
            Ok(Proposal {
                kind: KIND.into(),
                at: now,
                body: Json(serde_json::to_string(event)?),
                made_from: Vec::new(),
            })
        });
        let proposals: Result<Vec<_>, serde_json::Error> = proposals.collect();
        let proposals = proposals.map_err(|e| BookError::Damaged(e.to_string()))?;
        // Two drivers at the same place ask for the same key, and one gets it.
        let step = Step {
            engine: ENGINE.into(),
            owner: self.owner.clone(),
            key: StepKey(format!("{}/{}", self.work, self.saved)),
            basis: Vec::new(),
            seen: None,
        };
        let unsure = |e: psys_types::Unsure| BookError::Unsure(e.0);
        let claim = self.seat.claim(step, now, HOLD_MS, u8::MAX).await;
        let claim = match claim.map_err(unsure)? {
            Claimed::Yours(claim) | Claimed::GiveUp(claim) => claim,
            Claimed::Already | Claimed::Held(_) => return Err(BookError::Moved),
            Claimed::No(_) => return Err(BookError::NotAllowed),
        };
        let written = claim
            .commit_with(self.seat.as_ref(), |seat, claim| {
                seat.commit(claim, proposals)
            })
            .await;
        match written.map_err(unsure)? {
            Committed::Written(_) => {
                self.saved = next.events().len();
                self.ledger = next;
                Ok(())
            }
            Committed::Already(_) => Err(BookError::Moved),
            Committed::Refused(_) => Err(BookError::NotAllowed),
        }
    }
}
