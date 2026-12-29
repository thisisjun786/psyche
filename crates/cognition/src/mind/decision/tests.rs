// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use serde_json::json;

const T0: i64 = 1_700_000_000_000;

fn day(n: i64) -> Moment {
    Moment(T0 + n * DAY_MS)
}

fn before(at: Moment) -> Moment {
    Moment(at.0 - 1)
}

fn delivered(at: Moment) -> Event {
    Event::Delivered { at }
}

#[test]
fn an_explicit_decision_comes_due_on_day_90() {
    let d = Decision::unresolved(day(0));
    assert_eq!(d.status(), Status::Unresolved);
    assert_eq!(d.registration(), Some(Registration::Explicit));
    assert_eq!(d.review_due_at(), day(90));
    assert_eq!(d.open_expires_at(), day(365));
    assert_eq!(d.last_asked_at(), None);
    assert!(!d.eligible(before(day(90)), false));
    assert!(d.eligible(day(90), false));
    // Ordinary aging never drops it before the open deadline.
    assert!(d.eligible(before(day(365)), false));
}

#[test]
fn a_candidate_waits_for_the_user_or_core() {
    for by in [Confirmer::User, Confirmer::Core] {
        let mut d = Decision::candidate(day(0));
        assert_eq!(d.status(), Status::Candidate);
        assert_eq!(d.registration(), None);
        for n in [90, 183, 364, 365, 1_000] {
            for exempt in [false, true] {
                assert!(!d.eligible(day(n), exempt));
                assert!(!d.doctor(day(n), exempt));
            }
        }
        // It was never asked about, so only registration or rejection applies.
        for event in [delivered(day(1)), Event::Confirm, Event::KeepDeferred] {
            let same = d.clone();
            assert!(!d.apply(event, day(1), false));
            assert_eq!(d, same);
        }

        assert!(d.apply(Event::Register(by), day(100), false));
        assert_eq!(d.status(), Status::Unresolved);
        assert_eq!(d.registration(), Some(Registration::Confirmed(by)));
        // Waiting as a candidate is not waiting as an open decision.
        assert_eq!(d.review_due_at(), day(190));
        assert_eq!(d.open_expires_at(), day(465));
        assert!(!d.eligible(before(day(190)), false));
        assert!(d.eligible(day(190), false));
        assert!(!d.doctor(before(day(283)), false));
        assert!(d.doctor(day(283), false));

        let registered = d.clone();
        assert!(!d.apply(Event::Register(by), day(200), false));
        assert_eq!(d, registered);
    }
}

#[test]
fn a_rejected_or_expired_candidate_cannot_be_registered() {
    let register = Event::Register(Confirmer::User);
    let mut rejected = Decision::candidate(day(0));
    assert!(rejected.apply(Event::Discard, day(1), false));
    assert_eq!(rejected.status(), Status::Discarded);
    assert!(!rejected.apply(register, day(2), false));

    let mut old = Decision::candidate(day(0));
    assert!(!old.apply(register, day(365), false));
    assert_eq!(old.status(), Status::Candidate);
    assert!(old.apply(register, day(365), true));
}

#[test]
fn the_doctor_warns_from_day_183_without_changing_anything() {
    let d = Decision::unresolved(day(0));
    let same = d.clone();
    assert!(!d.doctor(before(day(183)), false));
    assert!(d.doctor(day(183), false));
    assert!(d.eligible(day(183), false));
    assert!(d.doctor(before(day(365)), false));
    // It has left the open list, so there is nothing to act on.
    assert!(!d.doctor(day(365), false));
    assert!(d.doctor(day(365), true));
    assert_eq!(d, same);
}

#[test]
fn only_pinned_or_permanent_decisions_outlive_day_365() {
    let mut d = Decision::unresolved(day(0));
    assert!(!d.expired(before(day(365)), false));
    assert!(d.expired(day(365), false));
    assert!(!d.eligible(day(365), false));
    assert!(!d.expired(day(5_000), true));
    assert!(d.eligible(day(5_000), true));

    for event in [
        delivered(day(365)),
        Event::Confirm,
        Event::KeepDeferred,
        Event::Discard,
    ] {
        let same = d.clone();
        assert!(!d.apply(event, day(365), false));
        assert_eq!(d, same);
    }
    assert!(d.apply(Event::Confirm, day(365), true));
}

