// SPDX-License-Identifier: AGPL-3.0-only
//! What the engines decided, from the ledger, and which models they asked, from
//! their receipts. A step of an engine that wrote nothing counts as well: it
//! looked and stayed silent.
use crate::{
    Batch,
    journal::{model, original, session_of},
};
use psys_outlets::corpus::{
    Address, Episode, EpisodeKind, Lineage, Module, Observation, Origin, Outcome, Reaction,
    Reference, Signal, Step, StepKind,
};
use psys_outlets::stream::{EngineId, SPACE, WORLD};
use psys_types::{At, Json, Owner, Receipt, Record, SourceRef, StepKey};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The name that the evidence of a goal is committed under.
pub const COMPLETION: &str = "completion";
/// The name that memory is committed under.
pub const MEMORY: &str = "moirai";

/// The module behind a name in the ledger.
#[must_use]
pub fn module(engine: &str) -> Module {
    match engine {
        MEMORY => return Module::Atropos,
        COMPLETION => return Module::Daedalus,
        WORLD => return Module::Clotho,
        space if space.starts_with(SPACE) => return Module::Clotho,
        _ => {}
    }
    match EngineId::writer(engine) {
        Some(EngineId::Atropos) => Module::Atropos,
        Some(EngineId::Lachesis) => Module::Lachesis,
        Some(EngineId::Clotho) => Module::Clotho,
        None => Module::Product,
    }
}

/// Where the calls of the engines for one owner are numbered, by their line in
/// the file of receipts.
#[must_use]
pub fn receipts(seat: &str, owner: &Owner) -> String {
    let parts = json!([seat, owner.product(), owner.person(), owner.agent()]);
    format!("receipts/{parts}")
}

/// The work of one engine for one owner in one ledger.
pub struct Stream<'a> {
    /// The ledger, which numbers its records on its own.
    pub seat: &'a str,
    pub engine: &'a str,
    pub owner: &'a Owner,
}

