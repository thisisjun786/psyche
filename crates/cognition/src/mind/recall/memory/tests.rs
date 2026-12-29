// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    claim::{Kind, Quote, Relation, Replaces},
    recall::tests::run,
};

#[test]
fn rare_word_beats_repeated_common_word_and_cosine_ignores_scale() {
    let (view, owner) = loaded(vec![
        (2, location("青 青 青")),
        (4, location("青")),
        (8, location("Ω")),
    ]);
    let hits = run(view.by_words(&owner, "青 Ω", Scope::default(), 3)).unwrap();
    assert_eq!(hits[0].item, Item::Claim(8));
    assert!(hits[0].score > hits[1].score);
    assert_eq!(hits[1].score, hits[2].score);
    let more = Batch {
        claims: vec![
            (101, location("A"), vec![3., 4.]),
            (102, location("B"), vec![0.1, 0.]),
            (103, location("C"), vec![-1., 0.]),
        ],
        upto: Mark {
            record: 104,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    run(view.apply(&owner, &more)).unwrap();
    let hits = run(view.by_meaning(&owner, &[2., 0.], Scope::default(), 10)).unwrap();
    assert_eq!(
        hits.iter().map(|h| &h.item).collect::<Vec<_>>(),
        [&Item::Claim(102), &Item::Claim(101), &Item::Claim(103)]
    );
    assert!((hits[1].score - 0.6).abs() < 1e-6);
}

fn location(city: &str) -> Claim {
    Claim {
        confidence: None,
        visibility: Default::default(),
        layer: Default::default(),
        revision_state: None,
        kind: Kind::Fact,
        holder: "Ada".into(),
        origin: None,
        text: format!("Office in {city}"),
        relation: Some(Relation {
            subject: "office".into(),
            predicate: "location".into(),
            object: city.into(),
        }),
        about: vec![],
        held: Span {
            from: Some(Moment(-10)),
            to: None,
        },
        said_at: None,
        utc_offset_min: None,
        held_utc_offset_min: None,
        learned_at: Moment(0),
        fiction: false,
        always: false,
        evidence: vec![],
        derived_from: vec![],
        replaces: None,
    }
}

fn loaded(claims: Vec<(u64, Claim)>) -> (MemoryView, Owner) {
    let owner = Owner::new("test", "reader", "agent").unwrap();
    let view = MemoryView::default();
    let batch = Batch {
        upto: Mark {
            record: 100,
            withdrawal: 0,
        },
        claims: claims
            .into_iter()
            .map(|(id, c)| (id, c, vec![1.0]))
            .collect(),
        ..Batch::default()
    };
    run(view.apply(&owner, &batch)).unwrap();
    (view, owner)
}

fn compare(view: &MemoryView, owner: &Owner, verdicts: Vec<(u64, Verdict)>) {
    let batch = Batch {
        verdicts,
        upto: Mark {
            record: 200,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    run(view.apply(owner, &batch)).unwrap();
}

fn pair(earlier: u64, later: u64, standing: Standing) -> Verdict {
    Verdict {
        earlier: record(earlier),
        later: record(later),
        standing,
        boundary: None,
        learned_at: Moment(0),
    }
}

#[test]
fn late_end_clips_only_known_history_and_preserves_the_ledger() {
    let old = location("Kyoto");
    let mut end = location("Kyoto");
    end.text = "Office closed".into();
    end.relation = None;
    end.held.from = Some(Moment(30));
    end.learned_at = Moment(50);
    let (view, owner) = loaded(vec![(4, old.clone()), (97, end)]);
    let mut verdict = pair(4, 97, Standing::Replaces(Why::Ended));
    verdict.boundary = Some(Moment(20));
    compare(&view, &owner, vec![(117, verdict)]);
    for (known, start, replaced, expected) in [
        (49, 20, false, true),
        (50, 19, false, false),
        (50, 19, true, true),
        (50, 20, true, false),
    ] {
        let scope = Scope {
            known_by: Some(Moment(known)),
            within: Some(Span {
                from: Some(Moment(start)),
                to: Some(Moment(start + 1)),
            }),
            replaced,
            ..Scope::default()
        };
        let hits = run(view.by_words(&owner, "Kyoto", scope, 10)).unwrap();
        let ids: Vec<_> = hits.into_iter().map(|hit| hit.item).collect();
        assert_eq!(
            ids,
            if expected {
                vec![Item::Claim(4)]
            } else {
                vec![]
            },
            "{scope:?}"
        );
    }
    let versions = run(view.versions(&owner, 97)).unwrap();
    assert_eq!(versions.iter().map(|k| k.seq).collect::<Vec<_>>(), [4, 97]);
    assert_eq!(versions[0].claim, old);
}

#[test]
fn indirect_fiction_cannot_replace_or_dispute_reality() {
    let mut story = location("Mars");
    story.fiction = true;
    story.relation = None;
    let mut page = location("Venus");
    page.derived_from.push(record(7));
    page.relation = None;
    let mut derived = location("Venus");
    derived.derived_from.push(record(44));
    derived.replaces = Some(Replaces {
        claim: record(3),
        why: Why::Corrected,
    });
    let (view, owner) = loaded(vec![
        (3, location("Oslo")),
        (91, derived),
        (44, page),
        (7, story),
    ]);
    compare(
        &view,
        &owner,
        vec![
            (111, pair(3, 91, Standing::Replaces(Why::Corrected))),
            (124, pair(3, 91, Standing::Undecided)),
        ],
    );
    assert!(run(view.verdicts(&owner, &[91])).unwrap().is_empty());
    let rows = run(view.claims(&owner, &[3, 91])).unwrap();
    assert!(rows[1].claim.fiction);
    assert_eq!(rows[0].replaced_by, None);
    assert!(rows.iter().all(|row| row.undecided.is_empty()));
    assert_eq!(run(view.versions(&owner, 3)).unwrap().len(), 1);
}

#[test]
fn sparse_return_to_same_value_loses_only_withdrawn_edges() {
    for removed in [5, 27, 89, 113, 176] {
        let (view, owner) = loaded(vec![
            (5, location("A")),
            (27, location("B")),
            (89, location("A")),
        ]);
        let change = Standing::Replaces(Why::Changed);
        let mut first = pair(5, 27, change);
        first.boundary = Some(Moment(10));
        let mut second = pair(27, 89, change);
        second.boundary = Some(Moment(20));
        let records = vec![(113, first), (176, second)];
        compare(&view, &owner, records.clone());
        assert_eq!(run(view.verdicts(&owner, &[27, 89, 27])).unwrap(), records);
        let history = run(view.versions(&owner, 89)).unwrap();
        assert_eq!(
            history
                .iter()
                .map(|k| (k.seq, k.replaced_by))
                .collect::<Vec<_>>(),
            [(5, Some(27)), (27, Some(89)), (89, None)]
        );
        let scope = Scope {
            replaced: true,
            within: Some(Span {
                from: Some(Moment(20)),
                to: None,
            }),
            known_by: None,
            ..Scope::default()
        };
        let hits = run(view.by_words(&owner, "office", scope, 5)).unwrap();
        assert_eq!(
            hits.into_iter().map(|h| h.item).collect::<Vec<_>>(),
            [Item::Claim(89)]
        );
        let batch = Batch {
            fallen: vec![record(removed)],
            upto: Mark {
                record: 200,
                withdrawal: 1,
            },
            ..Batch::default()
        };
        run(view.apply(&owner, &batch)).unwrap();
        let live = run(view.verdicts(&owner, &[5, 89])).unwrap();
        let expected: Vec<_> = records
            .into_iter()
            .filter(|(id, v)| {
                *id != removed && v.earlier != record(removed) && v.later != record(removed)
            })
            .collect();
        assert_eq!(live, expected);
        if removed == 113 || removed == 27 {
            assert_eq!(run(view.claims(&owner, &[5])).unwrap()[0].replaced_by, None);
        }
    }
}

#[test]
fn facts_need_explicit_verdicts_and_keep_their_original_fields() {
    let mut b = location("B");
    b.replaces = Some(Replaces {
        claim: record(1),
        why: Why::Corrected,
    });
    let (view, owner) = loaded(vec![(1, location("A")), (6, b.clone()), (9, location("A"))]);
    let before = run(view.claims(&owner, &[1, 6])).unwrap();
    assert_eq!(before[0].replaced_by, None);
    assert_eq!(before[1].claim, b);
    assert!(before.iter().all(|k| k.undecided.is_empty()));
    compare(
        &view,
        &owner,
        vec![
            (122, pair(1, 6, Standing::Undecided)),
            (150, pair(1, 9, Standing::Repeats)),
            (181, pair(6, 9, Standing::Together)),
        ],
    );
    let rows = run(view.claims(&owner, &[1, 6, 9])).unwrap();
    assert_eq!(rows[0].undecided, [6]);
    assert_eq!(rows[1].undecided, [1]);
    assert_eq!(rows[0].repeats, [9]);
    assert_eq!(rows[2].repeats, [1]);
    assert!(rows[2].undecided.is_empty());
}

#[test]
fn surviving_claim_only_cites_live_evidence() {
    let quote = |id: &str| Quote {
        line: Ref {
            id: id.into(),
            revision: 1,
        },
        start: 0,
        end: 1,
    };
    let mut claim = location("Lima");
    claim.evidence = vec![quote("withdrawn"), quote("kept")];
    let (view, owner) = loaded(vec![(41, claim.clone())]);
    let batch = Batch {
        fallen: vec![quote("withdrawn").line],
        upto: Mark {
            record: 100,
            withdrawal: 1,
        },
        ..Batch::default()
    };
    run(view.apply(&owner, &batch)).unwrap();
    claim.evidence = vec![quote("kept")];
    assert_eq!(run(view.claims(&owner, &[41])).unwrap()[0].claim, claim);
}