#[test]
fn only_a_confirmed_delivery_starts_the_14_day_cooldown() {
    let mut d = Decision::unresolved(day(0));
    // Offering or failing to deliver has no event. Reads leave no trace.
    assert!(d.eligible(day(90), false) && d.eligible(day(91), false));
    assert_eq!(d.last_asked_at(), None);

    assert!(d.apply(delivered(day(92)), day(93), false));
    assert_eq!(d.last_asked_at(), Some(day(92)));
    assert!(!d.eligible(day(93), false));
    assert!(!d.eligible(before(day(106)), false));
    assert!(d.eligible(day(106), false));
    // The review date stays, so the longest wait still comes first.
    assert_eq!(d.review_due_at(), day(90));
}

#[test]
fn replayed_and_foreign_receipts_cannot_move_the_cooldown() {
    let mut d = Decision::unresolved(day(0));
    assert!(!d.apply(delivered(before(day(0))), day(90), false));
    assert!(d.apply(delivered(day(92)), day(92), false));
    let once = d.clone();
    // The same receipt read again after a restart, then a late older one.
    assert!(!d.apply(delivered(day(92)), day(100), false));
    assert!(!d.apply(delivered(day(91)), day(100), false));
    assert_eq!(d, once);

    // A sender's fast clock cannot extend the silence.
    assert!(d.apply(delivered(day(900)), day(110), false));
    assert_eq!(d.last_asked_at(), Some(day(110)));
    let once = d.clone();
    assert!(!d.apply(delivered(day(900)), day(123), false));
    assert_eq!(d, once);
    // Once the clock is right again, a real delivery still counts.
    assert!(d.apply(delivered(day(124)), day(124), false));
    assert_eq!(d.last_asked_at(), Some(day(124)));
}

#[test]
fn keeping_a_decision_deferred_brings_it_back_14_days_after_delivery() {
    let mut d = Decision::unresolved(day(0));
    assert!(d.apply(delivered(day(90)), day(90), false));
    assert!(d.apply(Event::KeepDeferred, day(95), false));
    assert_eq!(d.status(), Status::Unresolved);
    assert_eq!(d.deferred_at(), Some(day(95)));
    assert_eq!(d.last_asked_at(), Some(day(90)));
    assert_eq!(d.open_expires_at(), day(365));
    assert!(!d.eligible(before(day(104)), false));
    assert!(d.eligible(day(104), false));

    // An answer without a receipt records no delivery.
    let mut d = Decision::unresolved(day(0));
    assert!(d.apply(Event::KeepDeferred, day(90), false));
    assert_eq!(d.last_asked_at(), None);
    assert!(!d.apply(Event::KeepDeferred, day(90), false));
}

#[test]
fn confirmed_and_discarded_decisions_never_return() {
    for (event, status) in [
        (Event::Confirm, Status::Confirmed),
        (Event::Discard, Status::Discarded),
    ] {
        let mut d = Decision::unresolved(day(0));
        assert!(d.apply(delivered(day(90)), day(90), false));
        assert!(d.apply(event, day(91), false));
        assert_eq!(d.status(), status);
        for n in [104, 183, 5_000] {
            assert!(!d.eligible(day(n), true));
            assert!(!d.doctor(day(n), true));
        }
        assert!(!d.expired(day(5_000), false));
        for later in [
            Event::Register(Confirmer::Core),
            delivered(day(92)),
            Event::Confirm,
            Event::KeepDeferred,
            Event::Discard,
        ] {
            let same = d.clone();
            assert!(!d.apply(later, day(92), true));
            assert_eq!(d, same);
        }
    }
}

#[test]
fn the_stored_form_is_stable_and_round_trips() {
    let mut d = Decision::candidate(Moment(0));
    let stored = json!({
        "status": "candidate",
        "registration": null,
        "opened_at": 0,
        "review_due_at": 7_776_000_000_i64,
        "open_expires_at": 31_536_000_000_i64,
        "last_asked_at": null,
        "last_receipt_at": null,
        "deferred_at": null,
    });
    assert_eq!(serde_json::to_value(&d).unwrap(), stored);
    assert!(d.apply(Event::Register(Confirmer::User), Moment(5), false));
    assert!(d.apply(delivered(Moment(6)), Moment(6), false));
    let stored = serde_json::to_value(&d).unwrap();
    assert_eq!(stored["registration"], json!({"confirmed": "user"}));
    assert_eq!(serde_json::from_value::<Decision>(stored).unwrap(), d);
}

#[test]
fn extreme_times_do_not_overflow() {
    for at in [i64::MIN, i64::MAX] {
        let mut d = Decision::unresolved(Moment(at));
        assert!(d.apply(delivered(Moment(at)), Moment(at), true));
        for now in [i64::MIN, 0, i64::MAX] {
            let _ = d.eligible(Moment(now), false);
            let _ = d.doctor(Moment(now), false);
        }
    }
}
