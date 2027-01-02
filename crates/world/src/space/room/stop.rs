// SPDX-License-Identifier: AGPL-3.0-only
//! Ends one matter of a room, such as an experiment that led nowhere. Its records and receipts
//! stay for whoever looks them up. Nothing current reads them any more.
use super::{Log, STOPPED, Space};
use crate::stream::Stream;
use psys_outlets::{
    At, BoxFuture, Json, Owner,
    commit::{Commit, Proposal, Step, StepKey},
    run::{Asked, Private, Todo, Worker, WorkerError},
};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};

/// Takes a single step: it puts down that this matter is stopped. A step of the room that is
/// out at that moment cannot be committed afterwards, because it has not seen this one.
pub struct Stop {
    space: Space,
    name: String,
    owner: Owner,
    seat: Arc<dyn Commit>,
    matter: String,
    stream: Stream<Log>,
}

impl Stop {
    /// # Errors
    /// Refuses a name that no matter can have.
    pub fn new(
        space: Space,
        owner: Owner,
        seat: Arc<dyn Commit>,
        matter: &str,
    ) -> Result<Self, WorkerError> {
        if !crate::schedule::valid_id(matter) {
            return Err(WorkerError("invalid matter id".into()));
        }
        let nothing = Log {
            space: space.clone(),
            matters: BTreeMap::new(),
            ended: None,
        };
        Ok(Self {
            name: space.engine(),
            stream: Stream::new(space.engine(), owner.clone(), nothing),
            space,
            owner,
            seat,
            matter: matter.into(),
        })
    }

    /// Whether the room has taken the matter up and nobody stopped it yet.
    ///
    /// # Errors
    /// The seat could not be read.
    pub async fn pending(&self) -> Result<bool, WorkerError> {
        let seen = self.stream.read(self.seat.as_ref()).await?;
        let known = seen.state.matters.get(&self.matter);
        Ok(known.is_some_and(|progress| !progress.void))
    }
}

impl Worker for Stop {
    fn name(&self) -> &str {
        &self.name
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            if *owner != self.owner {
                return Err(WorkerError("wrong space owner".into()));
            }
            if !self.pending().await? {
                return Ok(None);
            }
            let step = Step {
                engine: self.name.clone(),
                owner: self.owner.clone(),
                key: StepKey(format!("{}/stopped", self.matter)),
                basis: vec![],
                seen: None,
            };
            let body = json!({"v":1,"space":self.space.id(),"reality":self.space.reality(),
                "matter":self.matter});
            let proposal = Proposal {
                kind: STOPPED.into(),
                at: now,
                body: Json(body.to_string()),
                made_from: vec![],
            };
            Ok(Some(Todo::Ready(step, vec![proposal])))
        })
    }
    fn wake_at<'a>(
        &'a self,
        _: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        Box::pin(async { Ok(None) })
    }
    fn read(&self, _: &Step, _: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        Err(WorkerError("nothing was asked".into()))
    }
    fn shorter(&self, _: &Step, _: &Private) -> Option<Private> {
        None
    }
    fn give_up(&self, _: &Step) -> Vec<Proposal> {
        vec![]
    }
}
