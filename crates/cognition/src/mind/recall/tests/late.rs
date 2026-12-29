// SPDX-License-Identifier: AGPL-3.0-only
//! A recall that runs out of time answers with what it already found, and
//! only with what the seat still allows.
use super::*;
use crate::mind::{clock, ports::PortError};
use std::sync::atomic::{AtomicUsize, Ordering};

const LATE: Duration = Duration::from_millis(1_522);

/// Holds the thread past the whole time limit, like a cold model.
struct Cold;
impl Judge for Cold {
    fn score<'a>(
        &'a self,
        _: &'a str,
        texts: &'a [String],
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        Box::pin(async move {
            clock::advance(LATE);
            Ok(vec![1.; texts.len()])
        })
    }
}

/// Names each source as withdrawn from the given check on.
struct From(Vec<(Ref, usize)>, AtomicUsize);
impl Withdrawals for From {
    fn fallen<'a>(
        &'a self,
        refs: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        let seen = self.1.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let gone = |r: &SourceRef| {
                let withdrawn =
                    |(source, at): &(Ref, usize)| Ref::from(r) == *source && seen >= *at;
                self.0.iter().any(withdrawn)
            };
            Ok(refs.iter().filter(|r| gone(r)).cloned().collect())
        })
    }
}

/// Checks slowly, once.
struct SlowSeat(AtomicUsize);
impl Withdrawals for SlowSeat {
    fn fallen<'a>(&'a self, _: &'a [SourceRef]) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                clock::advance(LATE);
            }
            Ok(vec![])
        })
    }
}

fn story() -> MemoryView {
    let texts = [
        "Ada keeps the orchid in the hall.",
        "The orchid was a gift from Ben.",
        "It rained all day.",
    ];
    let lines = (1..).zip(texts).map(|(n, t)| line(n * 10, t)).collect();
    let mut view: Vec<Said> = lines;
    for (said, session) in view.iter_mut().zip(["a", "b", "c"]) {
        said.session = session.into();
    }
    load(view, vec![(2, claim(20, "Ben gave Ada the orchid."))])
}

#[test]
fn a_late_recall_still_returns_the_matches_in_hand() {
    let view = story();
    let o = owner("a");
    let _clock = clock::freeze();
    let mut q = Query::new(&o, "Where is the orchid?", Moment(1_000));
    q.judge = Some(&Cold);
    let found = run(recall(&view, &q)).unwrap();
    assert_eq!(found.ranking.judge, Some(Status::Late));
    let note = found.note.unwrap();
    assert!(note.text.contains("in the hall"), "{}", note.text);
    assert!(!found.delivered.is_empty() && !note.from.is_empty());
    // A complete note whose last check was slow is kept as well.
    let seat = SlowSeat(AtomicUsize::new(0));
    q.judge = None;
    q.seat = Some(&seat);
    let note = run(recall(&view, &q)).unwrap().note.unwrap();
    assert!(note.text.contains("in the hall"), "{}", note.text);
}

#[test]
fn a_late_recall_never_returns_what_was_withdrawn() {
    let view = story();
    let o = owner("a");
    let _clock = clock::freeze();
    let gone = line(20, "").source;
    let mut q = Query::new(&o, "Where is the orchid?", Moment(1_000));
    q.judge = Some(&Cold);
    // The view lags. The judge already saw the source, then it was forgotten.
    let seat = From(vec![(gone.clone(), 1)], AtomicUsize::new(0));
    q.seat = Some(&seat);
    let found = run(recall(&view, &q)).unwrap();
    let note = found.note.unwrap();
    assert!(note.text.contains("in the hall"), "{}", note.text);
    assert!(!note.text.contains("Ben"), "{}", note.text);
    assert!(!note.from.contains(&SourceRef::from(&gone)));
    assert!(found.delivered.iter().all(|quote| quote.line != gone));
    assert!(!format!("{:?}", found.ranking).contains("line-20"));
    // Forgotten between the filter and the last check, nothing is returned.
    let first = line(10, "").source;
    let seat = From(vec![(first, 1), (gone, 3)], AtomicUsize::new(0));
    q.seat = Some(&seat);
    assert!(run(recall(&view, &q)).is_err());
    assert_eq!(seat.1.load(Ordering::SeqCst), 4);
}

#[test]
fn a_cancelled_or_unverifiable_late_recall_returns_nothing() {
    struct Offline;
    impl Withdrawals for Offline {
        fn fallen<'a>(
            &'a self,
            _: &'a [SourceRef],
        ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
            clock::advance(LATE);
            Box::pin(async { Err(Unsure("offline".into())) })
        }
    }
    struct Stop(Cancel);
    impl Judge for Stop {
        fn score<'a>(
            &'a self,
            _: &'a str,
            texts: &'a [String],
            _: &'a Cancel,
        ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
            clock::advance(LATE);
            self.0.cancel();
            Box::pin(async move { Ok(vec![1.; texts.len()]) })
        }
    }
    let view = story();
    let o = owner("a");
    let _clock = clock::freeze();
    let mut q = Query::new(&o, "Where is the orchid?", Moment(1_000));
    q.seat = Some(&Offline);
    assert!(run(recall(&view, &q)).is_err());
    let stop = Stop(q.cancel.clone());
    q.seat = None;
    q.judge = Some(&stop);
    assert!(run(recall(&view, &q)).is_err());
}
