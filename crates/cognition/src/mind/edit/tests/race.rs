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
