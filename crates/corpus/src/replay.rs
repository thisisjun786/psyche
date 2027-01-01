// SPDX-License-Identifier: AGPL-3.0-only
//! Runs what was collected again, away from any conversation. What comes out is
//! another episode of the same lineage for the same [`Store`](crate::Store). It
//! knows neither the ledger nor a journal, so it cannot write to one.
use crate::{
    Batch,
    dataset::{Order, ranking},
    export::{Example, facts},
    hex, step_id,
};
use psys_outlets::{
    Cancel, PortError,
    corpus::{Address, Called, Episode, Observation, Outcome, Reaction, Signal, Step, StepKind},
    rerank::{Rerank, ordered},
};
use psys_types::{At, Json};
use serde_json::json;

/// One run of a model over rankings that were collected.
pub struct Rerun<'a> {
    /// Names this run. The same name over the same episodes gives the same
    /// steps, so a run that was cut short can start again.
    pub name: &'a str,
    /// The model of the host. One of this computer asks nobody outside.
    pub model: &'a dyn Rerank,
    /// The name of its connection, such as `local`.
    pub route: &'a str,
    pub now: At,
}

impl Rerun<'_> {
    /// Order the documents of each ranking in `example` again. The new episode
    /// repeats that one. A signal on each step tells whether the new best
    /// document is the one that was right before.
    ///
    /// An example without a ranking that this model can take gives an empty batch.
    ///
    /// # Errors
    /// If the model fails or its answer does not match the documents.
    pub async fn rank(&self, example: &Example, cancel: &Cancel) -> Result<Batch, PortError> {
        let first = &example.episode;
        let id = format!("replay/{}", json!([self.name, first.id]));
        let (mut steps, mut signals) = (Vec::new(), Vec::new());
        for told in &example.steps {
            let Some(Order {
                query,
                documents,
                best,
                ..
            }) = ranking(told)
            else {
                continue;
            };
            if documents.len() > self.model.cap() || !self.model.reads(query, &documents) {
                continue;
            }
            let asked = self.model.rerank(query, &documents, None, cancel).await?;
            let ranked = ordered(asked, documents.len(), None)?;
            let mut scores = vec![0.0; documents.len()];
            for place in &ranked {
                scores[place.index] = place.score;
            }
            let repeated = &told.step.address;
            let address = Address {
                // Named after the step it repeats, whatever else a later run of
                // this name leaves out or finds new.
                stream: format!("replay/{}", json!([self.name, repeated.stream])),
                position: repeated.position,
                revision: repeated.revision,
            };
            let same = ranked.first().is_some_and(|top| best.contains(&top.index));
            signals.push(Signal {
                id: format!("{}#{}", address.stream, address.position),
                revision: address.revision,
                episode: id.clone(),
                step: Some(address.clone()),
                reaction: if same {
                    Reaction::Verified
                } else {
                    Reaction::Rejected
                },
                at: self.now,
            });
            let body = json!({
                "scores": scores, "asked_by": facts(&told.step)["asked_by"],
                "replays": hex(&step_id(repeated)),
            });
            steps.push(Step {
                address,
                module: told.step.module,
                kind: StepKind::Ranking,
                turn: None,
                call: Some(Called::new(Some(self.route), Some(self.model.name()))),
                outcome: Outcome::Done,
                body: Json(body.to_string()),
                // The same texts and addresses, so nothing is stored twice.
                refs: told.step.refs.clone(),
                at: self.now,
            });
        }
        if steps.is_empty() {
            return Ok(Batch::default());
        }
        let episode = Episode {
            lineage: first.lineage.replayed(&first.id),
            at: self.now,
            id,
            ..first.clone()
        };
        Ok(Batch {
            observations: vec![Observation { episode, steps }],
            signals,
        })
    }
}
