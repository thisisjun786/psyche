// SPDX-License-Identifier: AGPL-3.0-only
//! This product's own world: a harbour that changes at set times, whether or
//! not anyone is talking.
use crate::step;
use psyche_outlets::{
    BoxFuture,
    commit::RecordReader,
    outlets::{Cx, Heard, HeardIn, Plug, PlugError},
    run::{Asked, Runs, Todo, Worker, WorkerError},
};
use psyche_types::{
    At, CallKind, Json, Note, Owner, Private, Proposal, Seen, SourceRef, Step, StepKey, Unsure,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

pub const NAME: &str = "tide";
pub const TURN: &str = "tide_turn";
pub const NEWS: &str = "tide.news";
pub const INSTRUCTIONS: &str =
    "Say in one sentence what changed in the harbour since the previous turn.";

#[derive(Serialize, Deserialize)]
struct Turn {
    scene: String,
}

#[derive(Clone)]
pub struct Tide {
    seat: Arc<dyn RecordReader>,
    turns: Arc<[u64]>,
    model: String,
}

impl Tide {
    pub fn new(seat: Arc<dyn RecordReader>, mut turns: Vec<u64>, model: String) -> Self {
        turns.sort_unstable();
        turns.dedup();
        Self {
            seat,
            turns: turns.into(),
            model,
        }
    }

    async fn latest(&self, owner: &Owner) -> Result<Option<(SourceRef, String)>, Unsure> {
        let records = step::records(self.seat.as_ref(), NAME, owner).await?;
        let Some(record) = records.last() else {
            return Ok(None);
        };
        let turn: Turn = serde_json::from_str(&record.proposal.body.0)
            .map_err(|_| Unsure("unreadable harbour record".into()))?;
        Ok(Some((step::record_source(record), turn.scene)))
    }
}

fn slot(step: &Step) -> Option<At> {
    step.key.0.strip_prefix("turn/")?.parse().ok().map(At)
}

impl Worker for Tide {
    fn name(&self) -> &str {
        NAME
    }

    /// Only the newest due turn. Turns missed while the core was closed do not pile up.
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            let Some(due) = self.turns.iter().rev().find(|at| **at <= now.0) else {
                return Ok(None);
            };
            let key = StepKey(format!("turn/{due}"));
            let (seen, done) = step::done(self.seat.as_ref(), NAME, owner).await?;
            if done.contains(&key) {
                return Ok(None);
            }
            let previous = self.latest(owner).await.map_err(step::failed)?;
            let (basis, scene) = previous.map_or((vec![], None), |(source, scene)| {
                (vec![source], Some(scene))
            });
            let step = Step {
                engine: NAME.into(),
                owner: owner.clone(),
                key,
                basis,
                seen: Some(seen),
            };
            let schema = json!({
                "type": "object",
                "properties": {"scene": {"type": "string"}},
                "required": ["scene"],
                "additionalProperties": false,
            });
            let run = step::ask(
                (NAME, CallKind::World),
                owner,
                &self.model,
                INSTRUCTIONS,
                schema,
                json!({"previous": scene, "at": due}).to_string(),
            );
            Ok(Some(Todo::Ask(step, Runs::one(run))))
        })
    }

    fn wake_at<'a>(
        &'a self,
        _: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        let next = self.turns.iter().find(|at| **at > now.0);
        Box::pin(async move { Ok(next.copied().map(At)) })
    }

    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        let wrong = || WorkerError("unreadable harbour turn".into());
        let [asked] = asked else { return Err(wrong()) };
        let turn: Turn = serde_json::from_str(&asked.answer.0).map_err(|_| wrong())?;
        if turn.scene.trim().is_empty() {
            return Err(wrong());
        }
        Ok(vec![Proposal {
            kind: TURN.into(),
            at: slot(step).ok_or_else(wrong)?,
            body: Json(serde_json::to_string(&turn).map_err(|_| wrong())?),
            made_from: step.basis.clone(),
        }])
    }

    fn shorter(&self, _: &Step, _: &Private) -> Option<Private> {
        None
    }

    fn give_up(&self, _: &Step) -> Vec<Proposal> {
        Vec::new()
    }
}

impl Plug<Heard> for Tide {
    fn name(&self) -> &str {
        NEWS
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            let latest = self.latest(&input.owner).await;
            let latest = latest.map_err(|e| PlugError(e.0))?;
            Ok(latest
                .map(|(source, scene)| Note {
                    text: format!("In the harbour now: {scene}"),
                    from: vec![source],
                    seen: Seen::ModelOnly,
                })
                .into_iter()
                .collect())
        })
    }
}
