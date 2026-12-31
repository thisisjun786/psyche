// SPDX-License-Identifier: AGPL-3.0-only
//! What the person told the agent, brought along into the village. Moirai keeps it. Here is
//! only the snapshot that the next step may use, so turning either engine off ends it.
use super::Shift;
use psys_cognition::mind::{
    claim::Moment,
    engine::{Engine as Mind, Personal},
};
use psys_model::Clock as _;
use psys_outlets::{
    At, BoxFuture, Owner,
    commit::{Proposal, Step},
    outlets::Cx,
    run::{Asked, Private, Todo, Worker, WorkerError},
};
use psys_types::Cancel;
use psys_world::{Memories, Memory};
use std::sync::{Arc, Mutex, PoisonError};

/// A step waits this long at most for new memories.
const REFRESH_MS: u64 = 3_000;
/// The first look in a process may have to read every conversation.
const OPEN_MS: u64 = 60_000;

pub(crate) struct Recollection {
    mind: Mind,
    owner: Owner,
    shift: Shift,
    ready: Mutex<Vec<Personal>>,
}

impl Recollection {
    pub(crate) fn new(mind: Mind, owner: Owner, shift: Shift) -> Self {
        Self {
            mind,
            owner,
            shift,
            ready: Mutex::default(),
        }
    }

    /// Reads the memories anew before a step chooses. If that fails or takes too long, the
    /// step goes on without any: an old snapshot could hold what was corrected since.
    pub(crate) async fn refresh(&self, cancel: &Cancel) {
        self.read(cancel, REFRESH_MS).await;
    }

    pub(crate) async fn open(&self, cancel: &Cancel) {
        self.read(cancel, OPEN_MS).await;
    }

    async fn read(&self, cancel: &Cancel, limit: u64) {
        let now = crate::live::Wall.now();
        let cx = Cx {
            utc_offset_min: None,
            now,
            deadline: At(now.0.saturating_add(limit)),
            cancel: cancel.clone(),
        };
        let found = tokio::select! {
            () = cancel.cancelled() => None,
            found = tokio::time::timeout(
                std::time::Duration::from_millis(limit),
                self.mind.personal(&self.owner, &cx),
            ) => found.ok().and_then(Result::ok).flatten(),
        };
        *self.ready.lock().unwrap_or_else(PoisonError::into_inner) = found.unwrap_or_default();
    }
}

impl Memories for Recollection {
    /// Only the agent the person talks to has any. A day lived later than it was due still
    /// knows no more than the agent did then.
    fn recall<'a>(
        &'a self,
        character: &'a Owner,
        at: At,
    ) -> BoxFuture<'a, Result<Option<Memory>, WorkerError>> {
        Box::pin(async move {
            if *character != self.owner {
                return Ok(None);
            }
            let at = Moment(self.shift.here(at).0.cast_signed());
            let ready = self.ready.lock().unwrap_or_else(PoisonError::into_inner);
            // Work details and sensitive information stay out of the village.
            let known = ready
                .iter()
                .filter(|one| one.holds(at) && psys_behavior::space::everyday(&one.text));
            Ok(Memory::gather(
                known.map(|one| (one.source.clone(), one.text.clone())),
            ))
        })
    }
}

/// A world whose memories are read anew before each choice.
pub(crate) struct Mindful<W>(W, Option<Arc<Recollection>>);

impl<W> Mindful<W> {
    pub(crate) fn new(world: W, memories: Option<Arc<Recollection>>) -> Self {
        Self(world, memories)
    }
}

impl<W: Worker> Worker for Mindful<W> {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            if let Some(memories) = &self.1 {
                memories.refresh(&Cancel::default()).await;
            }
            self.0.next(owner, now).await
        })
    }
    fn wake_at<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        self.0.wake_at(owner, now)
    }
    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        self.0.read(step, asked)
    }
    fn shorter(&self, step: &Step, asked: &Private) -> Option<Private> {
        self.0.shorter(step, asked)
    }
    fn give_up(&self, step: &Step) -> Vec<Proposal> {
        self.0.give_up(step)
    }
}
