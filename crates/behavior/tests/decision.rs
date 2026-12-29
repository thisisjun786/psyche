// SPDX-License-Identifier: AGPL-3.0-only
use psyche_behavior::decision::{Choice, Entry, Reader, question};
use psyche_outlets::{Owner, outlets::SourceRef};

fn owner(person: &str) -> Owner {
    Owner::new("product", person, "agent").unwrap()
}

fn reader(owner: &Owner) -> Reader<'_> {
    Reader {
        owner,
        seat: "desk",
        project: "shop",
    }
}

fn entry<'a>(owner: &'a Owner, id: &'a str, review_due_at: i64) -> Entry<'a> {
    Entry {
        owner,
        seat: "desk",
        project: "shop",
        source: SourceRef {
            id: id.into(),
            revision: 1,
        },
        text: id,
        review_due_at,
    }
}

#[test]
fn nothing_eligible_means_no_question() {
    let owner = owner("p");
    assert!(question(reader(&owner), &[], |_| true).is_none());
}

#[test]
fn the_longest_overdue_decision_is_the_only_one_asked() {
    let owner = owner("p");
    let mut entries = [
        entry(&owner, "newer", 30),
        entry(&owner, "oldest", -10),
        entry(&owner, "middle", 20),
    ];
    for _ in 0..entries.len() {
        entries.rotate_left(1);
        let asked = question(reader(&owner), &entries, |_| true).unwrap();
        assert_eq!(asked.text, "oldest");
        assert_eq!(asked.source.id, "oldest");
        assert_eq!(
            asked.options,
            [Choice::Confirm, Choice::KeepDeferred, Choice::Discard]
        );
        assert_eq!(
            asked.options.map(Choice::id),
            ["confirm", "keep_deferred", "discard"]
        );
    }
}

#[test]
fn equal_dates_have_a_stable_order() {
    let owner = owner("p");
    let mut entries = [entry(&owner, "b", 1), entry(&owner, "a", 1)];
    for _ in 0..2 {
        entries.reverse();
        let asked = question(reader(&owner), &entries, |_| true).unwrap();
        assert_eq!(asked.source.id, "a");
    }
}

#[test]
fn older_decisions_from_other_scopes_leave_no_trace() {
    let (mine, other) = (owner("p"), owner("q"));
    let foreign = [
        entry(&other, "SECRET owner", 1),
        Entry {
            seat: "other",
            ..entry(&mine, "SECRET seat", 1)
        },
        Entry {
            project: "other",
            ..entry(&mine, "SECRET project", 1)
        },
    ];
    // An absent question gives no hint that others were hidden, and the
    // permission check never learns about them.
    let asked = question(reader(&mine), &foreign, |source| {
        panic!("asked permission for {source:?}")
    });
    assert!(asked.is_none());

    let mut entries = foreign.to_vec();
    entries.push(entry(&mine, "private", 2));
    entries.push(entry(&mine, "visible", 3));
    let asked = question(reader(&mine), &entries, |source| source.id != "private").unwrap();
    assert_eq!(asked.text, "visible");
    let shown = format!("{asked:?}");
    assert!(!shown.contains("SECRET") && !shown.contains("private"));
}

#[test]
fn permission_is_checked_for_the_exact_revision() {
    let owner = owner("p");
    let mut entries = [entry(&owner, "a", 1), entry(&owner, "a", 2)];
    entries[1].source.revision = 2;
    let asked = question(reader(&owner), &entries, |source| source.revision == 2).unwrap();
    assert_eq!(asked.source.revision, 2);
}

#[test]
fn incomplete_scopes_and_entries_are_never_asked() {
    let owner = owner("p");
    let valid = entry(&owner, "a", 1);
    for reader in [
        Reader {
            seat: " ",
            ..reader(&owner)
        },
        Reader {
            project: "",
            ..reader(&owner)
        },
    ] {
        // Matching blanks are still not a scope.
        let blank = Entry {
            seat: reader.seat,
            project: reader.project,
            ..valid.clone()
        };
        assert!(question(reader, &[blank], |_| true).is_none());
    }
    let mut unnamed = valid.clone();
    unnamed.source.id = " ".into();
    let untold = Entry {
        text: "\n",
        ..valid
    };
    assert!(question(reader(&owner), &[unnamed, untold], |_| true).is_none());
}

#[test]
fn building_a_question_does_not_count_as_asking() {
    let owner = owner("p");
    let entries = [entry(&owner, "a", 1)];
    let first = question(reader(&owner), &entries, |_| true);
    assert!(first.is_some());
    // Undelivered, so the same snapshot still offers it.
    assert_eq!(question(reader(&owner), &entries, |_| true), first);
}
