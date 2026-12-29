// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::recall::{Evidence, Query, Ranked, Ranking, Roots, roots};
use psyche_outlets::past::Of;

fn source(n: u64) -> Ref {
    line(n, 1, "").source
}

fn expected(all: &[u64], ends: &[u64]) -> Roots {
    Roots {
        sources: all.iter().copied().map(source).collect(),
        roots: ends.iter().copied().map(source).collect(),
        unknown: ends.len(),
    }
}

fn cited(lines: &[u64], parents: &[u64]) -> Claim {
    let mut c = depot(&line(1, 1, "x"), "Bay", 1);
    c.evidence = lines
        .iter()
        .map(|&n| Quote {
            line: source(n),
            start: 0,
            end: 1,
        })
        .collect();
    c.derived_from = parents.iter().copied().map(record).collect();
    c
}

pub(super) async fn check(v: &dyn View, o: &Owner, other: &Owner) {
    for owner in [o, other] {
        v.clear(owner).await.unwrap();
    }
    let copy = |n| Some(Of::Copy((&source(n)).into()));
    let relay = |n| Some(Of::Relay((&source(n)).into()));
    let lines: Vec<_> = (1..=9)
        .zip([
            None,
            copy(1),
            copy(1),
            copy(2),
            relay(4),
            None,
            copy(8),
            relay(7),
            relay(0),
        ])
        .map(|(n, of)| Said {
            of,
            ..line(n, 1, "x")
        })
        .collect();
    let batch = Batch {
        said: lines.iter().cloned().map(|l| (l, vec![])).collect(),
        claims: vec![
            (1, cited(&[5], &[]), vec![]),
            (2, cited(&[3], &[]), vec![]),
            (3, cited(&[], &[1, 2]), vec![]),
            (4, cited(&[], &[1, 3]), vec![]),
            (5, cited(&[6], &[4]), vec![]),
            (6, cited(&[8, 7], &[]), vec![]),
            (7, cited(&[9], &[]), vec![]),
            (8, cited(&[1], &[]), vec![]),
        ],
        upto: Mark {
            record: 8,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    v.apply(o, &batch).await.unwrap();
    v.apply(
        other,
        &Batch {
            said: vec![(line(5, 1, "x"), vec![])],
            claims: vec![(1, cited(&[5], &[]), vec![])],
            upto: batch.upto,
            ..Batch::default()
        },
    )
    .await
    .unwrap();
    let ids: Vec<_> = (1..=9).map(source).collect();
    assert_eq!(v.lines(o, &ids, 0).await.unwrap(), lines);
    assert_eq!(roots(v, o, 1).await.unwrap(), expected(&[1, 2, 4, 5], &[1]));
    assert_eq!(
        roots(v, o, 4).await.unwrap(),
        expected(&[1, 2, 3, 4, 5], &[1])
    );
    assert_eq!(
        roots(v, o, 5).await.unwrap(),
        expected(&[1, 2, 3, 4, 5, 6], &[1, 6])
    );
    assert_eq!(roots(v, o, 6).await.unwrap(), expected(&[7, 8], &[7]));
    assert_eq!(roots(v, o, 7).await.unwrap(), expected(&[0, 9], &[0]));
    assert_eq!(roots(v, other, 1).await.unwrap(), expected(&[5], &[5]));
    assert_eq!(roots(v, other, 4).await.unwrap(), Roots::default());
    let ranking = Ranking {
        hits: vec![Ranked {
            item: Item::Claim(4),
            ranks: Default::default(),
            score: 1.,
            inside: false,
            judged: None,
            advice: None,
            audit: None,
        }],
        ..Ranking::default()
    };
    let q = Query::new(o, "Bay", Moment(10));
    let evidence = Evidence::load(v, &q, &ranking).await.unwrap();
    assert_eq!(evidence.roots[&4], [source(1)]);
    v.apply(
        o,
        &Batch {
            fallen: vec![source(1)],
            upto: Mark {
                record: 8,
                withdrawal: 1,
            },
            ..Batch::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(roots(v, o, 8).await.unwrap(), Roots::default());
    assert_eq!(
        roots(v, o, 4).await.unwrap(),
        expected(&[1, 2, 3, 4, 5], &[1])
    );
    assert_eq!(v.lines(o, &ids, 0).await.unwrap(), lines[1..]);
    let evidence = Evidence::load(v, &q, &ranking).await.unwrap();
    assert_eq!(evidence.roots[&4], [source(1)]);
    assert!(!evidence.lines.contains_key(&source(1)));
}
