// SPDX-License-Identifier: AGPL-3.0-only
use super::super::super::claim::{Claim, Ref, Replaces, Span};
use super::*;
fn would_cycle(rows: &[Kept], edge: &Relation, holder: &str) -> bool {
    would_cycle_in(rows, edge, holder, false)
}

fn edge(subject: &str, predicate: &str, object: &str) -> Relation {
    Relation {
        subject: subject.into(),
        predicate: predicate.into(),
        object: object.into(),
    }
}

fn kept(seq: u64, holder: &str, relation: Relation) -> Kept {
    Kept {
        seq,
        claim: Claim {
            confidence: None,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            kind: Kind::Fact,
            holder: holder.into(),
            origin: None,
            text: format!(
                "{} {} {}",
                relation.subject, relation.predicate, relation.object
            ),
            relation: Some(relation),
            about: vec![],
            held: Span::default(),
            said_at: None,
            utc_offset_min: None,
            held_utc_offset_min: None,
            learned_at: Moment(100),
            fiction: false,
            always: false,
            evidence: vec![],
            derived_from: vec![],
            replaces: None,
        },
        replaced_by: None,
        undecided: vec![],
        repeats: vec![],
    }
}

fn set<const N: usize>(values: [&str; N]) -> BTreeSet<String> {
    values.into_iter().map(str::to_owned).collect()
}

#[test]
fn only_explicit_identity_crosses_names_and_readings_are_private() {
    let mut private = kept(2, "h", edge("c", "same_as", "b"));
    private.claim.kind = Kind::Reading;
    private.claim.held = Span {
        from: Some(Moment(-2)),
        to: Some(Moment(3)),
    };
    let rows = [
        kept(1, "speaker", edge("a", "same_as", "b")),
        private,
        kept(3, "", edge("A", "same_as", "d")),
        kept(4, "", edge("a", "mentions", "e")),
    ];
    for (holder, at, expected) in [
        ("h", -3, set(["a", "b"])),
        ("h", -2, set(["a", "b", "c"])),
        ("h", 3, set(["a", "b"])),
        ("other", 0, set(["a", "b"])),
    ] {
        assert_eq!(names(&rows, "a", holder, Moment(at)), expected);
    }
}

#[test]
fn contradiction_blocks_the_whole_alias_chain_in_either_order() {
    let mut rows = [
        kept(1, "", edge("a", "same_as", "b")),
        kept(2, "", edge("b", "same_as", "c")),
        kept(3, "", edge("c", "not_same_as", "a")),
        kept(4, "", edge("a", "kind_of", "d")),
        kept(5, "", edge("d", "same_as", "e")),
    ];
    for _ in 0..2 {
        assert_eq!(names(&rows, "b", "", Moment(0)), set(["b"]));
        assert!(above(&rows, "c", "", Moment(0)).is_empty());
        assert_eq!(above(&rows, "a", "", Moment(0)), set(["d", "e"]));
        rows.reverse();
    }
}

#[test]
fn strict_paths_follow_aliases_at_every_step_and_stop_on_cycles() {
    let rows = [
        kept(1, "", edge("a", "same_as", "aa")),
        kept(2, "h", edge("aa", "kind_of", "b")),
        kept(3, "", edge("b", "same_as", "bb")),
        kept(4, "", edge("bb", "kind_of", "c")),
        kept(5, "other", edge("b", "kind_of", "d")),
        kept(6, "h", edge("c", "kind_of", "a")),
    ];
    assert_eq!(above(&rows, "a", "h", Moment(0)), set(["b", "bb", "c"]));
    assert_eq!(
        below(&rows, "c", "h", Moment(0)),
        set(["a", "aa", "b", "bb"])
    );
    assert_eq!(below(&rows, "c", "", Moment(0)), set(["b", "bb"]));
    assert_eq!(above(&rows, "b", "other", Moment(0)), set(["c", "d"]));
}

#[test]
fn missing_successor_and_undecided_rows_cannot_bridge_paths() {
    let mut stale = kept(1, "", edge("a", "kind_of", "b"));
    stale.replaced_by = Some(9);
    let mut disputed = kept(2, "", edge("a", "same_as", "c"));
    disputed.undecided.push(3);
    let rows = [stale, disputed, kept(4, "", edge("c", "kind_of", "d"))];
    assert!(above(&rows, "a", "", Moment(0)).is_empty());
}

