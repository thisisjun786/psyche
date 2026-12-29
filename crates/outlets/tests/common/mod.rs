// SPDX-License-Identifier: AGPL-3.0-only
//! A small seat in memory. `off` leaves one rule out.
mod write;

use psyche_outlets::{At, BoxFuture, Owner, commit::*, outlets::SourceRef, seat_test::Bench};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[derive(Default, Clone, PartialEq, Eq, Hash, Debug)]
pub struct Engine {
    pub on: bool,
    pub generation: u64,
}
#[derive(Default, Clone)]
pub struct Data {
    pub engines: BTreeMap<String, Engine>,
    pub held: BTreeMap<StepKey, (u64, u64)>,
    pub tries: BTreeMap<StepKey, u8>,
    pub fence: u64,
    pub records: Vec<Record>,
    pub sources: BTreeMap<String, Option<u64>>,
    finished: Vec<(u64, Step)>,
    falls: Vec<(u64, SourceRef)>,
    interrupt: bool,
    // Only the two faulty seats consult the step's basis after commit.
    basis: BTreeMap<u64, Vec<SourceRef>>,
}
/// `off` names the rule this seat leaves out.
pub struct Seat {
    pub data: Arc<Mutex<Data>>,
    pub off: &'static str,
}
/// The revision that stands now. A record is a source too, named `record:<seq>`, and falls with what it was made from.
fn standing(d: &Data, id: &str, off: &str) -> Option<u64> {
    if d.sources.get(id) == Some(&None) {
        return None;
    }
    let Some(seq) = id
        .strip_prefix("record:")
        .and_then(|s| s.parse::<u64>().ok())
    else {
        return match d.sources.get(id) {
            Some(revision) => *revision,
            None if off == "unseen" || id.starts_with("record:") => None,
            None => Some(0),
        };
    };
    let r = d.records.iter().find(|r| r.seq == seq)?;
    if off == "shared-sources"
        && d.records.iter().any(|other| {
            other.key == r.key
                && other
                    .proposal
                    .made_from
                    .iter()
                    .any(|s| standing(d, &s.id, off).is_none())
        })
    {
        return None;
    }
    if off == "basis-chain"
        && d.basis[&seq]
            .iter()
            .any(|s| standing(d, &s.id, off).is_none())
    {
        return None;
    }
    (off == "chain"
        || r.proposal
            .made_from
            .iter()
            .all(|s| standing(d, &s.id, off).is_some()))
    .then_some(1)
}
fn sound(d: &Data, all: &[SourceRef], off: &str) -> Result<(), Refusal> {
    for s in all {
        match standing(d, &s.id, off) {
            None if off != "withdrawn" => return Err(Refusal::Withdrawn),
            Some(r) if r > s.revision && !matches!(off, "changed" | "lower") => {
                return Err(Refusal::Changed);
            }
            Some(r)
                if r < s.revision
                    && (s.id.starts_with("record:")
                        || off == "higher" && d.sources.contains_key(&s.id)) =>
            {
                return Err(Refusal::Changed);
            }
            _ => {}
        }
    }
    Ok(())
}
impl RecordReader for Seat {
    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        Box::pin(async move {
            let d = self.data.lock().unwrap();
            Ok(d.records
                .iter()
                .filter(|r| {
                    r.engine == engine
                        && (r.owner == *owner || self.off == "owner")
                        && r.seq > after
                })
                .filter(|r| {
                    self.off != "basis-read"
                        || d.basis[&r.seq]
                            .iter()
                            .all(|s| standing(&d, &s.id, self.off).is_some())
                })
                .filter(|r| match self.off {
                    "read-withdrawn" => true,
                    "chain" => r
                        .proposal
                        .made_from
                        .iter()
                        .all(|s| standing(&d, &s.id, self.off).is_some()),
                    _ => standing(&d, &format!("record:{}", r.seq), self.off).is_some(),
                })
                .take(limit)
                .cloned()
                .collect())
        })
    }
    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        Box::pin(async move {
            let d = self.data.lock().unwrap();
            Ok(d.finished
                .iter()
                .filter(|(seq, s)| s.engine == engine && s.owner == *owner && *seq > after)
                .filter(|(seq, _)| {
                    self.off != "done-withdrawn"
                        || standing(&d, &format!("record:{seq}"), "").is_some()
                })
                .take(limit)
                .map(|(seq, s)| (*seq, s.key.clone()))
                .collect())
        })
    }
    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async move {
            let d = self.data.lock().unwrap();
            Ok(sources
                .iter()
                .filter(|s| self.off != "fallen" && standing(&d, &s.id, self.off).is_none())
                .cloned()
                .collect())
        })
    }
    fn fallen_since<'a>(
        &'a self,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, SourceRef)>, Unsure>> {
        Box::pin(async move {
            let d = self.data.lock().unwrap();
            Ok(d.falls
                .iter()
                .filter(|(seq, _)| *seq > after)
                .take(limit)
                .cloned()
                .collect())
        })
    }
}

