// SPDX-License-Identifier: AGPL-3.0-only
use psys_surface::{Busy, Hands, Lost};
use std::time::Duration;

const LONG: Duration = Duration::from_secs(600);

#[test]
fn of_two_agents_only_one_gets_the_keyboard() {
    let hands = Hands::new(LONG, LONG);
    let first = hands.take("Mara").unwrap();
    assert_eq!(
        hands.clone().take("Ben").unwrap_err(),
        Busy::Agent("Mara".into())
    );
    assert_eq!(first.check(&hands), Ok(()));
    drop(first);
    assert!(hands.take("Ben").is_ok());
}

#[test]
fn the_person_ends_a_lease_at_once_and_keeps_the_keyboard_while_typing() {
    let hands = Hands::new(LONG, LONG);
    let lease = hands.take("Mara").unwrap();
    assert!(!lease.taken_over());
    hands.person();
    assert!(lease.taken_over());
    assert_eq!(lease.check(&hands), Err(Lost::Person));
    assert_eq!(hands.take("Mara").unwrap_err(), Busy::Person);

    let relaxed = Hands::new(LONG, Duration::ZERO);
    let old = relaxed.take("Mara").unwrap();
    relaxed.person();
    let new = relaxed.take("Mara").unwrap();
    assert!(old.check(&relaxed).is_err());
    drop(old);
    assert_eq!(
        new.check(&relaxed),
        Ok(()),
        "an old lease ends no newer one"
    );
}

#[test]
fn an_idle_lease_runs_out_and_opens_no_other_screen() {
    let hands = Hands::new(Duration::ZERO, LONG);
    let idle = hands.take("Mara").unwrap();
    assert_eq!(idle.check(&hands), Err(Lost::Expired));
    assert!(hands.take("Ben").is_ok());

    let other = Hands::default();
    let lease = other.take("Mara").unwrap();
    assert_eq!(lease.check(&hands), Err(Lost::Elsewhere));
}
