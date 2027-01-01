// SPDX-License-Identifier: AGPL-3.0-only
//! How long memories of watched documents take when there are many. Nothing here asks a model,
//! and the seat is in memory, so the time is that of the engine:
//! `cargo test --release -p psys-cognition --test speed -- --ignored --nocapture`
#[path = "../../world/tests/support/mod.rs"]
mod support;

use psys_cognition::mind::{
    engine::NAME,
    external::{Fact, Originals, Version},
};
use psys_outlets::{At, Owner, commit::Commit, seat_test::block};
use std::{sync::Arc, time::Instant};
use support::{Seat, src};

const DOCUMENTS: u64 = 250;
const VERSIONS: u64 = 4;
const ROUNDS: usize = 5;
/// As many lines as one recall may look at.
const LINES: u64 = 200;

fn owner() -> Owner {
    Owner::new("bench", "person", "agent").unwrap()
}

fn line(document: u64, number: u64) -> String {
    format!("external/doc-{document}/lab/{number}")
}

/// Each version has a new price in the place of the old one, and three rules of its own.
fn version(document: u64, number: u64) -> Version {
    let price = |number: u64| format!("The fee of document {document} is {number} euros.");
    let mut facts = vec![Fact {
        quote: price(number),
        replaces: (number > 1).then(|| price(number - 1)),
    }];
    facts.extend((0..3).map(|n| Fact {
        quote: format!("Rule {n} of version {number} of document {document} holds."),
        replaces: None,
    }));
    Version {
        root: src(&format!("external/doc-{document}")),
        source: src(&line(document, number)),
        address: format!("docs/{document}.md"),
        title: format!("{document}.md"),
        at: At(number * 1000 + document),
        workspace: "project".into(),
        facts,
        ended: vec![],
    }
}

/// Prints the median and the range. `count` is the work that each round has to report.
fn time(name: &str, count: u64, mut round: impl FnMut(usize) -> u64) {
    round(0);
    let mut all: Vec<_> = (1..=ROUNDS)
        .map(|n| {
            let start = Instant::now();
            assert_eq!(round(n), count, "{name}: not all of the work was done");
            start.elapsed().as_nanos() as f64 / 1e6
        })
        .collect();
    all.sort_by(f64::total_cmp);
    println!(
        "{name}: {:.3} ms for {count} calls (range {:.3} to {:.3}, {ROUNDS} runs)",
        all[ROUNDS / 2],
        all[0],
        all[ROUNDS - 1]
    );
}

#[test]
#[ignore = "a measurement"]
fn memories_of_many_documents() {
    let seat = Seat::default();
    block(seat.start(NAME)).unwrap();
    let originals = Originals::new(Arc::new(seat.clone()));
    let all = || (1..=VERSIONS).flat_map(|n| (0..DOCUMENTS).map(move |d| version(d, n)));
    let promote = |originals: &Originals, version: &Version| {
        u64::from(block(originals.promote(&owner(), version, At(1_000_000))).unwrap())
    };
    let start = Instant::now();
    let count: u64 = all().map(|version| promote(&originals, &version)).sum();
    assert_eq!(count, DOCUMENTS * VERSIONS);
    println!(
        "first_promotion: {} ms for {count} versions (1 run)",
        start.elapsed().as_millis()
    );

    // What a recall asks of every line that it may show.
    time("recall_workspaces", LINES, |_| {
        let lines = (0..LINES).map(|n| line(n * 7 % DOCUMENTS, n % VERSIONS + 1));
        lines
            .filter(|line| {
                let found = block(originals.workspace(&owner(), line)).unwrap();
                found.as_deref() == Some("project")
            })
            .count() as u64
    });
    // A process that starts looks at everything once more.
    time("restart", DOCUMENTS * VERSIONS, |_| {
        let fresh = Originals::new(Arc::new(seat.clone()));
        all().map(|version| promote(&fresh, &version)).sum()
    });
    time("one_change", 1, |n| {
        promote(&originals, &version(3, VERSIONS + 1 + n as u64))
    });
    time("one_withdrawal", 1, |n| {
        let gone = n as u64 + 10;
        seat.withdraw(&format!("external/doc-{gone}"));
        let found = block(originals.workspace(&owner(), &line(gone, 1))).unwrap();
        u64::from(found.is_none())
    });
}
