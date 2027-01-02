// SPDX-License-Identifier: AGPL-3.0-only
//! Shared contract checks for recall backends.
use super::record;
use crate::mind::{
    claim::{Claim, Kind, Moment, Quote, Ref, Relation, Replaces, Span, Standing, Verdict, Why},
    ports::{Batch, Item, Kept, Mark, STALE_MARK, Said, Scope, View},
};
use psys_outlets::Owner;

mod boundaries;
mod branches;
mod cutoff;
mod inspection;
mod korean;
mod lineage;
mod origins;
mod search;
mod shadow;
mod verdicts;

fn kept(seq: u64, claim: Claim) -> Kept {
    Kept {
        seq,
        claim,
        replaced_by: None,
        undecided: vec![],
        repeats: vec![],
    }
}

fn replacement(pair: [u64; 2], why: Why, (boundary, learned_at): (i64, i64)) -> Verdict {
    Verdict {
        earlier: record(pair[0]),
        later: record(pair[1]),
        standing: Standing::Replaces(why),
        boundary: Some(Moment(boundary)),
        learned_at: Moment(learned_at),
    }
}

fn line(place: u64, at: i64, text: &str) -> Said {
    Said {
        of: None,
        utc_offset_min: None,
        source: Ref {
            id: format!("line-{place}"),
            revision: 1,
        },
        session: "dispatch".into(),
        place,
        speaker: "Ada".into(),
        person: false,
        other: false,
        at: Moment(at),
        text: text.into(),
    }
}

fn depot(line: &Said, city: &str, from: i64) -> Claim {
    Claim {
        confidence: None,
        other: false,
        visibility: Default::default(),
        layer: Default::default(),
        revision_state: None,
        kind: Kind::Fact,
        holder: line.speaker.clone(),
        origin: None,
        text: format!("The depot is in {city}."),
        relation: Some(Relation {
            subject: "depot".into(),
            predicate: "location".into(),
            object: city.into(),
        }),
        about: vec!["depot".into(), city.into()],
        held: Span {
            from: Some(Moment(from)),
            to: None,
        },
        said_at: Some(line.at),
        utc_offset_min: line.utc_offset_min,
        held_utc_offset_min: None,
        learned_at: line.at,
        fiction: false,
        evidence: vec![Quote {
            line: line.source.clone(),
            start: 0,
            end: line.text.len().try_into().expect("short fixture"),
        }],
        derived_from: vec![],
        replaces: None,
    }
}

