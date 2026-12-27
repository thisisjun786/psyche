// SPDX-License-Identifier: MIT
use super::*;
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
            f.seat.withdraw("first");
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
    f.seat.withdraw("second");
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
    use psyche_outlets::outlets::{Cx, OpeningIn};
    let f = setup(Kind::Fact);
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
