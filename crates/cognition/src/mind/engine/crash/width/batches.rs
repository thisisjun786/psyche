// SPDX-License-Identifier: AGPL-3.0-only
//! Short runs of one conversation that share an extraction.
use super::selective::{Turns, publish, talk};
use super::*;
use crate::mind::claim::Moment;

const PAUSE: u64 = 1_000;

/// A short turn: a fact from the person and a few words back.
fn turn(n: u64) -> (Stretch, u64) {
    let fact = (By::Person, format!("Shelf {n} holds {n} jars."));
    let mut turn = talk(n, vec![fact, (By::Agent, "Noted.".into())]);
    turn.session = "pantry".into();
    (turn, 0)
}

fn worker(seat: &Arc<Seat>, turns: Vec<(Stretch, u64)>, open: bool) -> Engine {
    let view = Arc::new(MemoryView::default());
    let past = Arc::new(Turns(turns));
    Engine::new(seat.clone(), past, view, "offline".into())
        .with_pause(PAUSE, move |_, session| open && session == "pantry")
}

fn seat(dir: &Scratch) -> Arc<Seat> {
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    seat
}

fn next(engine: &Engine, now: u64) -> Option<(Step, Private)> {
    match block(engine.next(&owner(), At(now))).unwrap()? {
        Todo::Ask(step, runs) => Some((step, *runs.first)),
        Todo::Ready(..) => panic!("expected an extraction"),
    }
}

fn wake(engine: &Engine) -> Option<At> {
    block(engine.wake_at(&owner(), At(0))).unwrap()
}

/// What the person said in this request.
fn said(run: &Private) -> Vec<Value> {
    let input: Value = serde_json::from_str(&run.input).unwrap();
    let rows = input["new"].as_array().unwrap().iter();
    rows.filter(|row| row["role"] == "person")
        .cloned()
        .collect()
}

fn keep(engine: &Engine, seat: &Seat, (step, run): (Step, Private)) {
    let items = said(&run).into_iter().map(
        |row| json!({"line":row["line"],"text":row["text"],"holder":row["speaker"],"kind":"fact"}),
    );
    publish(engine, seat, step, &run, items.collect());
}

fn texts(seat: &Seat) -> Vec<String> {
    claims(seat).into_iter().map(|(c, _)| c.text).collect()
}

#[test]
fn ten_short_turns_take_one_extraction_and_a_withdrawn_one_takes_only_its_memory() {
    let dir = Scratch::new();
    let seat = seat(&dir);
    for count in 1..=10 {
        let engine = worker(&seat, (1..=count).map(turn).collect(), true);
        assert!(next(&engine, count + PAUSE - 1).is_none(), "{count}");
        assert_eq!(wake(&engine), Some(At(count + PAUSE)));
        let left = engine.waiting(&owner()).unwrap();
        assert_eq!(left.runs as u64, count);
    }
    let engine = worker(&seat, (1..=10).map(turn).collect(), true);
    let asked = next(&engine, 10 + PAUSE).unwrap();
    assert_eq!(said(&asked.1).len(), 10);
    keep(&engine, &seat, asked);
    assert!(next(&engine, 10 + PAUSE).is_none());
    assert_eq!(wake(&engine), None);

    // Each memory rests on its own line, and was learned when its turn ended.
    let kept = claims(&seat);
    assert_eq!(kept.len(), 10);
    for (claim, from) in &kept {
        let [line] = from.as_slice() else {
            panic!("one line each")
        };
        let n: i64 = line.id.split('-').nth(1).unwrap().parse().unwrap();
        assert_eq!(claim.text, format!("Shelf {n} holds {n} jars."));
        assert_eq!(claim.learned_at, Moment(n));
    }

    seat.withdraw("line-3-0").unwrap();
    assert!(next(&engine, 10 + PAUSE).is_none());
    let reopened = worker(&seat, (1..=10).map(turn).collect(), true);
    assert!(next(&reopened, 10 + PAUSE).is_none());
    let left = texts(&seat);
    assert_eq!(left.len(), 9);
    assert!(!left.iter().any(|text| text.contains("Shelf 3 ")));
}