/// Exercises a view configured for **two-dimensional** vectors, and its shadow
/// index with 384 dimensions. Supply two
/// distinct disposable owners with no concurrent users. Both are cleared
/// on entry and again on success.
///
/// # Panics
/// Panics on a shared owner, a backend error or a contract violation.
pub async fn assert_view(view: &dyn View, owner: &Owner, other: &Owner) {
    assert_ne!(owner, other);
    boundaries::compare(view, owner).await;
    boundaries::citations(view, owner).await;
    boundaries::revisions(view, owner).await;
    korean::check(view, owner).await;
    lineage::aliases(view, owner).await;
    lineage::editions(view, owner).await;
    lineage::replay(view, owner).await;
    revised_sources(view, owner).await;
    branches::check(view, owner).await;
    cutoff::check(view, owner).await;
    origins::check(view, owner, other).await;
    inspection::check(view, owner, other).await;
    inspection::redrawn(view, owner).await;
    shadow::check(view, owner, other).await;
    for account in [owner, other] {
        view.clear(account).await.expect("initial clear");
    }
    let mut first = line(1, 10, "The depot is in Rome.");
    first.utc_offset_min = Some(345);
    first.person = true;
    let initial = Batch {
        said: vec![(first.clone(), vec![0.8, 0.6])],
        claims: vec![(1, depot(&first, "Rome", -10), vec![1., 0.])],
        upto: Mark {
            record: 1,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    view.apply(owner, &initial).await.expect("first record");
    search::empty(view, other, &first.source).await;
    view.apply(other, &initial)
        .await
        .expect("same keys in another owner");

    let mut second = line(2, 30, "The depot moved to Lima.");
    second.utc_offset_min = Some(0);
    second.other = true;
    let mut moved = depot(&second, "Lima", 20);
    moved.learned_at = Moment(40);
    let change = Batch {
        said: vec![(second.clone(), vec![0.8, 0.6])],
        claims: vec![(2, moved.clone(), vec![1., 0.])],
        verdicts: vec![(7, replacement([1, 2], Why::Changed, (20, 35)))],
        upto: Mark {
            record: 7,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    view.apply(owner, &change).await.expect("change");
    view.apply(owner, &change).await.expect("replay");
    assert_eq!(
        view.lines(owner, std::slice::from_ref(&second.source), 0)
            .await
            .unwrap(),
        std::slice::from_ref(&second)
    );
    assert_eq!(view.mark(owner).await.unwrap(), change.upto);
    search::scopes(view, owner, [first.source.clone(), second.source.clone()]).await;

    let third = line(3, 50, "The depot returned to Rome.");
    let returned = depot(&third, "Rome", 45);
    let next = Batch {
        said: vec![(third.clone(), vec![0.8, 0.6])],
        claims: vec![(19, returned.clone(), vec![1., 0.])],
        verdicts: vec![(31, replacement([2, 19], Why::Changed, (45, 55)))],
        upto: Mark {
            record: 31,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    view.apply(owner, &next).await.unwrap();
    assert_eq!(view.verdicts(owner, &[1]).await.unwrap(), change.verdicts);
    assert_eq!(view.verdicts(owner, &[19]).await.unwrap(), next.verdicts);
    let both = [change.verdicts.as_slice(), next.verdicts.as_slice()].concat();
    for seeds in [&[2][..], &[19, 1], &[19, 2, 1, 2]] {
        assert_eq!(
            view.verdicts(owner, seeds).await.unwrap(),
            both,
            "{seeds:?}"
        );
    }
    assert!(view.verdicts(owner, &[]).await.unwrap().is_empty());
    assert!(view.verdicts(owner, &[7, 31]).await.unwrap().is_empty());
    assert!(view.verdicts(other, &[1, 2, 19]).await.unwrap().is_empty());
    let history = view.versions(owner, 2).await.unwrap();
    let original = kept(1, depot(&first, "Rome", -10));
    let old = Kept {
        replaced_by: Some(2),
        ..original.clone()
    };
    let middle = kept(2, moved);
    assert_eq!(
        history,
        [
            old.clone(),
            Kept {
                replaced_by: Some(19),
                ..middle.clone()
            },
            kept(19, returned)
        ]
    );
    assert_eq!(
        view.claims(owner, &[1, 7, 31]).await.unwrap(),
        std::slice::from_ref(&old)
    );

    let removal = Batch {
        fallen: vec![third.source.clone(), record(19)],
        upto: Mark {
            record: 31,
            withdrawal: 2,
        },
        ..Batch::default()
    };
    view.apply(owner, &removal).await.unwrap();
    // A replay cannot add a line. Neither counter can compensate for a
    // regression of the other, even when the combined mark sorts later.
    let extra = line(4, 60, "Uncommitted dispatch.");
    for (batch, record, withdrawal) in [
        (&next, 31, 2),
        (&next, 31, 0),
        (&initial, 1, 0),
        (&initial, 30, 2),
        (&initial, 30, 3),
        (&next, 32, 1),
    ] {
        let mut replay = batch.clone();
        replay.said.push((extra.clone(), vec![]));
        replay.upto = Mark { record, withdrawal };
        let result = view.apply(owner, &replay).await;
        if replay.upto == removal.upto {
            result.expect("equal mark");
        } else {
            assert_eq!(result.expect_err("regressing mark").0, STALE_MARK);
        }
        assert_eq!(view.mark(owner).await.unwrap(), removal.upto);
        assert!(
            view.lines(owner, &[extra.source.clone(), third.source.clone()], 0)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            view.verdicts(owner, &[2, 19]).await.unwrap(),
            change.verdicts
        );
        assert!(view.claims(owner, &[19]).await.unwrap().is_empty());
    }
    let remaining = view.versions(owner, 1).await.unwrap();
    assert_eq!(remaining, [old, middle]);
    search::scopes(view, owner, [first.source.clone(), second.source]).await;
    view.clear(owner).await.unwrap();
    search::empty(view, owner, &first.source).await;
    assert_eq!(view.mark(other).await.unwrap(), initial.upto);
    use crate::mind::ports::EmbeddingSpace::{Compatible, RebuildRequired};
    assert_eq!(
        view.bind_embedding(other, "unidentified", 2).await.unwrap(),
        RebuildRequired
    );
    assert_eq!(
        view.lines(other, std::slice::from_ref(&first.source), 0)
            .await
            .unwrap(),
        std::slice::from_ref(&first)
    );
    assert_eq!(view.claims(other, &[1, 2, 19]).await.unwrap(), [original]);
    let closed = line(2, 60, "The depot closed.");
    let end = Claim {
        text: closed.text.clone(),
        relation: None,
        about: vec!["depot".into()],
        ..depot(&closed, "Rome", 50)
    };
    let closure = Batch {
        said: vec![(closed, vec![0.8, 0.6])],
        claims: vec![(2, end, vec![1., 0.])],
        verdicts: vec![(7, replacement([1, 2], Why::Ended, (50, 60)))],
        upto: change.upto,
        ..Batch::default()
    };
    view.apply(other, &closure).await.unwrap();
    assert_eq!(view.verdicts(other, &[1]).await.unwrap(), closure.verdicts);
    assert!(view.verdicts(owner, &[1, 2]).await.unwrap().is_empty());
    for (cutoff, expected) in [(49, 1), (60, 2)] {
        let scope = Scope {
            known_by: Some(Moment(cutoff)),
            ..Scope::default()
        };
        let hits = view.by_words(other, "depot", scope, 10).await.unwrap();
        let claims = hits.into_iter().filter_map(|hit| match hit.item {
            Item::Claim(seq) => Some(seq),
            Item::Said(_) => None,
        });
        assert_eq!(claims.collect::<Vec<_>>(), [expected]);
    }
    view.clear(other).await.unwrap();
    let late = line(4, 80, "A late dispatch.");
    let refs = [late.source.clone()];
    let missing = Batch {
        claims: vec![(1, depot(&late, "Rome", 80), vec![])],
        upto: initial.upto,
        ..Batch::default()
    };
    for account in [owner, other] {
        view.apply(account, &missing).await.unwrap();
    }
    let vectors = [
        (Item::Claim(1), vec![1., 0.]),
        (Item::Said(late.source.clone()), vec![0., 1.]),
        (Item::Claim(2), vec![1., 0.]),
    ];
    let lines = std::slice::from_ref(&late);
    assert_eq!(
        view.bind_embedding(owner, "first", 2).await.unwrap(),
        Compatible
    );
    assert_eq!(
        view.bind_embedding(owner, "second", 2).await.unwrap(),
        RebuildRequired
    );
    assert_eq!(
        view.bind_embedding(owner, "first", 3).await.unwrap(),
        RebuildRequired
    );
    assert_eq!(
        view.bind_embedding(other, "second", 2).await.unwrap(),
        Compatible
    );
    assert_eq!(
        view.missing(other, None, 2).await.unwrap(),
        [Item::Claim(1)]
    );
    let query = |account| view.by_meaning(account, &[1., 0.], Scope::default(), 10);
    assert!(
        !view
            .supplement(owner, Mark::default(), lines, &vectors)
            .await
            .unwrap()
    );
    assert!(view.lines(owner, &refs, 0).await.unwrap().is_empty());
    assert!(query(owner).await.unwrap().is_empty());
    assert!(
        view.supplement(owner, missing.upto, lines, &vectors)
            .await
            .unwrap()
    );
    let hits = query(owner).await.unwrap();
    assert!(view.missing(owner, None, 2).await.unwrap().is_empty());
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].item, Item::Claim(1));
    assert_eq!(hits[1].item, Item::Said(late.source.clone()));
    let changed = line(4, 90, "Different words.");
    let retry = vectors.map(|(item, _)| (item, vec![-1., 0.]));
    assert!(
        view.supplement(owner, missing.upto, &[changed], &retry)
            .await
            .unwrap()
    );
    assert_eq!(view.lines(owner, &refs, 0).await.unwrap(), lines);
    assert_eq!(query(owner).await.unwrap(), hits);
    assert_eq!(view.mark(owner).await.unwrap(), missing.upto);
    assert!(query(other).await.unwrap().is_empty());
    assert!(view.lines(other, &refs, 0).await.unwrap().is_empty());
    assert!(
        view.supplement(other, missing.upto, lines, &[])
            .await
            .unwrap()
    );
    let mut page = view.missing(other, None, 1).await.unwrap();
    assert_eq!(page.len(), 1);
    let tail = view.missing(other, page.last(), 1).await.unwrap();
    assert_eq!(tail.len(), 1);
    assert!(
        view.missing(other, tail.last(), 1)
            .await
            .unwrap()
            .is_empty()
    );
    page.extend(tail);
    page.sort();
    assert_eq!(page, [Item::Claim(1), Item::Said(late.source.clone())]);
    let withdrawn = Batch {
        fallen: vec![late.source.clone(), first.source.clone()],
        upto: Mark {
            record: 1,
            withdrawal: 2,
        },
        ..Batch::default()
    };
    view.apply(owner, &withdrawn).await.unwrap();
    view.apply(other, &withdrawn).await.unwrap();
    assert!(view.missing(other, None, 2).await.unwrap().is_empty());
    assert!(
        !view
            .supplement(owner, missing.upto, &[third], &retry)
            .await
            .unwrap()
    );
    assert!(
        view.supplement(owner, withdrawn.upto, &[late, first], &retry)
            .await
            .unwrap()
    );
    assert!(
        view.lines(owner, &withdrawn.fallen, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        view.lines(owner, &[line(3, 50, "").source], 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(query(owner).await.unwrap().is_empty());
    assert_eq!(view.mark(owner).await.unwrap(), withdrawn.upto);
    for account in [owner, other] {
        view.clear(account).await.unwrap();
    }
    search::ranking(view, owner).await;
    view.clear(owner).await.unwrap();
    verdicts::check(view, owner).await;

    let source = line(30, 10, "amberorchid");
    let safe = line(31, 20, "silverfern");
    let survivor = depot(&safe, "silverfern", 20);
    let page = Claim {
        kind: Kind::Page,
        evidence: vec![],
        derived_from: vec![record(1)],
        ..depot(&source, "indigopage", 10)
    };
    let original = Batch {
        said: vec![(source.clone(), vec![1., 0.]), (safe.clone(), vec![0., 1.])],
        claims: vec![
            (1, depot(&source, "amberorchid", 10), vec![1., 0.]),
            (2, page.clone(), vec![1., 0.]),
            (3, survivor.clone(), vec![0., 1.]),
        ],
        verdicts: vec![(4, replacement([3, 2], Why::Corrected, (30, 30)))],
        upto: Mark {
            record: 4,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    // The seat may withdraw an ID without knowing its revision.
    let fall = Batch {
        fallen: vec![Ref {
            revision: 0,
            ..source.source.clone()
        }],
        upto: Mark {
            record: 4,
            withdrawal: 1,
        },
        ..Batch::default()
    };
    let mut revision = source.clone();
    revision.source.revision = 2;
    let late = Batch {
        said: vec![(revision.clone(), vec![1., 0.])],
        claims: vec![
            (5, page, vec![1., 0.]),
            (6, depot(&revision, "amberorchid", 10), vec![]),
        ],
        upto: Mark {
            record: 6,
            withdrawal: 1,
        },
        ..Batch::default()
    };
    for _ in 0..2 {
        view.clear(owner).await.unwrap();
        view.apply(owner, &original).await.unwrap();
        assert_eq!(view.verdicts(owner, &[3]).await.unwrap(), original.verdicts);
        for (delta, stale) in [(&fall, false), (&original, true), (&late, false)] {
            let result = view.apply(owner, delta).await;
            if stale {
                assert_eq!(result.unwrap_err().0, STALE_MARK);
            } else {
                result.unwrap();
            }
            assert!(
                view.supplement(
                    owner,
                    view.mark(owner).await.unwrap(),
                    std::slice::from_ref(&revision),
                    &[]
                )
                .await
                .unwrap()
            );
            assert!(
                view.lines(owner, std::slice::from_ref(&revision.source), 0)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(view.claims(owner, &[6]).await.unwrap().is_empty());
            assert!(
                view.lines(owner, std::slice::from_ref(&source.source), 1)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(
                view.verdicts(owner, &[1, 2, 3, 5])
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                view.claims(owner, &[1, 2, 3, 5]).await.unwrap(),
                [kept(3, survivor.clone())]
            );
            let history = Scope {
                replaced: true,
                ..Scope::default()
            };
            for word in ["amberorchid", "indigopage"] {
                assert!(
                    view.by_words(owner, word, history, 10)
                        .await
                        .unwrap()
                        .is_empty()
                );
                assert!(
                    view.by_links(owner, &[], &[word.into()], history, 10)
                        .await
                        .unwrap()
                        .is_empty()
                );
            }
            let mut items: Vec<_> = query(owner)
                .await
                .unwrap()
                .into_iter()
                .map(|h| h.item)
                .collect();
            items.sort();
            assert_eq!(items, [Item::Claim(3), Item::Said(safe.source.clone())]);
        }
    }
    view.clear(owner).await.unwrap();
}

async fn revised_sources(view: &dyn View, owner: &Owner) {
    view.clear(owner).await.unwrap();
    let old = line(1, 10, "The depot is in Rome.");
    let mut current = line(1, 10, "The depot is in Lima.");
    current.source.revision = 2;
    let safe = line(2, 20, "The depot closes at five.");
    let mut mixed = depot(&old, "Rome", 1);
    mixed.evidence.extend(depot(&safe, "five", 1).evidence);
    let mark = Mark::default();
    // An explicit record retirement can precede the first indexed quote.
    assert!(view.retire(owner, mark, &[record(9)]).await.unwrap());
    assert_eq!(view.retired_records(owner).await.unwrap(), [9]);
    assert!(view.has_retired(owner, &[record(9)]).await.unwrap());
    view.clear(owner).await.unwrap();
    // Persist the containing stretch even when extraction has not started.
    let first = Batch {
        said: vec![(old.clone(), vec![])],
        ..Batch::default()
    };
    let stretch = Ref {
        id: "journal".into(),
        revision: 1,
    };
    let journal = |talk: &Ref, line: &Ref| {
        let mut delta = crate::mind::ports::JournalDelta::default();
        delta.include(talk.clone(), std::slice::from_ref(line));
        delta
    };
    assert!(
        view.apply_journal(owner, &first, &journal(&stretch, &old.source))
            .await
            .unwrap()
    );
    assert_eq!(
        view.indexed_lines(owner).await.unwrap(),
        [(old.source.clone(), old.session.clone(), Some(stretch))]
    );
    // Upgrade an existing supplement without re-inserting its words.
    view.clear(owner).await.unwrap();
    assert!(
        view.supplement(owner, mark, std::slice::from_ref(&old), &[])
            .await
            .unwrap()
    );
    let talk = Ref {
        id: "journal".into(),
        revision: 1,
    };
    assert!(
        view.apply_journal(owner, &Batch::default(), &journal(&talk, &old.source))
            .await
            .unwrap()
    );
    assert_eq!(
        view.indexed_lines(owner).await.unwrap(),
        [(old.source.clone(), old.session.clone(), Some(talk))]
    );
    assert!(
        !view
            .has_retired(owner, std::slice::from_ref(&old.source))
            .await
            .unwrap()
    );
    assert!(
        view.retire(owner, mark, std::slice::from_ref(&old.source))
            .await
            .unwrap()
    );
    assert!(
        view.has_retired(owner, std::slice::from_ref(&old.source))
            .await
            .unwrap()
    );
    assert!(
        !view
            .has_retired(owner, std::slice::from_ref(&current.source))
            .await
            .unwrap()
    );
    // Both writers saw the empty mark before extraction. The new stretch
    // replaces a line by a different ID. Check both commit orders.
    let mut replacement = current.clone();
    replacement.source.id = "new-id".into();
    let next = Batch {
        said: vec![(replacement.clone(), vec![])],
        ..Batch::default()
    };
    let earlier = Ref {
        id: "journal".into(),
        revision: 1,
    };
    let later = Ref {
        id: "journal".into(),
        revision: 2,
    };
    for old_first in [false, true] {
        view.clear(owner).await.unwrap();
        if old_first {
            assert!(
                view.apply_journal(owner, &first, &journal(&earlier, &old.source))
                    .await
                    .unwrap()
            );
        }
        assert!(
            view.apply_journal(owner, &next, &journal(&later, &replacement.source))
                .await
                .unwrap()
        );
        if !old_first {
            assert!(
                view.apply_journal(owner, &first, &journal(&earlier, &old.source))
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            view.indexed_lines(owner).await.unwrap(),
            [(
                replacement.source.clone(),
                replacement.session.clone(),
                Some(later.clone())
            )]
        );
        assert!(
            view.by_words(owner, "Rome", Scope::default(), 10)
                .await
                .unwrap()
                .is_empty()
        );
    }
    // A newer empty stretch must fence earlier writers by itself.
    for old_first in [false, true] {
        view.clear(owner).await.unwrap();
        if old_first {
            assert!(
                view.apply_journal(owner, &first, &journal(&earlier, &old.source))
                    .await
                    .unwrap()
            );
        }
        let mut empty = crate::mind::ports::JournalDelta::default();
        empty.include(later.clone(), &[]);
        for _ in 0..2 {
            assert!(
                view.apply_journal(owner, &Batch::default(), &empty)
                    .await
                    .unwrap()
            );
        }
        assert!(
            view.apply_journal(owner, &first, &journal(&earlier, &old.source))
                .await
                .is_err()
        );
        assert!(view.indexed_lines(owner).await.unwrap().is_empty());
        assert!(
            view.by_words(owner, "Rome", Scope::default(), 10)
                .await
                .unwrap()
                .is_empty()
        );
        let newest = Ref {
            id: later.id.clone(),
            revision: 3,
        };
        assert!(
            view.apply_journal(owner, &next, &journal(&newest, &replacement.source))
                .await
                .unwrap()
        );
        assert_eq!(
            view.lines(owner, std::slice::from_ref(&replacement.source), 0)
                .await
                .unwrap(),
            [replacement.clone()]
        );
    }
    // A slow follower can race a newer supplement without moving the seat mark.
    for (first, second) in [(&current, &old), (&old, &current)] {
        view.clear(owner).await.unwrap();
        for item in [first, second] {
            assert!(
                view.supplement(owner, mark, std::slice::from_ref(item), &[])
                    .await
                    .unwrap()
            );
        }
        assert_eq!(
            view.indexed_lines(owner).await.unwrap(),
            [(current.source.clone(), current.session.clone(), None)]
        );
        let batch = Batch {
            said: vec![(old.clone(), vec![]), (safe.clone(), vec![])],
            claims: vec![
                (1, mixed.clone(), vec![]),
                (2, depot(&current, "Lima", 1), vec![]),
            ],
            upto: Mark {
                record: 2,
                withdrawal: 0,
            },
            ..Batch::default()
        };
        view.apply(owner, &batch).await.unwrap();
        assert_eq!(
            view.claims(owner, &[1, 2]).await.unwrap(),
            [kept(2, depot(&current, "Lima", 1))]
        );
    }
    view.clear(owner).await.unwrap();
}
