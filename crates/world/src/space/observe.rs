// SPDX-License-Identifier: AGPL-3.0-only
//! Notices change. There is no way from here to a model: every step is ready as it is.
use super::{Protocol, Space, Stream, Withdrawal};
use psys_outlets::{
    At, BoxFuture, Json, Owner,
    commit::{Commit, Proposal, Step, StepKey},
    outlets::SourceRef,
    run::{Asked, Private, Todo, Worker, WorkerError},
};
use serde_json::{Value, json};
use std::sync::Arc;

/// How the surroundings look at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sight {
    /// Names this state. The same state has the same name.
    pub id: String,
    pub text: String,
    pub sources: Vec<SourceRef>,
}

/// What a core lets a space watch.
pub trait Surroundings: Send + Sync {
    /// `None` when there is nothing to see or it could not be seen in time.
    fn look(&self, now: At) -> BoxFuture<'_, Result<Option<Sight>, WorkerError>>;
    /// When the core expects something, as its own scheduler has it.
    fn expected(&self, _now: At) -> Option<At> {
        None
    }
}

pub struct Observer {
    space: Space,
    name: String,
    owner: Owner,
    seat: Arc<dyn Commit>,
    around: Arc<dyn Surroundings>,
}

impl Observer {
    /// # Errors
    /// Refuses a space with another protocol.
    pub fn new(
        space: Space,
        owner: Owner,
        seat: Arc<dyn Commit>,
        around: Arc<dyn Surroundings>,
    ) -> Result<Self, WorkerError> {
        if space.protocol() != Protocol::Observe {
            return Err(WorkerError("this space does not observe".into()));
        }
        Ok(Self {
            name: space.engine(),
            space,
            owner,
            seat,
            around,
        })
    }

    async fn notice(&self, now: At) -> Result<Option<Todo>, WorkerError> {
        let Some(sight) = self.around.look(now).await? else {
            return Ok(None);
        };
        let fallen = self.seat.fallen(&sight.sources).await;
        if !fallen.map_err(|e| WorkerError(e.0))?.is_empty() {
            return Ok(None);
        }
        let stream = Stream::read(self.seat.as_ref(), &self.name, &self.owner).await?;
        if let Some(last) = stream.records.last() {
            let last: Value = serde_json::from_str(&last.proposal.body.0)
                .map_err(|e| WorkerError(e.to_string()))?;
            super::room::same_reality(&self.space, &last)?;
            if last["sight"] == sight.id.as_str() {
                return Ok(None);
            }
        }
        let body = json!({"v":1,"space":self.space.id(),"reality":self.space.reality(),
            "sight":sight.id,"text":sight.text});
        let step = Step {
            engine: self.name.clone(),
            owner: self.owner.clone(),
            key: StepKey(format!("change/{}", stream.seen)),
            basis: sight.sources.clone(),
            seen: Some(stream.seen),
        };
        let proposal = Proposal {
            kind: "space_change".into(),
            at: now,
            body: Json(body.to_string()),
            made_from: match self.space.withdrawal() {
                Withdrawal::Follows => sight.sources,
                Withdrawal::Stands => vec![],
            },
        };
        Ok(Some(Todo::Ready(step, vec![proposal])))
    }
}

impl Worker for Observer {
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
            self.notice(now).await
        })
    }
    fn wake_at<'a>(
        &'a self,
        _: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        Box::pin(async move { Ok(self.around.expected(now).filter(|at| *at > now)) })
    }
    fn read(&self, _: &Step, _: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        Err(WorkerError("an observer asks nothing".into()))
    }
    fn shorter(&self, _: &Step, _: &Private) -> Option<Private> {
        None
    }
    fn give_up(&self, _: &Step) -> Vec<Proposal> {
        Vec::new()
    }
}
