// SPDX-License-Identifier: MIT
use super::*;
use crate::mind::{claim::Claim, clock, engine::ledger::claim_record};
use psyche_outlets::{
    BoxFuture,
    outlets::{Note, Opening, OpeningIn, Outlet, SourceRef},
    past::{Past, Stretch},
};
use std::{task::Context, time::Duration};

mod budget;

const REQUEST: &str = "Use metric units.";
const QUESTION: &str = "Volcanoes";

fn standing() -> (Scratch, Arc<Seat>, Engine) {
    let (dir, seat, engine) = setup();
    advance(&seat, &engine);
    let mut claim: Claim = serde_json::from_str(&snapshot(&seat).rows[0].proposal.body.0).unwrap();
    claim.always = true;
    claim.text = REQUEST.into();
    let step = crate::mind::engine::step(&owner(), "request".into(), claim.rests_on());
    write(&seat, step, vec![claim_record(&claim)]);
    (dir, seat, engine)
}

fn input() -> OpeningIn {
    OpeningIn {
        owner: owner(),
        session: "new".into(),
    }
}

fn context() -> Cx {
    Cx {
        now: NOW,
        deadline: At(NOW.0 + Opening::LIMIT_MS),
        utc_offset_min: None,
        cancel: Cancel::default(),
    }
}

fn listen(engine: &Engine, session: &str, words: &str) -> Vec<Note> {
    let heard = HeardIn {
        owner: owner(),
        session: session.into(),
        words: words.into(),
    };
    block(Plug::<Heard>::at(engine, &heard, &context())).unwrap()
}

// Pause at the first read, before any selection can finish.
struct Pause(Arc<dyn Past>);

impl Past for Pause {
    fn ended<'a>(
        &'a self,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move {
            let mut first = true;
            std::future::poll_fn(|cx| {
                if std::mem::take(&mut first) {
                    cx.waker().wake_by_ref();
                    std::task::Poll::Pending
                } else {
                    std::task::Poll::Ready(())
                }
            })
            .await;
            self.0.ended(owner).await
        })
    }

    fn stretch<'a>(
        &'a self,
        owner: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        self.0.stretch(owner, source)
    }
}

fn paused(engine: &Engine) -> Engine {
    let mut clone = engine.clone();
    clone.past = Arc::new(Pause(engine.past.clone()));
    clone
}

fn late(engine: &Engine) {
    let engine = paused(engine);
    let (input, cx) = (input(), context());
    let mut opening = Plug::<Opening>::at(&engine, &input, &cx);
    let mut poll = Context::from_waker(std::task::Waker::noop());
    assert!(opening.as_mut().poll(&mut poll).is_pending());
    clock::advance(Duration::from_millis(Opening::LIMIT_MS));
    assert!(block(opening).unwrap().is_empty());
}

#[test]
fn late_then_unrelated_heard_delivers_once_across_restore_and_clones() {
    let _clock = clock::freeze();
    let (_dir, _, engine) = standing();
    late(&engine);
    engine.restore(&owner(), "new", &[]);
    assert!(listen(&engine, "other", QUESTION).is_empty());
    let notes = listen(&engine, "new", QUESTION);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].text.contains(REQUEST));
    assert!(notes[0].from.iter().any(|s| s.id == "home"));
    engine.restore(&owner(), "new", &[]);
    assert!(listen(&engine, "new", QUESTION).is_empty());
}

#[test]
fn dropped_opening_precedes_recall_with_both_ranges_visible() {
    let _clock = clock::freeze();
    let (_dir, _, engine) = standing();
    let paused = paused(&engine);
    let (input, cx) = (input(), context());
    let mut opening = Plug::<Opening>::at(&paused, &input, &cx);
    let mut poll = Context::from_waker(std::task::Waker::noop());
    assert!(opening.as_mut().poll(&mut poll).is_pending());
    drop(opening);
    assert_eq!(engine.path_counts().note_late, 0);
    let notes = listen(&engine, "new", "cats");
    assert_eq!(notes.len(), 2);
    assert!(notes[0].text.contains(REQUEST));
    assert!(notes[1].text.contains("cats"));
    assert!(notes.iter().map(|n| n.text.chars().count()).sum::<usize>() <= Heard::MAX_CHARS);
    engine.restore(&owner(), "new", &notes);
    assert!(listen(&engine, "new", "cats metric").is_empty());
}

#[test]
fn matching_recall_does_not_repeat_the_recovered_request() {
    let _clock = clock::freeze();
    let (_dir, _, engine) = standing();
    drop(engine.opening(&input(), &context(), Heard::MAX_CHARS));
    let notes = listen(&engine, "new", "metric");
    let text = notes.iter().map(|n| n.text.as_str()).collect::<String>();
    assert_eq!(text.matches(REQUEST).count(), 1, "{text}");
    let body: serde_json::Value = serde_json::from_str(&notes[0].text).unwrap();
    assert_eq!(body["memory_data"][0]["text"], REQUEST);
}

