// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

pub(super) async fn check(view: &dyn View, owner: &Owner) {
    known_by(view, owner).await;
    undated(view, owner).await;
    for standing in [
        Standing::Replaces(Why::Changed),
        Standing::Undecided,
        Standing::Repeats,
        Standing::Together,
    ] {
        let first = line(1, 10, "The depot is in Rome.");
        let city = if standing == Standing::Repeats {
            "Rome"
        } else {
            "Lima"
        };
        let second = line(2, 40, &format!("The depot is in {city}."));
        let earlier = kept(11, depot(&first, "Rome", 5));
        let later = kept(37, depot(&second, city, 30));
        let claims = Batch {
            said: vec![(first, vec![1., 0.]), (second, vec![0., 1.])],
            claims: vec![
                (11, earlier.claim.clone(), vec![1., 0.]),
                (37, later.claim.clone(), vec![0., 1.]),
            ],
            upto: Mark {
                record: 37,
                withdrawal: 0,
            },
            ..Batch::default()
        };
        let mut left = earlier.clone();
        let mut right = later.clone();
        let mut verdict = Verdict {
            earlier: record(11),
            later: record(37),
            standing,
            boundary: None,
            learned_at: Moment(50),
        };
        match standing {
            Standing::Replaces(_) => {
                left.replaced_by = Some(37);
                verdict.boundary = Some(Moment(20));
            }
            Standing::Undecided => {
                left.undecided.push(37);
                right.undecided.push(11);
            }
            Standing::Repeats => {
                left.repeats.push(37);
                right.repeats.push(11);
            }
            Standing::Together => {}
        }
        let judged = Batch {
            verdicts: vec![(83, verdict)],
            upto: Mark {
                record: 83,
                withdrawal: 0,
            },
            ..Batch::default()
        };
        for withdrawn in [11, 37, 83] {
            view.apply(owner, &claims).await.unwrap();
            assert_eq!(pair(view, owner).await, [earlier.clone(), later.clone()]);
            view.apply(owner, &judged).await.unwrap();
            assert_eq!(view.mark(owner).await.unwrap(), judged.upto);
            assert_eq!(
                view.verdicts(owner, &[37, 11]).await.unwrap(),
                judged.verdicts
            );
            assert_eq!(
                pair(view, owner).await,
                [left.clone(), right.clone()],
                "{standing:?}"
            );
            let active = if left.replaced_by.is_some() {
                vec![37]
            } else {
                vec![11, 37]
            };
            assert_eq!(visible(view, owner, Scope::default()).await, active);
            let gap = Scope {
                within: Some(Span {
                    from: Some(Moment(20)),
                    to: Some(Moment(30)),
                }),
                replaced: true,
                ..Scope::default()
            };
            if left.replaced_by.is_some() {
                assert!(visible(view, owner, gap).await.is_empty());
            }
            // As stated, neither the replacement nor its end applies.
            for replaced in [false, true] {
                let stated = |scope| Scope {
                    replaced,
                    stated: true,
                    ..scope
                };
                assert_eq!(visible(view, owner, stated(gap)).await, [11]);
                let all = stated(Scope::default());
                assert_eq!(visible(view, owner, all).await, [11, 37]);
                let edition = Scope {
                    edition: Some(crate::mind::ports::Edition::Latest),
                    ..all
                };
                assert_eq!(visible(view, owner, edition).await, [11, 37]);
            }
            let removal = Batch {
                fallen: vec![record(withdrawn)],
                upto: Mark {
                    record: 83,
                    withdrawal: 1,
                },
                ..Batch::default()
            };
            view.apply(owner, &removal).await.unwrap();
            assert!(
                view.verdicts(owner, &[11, 37]).await.unwrap().is_empty(),
                "{standing:?}, withdrew {withdrawn}"
            );
            let survivors: Vec<_> = [earlier.clone(), later.clone()]
                .into_iter()
                .filter(|k| k.seq != withdrawn)
                .collect();
            assert_eq!(
                pair(view, owner).await,
                survivors,
                "{standing:?}, withdrew {withdrawn}"
            );
            assert_eq!(
                visible(view, owner, Scope::default()).await,
                survivors.iter().map(|k| k.seq).collect::<Vec<_>>()
            );
            if withdrawn != 11 {
                assert_eq!(visible(view, owner, gap).await, [11]);
            }
            view.clear(owner).await.unwrap();
        }
    }
    for kind in [Kind::Reading, Kind::Page] {
        let first = line(1, 10, "The depot is in Rome.");
        let second = line(2, 30, "The depot is in Lima.");
        let old = Claim {
            kind,
            holder: owner.agent().into(),
            ..depot(&first, "Rome", 5)
        };
        let new = Claim {
            kind,
            holder: owner.agent().into(),
            replaces: Some(Replaces {
                claim: record(11),
                why: Why::Reread,
            }),
            ..depot(&second, "Lima", 20)
        };
        let batch = Batch {
            said: vec![(first, vec![1., 0.]), (second, vec![0., 1.])],
            claims: vec![
                (11, old.clone(), vec![1., 0.]),
                (37, new.clone(), vec![0., 1.]),
            ],
            upto: Mark {
                record: 37,
                withdrawal: 0,
            },
            ..Batch::default()
        };
        view.apply(owner, &batch).await.unwrap();
        assert!(view.verdicts(owner, &[11, 37]).await.unwrap().is_empty());
        assert_eq!(
            view.versions(owner, 37).await.unwrap(),
            [
                Kept {
                    replaced_by: Some(37),
                    ..kept(11, old)
                },
                kept(37, new)
            ]
        );
        assert_eq!(visible(view, owner, Scope::default()).await, [37]);
        view.clear(owner).await.unwrap();
    }
}

