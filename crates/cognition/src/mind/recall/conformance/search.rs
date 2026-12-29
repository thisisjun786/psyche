// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use Item::{Claim as Fact, Said as Line};

fn interval(from: i64, to: i64) -> Span {
    Span {
        from: Some(Moment(from)),
        to: Some(Moment(to)),
    }
}

struct Queries<'a> {
    view: &'a dyn View,
    owner: &'a Owner,
}

impl Queries<'_> {
    async fn paths(&self, scope: Scope, limit: usize) -> [Vec<Item>; 4] {
        let Self { view, owner } = *self;
        let hits = [
            view.by_meaning(owner, &[1., 0.], scope, limit)
                .await
                .unwrap(),
            view.by_words(owner, "depot", scope, limit).await.unwrap(),
            view.by_time(owner, interval(30, 31), scope, limit)
                .await
                .unwrap(),
            view.by_links(owner, &[], &["depot".into()], scope, limit)
                .await
                .unwrap(),
        ];
        hits.map(|answer| {
            assert!(answer.len() <= limit, "limit {limit}: {answer:?}");
            assert!(answer.iter().all(|h| h.score.is_finite()));
            assert!(
                answer.windows(2).all(|pair| pair[0].score >= pair[1].score),
                "expected best first: {answer:?}"
            );
            answer.into_iter().map(|hit| hit.item).collect()
        })
    }

    async fn visible(&self, scope: Scope, expected: &[Item]) {
        for (path, mut items) in self.paths(scope, 16).await.into_iter().enumerate() {
            // Links promise claims. A backend may also return their lines.
            assert!(
                items.iter().all(|item| expected.contains(item)),
                "unexpected hit on path {path} in {scope:?}: {items:?}"
            );
            let mut required = expected.to_vec();
            if path == 3 {
                items.retain(|i| matches!(i, Fact(_)));
                required.retain(|i| matches!(i, Fact(_)));
            }
            items.sort();
            required.sort();
            assert_eq!(items, required, "path {path} in {scope:?}");
        }
    }
}

pub(super) async fn empty(view: &dyn View, owner: &Owner, source: &Ref) {
    assert_eq!(view.mark(owner).await.unwrap(), Mark::default());
    assert!(view.claims(owner, &[1, 2, 19]).await.unwrap().is_empty());
    assert!(view.verdicts(owner, &[1, 2, 19]).await.unwrap().is_empty());
    assert!(view.versions(owner, 1).await.unwrap().is_empty());
    assert!(
        view.lines(owner, std::slice::from_ref(source), 1)
            .await
            .unwrap()
            .is_empty()
    );
    Queries { view, owner }
        .visible(
            Scope {
                replaced: true,
                ..Scope::default()
            },
            &[],
        )
        .await;
}

pub(super) async fn scopes(view: &dyn View, owner: &Owner, [first, second]: [Ref; 2]) {
    let q = Queries { view, owner };
    let now = Scope::default();
    let history = Scope {
        replaced: true,
        ..now
    };
    let a = Line(first);
    let b = Line(second);
    q.visible(now, &[Fact(2), a.clone(), b.clone()]).await;
    q.visible(history, &[Fact(1), Fact(2), a.clone(), b.clone()])
        .await;
    // The move held from 20, was said at 30, judged at 35 and learned at 40.
    q.visible(
        Scope {
            known_by: Some(Moment(29)),
            ..now
        },
        &[Fact(1), a.clone()],
    )
    .await;
    for cutoff in [30, 35, 39] {
        q.visible(
            Scope {
                known_by: Some(Moment(cutoff)),
                ..now
            },
            &[Fact(1), a.clone(), b.clone()],
        )
        .await;
    }
    q.visible(
        Scope {
            known_by: Some(Moment(40)),
            ..now
        },
        &[Fact(2), a.clone(), b.clone()],
    )
    .await;
    q.visible(
        Scope {
            within: Some(interval(10, 20)),
            ..history
        },
        &[Fact(1), a],
    )
    .await;
    q.visible(
        Scope {
            within: Some(interval(20, 30)),
            ..now
        },
        &[Fact(2)],
    )
    .await;
    q.visible(
        Scope {
            within: Some(interval(30, 31)),
            ..now
        },
        &[Fact(2), b],
    )
    .await;
    q.visible(
        Scope {
            known_by: Some(Moment(29)),
            within: Some(interval(-11, -9)),
            ..now
        },
        &[Fact(1)],
    )
    .await;
}

pub(super) async fn ranking(view: &dyn View, owner: &Owner) {
    let a = line(1, 10, "The depot is in Rome.");
    let b = line(2, 30, "Depot inventory");
    let c = line(3, 50, "The depot is in Lima.");
    let d = line(4, 60, "Dispatch closed");
    let mut separate = line(5, 70, "Unrelated");
    separate.session = "elsewhere".into();
    separate.place = 2;
    let rome = depot(&a, "Rome", 5);
    let lima = depot(&c, "Lima", 35);
    let batch = Batch {
        said: vec![
            (a.clone(), vec![0.6, 0.8]),
            (b.clone(), vec![0., 1.]),
            (c.clone(), vec![0.6, 0.8]),
            (d.clone(), vec![0.6, 0.8]),
            (separate, vec![0.6, 0.8]),
        ],
        claims: vec![
            (1, rome.clone(), vec![0.8, 0.6]),
            (2, lima.clone(), vec![1., 0.]),
        ],
        upto: Mark {
            record: 2,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    view.apply(owner, &batch).await.unwrap();
    let mut claims = view.claims(owner, &[2, 1, 99]).await.unwrap();
    claims.sort_by_key(|k| k.seq);
    assert_eq!(claims, [kept(1, rome), kept(2, lima)]);
    let now = Scope::default();
    let q = Queries { view, owner };
    assert!(q.paths(now, 0).await.iter().all(Vec::is_empty));
    let [meaning, words, time, links] = q.paths(now, 1).await;
    assert_eq!(meaning, [Fact(2)]);
    assert_eq!(words.len(), 1);
    assert_eq!(links.len(), 1);
    // An open claim may also cover 30. Before the first claim there is
    // only one nearest interval.
    assert_eq!(time.len(), 1);
    let nearest = view.by_time(owner, interval(-5, 0), now, 1).await.unwrap();
    assert_eq!(
        nearest.into_iter().map(|h| h.item).collect::<Vec<_>>(),
        [Fact(1)]
    );
    let raw = view.by_meaning(owner, &[0., 1.], now, 1).await.unwrap();
    assert_eq!(
        raw.into_iter().map(|h| h.item).collect::<Vec<_>>(),
        [Line(b.source.clone())]
    );
    let [_, words, _, links] = q.paths(now, 16).await;
    assert!(words.contains(&Line(b.source.clone())));
    for item in [Fact(1), Fact(2)] {
        assert!(words.contains(&item) && links.contains(&item));
    }
    for (seed, target) in [(Line(a.source.clone()), Fact(1)), (Fact(1), Fact(2))] {
        let linked = view.by_links(owner, &[seed], &[], now, 16).await.unwrap();
        assert!(
            linked.iter().any(|h| h.item == target),
            "missing {target:?} in {linked:?}"
        );
    }
    let centers = [c.source.clone(), b.source.clone(), b.source.clone()];
    assert_eq!(view.lines(owner, &centers, 1).await.unwrap(), [a, b, c, d]);
}
