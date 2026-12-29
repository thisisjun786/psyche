// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    ports::{Impact, Inspection, Walk},
    recall::trace,
};
mod fiction;
mod shared_names;

fn edge(id: u64, a: &str, b: &str) -> Claim {
    let mut c = depot(&line(id, 1, "x"), b, 0);
    c.relation.as_mut().unwrap().subject = a.into();
    c
}

pub(super) async fn redrawn(v: &dyn View, o: &Owner) {
    v.clear(o).await.unwrap();
    let claims = [
        (1, "East"),
        (2, "South"),
        (3, "West"),
        (6, "North"),
        (8, "Harbor"),
        (40, "North"),
    ]
    .into_iter()
    .map(|(id, name)| (id, edge(id, "office", name), vec![]))
    .collect();
    let pair = |peer, standing| Verdict {
        earlier: record(40),
        later: record(peer),
        standing,
        boundary: None,
        learned_at: Moment(5),
    };
    let batch = Batch {
        claims,
        verdicts: vec![
            (41, replacement([40, 3], Why::Changed, (10, 12))),
            (42, replacement([3, 8], Why::Changed, (20, 22))),
            (43, replacement([40, 2], Why::Changed, (10, 15))),
            (44, pair(1, Standing::Undecided)),
            (45, pair(6, Standing::Repeats)),
        ],
        upto: Mark {
            record: 45,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    v.apply(o, &batch).await.unwrap();
    let rows = v.versions(o, 3).await.unwrap();
    assert_eq!(
        rows.iter()
            .map(|k| (k.seq, k.replaced_by))
            .collect::<Vec<_>>(),
        [(40, Some(2)), (2, None), (3, Some(8)), (8, None)]
    );
    assert_eq!(rows[0].undecided, [1]);
    assert_eq!(rows[0].repeats, [6]);
    // Record 40 has two successors. Each keeps it as a predecessor.
    for (seq, expected) in [(8, vec![40, 3, 8]), (2, vec![40, 2]), (40, vec![40])] {
        let found = trace(v, o, seq).await.unwrap();
        let versions: Vec<_> = found.versions.iter().map(|k| k.seq).collect();
        assert_eq!(versions, expected);
    }
    let peers = v.claims(o, &[6, 1]).await.unwrap();
    assert_eq!(peers[0].repeats, [40]);
    assert_eq!(peers[1].undecided, [40]);
    let before = Inspection {
        fiction: false,
        minimum: batch.upto,
        known_by: Some(Moment(11)),
        limit: 20,
    };
    let after = Inspection {
        known_by: Some(Moment(12)),
        ..before
    };
    assert_eq!(v.shared(o, &[40], before).await.unwrap().len(), 6);
    assert!(v.shared(o, &[40], after).await.unwrap().is_empty());
    assert!(
        v.overlaps(o, &["location"], before)
            .await
            .unwrap()
            .contains(&(1, 40))
    );
    assert!(
        !v.overlaps(o, &["location"], after)
            .await
            .unwrap()
            .contains(&(1, 40))
    );
    assert_eq!(
        v.walk(
            o,
            Walk::Inside("West", "location"),
            Moment(19),
            1,
            Inspection {
                known_by: None,
                ..after
            }
        )
        .await
        .unwrap(),
        [("office".into(), 1)]
    );
    assert_eq!(
        v.preview(o, &line(40, 1, "").source, after)
            .await
            .unwrap()
            .fall,
        [40]
    );
}

pub(super) async fn check(v: &dyn View, o: &Owner, other: &Owner) {
    fiction::check(v, o).await;
    shared_names::check(v, o, other).await;
    for owner in [o, other] {
        v.clear(owner).await.unwrap();
    }
    let mut both = edge(4, "D", "E");
    both.evidence.extend(edge(2, "B", "C").evidence);
    let mut child = edge(5, "E", "F");
    child.evidence.clear();
    child.derived_from = vec![record(4)];
    let mut last = edge(6, "F", "G");
    last.derived_from = vec![record(2)];
    last.evidence.clear();
    let mut wrong = edge(7, "Z", "C");
    wrong.relation.as_mut().unwrap().predicate = "beside".into();
    let batch = Batch {
        upto: Mark {
            record: 7,
            withdrawal: 0,
        },
        claims: vec![
            (1, edge(1, "A", "B"), vec![]),
            (2, edge(2, "B", "C"), vec![]),
            (3, edge(3, "C", "A"), vec![]),
            (4, both, vec![]),
            (5, child, vec![]),
            (6, last, vec![]),
            (7, wrong, vec![]),
        ],
        ..Batch::default()
    };
    v.apply(o, &batch).await.unwrap();
    let mut read = Inspection {
        fiction: false,
        minimum: batch.upto,
        known_by: None,
        limit: 50,
    };
    let near = Walk::Near("A");
    assert!(v.walk(other, near, Moment(2), 3, read).await.is_err());
    assert_eq!(
        v.walk(o, near, Moment(2), 2, read).await.unwrap(),
        [("B".into(), 1), ("C".into(), 1), ("Z".into(), 2)]
    );
    assert_eq!(
        v.walk(o, near, Moment(2), 2, Inspection { limit: 1, ..read })
            .await
            .unwrap(),
        [("B".into(), 1)]
    );
    assert_eq!(
        v.walk(o, Walk::Path("B", "B"), Moment(2), 0, read)
            .await
            .unwrap(),
        [("B".into(), 0)]
    );
    let path = Walk::Path("Z", "B");
    assert!(
        v.walk(o, path, Moment(2), 1, read)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        v.walk(o, path, Moment(2), 5, read).await.unwrap(),
        [("B".into(), 2)]
    );
    let inside = Walk::Inside("C", "location");
    assert_eq!(
        v.walk(o, inside, Moment(2), 8, read).await.unwrap(),
        [("A".into(), 2), ("B".into(), 1), ("C".into(), 3)]
    );
    let source = line(2, 1, "x").source;
    assert_eq!(
        v.preview(o, &source, read).await.unwrap(),
        Impact {
            fall: vec![2, 4, 5, 6],
            redraw: vec![4, 5]
        }
    );
    assert!(
        v.preview(o, &source, Inspection { limit: 2, ..read })
            .await
            .is_err()
    );
    assert_eq!(v.mark(o).await.unwrap(), batch.upto);
    assert_eq!(v.claims(o, &[2, 4, 5, 6]).await.unwrap().len(), 4);
    assert_eq!(
        v.shared(o, &[1, 2, 1], read).await.unwrap(),
        [(1, 2), (2, 2), (3, 2), (7, 1)]
    );
    v.apply(other, &batch).await.unwrap();
    let delta = Batch {
        fallen: vec![source, record(4)],
        upto: Mark {
            record: 7,
            withdrawal: 1,
        },
        ..Batch::default()
    };
    v.apply(o, &delta).await.unwrap();
    read.minimum = delta.upto;
    assert!(
        v.walk(o, inside, Moment(2), 8, read)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        v.walk(o, path, Moment(2), 5, read).await.unwrap(),
        [("B".into(), 3)]
    );
    assert!(v.shared(o, &[2], read).await.unwrap().is_empty());
    assert!(
        v.preview(other, &line(2, 1, "").source, read)
            .await
            .is_err()
    );
    let prior = Batch {
        fallen: vec![line(4, 1, "").source],
        upto: delta.upto,
        ..Batch::default()
    };
    v.apply(other, &prior).await.unwrap();
    assert_eq!(
        v.preview(other, &line(2, 1, "").source, read)
            .await
            .unwrap(),
        Impact {
            fall: vec![2, 4, 5, 6],
            redraw: vec![]
        }
    );
    assert_eq!(
        v.preview(o, &line(2, 1, "").source, read).await.unwrap(),
        Impact::default()
    );
    v.clear(o).await.unwrap();
    comparisons(v, o).await;
}

async fn comparisons(v: &dyn View, o: &Owner) {
    let mut old = edge(1, "X", "Y");
    old.held.from = None;
    let mut new = edge(2, "X", "Z");
    new.held.from = Some(Moment(4));
    let mut first = old.clone();
    first.kind = Kind::Reading;
    let mut second = new.clone();
    second.kind = Kind::Reading;
    second.holder = "Bea".into();
    let mut adjacent = edge(5, "X", "W");
    adjacent.held.to = Some(Moment(4));
    adjacent.held.from = Some(Moment(3));
    let b = Batch {
        claims: vec![
            (1, old, vec![]),
            (2, new, vec![]),
            (3, first, vec![]),
            (4, second, vec![]),
            (5, adjacent, vec![]),
        ],
        verdicts: vec![
            (6, replacement([1, 2], Why::Changed, (4, 8))),
            (7, replacement([5, 2], Why::Corrected, (4, 9))),
        ],
        upto: Mark {
            record: 7,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    v.apply(o, &b).await.unwrap();
    let now = Inspection {
        fiction: false,
        minimum: b.upto,
        known_by: None,
        limit: 20,
    };
    let before = Inspection {
        known_by: Some(Moment(7)),
        ..now
    };
    assert_eq!(
        v.differences(o, "X", now).await.unwrap(),
        [("Ada".into(), "Bea".into(), "location".into())]
    );
    assert!(v.overlaps(o, &["beside"], before).await.unwrap().is_empty());
    assert_eq!(
        v.overlaps(o, &["location"], before).await.unwrap(),
        [(1, 2), (1, 5)]
    );
    assert!(v.overlaps(o, &["location"], now).await.unwrap().is_empty());
    assert!(v.claims(o, &[1]).await.unwrap()[0].undecided.is_empty());
    let inside = Walk::Inside("Y", "location");
    assert_eq!(
        v.walk(o, inside, Moment(-1), 4, now).await.unwrap(),
        [("X".into(), 1)]
    );
    assert!(
        v.walk(o, inside, Moment(4), 4, now)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        v.walk(o, inside, Moment(4), 4, before).await.unwrap(),
        [("X".into(), 1)]
    );
    assert!(
        v.walk(o, Walk::Inside("W", "location"), Moment(3), 4, now)
            .await
            .unwrap()
            .is_empty()
    );
    let reread = Claim {
        kind: Kind::Reading,
        holder: "Bea".into(),
        replaces: Some(Replaces {
            claim: record(4),
            why: Why::Reread,
        }),
        learned_at: Moment(12),
        ..edge(8, "X", "Y")
    };
    let later = Batch {
        claims: vec![(8, reread, vec![])],
        upto: Mark {
            record: 8,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    v.apply(o, &later).await.unwrap();
    assert!(v.differences(o, "X", now).await.unwrap().is_empty());
    assert_eq!(
        v.differences(o, "X", before).await.unwrap(),
        [("Ada".into(), "Bea".into(), "location".into())]
    );
    // Readings are eligible for the explicit comparison above, never as shared seeds.
    assert!(v.shared(o, &[4], before).await.unwrap().is_empty());
    assert_eq!(
        v.shared(o, &[1], before).await.unwrap(),
        [(1, 1), (2, 1), (5, 1)]
    );
    assert!(v.shared(o, &[4], now).await.unwrap().is_empty());
}