#[test]
fn cycle_check_combines_disjoint_spans_only_in_the_visible_graph() {
    let mut early = kept(1, "", edge("a", "kind_of", "b"));
    early.claim.held.to = Some(Moment(0));
    let mut late = kept(2, "h", edge("b", "kind_of", "c"));
    late.claim.held.from = Some(Moment(0));
    let rows = [early, late, kept(3, "", edge("c", "same_as", "d"))];
    let back = edge("d", "kind_of", "a");
    assert!(would_cycle(&rows, &back, "h"));
    assert!(!would_cycle(&rows, &back, "other"));
    assert!(would_cycle(&rows, &edge("a", "same_as", "d"), "h"));
    assert!(would_cycle(&rows, &edge("d", "kind_of", "c"), "h"));
    assert!(!would_cycle(&rows, &edge("a", "kind_of", "d"), "h"));
}

#[test]
fn fiction_cannot_supply_an_alias_a_parent_or_a_cycle() {
    let mut alias = kept(1, "", edge("a", "same_as", "b"));
    let mut parent = kept(2, "", edge("a", "kind_of", "c"));
    alias.claim.fiction = true;
    parent.claim.fiction = true;
    let rows = [alias, parent];
    assert_eq!(names(&rows, "a", "", Moment(0)), set(["a"]));
    assert!(above(&rows, "a", "", Moment(0)).is_empty());
    assert!(!would_cycle(&rows, &edge("c", "kind_of", "a"), ""));
}

fn successor(previous: u64, why: Why, from: i64) -> Kept {
    let mut row = kept(previous + 1, "", edge("a", "kind_of", "c"));
    row.claim.held.from = Some(Moment(from));
    row.claim.replaces = Some(Replaces {
        claim: Ref {
            id: format!("record:{previous}"),
            revision: 1,
        },
        why,
    });
    row
}

#[test]
fn a_second_inline_successor_can_end_a_relation_earlier() {
    let mut old = kept(1, "", edge("a", "kind_of", "b"));
    old.replaced_by = Some(2);
    let first = successor(1, Why::Changed, 20);
    let mut second = successor(1, Why::Changed, 10);
    second.seq = 3;
    assert_eq!(
        above(&[old, first, second], "a", "", Moment(10)),
        set(["c"])
    );
}

#[test]
fn change_and_end_keep_history_until_each_successor_begins() {
    let mut old = kept(1, "", edge("a", "kind_of", "b"));
    old.replaced_by = Some(2);
    let mut changed = successor(1, Why::Changed, 10);
    changed.replaced_by = Some(3);
    let ended = successor(2, Why::Ended, 20);
    let rows = [ended, old, changed];
    for (at, expected) in [
        (9, set(["b"])),
        (10, set(["c"])),
        (19, set(["c"])),
        (20, set([])),
    ] {
        assert_eq!(above(&rows, "a", "", Moment(at)), expected);
    }
}

#[test]
fn correction_and_rereading_remove_the_old_edge_even_before_the_successor() {
    for why in [Why::Corrected, Why::Reread] {
        let mut old = kept(1, "", edge("a", "kind_of", "b"));
        old.replaced_by = Some(2);
        let mut next = successor(1, why, 10);
        if why == Why::Reread {
            old.claim.holder = "reader".into();
            next.claim.holder = "reader".into();
            old.claim.kind = Kind::Reading;
            next.claim.kind = Kind::Reading;
        }
        let rows = [old, next];
        assert!(above(&rows, "a", "reader", Moment(9)).is_empty());
        assert_eq!(above(&rows, "a", "reader", Moment(10)), set(["c"]));
    }
}

#[test]
fn document_names_follow_only_visible_paths_and_aliases() {
    let mut hidden = kept(1, "A", edge("Secret", "same_as", "Atlas"));
    hidden.claim.visibility = crate::mind::claim::Visibility::Private;
    let rows = [
        hidden,
        kept(2, "", edge("Atlas", "document_link", "spec/Launch.md")),
    ];
    assert_eq!(
        names(&rows, "Launch.md", "B", Moment(101)),
        set(["Atlas", "Launch.md", "spec/Launch.md"])
    );
    assert!(names(&rows, "Launch.md", "A", Moment(101)).contains("Secret"));
    assert_eq!(names(&rows, "Secret", "", Moment(101)), set(["Secret"]));
}
