// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A seat in memory that passes, and one broken seat for each rule that must be caught.
use psyche_outlets::{
    At, BoxFuture, Owner,
    commit::*,
    outlets::SourceRef,
    seat_test::{Bench, broken},
};
use std::{
    cell::Cell,
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct Engine {
    on: bool,
    generation: u64,
}
#[derive(Default)]
struct Data {
    engines: HashMap<String, Engine>,
    held: HashMap<StepKey, (u64, u64)>,
    tries: HashMap<StepKey, u8>,
    fence: u64,
    records: Vec<Record>,
    sources: HashMap<String, Option<u64>>,
}
/// `off` names the rule this seat leaves out.
struct Seat {
    data: Arc<Mutex<Data>>,
    off: &'static str,
}
fn sound(d: &Data, all: &[SourceRef], off: &str) -> Result<(), Refusal> {
    for s in all {
        match d.sources.get(&s.id).copied().flatten() {
            None if off != "withdrawn" => return Err(Refusal::Withdrawn),
            Some(r) if r != s.revision && off != "changed" => return Err(Refusal::Changed),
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
                && self.off != "held"
            {
                return Ok(Claimed::Held(At(*until)));
            }
            d.fence += 1;
            let t = d.tries.entry(step.key.clone()).or_default();
            let spent = *t >= max;
            if self.off != "tries" {
                *t = t.saturating_add(1);
            }
            d.held.insert(step.key.clone(), (d.fence, now.0 + hold_ms));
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
            if self.off != "made_from"
                && let Err(r) = sound(d, &p.made_from, self.off)
            {
                return Ok(Committed::Refused(r));
            }
            let seq = d.records.len() as u64 + 1;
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
                    self.off == "read-withdrawn"
                        || r.proposal
                            .made_from
                            .iter()
                            .all(|s| d.sources.get(&s.id).copied().flatten().is_some())
                })
                .take(limit)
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
struct Mem {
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
        self.seat
            .data
            .lock()
            .unwrap()
            .sources
            .insert(id.into(), None);
    }
}
fn seat(off: &'static str) -> impl Fn() -> Mem {
    move || Mem {
        seat: Seat {
            data: Arc::default(),
            off,
        },
        opened: Cell::new(0),
    }
}

#[test]
fn a_sound_seat_breaks_no_rule() {
    assert_eq!(broken(seat("")), Vec::<&str>::new());
}
#[test]
fn each_missing_rule_is_caught() {
    let offs = [
        "already",
        "stopped-claim",
        "withdrawn",
        "changed",
        "held",
        "tries",
        "release",
        "generation",
        "raise",
        "fence",
        "made_from",
        "owner",
        "read-withdrawn",
        "restart-stop",
        "restart-tries",
    ];
    let missed: Vec<_> = offs
        .into_iter()
        .filter(|o| {
            let b = broken(seat(o));
            println!("{o}: {b:?}");
            b.is_empty()
        })
        .collect();
    assert_eq!(missed, Vec::<&str>::new());
}
