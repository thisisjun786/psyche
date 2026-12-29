// SPDX-License-Identifier: AGPL-3.0-only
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
    let cases: [(&str, &str); 31] = [
        ("unseen", "a first claim registers an outside source"),
        ("higher", "a higher revision fences an earlier claim"),
        ("lower", "a lower revision after commit is changed"),
        ("forget-early", "withdrawal before first sight is permanent"),
        ("owner", "a step is committed and read back"),
        (
            "already",
            "a committed step is not done again, also after a restart",
        ),
        ("held", "two cannot hold one step"),
        ("clock", "a clock that went back does not keep a step held"),
        ("fence", "made-up and superseded claims are refused"),
        ("stopped-claim", "a stopped engine refuses new claims"),
        ("generation", "what comes after a stop is not written"),
        (
            "raise",
            "what comes after a stop is not written, also when the engine runs again",
        ),
        ("restart-stop", "a stop is not forgotten by a restart"),
        ("withdrawn", "a source withdrawn meanwhile stops the commit"),
        (
            "made_from",
            "a source only the proposal names is checked too",
        ),
        ("changed", "a source changed meanwhile stops the commit"),
        ("read-withdrawn", "what was withdrawn is never read again"),
        (
            "basis-read",
            "a basis-only withdrawal leaves the record readable",
        ),
        (
            "basis-chain",
            "a basis-only withdrawal leaves the record usable",
        ),
        (
            "done-withdrawn",
            "a finished step stays finished when its content was withdrawn",
        ),
        (
            "fallen",
            "a session can ask what has fallen, also after a restart",
        ),
        (
            "seen",
            "two different steps cannot take the same place in an order",
        ),
        (
            "chain",
            "a withdrawal reaches what was made from a record, through every step",
        ),
        ("tries", "claims count before the model answers"),
        (
            "restart-tries",
            "a step that keeps killing the process is given up",
        ),
        ("release", "yielding does not count as a try"),
        (
            "shared-sources",
            "only the dependent record falls in a batch",
        ),
        ("partial-refusal", "one refused proposal leaves no batch"),
        (
            "double-fall",
            "a withdrawal crosses a diamond once and preserves standing relatives",
        ),
        ("torn-write", "an interrupted batch is all or nothing"),
        (
            "forget-empty",
            "an empty step finishes once and advances seen",
        ),
    ];
    let mut faults = std::collections::BTreeSet::new();
    let mut rules = std::collections::BTreeSet::new();
    for (fault, rule) in cases {
        assert!(faults.insert(fault), "duplicate fault {fault}");
        assert!(rules.insert(rule), "duplicate rule {rule}");
        let failures = broken(seat(fault));
        assert!(
            failures.contains(&rule),
            "{fault} missed {rule}: {failures:?}"
        );
    }
}

#[path = "common/driver.rs"]
mod driver;
