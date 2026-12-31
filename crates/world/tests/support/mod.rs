// SPDX-License-Identifier: AGPL-3.0-only
//! A commit seat in memory that finds everything by index, so that a test of thousands of
//! records measures the engine and not the seat. `seat_test::broken` holds it to the contract.
#![allow(dead_code)]
use psys_outlets::{
    At, BoxFuture, Json, Owner,
    commit::*,
    outlets::SourceRef,
    run::{Asked, Private, Todo, Worker},
    seat_test::{Bench, block},
};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

type Place = (String, Owner);

#[derive(Default)]
struct Line {
    done: Vec<(u64, StepKey)>,
    keys: HashMap<String, Vec<u64>>,
    rows: Vec<Record>,
}

struct Lease {
    generation: u64,
    fence: u64,
    until: u64,
}

#[derive(Default)]
struct Data {
    engines: HashMap<String, (bool, u64)>,
    lines: HashMap<Place, Line>,
    held: HashMap<(Place, String), Lease>,
    tries: HashMap<(Place, String), u8>,
    /// The latest revision, or `None` once it was withdrawn.
    sources: HashMap<String, Option<u64>>,
    /// The records made from a source.
    made: HashMap<String, Vec<u64>>,
    falls: Vec<(u64, SourceRef)>,
    fence: u64,
    last: u64,
}

/// Clones share the same data, like two processes on one database.
#[derive(Clone, Default)]
pub struct Seat {
    data: Arc<Mutex<Data>>,
    reads: Arc<AtomicU64>,
}

fn number(id: &str) -> Option<u64> {
    id.strip_prefix("record:")?.parse().ok()
}

impl Data {
    fn check(&self, source: &SourceRef) -> Result<(), Refusal> {
        match (self.sources.get(&source.id), number(&source.id)) {
            (Some(None), _) | (None, Some(_)) => Err(Refusal::Withdrawn),
            (Some(Some(known)), None) if source.revision < *known => Err(Refusal::Changed),
            (Some(Some(known)), Some(_)) if source.revision != *known => Err(Refusal::Changed),
            _ => Ok(()),
        }
    }

    fn register(&mut self, source: &SourceRef) {
        let new = || Some(source.revision);
        if let Some(known) = self
            .sources
            .entry(source.id.clone())
            .or_insert_with(new)
            .as_mut()
        {
            *known = source.revision.max(*known);
        }
    }

    fn withdraw(&mut self, id: &str) {
        let mut open = BTreeSet::new();
        self.fall(id, &mut open);
        while let Some(seq) = open.pop_first() {
            self.fall(&format!("record:{seq}"), &mut open);
        }
    }

    fn fall(&mut self, id: &str, open: &mut BTreeSet<u64>) {
        let revision = match self.sources.insert(id.into(), None) {
            Some(None) => return,
            Some(Some(revision)) => revision,
            None => 0,
        };
        let id = id.to_owned();
        open.extend(self.made.get(&id).into_iter().flatten());
        let n = self.falls.len() as u64 + 1;
        self.falls.push((n, SourceRef { id, revision }));
    }

    fn write(&mut self, claim: &Claim, proposals: Vec<Proposal>) -> Committed {
        let step = claim.step();
        let place = (step.engine.clone(), step.owner.clone());
        if self.engines.get(&step.engine) != Some(&(true, claim.generation())) {
            return Committed::Refused(Refusal::Stopped);
        }
        let line = self.lines.entry(place.clone()).or_default();
        if let Some(numbers) = line.keys.get(&step.key.0) {
            return Committed::Already(numbers.clone());
        }
        let last = line.done.last().map_or(0, |(seq, _)| *seq);
        let held = (place.clone(), step.key.0.clone());
        if self.held.get(&held).map(|h| (h.fence, h.generation))
            != Some((claim.fence(), claim.generation()))
        {
            return Committed::Refused(Refusal::NotHeld);
        }
        if step.seen.is_some_and(|seen| seen != last) {
            return Committed::Refused(Refusal::Changed);
        }
        let sources = || proposals.iter().flat_map(|p| &p.made_from);
        if let Err(why) = step
            .basis
            .iter()
            .chain(sources())
            .try_for_each(|s| self.check(s))
        {
            return Committed::Refused(why);
        }
        for source in sources() {
            self.register(source);
        }
        self.held.remove(&held);
        let mut numbers = vec![];
        for proposal in proposals {
            self.last += 1;
            let seq = self.last;
            numbers.push(seq);
            for source in &proposal.made_from {
                self.made.entry(source.id.clone()).or_default().push(seq);
            }
            self.sources.insert(format!("record:{seq}"), Some(1));
            let line = self.lines.entry(place.clone()).or_default();
            line.rows.push(Record {
                seq,
                engine: step.engine.clone(),
                owner: step.owner.clone(),
                key: step.key.clone(),
                proposal,
            });
        }
        if numbers.is_empty() {
            self.last += 1;
        }
        let line = self.lines.entry(place).or_default();
        line.done.push((self.last, step.key.clone()));
        line.keys.insert(step.key.0.clone(), numbers.clone());
        Committed::Written(numbers)
    }
}