#[test]
fn cancelled_opening_retries_but_completed_empty_opening_does_not() {
    let _clock = clock::freeze();
    let (_dir, _, engine) = standing();
    let cx = context();
    cx.cancel.cancel();
    assert!(
        block(Plug::<Opening>::at(&engine, &input(), &cx))
            .unwrap()
            .is_empty()
    );
    let recovered = listen(&engine, "new", QUESTION);
    assert!(recovered[0].text.contains(REQUEST));
    // Everything is already visible, so this opening legitimately has no output.
    assert!(
        block(Plug::<Opening>::at(&engine, &input(), &context()))
            .unwrap()
            .is_empty()
    );
    engine.restore(&owner(), "new", &[]);
    let fresh = listen(&engine, "fresh", "cats");
    assert!(fresh[0].text.contains("cats"));
    assert!(!fresh[0].text.contains(REQUEST));
    assert_eq!(listen(&engine, "new", "cats"), fresh);
    assert_eq!(engine.path_counts().opening_late, 0);
}

#[test]
fn withdrawal_before_retry_reselects_only_surviving_requests() {
    let _clock = clock::freeze();
    let (_dir, seat, engine) = standing();
    late(&engine);
    let mut claim: Claim = serde_json::from_str(&snapshot(&seat).rows[0].proposal.body.0).unwrap();
    seat.withdraw("home");
    claim.evidence[0].line.id = "pets".into();
    claim.evidence[0].end = 4;
    claim.always = true;
    claim.text = "Prefer short replies.".into();
    let step = crate::mind::engine::step(&owner(), "second".into(), claim.rests_on());
    write(&seat, step, vec![claim_record(&claim)]);
    let notes = listen(&engine, "new", QUESTION);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].text.contains(&claim.text));
    assert!(!notes[0].text.contains(REQUEST));
    assert!(notes[0].from.iter().all(|s| s.id != "home"));
}

#[test]
fn late_heard_leaves_request_for_the_following_heard() {
    let _clock = clock::freeze();
    let (_dir, _, engine) = standing();
    late(&engine);
    let cx = Cx {
        deadline: NOW,
        ..context()
    };
    let heard = HeardIn {
        owner: owner(),
        session: "new".into(),
        words: QUESTION.into(),
    };
    assert!(
        block(Plug::<Heard>::at(&engine, &heard, &cx))
            .unwrap()
            .is_empty()
    );
    let next = listen(&engine, "new", QUESTION);
    assert_eq!(next.len(), 1);
    assert!(next[0].text.contains(REQUEST));
    let counts = engine.path_counts();
    assert_eq!(
        (counts.opening_late, counts.note_late, counts.late),
        (1, 2, 0)
    );
}

#[test]
fn deadline_drop_and_failed_heard_preserve_the_request() {
    let _clock = clock::freeze();
    let (_dir, seat, engine) = standing();
    let paused = paused(&engine);
    let (input, cx) = (input(), context());
    let mut opening = Plug::<Opening>::at(&paused, &input, &cx);
    let mut poll = Context::from_waker(std::task::Waker::noop());
    assert!(opening.as_mut().poll(&mut poll).is_pending());
    clock::advance(Duration::from_millis(Opening::LIMIT_MS));
    drop(opening);
    assert_eq!(engine.path_counts().opening_late, 1);
    let heard = HeardIn {
        owner: owner(),
        session: "new".into(),
        words: QUESTION.into(),
    };
    seat.unavailable
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(block(Plug::<Heard>::at(&engine, &heard, &context())).is_err());
    seat.unavailable
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(listen(&engine, "new", QUESTION)[0].text.contains(REQUEST));
}

#[test]
fn successful_opening_wins_over_a_concurrent_retry() {
    let _clock = clock::freeze();
    let (_dir, _, engine) = standing();
    late(&engine);
    let clone = paused(&engine);
    let cx = context();
    let heard = HeardIn {
        owner: owner(),
        session: "new".into(),
        words: QUESTION.into(),
    };
    let mut retry = Plug::<Heard>::at(&clone, &heard, &cx);
    let mut poll = Context::from_waker(std::task::Waker::noop());
    assert!(retry.as_mut().poll(&mut poll).is_pending());
    let first = block(Plug::<Opening>::at(&engine, &input(), &context())).unwrap();
    assert!(first[0].text.contains(REQUEST));
    assert!(block(retry).unwrap().is_empty());
    engine.restore(&owner(), "new", &[]);
    assert!(listen(&engine, "new", QUESTION).is_empty());
}
