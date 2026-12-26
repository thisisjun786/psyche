// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One sound seat, and one broken seat for each rule. The public test must catch every broken one.
mod common;
use common::seat;
use psyche_outlets::seat_test::broken;
#[test]
fn a_sound_seat_breaks_no_rule() {
    assert_eq!(broken(seat("")), Vec::<&str>::new());
}
#[test]
fn each_missing_rule_is_caught() {
    let offs = [
        "already",
        "stopped-claim",
        "withdrawn",
        "changed",
        "held",
        "tries",
        "release",
        "generation",
        "raise",
        "fence",
        "made_from",
        "owner",
        "read-withdrawn",
        "restart-stop",
        "restart-tries",
        "chain",
        "seen",
        "done-withdrawn",
        "fallen",
    ];
    let missed: Vec<_> = offs
        .into_iter()
        .filter(|o| {
            let b = broken(seat(o));
            println!("{o}: {b:?}");
            b.is_empty()
        })
        .collect();
    assert_eq!(missed, Vec::<&str>::new());
}

#[path = "common/driver.rs"]
mod driver;