impl Commit for Seat {
    fn claim<'a>(
        &'a self,
        step: Step,
        now: At,
        hold_ms: u64,
        max: u8,
    ) -> BoxFuture<'a, Result<Claimed, Unsure>> {
        Box::pin(async move {
            let d = &mut *self.data.lock().unwrap();
            if self.off != "already" && d.finished(&step) {
                return Ok(Claimed::Already);
            }
            let e = &d.engines[&step.engine];
            let generation = e.generation;
            if !e.on && self.off != "stopped-claim" {
                return Ok(Claimed::No(Refusal::Stopped));
            }
            if let Err(r) = sound(d, &step.basis, self.off) {
                return Ok(Claimed::No(r));
            }
            if let Some((_, until)) = d.held.get(&step.key)
                && *until > now.0
                && (self.off == "clock" || *until - now.0 <= hold_ms.saturating_mul(2))
                && self.off != "held"
            {
                return Ok(Claimed::Held(At(*until)));
            }
            d.fence += 1;
            for source in &step.basis {
                d.sources.insert(source.id.clone(), Some(source.revision));
            }
            let t = d.tries.entry(step.key.clone()).or_default();
            let spent = *t >= max;
            if self.off != "tries" {
                *t = t.saturating_add(1);
            }
            d.held
                .insert(step.key.clone(), (d.fence, now.0.saturating_add(hold_ms)));
            let c = Claim::issue(step, generation, d.fence);
            Ok(if spent {
                Claimed::GiveUp(c)
            } else {
                Claimed::Yours(c)
            })
        })
    }
    fn release<'a>(&'a self, claim: Claim) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move {
            let d = &mut *self.data.lock().unwrap();
            let k = &claim.step().key;
            if d.held.get(k).is_some_and(|h| h.0 == claim.fence()) {
                d.held.remove(k);
                if self.off != "release" {
                    let t = d.tries.get_mut(k).unwrap();
                    *t = t.saturating_sub(1);
                }
            }
            Ok(())
        })
    }
    fn commit<'a>(
        &'a self,
        claim: Claim,
        proposals: Vec<Proposal>,
    ) -> BoxFuture<'a, Result<Committed, Unsure>> {
        Box::pin(async move { self.write(claim, proposals) })
    }
    fn stop<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.set(engine, false)
    }
    fn start<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.set(engine, true)
    }
}
impl Seat {
    fn set<'a>(&'a self, engine: &'a str, on: bool) -> BoxFuture<'a, Result<u64, Unsure>> {
        Box::pin(async move {
            let mut d = self.data.lock().unwrap();
            let e = d.engines.entry(engine.into()).or_default();
            e.on = on;
            if self.off != "raise" {
                e.generation += 1;
            }
            Ok(e.generation)
        })
    }
}
pub struct Mem {
    seat: Seat,
}
impl Bench for Mem {
    fn seat(&self) -> &dyn Commit {
        &self.seat
    }
    fn reopen(&mut self) {
        if self.seat.off == "restart-stop" {
            for e in self.seat.data.lock().unwrap().engines.values_mut() {
                e.on = true
            }
        }
        if self.seat.off == "restart-tries" {
            self.seat.data.lock().unwrap().tries.clear()
        }
    }
    fn interrupt(&mut self, claim: Claim, proposals: Vec<Proposal>) -> Result<Committed, Unsure> {
        self.seat.data.lock().unwrap().interrupt = true;
        self.block(self.seat.commit(claim, proposals))
    }
    fn put(&self, s: &SourceRef) {
        self.seat
            .data
            .lock()
            .unwrap()
            .sources
            .insert(s.id.clone(), Some(s.revision));
    }
    fn withdraw(&self, id: &str) {
        let mut d = self.seat.data.lock().unwrap();
        if self.seat.off == "forget-early" && !d.sources.contains_key(id) {
            return;
        }
        d.withdraw(id, self.seat.off);
    }
}
pub fn seat(off: &'static str) -> impl Fn() -> Mem {
    move || Mem {
        seat: Seat {
            data: Arc::default(),
            off,
        },
    }
}