impl Seat {
    fn data(&self) -> MutexGuard<'_, Data> {
        self.data.lock().unwrap()
    }
    pub fn withdraw(&self, id: &str) {
        self.data().withdraw(id);
    }
    /// Operations that only read, since the last call.
    pub fn reads(&self) -> u64 {
        self.reads.swap(0, Ordering::Relaxed)
    }
    fn reply<T: Send + 'static>(&self, value: T) -> BoxFuture<'_, Result<T, Unsure>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        Box::pin(std::future::ready(Ok(value)))
    }
    pub fn rows(&self, engine: &str, owner: &Owner) -> Vec<Record> {
        block(self.read(engine, owner, 0, usize::MAX)).unwrap()
    }
    /// Commits one finished step of a stream directly.
    pub fn put(&self, engine: &str, owner: &Owner, key: &str, proposals: Vec<Proposal>) -> u64 {
        let step = Step {
            engine: engine.into(),
            owner: owner.clone(),
            key: StepKey(key.into()),
            basis: vec![],
            seen: None,
        };
        let Claimed::Yours(claim) = block(self.claim(step, At(0), 10, 3)).unwrap() else {
            panic!("claim denied: {key}")
        };
        let committed = block(self.commit(claim, proposals)).unwrap();
        assert!(matches!(committed, Committed::Written(_)), "{committed:?}");
        self.data().last
    }
}

fn after<T: Clone>(items: &[T], seq: impl Fn(&T) -> u64, after: u64) -> &[T] {
    &items[items.partition_point(|item| seq(item) <= after)..]
}

impl RecordReader for Seat {
    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        from: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        let data = self.data();
        let line = data.lines.get(&(engine.to_owned(), owner.clone()));
        let rows = line.map_or(&[][..], |line| after(&line.rows, |r| r.seq, from));
        let stands = |r: &&Record| data.sources[&format!("record:{}", r.seq)].is_some();
        let page = rows.iter().filter(stands).take(limit).cloned().collect();
        drop(data);
        self.reply(page)
    }
    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        from: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        let data = self.data();
        let line = data.lines.get(&(engine.to_owned(), owner.clone()));
        let done = line.map_or(&[][..], |line| after(&line.done, |(seq, _)| *seq, from));
        let page = done.iter().take(limit).cloned().collect();
        drop(data);
        self.reply(page)
    }
    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        let data = self.data();
        let gone = |s: &&SourceRef| match data.sources.get(&s.id) {
            Some(known) => known.is_none(),
            None => number(&s.id).is_some(),
        };
        let gone = sources.iter().filter(gone).cloned().collect();
        drop(data);
        self.reply(gone)
    }
    fn fallen_since(
        &self,
        from: u64,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<(u64, SourceRef)>, Unsure>> {
        let data = self.data();
        let falls = after(&data.falls, |(n, _)| *n, from);
        let page = falls.iter().take(limit).cloned().collect();
        drop(data);
        self.reply(page)
    }
}