impl Stream<'_> {
    /// Where the decisions of this engine are numbered.
    #[must_use]
    pub fn decisions(&self) -> String {
        let owner = self.owner;
        let parts = json!([
            self.seat,
            self.engine,
            owner.product(),
            owner.person(),
            owner.agent()
        ]);
        format!("seat/{parts}")
    }

    fn episode(&self, key: &str, at: At) -> Episode {
        let owner = self.owner;
        let parts = json!([
            self.seat,
            self.engine,
            owner.product(),
            owner.person(),
            owner.agent(),
            key
        ]);
        let id = format!("engine/{parts}");
        let mut lineage = Lineage::top(&id, Origin::Engine);
        // The steps of one goal share its name.
        if module(self.engine) == Module::Daedalus {
            lineage.job = key.split_once('/').map(|(goal, _)| goal.to_owned());
        }
        Episode {
            lineage,
            owner: owner.clone(),
            module: module(self.engine),
            kind: EpisodeKind::Engine,
            at,
            id,
        }
    }

    /// Finished steps with the number that each ended at, and the records that
    /// stand between `after` and the last of them. `now` dates a step that left
    /// no record.
    #[must_use]
    pub fn finished(&self, done: &[(u64, StepKey)], records: &[Record], now: At) -> Batch {
        let mut by_key: BTreeMap<&str, Vec<&Record>> = BTreeMap::new();
        for record in records {
            by_key.entry(&record.key.0).or_default().push(record);
        }
        let mut batch = Batch::default();
        for (last, key) in done {
            let mine = by_key.remove(key.0.as_str()).unwrap_or_default();
            let at = mine.first().map_or(now, |record| record.proposal.at);
            let episode = self.episode(&key.0, at);
            let mut steps: Vec<_> = mine.iter().map(|record| self.decision(record)).collect();
            if steps.is_empty() {
                steps.push(self.silence(*last, at));
            } else if mine.iter().all(|record| record.seq < *last) {
                steps.push(self.cut_short(*last, at));
            }
            for record in &mine {
                batch.signals.extend(self.signal(record, &episode));
            }
            batch.observations.push(Observation { episode, steps });
        }
        batch
    }

    fn step(&self, seq: u64, kind: StepKind, outcome: Outcome, body: &Value, at: At) -> Step {
        Step {
            address: Address {
                stream: self.decisions(),
                position: seq,
                revision: 1,
            },
            module: module(self.engine),
            kind,
            turn: None,
            call: None,
            outcome,
            body: Json(body.to_string()),
            refs: Vec::new(),
            at,
        }
    }

    // Nothing stands for it. Either it wrote nothing, or that was withdrawn
    // since. Both leave nothing to learn from except that it ended here.
    fn silence(&self, seq: u64, at: At) -> Step {
        let body = json!({"decision": null});
        self.step(seq, StepKind::Decision, Outcome::Silent, &body, at)
    }

    // The last record was withdrawn and an earlier one stands. Without a step
    // here the next reading would start inside this one and find it empty.
    fn cut_short(&self, seq: u64, at: At) -> Step {
        let body = json!({"stage": "withdrawn"});
        self.step(seq, StepKind::Stage, Outcome::Done, &body, at)
    }

    fn decision(&self, record: &Record) -> Step {
        let proposal = &record.proposal;
        let body = json!({"decision": proposal.kind, "chars": proposal.body.0.chars().count()});
        let kind = if module(self.engine) == Module::Daedalus {
            StepKind::Stage
        } else {
            StepKind::Decision
        };
        let mut step = self.step(
            record.seq,
            kind,
            outcome(&proposal.kind),
            &body,
            proposal.at,
        );
        let refer = |role: &'static str, source: &SourceRef| Reference {
            role: role.into(),
            target: original(source, self.seat),
        };
        let own = SourceRef {
            id: format!("record:{}", record.seq),
            revision: 1,
        };
        step.refs.push(refer("decision", &own));
        let made_from = proposal.made_from.iter();
        step.refs
            .extend(made_from.map(|source| refer("made_from", source)));
        step
    }

    /// What a record says about how a person took something. The conversation
    /// that it came from is what was taken that way.
    fn signal(&self, record: &Record, episode: &Episode) -> Option<Signal> {
        let reaction = reaction(&record.proposal.kind)?;
        let mut sources = record.proposal.made_from.iter();
        let said_in = sources.find_map(|source| session_of(self.seat, &source.id));
        Some(Signal {
            id: format!("{}#{}", self.decisions(), record.seq),
            revision: 1,
            episode: said_in.unwrap_or_else(|| episode.id.clone()),
            step: None,
            reaction,
            at: record.proposal.at,
        })
    }

    /// One call of this engine to a model. `line` is its place in the file of
    /// receipts.
    #[must_use]
    pub fn asked(&self, key: &str, line: u64, receipt: &Receipt) -> Observation {
        let (call, outcome, body) = model(receipt);
        let at = At(receipt.sent_ms);
        let step = Step {
            address: Address {
                stream: receipts(self.seat, self.owner),
                position: line,
                revision: 1,
            },
            call: Some(call),
            ..self.step(line, StepKind::Model, outcome, &body, at)
        };
        Observation {
            episode: self.episode(key, at),
            steps: vec![step],
        }
    }
}

/// How a decision of this kind turned out. What was considered and turned down
/// teaches as much as what was kept.
fn outcome(kind: &str) -> Outcome {
    match kind {
        "mind_doubt" => Outcome::Unsure,
        "mind_left_out" | "space_declined" | "world_skipped" | "pieria_dropped"
        | "pieria_cancel" => Outcome::Dismissed,
        "give_up" | "world_give_up" | "space_gave_up" | "space_missed" => Outcome::Failed,
        _ => Outcome::Done,
    }
}

fn reaction(kind: &str) -> Option<Reaction> {
    match kind {
        "pieria_correction" => Some(Reaction::Corrected),
        // The person took a correction or a promise back.
        "pieria_cancel" => Some(Reaction::Rejected),
        "completed" => Some(Reaction::Verified),
        _ => None,
    }
}
