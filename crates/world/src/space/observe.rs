// SPDX-License-Identifier: AGPL-3.0-only
//! Notices change. There is no way from here to a model: every step is ready as it is.
use super::{Protocol, Space, Withdrawal};
use crate::stream::{Fold, Seen, Stream};
use psys_outlets::{
    At, BoxFuture, Json, Owner,
    commit::{Commit, Proposal, Record, Step, StepKey},
    outlets::SourceRef,
    run::{Asked, Private, Todo, Worker, WorkerError},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, PoisonError};

/// How the surroundings look at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sight {
    /// Names this state. The same state has the same name.
    pub id: String,
    pub text: String,
    pub sources: Vec<SourceRef>,
}

/// What came of one look.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Look {
    Seen(Sight),
    /// There is nothing to see.
    Nothing,
    /// It could not be seen, with the reason in a few words. Nobody knows whether anything
    /// changed.
    Unknown(String),
    /// Only a part could be seen, with the reason in a few words. The state holds what was
    /// last seen of the rest, so nothing there counts as a change.
    Partly(Sight, String),
}

/// What a core lets a space watch.
pub trait Surroundings: Send + Sync {
    fn look(&self, now: At) -> BoxFuture<'_, Result<Look, WorkerError>>;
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
    /// Whether the last look on record failed.
    blind: bool,
    /// The last look on record that did not.
    ok: Option<At>,
}

impl Fold for Noticed {
    fn add(&mut self, record: Record) -> Result<(), WorkerError> {
        let body = super::body(&self.space, &record)?;
        self.made = true;
        // A board writes into the same stream and says nothing about the surroundings.
        if let Some(sight) = body["sight"].as_str() {
            self.last = Some(sight.into());
            self.blind = body["unseen"].is_string();
            if !self.blind {
                self.ok = Some(record.proposal.at);
            }
        }
        if let Some(watch) = body["watch"].as_str() {
            self.blind = watch == "unknown";
            self.ok = body["last_ok_at"].as_u64().map(At).or(self.ok);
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
    /// The last look of this process that did not fail.
    ok: Mutex<Option<At>>,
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
            blind: false,
            ok: None,
        };
        Ok(Self {
            name: space.engine(),
            stream: Stream::new(space.engine(), owner.clone(), nothing),
            space,
            owner,
            seat,
            around,
            ok: Mutex::default(),
        })
    }

    async fn notice(&self, now: At) -> Result<Option<Todo>, WorkerError> {
        let seen = self.stream.read(self.seat.as_ref()).await?;
        if let Some(last) = &seen.state.last {
            self.around.recorded(last);
        }
        let (sight, unseen) = match self.around.look(now).await? {
            Look::Seen(sight) => (Some(sight), None),
            Look::Nothing => (None, None),
            // Once is enough, however long it lasts.
            Look::Unknown(_) if seen.state.blind => return Ok(None),
            Look::Partly(sight, why) if seen.state.blind => (Some(sight), Some(why)),
            Look::Unknown(why) | Look::Partly(_, why) => {
                let here = *self.ok.lock().unwrap_or_else(PoisonError::into_inner);
                let body = json!({"watch":"unknown","why":why,
                    "last_ok_at":here.max(seen.state.ok).map(|at| at.0)});
                return self.say(&seen, "space_watch", body, vec![], now).map(Some);
            }
        };
        if unseen.is_none() {
            *self.ok.lock().unwrap_or_else(PoisonError::into_inner) = Some(now);
        }
        let again = || {
            let body = json!({"watch":"ok","last_ok_at":now.0});
            let sees = seen.state.blind && unseen.is_none();
            let said = sees.then(|| self.say(&seen, "space_watch", body, vec![], now));
            said.transpose()
        };
        let Some(sight) = sight else {
            return again();
        };
        let fallen = self.seat.fallen(&sight.sources).await;
        let fallen = !fallen.map_err(|e| WorkerError(e.0))?.is_empty();
        if fallen || seen.state.last.as_ref() == Some(&sight.id) {
            return again();
        }
        let stands = self.space.withdrawal() == Withdrawal::Keep;
        let mut body = if stands && !sight.sources.is_empty() {
            // The event outlives what was seen, so it only names it.
            let ids: Vec<_> = sight.sources.iter().map(|source| &source.id).collect();
            json!({"sight":sight.id,"basis":ids})
        } else {
            json!({"sight":sight.id,"text":sight.text})
        };
        if let Some(why) = &unseen {
            body["unseen"] = json!(why);
        }
        self.say(&seen, "space_change", body, sight.sources, now)
            .map(Some)
    }

    /// A step that puts one record down.
    fn say(
        &self,
        seen: &Seen<Noticed>,
        kind: &str,
        body: Value,
        sources: Vec<SourceRef>,
        now: At,
    ) -> Result<Todo, WorkerError> {
        // Counted in this space alone, so that no other space shows in what it writes. Records
        // from before are named after a number of the whole seat, which can be the same.
        let key = (seen.finished.len()..)
            .map(|n| format!("{}/{n}", kind.trim_start_matches("space_")))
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
        let step = Step {
            engine: self.name.clone(),
            owner: self.owner.clone(),
            key: StepKey(key),
            basis: sources.clone(),
            seen: Some(seen.last),
        };
        proposals.push(Proposal {
            kind: kind.into(),
            at: now,
            body: of(body),
            made_from: match self.space.withdrawal() {
                Withdrawal::Keep => vec![],
                Withdrawal::RemoveDerived => sources,
            },
        });
        Ok(Todo::Ready(step, proposals))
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
