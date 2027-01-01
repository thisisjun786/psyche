// SPDX-License-Identifier: AGPL-3.0-only
//! Notices change. There is no way from here to a model: every step is ready as it is.
use super::{Protocol, Space, Withdrawal};
use crate::stream::{Fold, Stream};
use psys_outlets::{
    At, BoxFuture, Json, Owner,
    commit::{Commit, Proposal, Record, Step, StepKey},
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
    /// The last state that the space has on record, told before each look. What is
    /// seen can differ from it several times before it is written down.
    fn recorded(&self, _sight: &str) {}
    /// When the core expects something, as its own scheduler has it.
    fn expected(&self, _now: At) -> Option<At> {
        None
    }
}

/// What an observer still has of what it noticed.
#[derive(Clone)]
struct Noticed {
    space: Space,
    /// Whether any record stands.
    made: bool,
    /// The last state that still stands.
    last: Option<String>,
}

impl Fold for Noticed {
    fn add(&mut self, record: Record) -> Result<(), WorkerError> {
        let body = super::body(&self.space, &record)?;
        self.made = true;
        // A board writes into the same stream and says nothing about the surroundings.
        if let Some(sight) = body["sight"].as_str() {
            self.last = Some(sight.into());
        }
        Ok(())
    }
}

pub struct Observer {
    space: Space,
    name: String,
    owner: Owner,
    seat: Arc<dyn Commit>,
    stream: Stream<Noticed>,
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
        let nothing = Noticed {
            space: space.clone(),
            made: false,
            last: None,
        };
        Ok(Self {
            name: space.engine(),
            stream: Stream::new(space.engine(), owner.clone(), nothing),
            space,
            owner,
            seat,
            around,
        })
    }

    async fn notice(&self, now: At) -> Result<Option<Todo>, WorkerError> {
        let seen = self.stream.read(self.seat.as_ref()).await?;
        if let Some(last) = &seen.state.last {
            self.around.recorded(last);
        }
        let Some(sight) = self.around.look(now).await? else {
            return Ok(None);
        };
        let fallen = self.seat.fallen(&sight.sources).await;
        if !fallen.map_err(|e| WorkerError(e.0))?.is_empty() {
            return Ok(None);
        }
        if seen.state.last.as_ref() == Some(&sight.id) {
            return Ok(None);
        }
        // Counted in this space alone, so that no other space shows in what it writes. Records
        // from before are named after a number of the whole seat, which can be the same.
        let key = (seen.finished.len()..)
            .map(|n| format!("change/{n}"))
            .find(|key| !seen.finished.contains(key))
            .ok_or_else(|| WorkerError("no step left".into()))?;
        let of = |more: Value| {
            let mut body = json!({"v":1,"space":self.space.id(),"reality":self.space.reality()});
            if let (Some(body), Value::Object(more)) = (body.as_object_mut(), more) {
                body.extend(more);
            }
            Json(body.to_string())
        };
        let mut proposals = vec![];
        // Settles the reality of the space, whatever is withdrawn later.
        if !seen.state.made {
            proposals.push(Proposal {
                kind: "space_made".into(),
                at: now,
                body: of(json!({"withdrawal":self.space.withdrawal()})),
                made_from: vec![],
            });
        }
        let stands = self.space.withdrawal() == Withdrawal::Keep;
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
            key: StepKey(key),
            basis: sight.sources.clone(),
            seen: Some(seen.last),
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
