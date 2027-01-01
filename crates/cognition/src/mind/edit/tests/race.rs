// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    reading::Reading,
    thought::{Material, Offer, Question, Thought},
};
use psys_outlets::commit::RecordReader;
use std::{
    pin::pin,
    task::{Context, Waker},
};

#[test]
fn a_change_after_reading_the_rows_still_fences_the_write() {
    for withdraw in [false, true] {
        let f = setup(Kind::Fact);
        let mut reader = seat::Seat::open(&f.dir);
        reader.pending_first = true;
        let stale = Edits(Arc::new(reader));
        let who = owner();
        let other = Journal::new("other", "Prague");
        let mut pending = pin!(stale.correct(&who, &other, other.edit(1, 1)));
        // The seat yields once at the final withdrawal check, after the
        // stale writer has read both the receipt cursor and the original.
        assert!(
            pending
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        if withdraw {
            f.seat.withdraw("first").unwrap();
            assert_eq!(block(pending), Err(Error::Changed));
            assert_eq!(f.receipts().len(), 1);
        } else {
            assert_eq!(f.correct(), Ok(2));
            assert_eq!(block(pending), Err(Error::Refused(Refusal::Changed)));
            assert_eq!(f.receipts().len(), 3);
            assert_eq!(f.list().claims[1].claim.text, "서울");
        }
    }
}

#[test]
fn withdrawn_new_words_cannot_publish_even_if_the_journal_lags() {
    let f = setup(Kind::Event);
    f.seat.withdraw("second").unwrap();
    assert_eq!(f.correct(), Err(Error::Refused(Refusal::Withdrawn)));
    assert_eq!(f.receipts().len(), 1);
    assert_eq!(f.list().claims[0].replaced_by, None);
}

#[test]
fn concurrent_retirement_invalidates_a_listing_even_at_the_same_mark() {
    let f = setup(Kind::Fact);
    let (_, view) = f.follow();
    let mut reader = seat::Seat::open(&f.dir);
    reader.pending_done = true;
    let edits = Edits(Arc::new(reader));
    let who = owner();
    let mark = block(view.mark(&who)).unwrap();
    let mut listing = pin!(edits.list(&who, &*view, 0));
    // The first receipt lookup follows the read of the page's claims.
    assert!(
        listing
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    assert!(block(view.retire(&who, mark, &[Ref::from(&source("first"))])).unwrap());
    assert_eq!(block(view.mark(&who)).unwrap(), mark);
    assert!(matches!(block(listing), Err(Error::Changed)));
    assert!(
        block(f.edits.list(&who, &*view, 0))
            .unwrap()
            .claims
            .is_empty()
    );
}

#[test]
fn shared_retirement_during_the_last_seat_check_blocks_the_opening_note() {
    use psys_outlets::outlets::{Cx, OpeningIn};
    let f = setup_with(Kind::Reading, |claim| {
        claim.holder = owner().agent().into();
        claim.about = vec!["Ada".into()];
    });
    let (_, view) = f.follow();
    let mut reader = seat::Seat::open(&f.dir);
    reader.pending_first = true;
    let reader = Arc::new(reader);
    let engine = Engine::new(
        reader.clone(),
        Arc::new(Journal(f.journal.0.clone())),
        view.clone(),
        "test".into(),
    );
    let input = OpeningIn {
        owner: owner(),
        session: "next".into(),
    };
    let cx = Cx {
        now: At(100),
        utc_offset_min: None,
        deadline: At(5000),
        cancel: Cancel::default(),
    };
    let mark = block(view.mark(&owner())).unwrap();
    let mut notes = pin!(engine.opening(&input, &cx, 32000));
    // First the journal checks sources, then publication checks the selected note.
    for n in [1, 2] {
        assert!(
            notes
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        assert_eq!(
            reader
                .fallen_calls
                .load(std::sync::atomic::Ordering::Relaxed),
            n
        );
    }
    assert!(block(view.retire(&owner(), mark, &[Ref::from(&source("first"))])).unwrap());
    assert_eq!(block(view.mark(&owner())).unwrap(), mark);
    assert!(block(notes).unwrap().is_empty());
}

/// A direct correction carries no names, so it never prompts a real reading.
/// Name its words here, because these tests are about refreshing a question.
struct Named;

fn named(m: &Material) -> Material {
    let mut m = m.clone();
    for row in m.fresh.iter_mut().chain(&mut m.near) {
        if row.claim.about.is_empty() {
            row.claim.about.push(row.claim.text.clone());
        }
    }
    m
}

impl Thought for Named {
    fn name(&self) -> &str {
        Reading.name()
    }
    fn ask(&self, m: &Material, now: Moment) -> Vec<Question> {
        Reading.ask(&named(m), now)
    }
    fn read(&self, m: &Material, q: &Question, a: &Json, now: Moment) -> Result<Offer, String> {
        Reading.read(&named(m), q, a, now)
    }
}

fn before_correction() -> (Fixture, Arc<Published>) {
    let mut f = setup(Kind::Fact);
    f.journal = Journal::new("second", "Seoul");
    let past = Arc::new(Published::default());
    past.push(&Journal::new("first", "Oslo"));
    (f, past)
}

#[test]
fn correction_fences_background_work_and_refreshes_only_the_delta() {
    use crate::mind::authority::publish_past;
    use psys_outlets::{
        outlets::{Cx, OpeningIn},
        run::Asked,
    };
    use std::sync::atomic::Ordering::Relaxed;
    let _clock = crate::mind::clock::freeze();
    let (f, past) = before_correction();
    let view = Arc::new(MemoryView::default());
    let engine = Engine::new(f.seat.clone(), past.clone(), view.clone(), "test".into())
        .with_thought(Arc::new(Named));
    let Some(Todo::Ask(step, runs)) = block(engine.next(&owner(), At(10))).unwrap() else {
        panic!("expected an interpretation of the original fact");
    };
    assert!(runs.first.input.contains("Oslo"));
    let Claimed::Yours(lease) = block(f.seat.claim(step, At(10), 100, 3)).unwrap() else {
        panic!("expected background lease");
    };
    assert_eq!(f.correct(), Ok(2));
    past.push(&f.journal);
    let answer = Json(
        serde_json::json!({"readings":[{
            "about":["Oslo"], "guess":"Ada prefers Oslo", "because":"She chose to live there",
            "sources":[1], "replaces":null
        }]})
        .to_string(),
    );
    let late = engine
        .read(
            lease.step(),
            &[Asked {
                run: &runs.first,
                answer: &answer,
            }],
        )
        .unwrap();
    assert!(
        late.iter()
            .any(|p| p.kind == kind::CLAIM && p.body.0.contains("prefers Oslo"))
    );
    f.seat.earliest_read.store(u64::MAX, Relaxed);
    assert_eq!(
        block(publish_past(f.seat.as_ref(), lease, late, At(35), 100, 3)).unwrap(),
        Committed::Refused(Refusal::Changed)
    );
    assert_eq!(f.receipts().len(), 3);
    let Some(Todo::Ask(fresh, runs)) = block(engine.next(&owner(), At(40))).unwrap() else {
        panic!("expected a refreshed interpretation");
    };
    assert_eq!(fresh.seen, Some(4));
    assert!(runs.first.input.contains("Seoul"));
    assert!(!runs.first.input.contains("Oslo"));
    assert_eq!(block(view.mark(&owner())).unwrap().record, 4);
    let notes = block(engine.opening(
        &OpeningIn {
            owner: owner(),
            session: "after".into(),
        },
        &Cx {
            now: At(50),
            utc_offset_min: None,
            deadline: At(3050),
            cancel: Cancel::default(),
        },
        16000,
    ))
    .unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].text.contains("Seoul"));
    assert!(!notes[0].text.contains("Oslo"));
    assert_eq!(f.seat.earliest_read.load(Relaxed), 1);
}

#[test]
fn a_frozen_turn_cannot_reinstate_a_corrected_fact() {
    use psys_outlets::run::Asked;
    let (f, past) = before_correction();
    let engine = Engine::new(
        f.seat.clone(),
        past.clone(),
        Arc::new(MemoryView::default()),
        "test".into(),
    )
    .with_thought(Arc::new(Named));
    let Some(Todo::Ask(step, runs)) = block(engine.next(&owner(), At(10))).unwrap() else {
        panic!()
    };
    let rows = engine
        .read(
            &step,
            &[Asked {
                run: &runs.first,
                answer: &Json(r#"{"readings":[]}"#.into()),
            }],
        )
        .unwrap();
    assert!(rows.iter().any(|row| row.kind == kind::TURN_INPUT));
    let Claimed::Yours(lease) = block(f.seat.claim(step, At(10), 100, 3)).unwrap() else {
        panic!()
    };
    let Committed::Written(ids) = block(f.seat.commit(lease, rows)).unwrap() else {
        panic!()
    };
    let seen = *ids.last().unwrap();
    block(
        f.edits
            .correct(&owner(), &f.journal, f.journal.edit(1, seen)),
    )
    .unwrap();
    past.push(&f.journal);
    let Some(Todo::Ask(_, runs)) = block(engine.next(&owner(), At(40))).unwrap() else {
        panic!("expected a fresh question after correction");
    };
    assert!(runs.first.input.contains("Seoul"));
    assert!(!runs.first.input.contains("Oslo"));
}

#[test]
fn correction_reopens_a_question_even_when_the_window_end_stays_fixed() {
    use crate::mind::reading::Reading;
    use psys_outlets::run::Asked;
    let (f, past) = before_correction();
    let seed = block(f.seat.read(NAME, &owner(), 0, 1))
        .unwrap()
        .remove(0)
        .proposal;
    write(&*f.seat, "form/1/queued", vec![seed; 25]);
    let engine = Engine::new(
        f.seat.clone(),
        past.clone(),
        Arc::new(MemoryView::default()),
        "test".into(),
    )
    .with_thought(Arc::new(Reading));
    let Some(Todo::Ask(first, runs)) = block(engine.next(&owner(), At(10))).unwrap() else {
        panic!()
    };
    let rows = engine
        .read(
            &first,
            &[Asked {
                run: &runs.first,
                answer: &Json(r#"{"readings":[]}"#.into()),
            }],
        )
        .unwrap();
    write(&*f.seat, &first.key.0, rows);
    let seen = f.receipts().last().unwrap().0;
    block(
        f.edits
            .correct(&owner(), &f.journal, f.journal.edit(1, seen)),
    )
    .unwrap();
    past.push(&f.journal);
    let Some(Todo::Ask(revised, _)) = block(engine.next(&owner(), At(40))).unwrap() else {
        panic!("question skipped")
    };
    assert_ne!(revised.key, first.key);
}

#[test]
fn a_late_cursor_refusal_releases_the_original_or_renewed_lease() {
    use crate::mind::authority::{Role, publish_past};
    for renew in [false, true] {
        let f = setup(Kind::Fact);
        let mut slow = seat::Seat::open(&f.dir);
        slow.pending_commit = true;
        let who = owner();
        let writer = Role::Past.writer(&slow, &who);
        let mut step = Step {
            owner: who.clone(),
            engine: NAME.into(),
            key: StepKey("form/1/slow".into()),
            basis: vec![source("first")],
            seen: Some(1),
        };
        let Claimed::Yours(lease) = block(writer.claim(step.clone(), At(10), 900_000, 1)).unwrap()
        else {
            panic!()
        };
        if renew {
            write(f.seat.as_ref(), "form/1/peer", vec![]);
        }
        // Pause the atomic commit after the last receipt check, including
        // after obtaining a new fence when a sibling already finished.
        let mut pending = pin!(publish_past(&slow, lease, vec![], At(15), 900_000, 1));
        assert!(
            pending
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        let seen = f.receipts().last().unwrap().0;
        block(f.edits.correct(&who, &f.journal, f.journal.edit(1, seen))).unwrap();
        assert_eq!(
            block(pending).unwrap(),
            Committed::Refused(Refusal::Changed)
        );
        step.seen = Some(f.receipts().last().unwrap().0);
        let retry = block(writer.claim(step, At(31), 900_000, 1)).unwrap();
        assert!(
            matches!(retry, Claimed::Yours(_)),
            "renew={renew} retry={retry:?}"
        );
    }
}

#[test]
fn a_peer_finishing_between_release_and_reclaim_allows_reselection() {
    use crate::mind::authority::{Role, publish_past};
    let f = setup(Kind::Fact);
    let mut slow = seat::Seat::open(&f.dir);
    slow.pending_release = true;
    let who = owner();
    let step = Step {
        owner: who.clone(),
        engine: NAME.into(),
        key: StepKey("form/1/slow".into()),
        basis: vec![source("first")],
        seen: Some(1),
    };
    let writer = Role::Past.writer(&slow, &who);
    let Claimed::Yours(lease) = block(writer.claim(step.clone(), At(10), 100, 1)).unwrap() else {
        panic!()
    };
    write(&*f.seat, "form/1/peer", vec![]);
    let mut pending = pin!(publish_past(&slow, lease, vec![], At(15), 100, 1));
    assert!(
        pending
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    write(&*f.seat, &step.key.0, vec![]);
    assert!(matches!(
        block(pending).unwrap(),
        Committed::Already(_) | Committed::Refused(Refusal::Changed)
    ));
    assert_eq!(f.receipts().len(), 3);
}

#[test]
fn a_follower_with_no_closed_stretches_reads_only_new_records() {
    use std::sync::atomic::Ordering::Relaxed;
    let f = setup(Kind::Fact);
    let view = Arc::new(MemoryView::default());
    let engine = Engine::new(
        f.seat.clone(),
        Arc::new(Published::default()),
        view.clone(),
        "test".into(),
    );
    block(engine.follow(&owner(), &Cancel::default())).unwrap();
    assert_eq!(block(view.mark(&owner())).unwrap().record, 1);
    assert_eq!(f.correct(), Ok(2));
    f.seat.earliest_read.store(u64::MAX, Relaxed);
    block(engine.follow(&owner(), &Cancel::default())).unwrap();
    assert_eq!(f.seat.earliest_read.load(Relaxed), 1);
    assert_eq!(block(view.mark(&owner())).unwrap().record, 4);
}