/// The end of an undated claim opens the time before it.
async fn undated(view: &dyn View, owner: &Owner) {
    let first = line(1, 10, "The depot is in Rome.");
    let second = line(2, 30, "The depot is in Lima.");
    let mut old = depot(&first, "Rome", 5);
    old.held = Span::default();
    let mut new = depot(&second, "Lima", 30);
    new.held = Span::default();
    let batch = Batch {
        said: vec![(first, vec![1., 0.]), (second, vec![0., 1.])],
        claims: vec![(11, old, vec![1., 0.]), (37, new, vec![0., 1.])],
        verdicts: vec![(83, replacement([11, 37], Why::Changed, (20, 50)))],
        upto: Mark {
            record: 83,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    view.apply(owner, &batch).await.unwrap();
    for stated in [false, true] {
        let gap = Scope {
            within: Some(Span {
                from: Some(Moment(14)),
                to: Some(Moment(16)),
            }),
            replaced: true,
            stated,
            ..Scope::default()
        };
        assert_eq!(visible(view, owner, gap).await, [11], "stated: {stated}");
    }
    view.clear(owner).await.unwrap();
}

async fn known_by(view: &dyn View, owner: &Owner) {
    // Each of the three records is the last to become known in one case.
    for (old_at, new_at, judged_at, before, in_gap) in [
        (10, 40, 50, &[11, 37][..], &[11][..]),
        (10, 50, 40, &[11], &[11]),
        (50, 40, 45, &[37], &[]),
    ] {
        let first = line(1, 10, "The depot is in Rome.");
        let second = line(2, 30, "The depot is in Lima.");
        let mut old = depot(&first, "Rome", 5);
        let mut new = depot(&second, "Lima", 30);
        old.learned_at = Moment(old_at);
        new.learned_at = Moment(new_at);
        let batch = Batch {
            said: vec![(first, vec![1., 0.]), (second, vec![0., 1.])],
            claims: vec![(11, old, vec![1., 0.]), (37, new, vec![0., 1.])],
            verdicts: vec![(83, replacement([11, 37], Why::Changed, (20, judged_at)))],
            upto: Mark {
                record: 83,
                withdrawal: 0,
            },
            ..Batch::default()
        };
        view.apply(owner, &batch).await.unwrap();
        for (cutoff, active, known, gap) in
            [(49, before, before, in_gap), (50, &[37], &[11, 37], &[])]
        {
            let scope = Scope {
                known_by: Some(Moment(cutoff)),
                ..Scope::default()
            };
            assert_eq!(
                visible(view, owner, scope).await,
                active,
                "{old_at}/{new_at}/{judged_at} at {cutoff}"
            );
            // Even with replaced claims included, only a known verdict can end the old span.
            let history = Scope {
                replaced: true,
                ..scope
            };
            assert_eq!(visible(view, owner, history).await, known);
            let window = Scope {
                within: Some(Span {
                    from: Some(Moment(20)),
                    to: Some(Moment(30)),
                }),
                ..history
            };
            assert_eq!(
                visible(view, owner, window).await,
                gap,
                "{old_at}/{new_at}/{judged_at} at {cutoff}"
            );
        }
        view.clear(owner).await.unwrap();
    }
}

async fn pair(view: &dyn View, owner: &Owner) -> Vec<Kept> {
    let mut claims = view.claims(owner, &[37, 83, 11]).await.unwrap();
    claims.sort_by_key(|k| k.seq);
    claims
}

async fn visible(view: &dyn View, owner: &Owner, scope: Scope) -> Vec<u64> {
    let mut seqs: Vec<_> = view
        .by_words(owner, "depot", scope, 10)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|hit| match hit.item {
            Item::Claim(seq) => Some(seq),
            Item::Said(_) => None,
        })
        .collect();
    seqs.sort_unstable();
    seqs
}
