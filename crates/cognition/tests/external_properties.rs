// SPDX-License-Identifier: AGPL-3.0-only
//! What has to hold for memories of originals however their versions, the spaces that watch them
//! and a withdrawal fall together.
#[path = "../../world/tests/support/mod.rs"]
mod support;

use proptest::{collection::vec, prelude::*};
use psys_cognition::mind::{
    claim::{Claim, Verdict},
    engine::{NAME, kind},
    external::{Fact, Originals, Provenance, SourceKind, Version},
};
use psys_outlets::{
    At, Owner,
    commit::{Commit, Record},
    seat_test::block,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use support::{Seat, src};

const SPACES: [&str; 2] = ["fast", "slow"];
const WORDS: [&str; 5] = [
    "The ferry leaves on Monday.",
    "The ferry leaves on Tuesday.",
    "The ferry uses berth 4.",
    "Dogs pay half.",
    "Bring rope.",
];

fn owner() -> Owner {
    Owner::new("app", "Ada", "agent").unwrap()
}

fn seat() -> Seat {
    let seat = Seat::default();
    block(seat.start(NAME)).unwrap();
    seat
}

/// What one space makes of an original that has just these words now. `before` is what the space
/// read last, and `swaps` says which new words take the place of old ones.
fn version(
    document: u64,
    space: &str,
    (number, at): (u64, u64),
    before: &BTreeSet<usize>,
    now: &BTreeSet<usize>,
    swaps: bool,
) -> Version {
    let mut gone: Vec<_> = before.difference(now).map(|n| WORDS[*n].into()).collect();
    let facts = now.difference(before).map(|n| Fact {
        quote: WORDS[*n].into(),
        replaces: if swaps { gone.pop() } else { None },
    });
    Version {
        from: Provenance::person(SourceKind::Document),
        facts: facts.collect(),
        root: src(&format!("external/doc-{document}")),
        source: src(&format!("external/doc-{document}/{space}/{number}")),
        address: format!("docs/{document}.md"),
        title: format!("{document}.md"),
        at: At(at),
        workspace: "harbor".into(),
        ended: gone,
    }
}

/// One text of an original after the other, which spaces saw it, and whether its words changed
/// places.
type Edit = (BTreeSet<usize>, [bool; 2], bool);

fn edits() -> impl Strategy<Value = Vec<Edit>> {
    let words = proptest::collection::btree_set(0..WORDS.len(), 0..4);
    vec((words, any::<[bool; 2]>(), any::<bool>()), 1..7)
}

/// The versions of each space in their order.
fn versions(document: u64, edits: &[Edit]) -> [Vec<Version>; 2] {
    let mut all = [vec![], vec![]];
    for (space, all) in all.iter_mut().enumerate() {
        let mut before = BTreeSet::new();
        for (at, (now, saw, swaps)) in (1..).zip(edits) {
            if saw[space] {
                let number = (all.len() as u64 + 1, at);
                let version = version(document, SPACES[space], number, &before, now, *swaps);
                all.push(version);
                before.clone_from(now);
            }
        }
    }
    all
}

/// Puts the versions of both spaces in one row. Each `turn` lets one of them go on.
fn mixed(versions: [Vec<Version>; 2], turns: &[bool]) -> Vec<Version> {
    let [mut fast, mut slow] = versions.map(Vec::into_iter);
    let turns = turns.iter().copied().chain(std::iter::repeat(true));
    let mut all = vec![];
    for turn in turns {
        let next = if turn {
            fast.next().or_else(|| slow.next())
        } else {
            slow.next().or_else(|| fast.next())
        };
        let Some(next) = next else { break };
        all.push(next);
    }
    all
}

fn promote(originals: &Originals, version: &Version) -> bool {
    block(originals.promote(&owner(), version, At(1_000))).unwrap()
}

fn read<T: serde::de::DeserializeOwned>(rows: &[Record], of: &str) -> BTreeMap<u64, T> {
    let rows = rows.iter().filter(|row| row.proposal.kind == of);
    rows.map(|row| (row.seq, serde_json::from_str(&row.proposal.body.0).unwrap()))
        .collect()
}

/// Words of an original that nothing took the place of, with the space and the time of each.
fn standing(rows: &[Record]) -> Vec<(String, String, i64)> {
    let verdicts = read::<Verdict>(rows, kind::VERDICT);
    let over: BTreeSet<_> = verdicts.into_values().map(|v| v.earlier.id).collect();
    let claims = read::<Claim>(rows, kind::CLAIM).into_iter();
    claims
        .filter(|(seq, claim)| {
            claim.derived_from.is_empty() && !over.contains(&format!("record:{seq}"))
        })
        .map(|(_, claim)| {
            let line = &claim.evidence[0].line.id;
            let space = line.split('/').nth(2).unwrap().to_owned();
            (claim.text, space, claim.held.from.unwrap().0)
        })
        .collect()
}

/// The words that stand although a version of a later time no longer has them.
fn revived(edits: &[Edit], turns: &[bool]) -> Vec<String> {
    let seat = seat();
    let originals = Originals::new(Arc::new(seat.clone()));
    let versions = versions(1, edits);
    for version in mixed(versions.clone(), turns) {
        assert!(promote(&originals, &version));
    }
    let mut revived = vec![];
    for (text, space, from) in standing(&seat.rows(NAME, &owner())) {
        for version in versions.iter().flatten().filter(|v| v.at.0 as i64 > from) {
            let replaced = version.facts.iter().filter_map(|f| f.replaces.as_ref());
            if replaced.chain(&version.ended).any(|gone| *gone == text) {
                let at = version.at;
                revived.push(format!("{text:?} of {space} at {from} was over at {at:?}"));
            }
        }
    }
    revived
}

/// The slower space saw the words end, and then come back. Before it told of their return, the
/// faster one saw them end again, when none of them stood any more.
#[test]
fn words_that_end_while_none_of_them_stands_stay_over() {
    let has = |words: &[usize]| words.iter().copied().collect::<BTreeSet<_>>();
    // The last version has nothing in their place, or other words.
    for last in [(has(&[]), false), (has(&[1]), true)] {
        let edits = [
            (has(&[0]), [true, true], false),
            (has(&[]), [false, true], false),
            (has(&[0]), [false, true], false),
            (last.0, [true, false], last.1),
        ];
        assert_eq!(revived(&edits, &[false, false]), Vec::<String>::new());
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Words that one space saw end or change never stand because another space, which was
    /// behind, told of them afterwards. Nor do the words of a space's own earlier version.
    #[test]
    fn a_slower_space_never_revives_what_is_over(
        edits in edits(),
        turns in vec(any::<bool>(), 0..14),
    ) {
        let revived = revived(&edits, &turns);
        prop_assert!(revived.is_empty(), "{revived:?}");
    }

    /// A process that lives long knows what came one by one. One that starts anew reads it all.
    /// Both write the same, and doing everything again writes nothing.
    #[test]
    fn what_is_known_step_by_step_is_what_a_new_start_reads(
        edits in edits(),
        turns in vec(any::<bool>(), 0..14),
        gone in proptest::option::of((0_usize..14, any::<bool>())),
    ) {
        let (long, fresh) = (seat(), seat());
        let lasting = Originals::new(Arc::new(long.clone()));
        let other = versions(2, &edits);
        let all = mixed(versions(1, &edits), &turns).into_iter().zip(0..);
        let mut others = mixed(other, &turns).into_iter();
        let mut told = vec![];
        for (version, n) in all {
            let other = others.next().unwrap();
            for version in [version, other] {
                let started = Originals::new(Arc::new(fresh.clone()));
                prop_assert_eq!(promote(&lasting, &version), promote(&started, &version));
                told.push(version);
            }
            if let Some((_, whole)) = gone.filter(|(at, _)| *at == n) {
                // The whole original, or the copy of one space.
                let id = if whole { "external/doc-1" } else { "external/doc-1/fast/1" };
                for seat in [&long, &fresh] {
                    seat.withdraw(id);
                }
            }
        }
        let rows = long.rows(NAME, &owner());
        prop_assert_eq!(&rows, &fresh.rows(NAME, &owner()));
        for version in &told {
            let started = Originals::new(Arc::new(fresh.clone()));
            promote(&lasting, version);
            promote(&started, version);
            let line = &version.source.id;
            prop_assert_eq!(
                block(lasting.workspace(&owner(), line)).unwrap(),
                block(started.workspace(&owner(), line)).unwrap()
            );
        }
        prop_assert_eq!(rows, long.rows(NAME, &owner()));
    }

    /// Withdrawing an original takes every memory of it, in every space, and nothing else. It
    /// never comes back.
    #[test]
    fn withdrawing_an_original_takes_all_of_it_and_nothing_else(
        edits in edits(),
        turns in vec(any::<bool>(), 0..14),
        cut in 0_usize..14,
    ) {
        let seat = seat();
        let originals = Originals::new(Arc::new(seat.clone()));
        let other = mixed(versions(2, &edits), &turns);
        other.iter().for_each(|version| assert!(promote(&originals, version)));
        let kept = seat.rows(NAME, &owner());
        let all = mixed(versions(1, &edits), &turns);
        let cut = cut.min(all.len());
        all[..cut].iter().for_each(|version| assert!(promote(&originals, version)));
        seat.withdraw("external/doc-1");
        for version in &all {
            let told = promote(&originals, version);
            prop_assert!(!told || version.facts.is_empty());
        }
        prop_assert_eq!(kept, seat.rows(NAME, &owner()));
    }

    /// The memory holds the words of the original, its title and its address. Everything rests on
    /// the original itself, and nothing says that it is true or that somebody else said it.
    #[test]
    fn a_memory_has_only_the_words_of_the_original(
        edits in edits(),
        turns in vec(any::<bool>(), 0..14),
    ) {
        let seat = seat();
        let originals = Originals::new(Arc::new(seat.clone()));
        for version in mixed(versions(1, &edits), &turns) {
            promote(&originals, &version);
        }
        let rows = seat.rows(NAME, &owner());
        for (seq, claim) in read::<Claim>(&rows, kind::CLAIM) {
            let said = claim.text.strip_prefix("1.md no longer says: ").unwrap_or(&claim.text);
            prop_assert!(WORDS.contains(&said), "{said}");
            prop_assert_eq!(&claim.holder, "docs/1.md");
            prop_assert!(claim.confidence.is_none() && !claim.fiction);
            let row = rows.iter().find(|row| row.seq == seq).unwrap();
            prop_assert!(row.proposal.made_from.contains(&src("external/doc-1")));
        }
    }
}

/// Many look and write at once while an original is withdrawn. Whoever asks afterwards gets the
/// same answer as a new start, and nothing of the withdrawn one is left.
#[test]
fn looks_at_the_same_time_lose_nothing_and_revive_nothing() {
    const DOCUMENTS: u64 = 6;
    for round in 0..40 {
        let seat = seat();
        let originals = Originals::new(Arc::new(seat.clone()));
        let text = |n: usize| BTreeSet::from([n % 2, 2]);
        let all = |document| (1..6).map(move |n| (document, n, text(n), text(n + 1)));
        std::thread::scope(|scope| {
            for document in 0..DOCUMENTS {
                let originals = &originals;
                scope.spawn(move || {
                    for (document, n, before, now) in all(document) {
                        let before = if n == 1 { BTreeSet::new() } else { before };
                        let number = (n as u64, n as u64);
                        let version = version(document, "fast", number, &before, &now, true);
                        let told = promote(originals, &version);
                        assert!(told || document == 0, "{document} was not withdrawn");
                        let line = &version.source.id;
                        let found = block(originals.workspace(&owner(), line)).unwrap();
                        assert!(
                            found.is_some() || document == 0,
                            "its own words are missing"
                        );
                    }
                });
            }
            scope.spawn(|| {
                (0..round * 20).for_each(|_| std::hint::spin_loop());
                seat.withdraw("external/doc-0");
            });
        });
        let started = Originals::new(Arc::new(seat.clone()));
        for document in 0..DOCUMENTS {
            for n in 1..6 {
                let line = format!("external/doc-{document}/fast/{n}");
                let [lasting, fresh] = [&originals, &started]
                    .map(|one| block(one.workspace(&owner(), &line)).unwrap());
                assert_eq!(lasting, fresh);
                // A version without new words leaves none.
                assert_eq!(lasting.is_some(), document != 0, "{line}");
            }
        }
        let standing = standing(&seat.rows(NAME, &owner()));
        assert_eq!(standing.len() as u64, (DOCUMENTS - 1) * 2, "{standing:?}");
    }
}
