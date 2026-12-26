// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A small seat in memory. `off` leaves one rule out.

use psyche_outlets::{At, BoxFuture, Owner, commit::*, outlets::SourceRef, seat_test::Bench};
use std::{
    cell::Cell,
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
    // Only the two faulty seats retain the step's basis after commit.
    basis: BTreeMap<u64, Vec<SourceRef>>,
}
/// `off` names the rule this seat leaves out.
pub struct Seat {
    pub data: Arc<Mutex<Data>>,
    pub off: &'static str,
}
/// The revision that stands now. A record is a source too, named `record:<seq>`, and falls with what it was made from.
fn standing(d: &Data, id: &str, off: &str) -> Option<u64> {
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
            if self.off != "already" && d.records.iter().any(|r| r.key == step.key) {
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
    fn commit<'a>(&'a self, claim: Claim, p: Proposal) -> BoxFuture<'a, Result<Committed, Unsure>> {
        Box::pin(async move {
            let d = &mut *self.data.lock().unwrap();
            let s = claim.step();
            let e = &d.engines[&s.engine];
            if (!e.on || e.generation != claim.generation()) && self.off != "generation" {
                return Ok(Committed::Refused(Refusal::Stopped));
            }
            if d.held.get(&s.key).map(|h| h.0) != Some(claim.fence()) && self.off != "fence" {
                return Ok(Committed::Refused(Refusal::NotHeld));
            }
            if let Err(r) = sound(d, &s.basis, self.off) {
                return Ok(Committed::Refused(r));
            }
            if self.off != "seen"
                && s.seen.is_some_and(|n| {
                    d.records
                        .iter()
                        .any(|r| r.engine == s.engine && r.owner == s.owner && r.seq > n)
                })
            {
                return Ok(Committed::Refused(Refusal::Changed));
            }
            if self.off != "made_from"
                && let Err(r) = sound(d, &p.made_from, self.off)
            {
                return Ok(Committed::Refused(r));
            }
            let seq = d.records.len() as u64 + 1;
            for source in &p.made_from {
                d.sources.insert(source.id.clone(), Some(source.revision));
            }
            if matches!(self.off, "basis-read" | "basis-chain") {
                d.basis.insert(seq, s.basis.clone());
            }
            d.records.push(Record {
                seq,
                engine: s.engine.clone(),
                owner: s.owner.clone(),
                key: s.key.clone(),
                proposal: p,
            });
            Ok(Committed::Written(seq))
        })
    }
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
                .filter(|r| {
                    self.off == "read-withdrawn"
                        || r.proposal
                            .made_from
                            .iter()
                            .all(|s| standing(&d, &s.id, self.off).is_some())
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
            Ok(d.records
                .iter()
                .filter(|r| r.engine == engine && r.owner == *owner && r.seq > after)
                .filter(|r| {
                    self.off != "done-withdrawn"
                        || standing(&d, &format!("record:{}", r.seq), "").is_some()
                })
                .take(limit)
                .map(|r| (r.seq, r.key.clone()))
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
    opened: Cell<u32>,
}
impl Bench for Mem {
    fn seat(&self) -> &dyn Commit {
        &self.seat
    }
    fn reopen(&mut self) {
        self.opened.set(self.opened.get() + 1);
        if self.seat.off == "restart-stop" {
            for e in self.seat.data.lock().unwrap().engines.values_mut() {
                e.on = true
            }
        }
        if self.seat.off == "restart-tries" {
            self.seat.data.lock().unwrap().tries.clear()
        }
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
        if self.seat.off != "forget-early" || d.sources.contains_key(id) {
            d.sources.insert(id.into(), None);
        }
    }
}
pub fn seat(off: &'static str) -> impl Fn() -> Mem {
    move || Mem {
        seat: Seat {
            data: Arc::default(),
            off,
        },
        opened: Cell::new(0),
    }
}