impl Commit for Seat {
    fn claim<'a>(
        &'a self,
        step: Step,
        now: At,
        hold: u64,
        most: u8,
    ) -> BoxFuture<'a, Result<Claimed, Unsure>> {
        let mut data = self.data();
        let place = (step.engine.clone(), step.owner.clone());
        let claimed = 'claim: {
            if data
                .lines
                .get(&place)
                .is_some_and(|line| line.keys.contains_key(&step.key.0))
            {
                break 'claim Claimed::Already;
            }
            let Some(&(true, generation)) = data.engines.get(&step.engine) else {
                break 'claim Claimed::No(Refusal::Stopped);
            };
            if let Err(why) = step.basis.iter().try_for_each(|s| data.check(s)) {
                break 'claim Claimed::No(why);
            }
            let key = (place, step.key.0.clone());
            if let Some(held) = data.held.get(&key)
                && held.generation == generation
                && held.until > now.0
                && held.until - now.0 <= hold.saturating_mul(2)
            {
                break 'claim Claimed::Held(At(held.until));
            }
            for source in &step.basis {
                data.register(source);
            }
            data.fence += 1;
            let fence = data.fence;
            let tries = data.tries.entry(key.clone()).or_default();
            let spent = *tries >= most;
            *tries = tries.saturating_add(1);
            let until = now.0.saturating_add(hold);
            let lease = Lease {
                generation,
                fence,
                until,
            };
            data.held.insert(key, lease);
            let claim = Claim::issue(step, generation, fence);
            match spent {
                true => Claimed::GiveUp(claim),
                false => Claimed::Yours(claim),
            }
        };
        Box::pin(std::future::ready(Ok(claimed)))
    }
    fn release<'a>(&'a self, claim: Claim) -> BoxFuture<'a, Result<(), Unsure>> {
        let mut data = self.data();
        let step = claim.step();
        let key = (
            (step.engine.clone(), step.owner.clone()),
            step.key.0.clone(),
        );
        if data
            .held
            .get(&key)
            .is_some_and(|h| h.fence == claim.fence())
        {
            data.held.remove(&key);
            if let Some(tries) = data.tries.get_mut(&key) {
                *tries = tries.saturating_sub(1);
            }
        }
        Box::pin(std::future::ready(Ok(())))
    }
    fn commit<'a>(
        &'a self,
        claim: Claim,
        proposals: Vec<Proposal>,
    ) -> BoxFuture<'a, Result<Committed, Unsure>> {
        let committed = self.data().write(&claim, proposals);
        Box::pin(std::future::ready(Ok(committed)))
    }
    fn stop<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.switch(engine, false)
    }
    fn start<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.switch(engine, true)
    }
}

impl Seat {
    fn switch(&self, engine: &str, on: bool) -> BoxFuture<'_, Result<u64, Unsure>> {
        let mut data = self.data();
        let engine = data.engines.entry(engine.into()).or_default();
        *engine = (on, engine.1 + 1);
        Box::pin(std::future::ready(Ok(engine.1)))
    }
}

impl Bench for Seat {
    fn seat(&self) -> &dyn Commit {
        self
    }
    fn reopen(&mut self) {}
    fn put(&self, source: &SourceRef) {
        self.data().register(source);
    }
    fn withdraw(&self, id: &str) {
        self.data().withdraw(id);
    }
}

pub fn src(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

/// What came of asking a worker for its next step.
pub enum Moved {
    Quiet,
    Ready(StepKey),
    /// The requests a model was asked.
    Asked(StepKey, Vec<Private>),
}

/// Takes one step of a worker, with `reply` as the model. An answer that cannot be used gives
/// the step up, as the driver does in the end.
pub fn step(
    seat: &Seat,
    worker: &dyn Worker,
    owner: &Owner,
    now: At,
    reply: &mut dyn FnMut(&Private) -> String,
) -> Moved {
    let Some(todo) = block(worker.next(owner, now)).unwrap() else {
        return Moved::Quiet;
    };
    let (Todo::Ready(step, _) | Todo::Ask(step, _)) = &todo;
    let step = step.clone();
    let claim = match block(seat.claim(step.clone(), now, 10, 3)).unwrap() {
        Claimed::Yours(claim) => claim,
        other => panic!("{}: {other:?}", step.key.0),
    };
    let (proposals, asked) = match todo {
        Todo::Ready(_, proposals) => (proposals, None),
        Todo::Ask(_, runs) => {
            let runs: Vec<_> = runs.iter().cloned().collect();
            let answers: Vec<_> = runs.iter().map(|run| Json(reply(run))).collect();
            let pairs = runs.iter().zip(&answers);
            let asked: Vec<_> = pairs.map(|(run, answer)| Asked { run, answer }).collect();
            let read = worker.read(&step, &asked);
            (read.unwrap_or_else(|_| worker.give_up(&step)), Some(runs))
        }
    };
    let committed = block(seat.commit(claim, proposals)).unwrap();
    assert!(
        matches!(committed, Committed::Written(_)),
        "{}: {committed:?}",
        step.key.0
    );
    match asked {
        Some(runs) => Moved::Asked(step.key, runs),
        None => Moved::Ready(step.key),
    }
}

/// A seeded stream of numbers. The same seed gives the same case on every machine.
pub struct Dice(u64);
impl Dice {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x5851_f42d_4c95_7f2d)
    }
    /// A number below `n`.
    pub fn below(&mut self, n: u64) -> u64 {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }
    pub fn flip(&mut self) -> bool {
        self.below(2) == 0
    }
    pub fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len() as u64) as usize]
    }
}
