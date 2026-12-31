// SPDX-License-Identifier: AGPL-3.0-only
//! A world that carries itself from day to day. `Life` is the committed records
//! applied in order, and the next step follows from `Life` and the time alone.
//! The host wakes `Living` at idle priority and commits one step at a time.
//! A restart resumes the last committed turn. A long absence leaves one gap.
//! With World off the host schedules no steps and attaches no World notes.
//! The seat keeps the original events. Only Moirai interprets what they mean.
//!
//! Each part owns one or more fields of `Life` and changes them in its `apply`.
//! A part reads the other fields as they stood before the record. `Life::apply`
//! calls the parts in an order that keeps this true without a copy of the life.
pub mod group;
pub mod ledger;

mod ask;
mod bond;
mod book;
mod clock;
mod day;
mod guest;
mod judge;
mod known;
mod meet;
mod plan;
mod post;
mod reach;
#[cfg(test)]
pub(crate) mod support;
#[cfg(test)]
mod tests;
mod worker;

pub use guest::{Guest, Said};
pub(crate) use known::confided;
pub use worker::{Living, News, VILLAGE};

use ledger::{Body, Life, Seq, Setting, VERSION};
use psys_outlets::{commit::Record, run::WorkerError};
use serde::Deserialize;

/// A record as every part sees it.
pub(crate) struct Entry<'a> {
    pub seq: Seq,
    /// World time of receipt, even when an earlier record is later withdrawn.
    pub at: ledger::Ms,
    /// The step key. Plans and matters are named after it.
    pub key: &'a str,
    pub body: &'a Body,
}

/// Prefix of every proposal kind. Older `world_*` records are not part of a life.
pub(crate) const KIND: &str = "life_";

pub(crate) fn body(record: &Record) -> Result<Option<Body>, WorkerError> {
    #[derive(Deserialize)]
    struct Recorded {
        v: u32,
        #[serde(flatten)]
        body: Body,
    }
    if !record.proposal.kind.starts_with(KIND) {
        return Ok(None);
    }
    let broken = |why: String| WorkerError(format!("record {}: {why}", record.seq));
    let mut read: Recorded =
        serde_json::from_str(&record.proposal.body.0).map_err(|e| broken(e.to_string()))?;
    // v1 also stored private reactions and relationship changes on sides and
    // at bedtime. Replay reads the event fields only, leaving the original intact.
    if !matches!(read.v, 1 | VERSION) {
        return Err(broken(format!("unknown version {}", read.v)));
    }
    let kind = match &read.body {
        Body::Wake(_) => "life_wake",
        Body::Rethink(_) => "life_rethink",
        Body::Tick(_) => "life_tick",
        Body::Chat(_) => "life_chat",
        Body::Open(_) => "life_open",
        Body::Turn(_) => "life_turn",
        Body::Close(_) => "life_close",
        Body::Sleep(_) => "life_sleep",
        Body::In(_) => "life_in",
        Body::Talked(_) => "life_talked",
        Body::Gap(_) => "life_gap",
    };
    if record.proposal.kind != kind {
        return Err(broken("world record kind does not match its body".into()));
    }
    // The first version explicitly invited imaginary details about successful
    // activities. Keep the tick as the account of what happened on replay.
    if read.v == 1
        && let Body::Sleep(sleep) = &mut read.body
    {
        sleep.went.clear();
    }
    Ok(Some(read.body))
}

impl Life {
    /// Before the first record: what the setting says already stood.
    pub(crate) fn start(setting: &Setting) -> Self {
        let mut life = Self::default();
        plan::start(&mut life, setting);
        bond::start(&mut life, setting);
        life
    }

    /// Adds one record. The same records give the same `Life`, however often it stopped.
    /// A record is read in full before anything changes, so a refused one leaves no trace.
    pub(crate) fn apply(&mut self, setting: &Setting, record: &Record) -> Result<(), WorkerError> {
        if record.seq <= self.seq {
            return Err(WorkerError("unordered world records".into()));
        }
        if let Some(body) = body(record)? {
            let entry = Entry {
                seq: record.seq,
                at: record.proposal.at.0,
                key: &record.key.0,
                body: &body,
            };
            // These rest on several fields at once, so they are taken before any changes.
            let stood = judge::stood(setting, self, entry.at);
            let terms = match &body {
                Body::Close(close) => meet::terms(setting, self, close),
                _ => meet::Terms::default(),
            };
            // It reads what nearly every other part changes, and none of them reads it.
            known::apply(self, setting, &entry);
            post::apply(self, &entry);
            clock::apply(self, setting, &entry, &terms);
            judge::apply(self, setting, &entry);
            // A new day of `clock` can open a seed.
            plan::apply(self, setting, &entry, &terms);
            bond::apply(self, setting, &entry);
            // The parts above still read the meeting that this one ends.
            meet::apply(self, setting, &entry);
            judge::turn_back(self, setting, stood, entry.at);
        }
        self.seq = record.seq;
        self.now = self.now.max(record.proposal.at.0);
        // Records come in the order of World time. A step left behind came back when the line
        // that had called it off was taken back, and its hour is over. An instant is judged once.
        for day in self.days.values_mut() {
            day.tries
                .retain(|a| a.at >= self.now && self.judged != Some(a.at));
        }
        for plan in self.plans.values_mut() {
            if plan.trail.last() == Some(&record.seq) {
                plan.changed = self.now;
            }
        }
        Ok(())
    }
}

/// Preserve candidate order on ties. No recommendation is a valid result.
fn rank<T>(items: impl IntoIterator<Item = T>, mut score: impl FnMut(&T) -> Option<f64>) -> Vec<T> {
    let mut ranked: Vec<_> = items
        .into_iter()
        .filter_map(|item| {
            let value = score(&item)?;
            (value > 0.0 && value <= 1.0).then_some((value, item))
        })
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    ranked.into_iter().map(|(_, item)| item).collect()
}
