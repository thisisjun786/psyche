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
        let mut last = None;
        for record in &stream.records {
            let body: Value = serde_json::from_str(&record.proposal.body.0)
                .map_err(|e| WorkerError(e.to_string()))?;
            super::room::same_reality(&self.space, &body)?;
            last = body["sight"].as_str().map(str::to_owned);
        }
        if last.as_ref() == Some(&sight.id) {
            return Ok(None);
        }
        let of = |more: Value| {
            let mut body = json!({"v":1,"space":self.space.id(),"reality":self.space.reality()});
            if let (Some(body), Value::Object(more)) = (body.as_object_mut(), more) {
                body.extend(more);
            }
            Json(body.to_string())
        };
        let mut proposals = vec![];
        // Settles the reality of the space, whatever is withdrawn later.
        if stream.records.is_empty() {
            proposals.push(Proposal {
                kind: "space_made".into(),
                at: now,
                body: of(json!({"withdrawal":self.space.withdrawal()})),
                made_from: vec![],
            });
        }
        let stands = self.space.withdrawal() == Withdrawal::Stands;
        let body = if stands && !sight.sources.is_empty() {
            // The event outlives what was seen, so it only names it.
            let ids: Vec<_> = sight.sources.iter().map(|source| &source.id).collect();
            json!({"sight":sight.id,"basis":ids})
        } else {
            json!({"sight":sight.id,"text":sight.text})
        };
        let step = Step {
            engine: self.name.clone(),
            owner: self.owner.clone(),
            key: StepKey(format!("change/{}", stream.seen)),
            basis: sight.sources.clone(),
            seen: Some(stream.seen),
        };
        proposals.push(Proposal {
            kind: "space_change".into(),
            at: now,
            body: of(body),
            made_from: if stands { vec![] } else { sight.sources },
        });
        Ok(Some(Todo::Ready(step, proposals)))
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
