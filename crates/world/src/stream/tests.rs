// SPDX-License-Identifier: AGPL-3.0-only
//! Reading on from the last look is compared with the plain way: ask the seat for all of it.
use super::*;
use crate::support::{Dice, Seat, src};
use psys_outlets::commit::Commit;
use psys_outlets::{
    At, BoxFuture, Json,
    commit::{Proposal, RecordReader, Step, StepKey},
    seat_test::block,
};
use std::{
    cell::Cell,
    pin::pin,
    task::{Context, Poll, Waker},
};

#[derive(Clone, Debug, Default, PartialEq)]
struct All {
    records: Vec<Record>,
    /// Sources that records name in what they say.
    named: Vec<SourceRef>,
}

impl Fold for All {
    fn add(&mut self, record: Record) -> Result<(), WorkerError> {
        if record.proposal.kind == "bad" {
            return Err(WorkerError("bad record".into()));
        }
        let named = record.proposal.made_from.iter();
        self.named
            .extend(named.filter(|s| !s.id.starts_with("record:")).cloned());
        self.records.push(record);
        Ok(())
    }
    fn sources(&self) -> &[SourceRef] {
        &self.named
    }
}

fn owner(person: u64) -> Owner {
    Owner::new("app", &format!("p{person}"), "a").unwrap()
}

const ENGINES: [&str; 2] = ["one", "two"];

/// Commits or withdraws something, in any of four streams.
fn disturb(seat: &Seat, dice: &mut Dice, steps: &Cell<u64>) {
    let n = steps.get();
    steps.set(n + 1);
    if dice.below(3) == 0 {
        // A record that stands, an outside source or something never seen.
        let standing = seat.rows(dice.pick(&ENGINES), &owner(dice.below(2)));
        let id = match dice.below(3) {
            0 if !standing.is_empty() => format!("record:{}", dice.pick(&standing).seq),
            0 | 1 => format!("s{}", dice.below(12)),
            _ => format!("elsewhere{n}"),
        };
        seat.withdraw(&id);
        return;
    }
    let (engine, owner) = (*dice.pick(&ENGINES), owner(dice.below(2)));
    let standing = seat.rows(engine, &owner);
    // A step can finish with several records or with none.
    let proposals = (0..dice.below(4)).map(|n| {
        let mut made_from = vec![];
        if dice.flip() {
            made_from.push(src(&format!("s{}", dice.below(12))));
        }
        if !standing.is_empty() && dice.below(3) == 0 {
            made_from.push(src(&format!("record:{}", dice.pick(&standing).seq)));
        }
        let fallen = block(seat.fallen(&made_from)).unwrap();
        made_from.retain(|source| !fallen.contains(source));
        Proposal {
            kind: "k".into(),
            at: At(n),
            body: Json(n.to_string()),
            made_from,
        }
    });
    let proposals = proposals.collect();
    seat.put(engine, &owner, &format!("step/{n}"), proposals);
}

/// A seat on which others write between two reads, and which fails now and then.
struct Busy<'a> {
    seat: &'a Seat,
    dice: Mutex<Dice>,
    steps: Mutex<Cell<u64>>,
    fails: bool,
    /// How much had fallen when the stream was last read.
    fell: Mutex<usize>,
}

impl Busy<'_> {
    fn look(&self) {
        let falls = block(self.seat.fallen_since(0, usize::MAX)).unwrap();
        *self.fell.lock().unwrap() = falls.len();
    }
    fn between<'a, T: Send + 'a>(
        &'a self,
        read: impl FnOnce() -> BoxFuture<'a, Result<T, Unsure>> + Send + 'a,
    ) -> BoxFuture<'a, Result<T, Unsure>> {
        Box::pin(async move {
            let (disturbs, fails) = {
                let mut dice = self.dice.lock().unwrap();
                (dice.below(6) == 0, self.fails && dice.below(8) == 0)
            };
            if disturbs {
                disturb(
                    self.seat,
                    &mut self.dice.lock().unwrap(),
                    &self.steps.lock().unwrap(),
                );
            }
            // A chance to be dropped here.
            let mut waited = false;
            std::future::poll_fn(|_| match std::mem::replace(&mut waited, true) {
                true => Poll::Ready(()),
                false => Poll::Pending,
            })
            .await;
            match fails {
                true => Err(Unsure("seat down".into())),
                false => read().await,
            }
        })
    }
}