#[test]
fn a_restart_neither_loses_nor_repeats_a_batch() {
    let dir = Scratch::new();
    let seat = seat(&dir);
    let open = |count| worker(&seat, (1..=count).map(turn).collect(), true);
    // The process ends while the turns wait, and again during the request.
    assert!(next(&open(4), 4).is_none());
    let lost = next(&open(4), 4 + PAUSE).unwrap();
    let engine = open(4);
    let again = next(&engine, 4 + PAUSE).unwrap();
    assert_eq!(again, lost);
    keep(&engine, &seat, again);

    // Only later turns are left, in a batch of their own.
    let engine = open(7);
    assert!(next(&engine, 7).is_none());
    let later = next(&open(7), 7 + PAUSE).unwrap();
    assert_eq!(said(&later.1).len(), 3);
    let engine = open(7);
    let later = next(&engine, 7 + PAUSE).unwrap();
    keep(&engine, &seat, later);
    assert!(next(&open(7), 7 + PAUSE).is_none());
    assert_eq!(
        texts(&seat),
        (1..=7)
            .map(|n| format!("Shelf {n} holds {n} jars."))
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_changed_turn_of_a_batch_is_read_again_alone() {
    let dir = Scratch::new();
    let seat = seat(&dir);
    let engine = worker(&seat, (1..=3).map(turn).collect(), false);
    let asked = next(&engine, 3).unwrap();
    keep(&engine, &seat, asked);

    // The first run names the batch, and it did not change.
    let mut turns: Vec<_> = (1..=3).map(turn).collect();
    let (changed, _) = &mut turns[1];
    changed.source.revision = 2;
    changed.lines[0].source.id = "line-2-9".into();
    changed.lines[0].what = What::Said {
        by: By::Person,
        text: "Shelf 2 is empty.".into(),
    };
    let engine = worker(&seat, turns, false);
    let asked = next(&engine, 3).unwrap();
    let new = said(&asked.1);
    assert_eq!(new.len(), 1);
    assert_eq!(new[0]["text"], "Shelf 2 is empty.");
    keep(&engine, &seat, asked);
    assert!(next(&engine, 3).is_none());
    let recalled = block(engine.recall_view(&owner())).unwrap();
    let all = snapshot(&seat).rows;
    let all = all.iter().filter(|r| r.proposal.kind == kind::CLAIM);
    let all: Vec<_> = all.map(|r| r.seq).collect();
    let facts = block(recalled.claims(&owner(), &all)).unwrap();
    let mut facts: Vec<_> = facts.into_iter().map(|k| k.claim.text).collect();
    facts.sort();
    assert_eq!(
        facts,
        [
            "Shelf 1 holds 1 jars.",
            "Shelf 2 is empty.",
            "Shelf 3 holds 3 jars."
        ]
    );
}

#[test]
fn a_summary_a_full_request_and_the_end_of_a_conversation_do_not_wait() {
    // A summary replaced the first two turns.
    let dir = Scratch::new();
    let store = seat(&dir);
    let mut turns: Vec<_> = (1..=4).map(turn).collect();
    turns[2].1 = 9;
    turns[3].1 = 9;
    let engine = worker(&store, turns, true);
    let asked = next(&engine, 4).unwrap();
    assert_eq!(said(&asked.1).len(), 2);
    keep(&engine, &store, asked);
    assert!(next(&engine, 4).is_none());

    // About 16K tokens fill a request. Each of these turns has about 5K.
    let dir = Scratch::new();
    let store = seat(&dir);
    let long = |n| {
        let (mut turn, cut) = turn(n);
        let What::Said { text, .. } = &mut turn.lines[0].what else {
            panic!("the person speaks first")
        };
        text.push_str(&" Count the jars again.".repeat(900));
        (turn, cut)
    };
    let engine = worker(&store, (1..=4).map(long).collect(), true);
    let asked = next(&engine, 4).unwrap();
    assert_eq!(said(&asked.1).len(), 3);
    drop(asked);
    assert!(next(&worker(&store, (1..=3).map(long).collect(), true), 3).is_none());

    let closed = worker(&store, (1..=3).map(turn).collect(), false);
    assert_eq!(said(&next(&closed, 3).unwrap().1).len(), 3);
}
