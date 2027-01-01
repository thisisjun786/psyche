// SPDX-License-Identifier: AGPL-3.0-only
//! What the person told the agent, brought along into the village. Moirai keeps it. Here is
//! only the snapshot that the next scene may use, so turning either engine off ends it.
use super::Shift;
use psys_cognition::mind::{
    claim::Moment,
    engine::{Engine as Mind, Personal},
};
use psys_model::Clock as _;
use psys_outlets::{At, BoxFuture, Owner, outlets::Cx, run::WorkerError};
use psys_types::Cancel;
use psys_world::{Memories, Memory};
use std::sync::{Arc, Mutex, PoisonError};

/// A scene waits this long at most for new memories.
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

    /// Reads the memories anew before a scene begins. If that fails or takes too long, the
    /// scene goes on without any: an old snapshot could hold what was corrected since.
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

/// The same, read anew when a scene with the agent begins.
pub(crate) struct Fresh(pub Arc<Recollection>);

impl Memories for Fresh {
    fn prepare<'a>(&'a self, characters: &'a [Owner]) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if characters.contains(&self.0.owner) {
                self.0.refresh(&Cancel::default()).await;
            }
        })
    }

    fn recall<'a>(
        &'a self,
        character: &'a Owner,
        at: At,
    ) -> BoxFuture<'a, Result<Option<Memory>, WorkerError>> {
        self.0.recall(character, at)
    }
}