impl RecordReader for Busy<'_> {
    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        self.between(move || {
            self.look();
            self.seat.read(engine, owner, after, limit.min(3))
        })
    }
    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        self.between(move || {
            self.look();
            self.seat.done(engine, owner, after, limit.min(3))
        })
    }
    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        self.between(move || self.seat.fallen(sources))
    }
    fn fallen_since(
        &self,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<(u64, SourceRef)>, Unsure>> {
        self.between(move || self.seat.fallen_since(after, limit.min(3)))
    }
}

/// Nothing here writes through the seat it reads.
impl Commit for Busy<'_> {
    fn claim<'a>(
        &'a self,
        _: Step,
        _: At,
        _: u64,
        _: u8,
    ) -> BoxFuture<'a, Result<psys_outlets::commit::Claimed, Unsure>> {
        unreachable!()
    }
    fn release<'a>(&'a self, _: psys_outlets::commit::Claim) -> BoxFuture<'a, Result<(), Unsure>> {
        unreachable!()
    }
    fn commit<'a>(
        &'a self,
        _: psys_outlets::commit::Claim,
        _: Vec<Proposal>,
    ) -> BoxFuture<'a, Result<psys_outlets::commit::Committed, Unsure>> {
        unreachable!()
    }
    fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        unreachable!()
    }
    fn start<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        unreachable!()
    }
}

/// The seat in full, without anything remembered.
fn plain(seat: &Seat, engine: &str, owner: &Owner) -> (Vec<Record>, BTreeSet<String>, u64) {
    let done = block(seat.done(engine, owner, 0, usize::MAX)).unwrap();
    let last = done.last().map_or(0, |(seq, _)| *seq);
    let keys = done.into_iter().map(|(_, key)| key.0).collect();
    (seat.rows(engine, owner), keys, last)
}

fn same(seen: &Seen<All>, seat: &Seat, engine: &str, owner: &Owner, case: u64) {
    let (records, finished, last) = plain(seat, engine, owner);
    assert_eq!(seen.state.records, records, "case {case}");
    assert_eq!(*seen.finished, finished, "case {case}");
    assert_eq!(seen.last, last, "case {case}");
}

fn started() -> Seat {
    let seat = Seat::default();
    for engine in ENGINES {
        block(seat.start(engine)).unwrap();
    }
    seat
}

#[test]
fn the_seat_of_these_tests_keeps_the_contract() {
    let broken = psys_outlets::seat_test::broken(Seat::default);
    assert!(broken.is_empty(), "{broken:?}");
}

#[test]
fn reading_on_is_the_same_as_reading_all_of_it() {
    for case in 0..2000 {
        let mut dice = Dice::new(case);
        let seat = started();
        let steps = Cell::new(0);
        let streams = [0, 1, 2, 3].map(|n: u64| {
            let (engine, owner) = (ENGINES[n as usize / 2], owner(n % 2));
            let stream = Stream::new(engine.into(), owner.clone(), All::default());
            (engine, owner, stream)
        });
        for _ in 0..12 {
            for _ in 0..dice.below(4) {
                disturb(&seat, &mut dice, &steps);
            }
            let (engine, owner, stream) = dice.pick(&streams);
            let seen = block(stream.read(&seat)).unwrap();
            same(&seen, &seat, engine, owner, case);
        }
        for (engine, owner, stream) in &streams {
            same(
                &block(stream.read(&seat)).unwrap(),
                &seat,
                engine,
                owner,
                case,
            );
        }
    }
}

