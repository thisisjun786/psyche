// SPDX-License-Identifier: AGPL-3.0-only
//! What the ledger says about a space: what it was opened as, and whether somebody stopped or
//! forgot it. A worker asks before each step, so an end reaches a space that runs elsewhere too.
use psys_outlets::{
    At, BoxFuture, Owner,
    canon::{Ending, Event, Reality, SpaceOpened},
    commit::{Commit, Proposal, RecordReader, Step, Unsure},
    run::{Asked, Looks, Private, Todo, Worker, WorkerError},
    stream::EngineId,
};
use std::sync::Arc;
use tokio::sync::Mutex;

/// Records read at once.
const PAGE: usize = 64;
/// How long a stopped space rests before it looks whether it was started again.
const RECHECK_MS: u64 = 10_000;

#[derive(Clone, Debug, Default)]
pub(crate) struct Standing {
    /// The opening that holds, with its number.
    pub opened: Option<(u64, SpaceOpened)>,
    /// How the whole space ended. A forgotten one never opens again.
    pub ended: Option<(u64, Ending)>,
    after: u64,
}

impl Standing {
    pub async fn read(seat: &(impl RecordReader + ?Sized), owner: &Owner) -> Result<Self, Unsure> {
        let mut all = Self::default();
        all.follow(seat, owner).await?;
        Ok(all)
    }

    /// Reads only what came since.
    async fn follow(
        &mut self,
        seat: &(impl RecordReader + ?Sized),
        owner: &Owner,
    ) -> Result<(), Unsure> {
        loop {
            let engine = EngineId::Clotho.name();
            let page = seat.read(engine, owner, self.after, PAGE).await?;
            for record in &page {
                self.after = record.seq;
                match Event::read(&record.proposal.kind, &record.proposal.body) {
                    Some(Ok(Event::SpaceOpened(opened))) => {
                        self.opened = Some((record.seq, opened));
                        self.ended.take_if(|(_, how)| *how == Ending::Stopped);
                    }
                    Some(Ok(Event::SpaceEnded(ended)))
                        if ended.matter.is_none()
                            && !matches!(self.ended, Some((_, Ending::Forgotten))) =>
                    {
                        self.ended = Some((record.seq, ended.how));
                    }
                    _ => {}
                }
            }
            if page.len() < PAGE {
                return Ok(());
            }
        }
    }

    pub fn reality(&self) -> Option<Reality> {
        self.opened.as_ref().map(|(_, opened)| opened.reality)
    }

    /// The number of the last event about the whole space.
    pub fn last(&self) -> u64 {
        let opened = self.opened.as_ref().map_or(0, |(seq, _)| *seq);
        opened.max(self.ended.map_or(0, |(seq, _)| seq))
    }
}

/// A worker of a space that rests once the space has ended, and goes on once it opens again.
pub(crate) struct Gated<W> {
    worker: W,
    seat: Arc<dyn Commit>,
    owner: Owner,
    known: Mutex<Standing>,
}

impl<W> Gated<W> {
    pub fn new(worker: W, seat: Arc<dyn Commit>, owner: Owner) -> Self {
        let known = Mutex::default();
        Self {
            worker,
            seat,
            owner,
            known,
        }
    }

    async fn ended(&self) -> Result<Option<Ending>, WorkerError> {
        let mut known = self.known.lock().await;
        let followed = known.follow(self.seat.as_ref(), &self.owner).await;
        followed.map_err(|cause| WorkerError(cause.0))?;
        Ok(known.ended.map(|(_, how)| how))
    }
}

impl<W: Worker> Worker for Gated<W> {
    fn name(&self) -> &str {
        self.worker.name()
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            match self.ended().await? {
                Some(_) => Ok(None),
                None => self.worker.next(owner, now).await,
            }
        })
    }
    fn wake_at<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        Box::pin(async move {
            match self.ended().await? {
                Some(Ending::Forgotten) => Ok(None),
                // Another process can start it again, and only the ledger tells.
                Some(Ending::Stopped) => Ok(Some(At(now.0.saturating_add(RECHECK_MS)))),
                None => self.worker.wake_at(owner, now).await,
            }
        })
    }
    fn looks(&self) -> Option<&dyn Looks> {
        self.worker.looks()
    }
    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        self.worker.read(step, asked)
    }
    fn shorter(&self, step: &Step, asked: &Private) -> Option<Private> {
        self.worker.shorter(step, asked)
    }
    fn give_up(&self, step: &Step) -> Vec<Proposal> {
        self.worker.give_up(step)
    }
}