#[test]
fn a_read_that_is_disturbed_fails_or_is_dropped_leaves_nothing_wrong_behind() {
    let (mut failed, mut dropped, mut disturbed) = (0, 0, 0);
    for case in 0..2000 {
        let mut dice = Dice::new(case);
        let seat = started();
        let steps = Cell::new(0);
        for _ in 0..6 {
            disturb(&seat, &mut dice, &steps);
        }
        let owner = owner(0);
        let stream = Stream::new("one".into(), owner.clone(), All::default());
        for round in 0..6 {
            let busy = Busy {
                seat: &seat,
                dice: Mutex::new(Dice::new(case * 100 + round)),
                steps: Mutex::new(steps.clone()),
                fails: dice.flip(),
                fell: Mutex::default(),
            };
            let at_start = steps.get();
            // Drop every third read at some point.
            let polls = if dice.below(3) == 0 {
                dice.below(12)
            } else {
                10_000
            };
            let mut read = pin!(stream.read(&busy));
            let mut cx = Context::from_waker(Waker::noop());
            let end = (0..polls).find_map(|_| match read.as_mut().poll(&mut cx) {
                Poll::Ready(end) => Some(end),
                Poll::Pending => None,
            });
            match end {
                None => dropped += 1,
                Some(Err(why)) => {
                    assert_eq!(why.0, "seat down", "case {case}");
                    failed += 1;
                }
                Some(Ok(seen)) => {
                    // Whatever fell before the last page of the stream was read is in none of it.
                    let falls = block(seat.fallen_since(0, usize::MAX)).unwrap();
                    let before = &falls[..*busy.fell.lock().unwrap()];
                    let gone = |r: &Record| {
                        let id = format!("record:{}", r.seq);
                        before.iter().any(|(_, source)| source.id == id)
                    };
                    assert!(!seen.state.records.iter().any(gone), "case {case}");
                    let last = seen.state.records.last().map_or(0, |r| r.seq);
                    assert!(last <= seen.last, "case {case}");
                }
            }
            steps.set(busy.steps.lock().unwrap().get());
            disturbed += steps.get() - at_start;
            if dice.flip() {
                same(
                    &block(stream.read(&seat)).unwrap(),
                    &seat,
                    "one",
                    &owner,
                    case,
                );
            }
        }
        same(
            &block(stream.read(&seat)).unwrap(),
            &seat,
            "one",
            &owner,
            case,
        );
    }
    // All three really happened.
    assert!(
        failed > 100 && dropped > 100 && disturbed > 100,
        "{failed} {dropped} {disturbed}"
    );
}

#[test]
fn a_quiet_look_costs_the_same_however_long_the_past_is() {
    let seat = started();
    let owner = owner(0);
    let stream = Stream::new("one".into(), owner.clone(), All::default());
    let mut costs = BTreeSet::new();
    for n in 0..500 {
        let proposal = Proposal {
            kind: "k".into(),
            at: At(n),
            body: Json("{}".into()),
            made_from: vec![src(&format!("s{n}"))],
        };
        seat.put("one", &owner, &n.to_string(), vec![proposal]);
        block(stream.read(&seat)).unwrap();
        seat.reads();
        let seen = block(stream.read(&seat)).unwrap();
        assert_eq!(seen.state.records.len() as u64, n + 1);
        costs.insert(seat.reads());
    }
    assert_eq!(costs, [2].into());
    // What falls in another stream is looked at and costs no second reading of this one.
    seat.withdraw("elsewhere");
    let kept = block(stream.read(&seat)).unwrap();
    assert_eq!(seat.reads(), 3);
    let again = block(stream.read(&seat)).unwrap();
    assert!(Arc::ptr_eq(&kept.state, &again.state));
}

#[test]
fn a_record_that_cannot_be_read_stops_every_look_until_it_is_withdrawn() {
    let seat = started();
    let owner = owner(0);
    let stream = Stream::new("one".into(), owner.clone(), All::default());
    let put = |key: &str, kind: &str| {
        let proposal = Proposal {
            kind: kind.into(),
            at: At(0),
            body: Json("{}".into()),
            made_from: vec![],
        };
        seat.put("one", &owner, key, vec![proposal])
    };
    put("a", "k");
    let bad = put("b", "bad");
    put("c", "k");
    for _ in 0..3 {
        let refused = block(stream.read(&seat)).unwrap_err();
        assert_eq!(refused.0, "bad record");
    }
    seat.withdraw(&format!("record:{bad}"));
    same(&block(stream.read(&seat)).unwrap(), &seat, "one", &owner, 0);
}
