// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

pub(super) async fn check(v: &dyn View, o: &Owner) {
    v.clear(o).await.unwrap();
    let mut b = Batch::default();
    // A to C needs a real edge followed by an invented one.
    for (id, a, z, fiction) in [
        (1, "A", "B", false),
        (2, "B", "C", true),
        (3, "D", "B", true),
        (4, "B", "E", false),
        (5, "site", "North", false),
        (6, "site", "South", false),
        (7, "site", "East", true),
        (8, "site", "West", true),
    ] {
        let mut c = edge(id, a, z);
        c.fiction = fiction;
        if id == 3 {
            c.evidence = edge(1, "A", "B").evidence;
        }
        b.claims.push((id, c, vec![]));
    }
    for (id, holder) in [(9, "Ada"), (10, "Bea"), (11, "Cam"), (12, "Dan")] {
        let mut c = edge(id, "topic", holder);
        c.kind = Kind::Reading;
        c.holder = holder.into();
        c.fiction = id > 10;
        b.claims.push((id, c, vec![]));
    }
    let mut child = edge(13, "X", "Y");
    child.derived_from.push(record(14));
    b.claims.push((13, child, vec![]));
    b.upto.record = 13;
    v.apply(o, &b).await.unwrap();
    let read = Inspection {
        minimum: b.upto,
        known_by: None,
        limit: 32,
        fiction: false,
    };
    let invented = Inspection {
        fiction: true,
        ..read
    };
    for r in [read, invented] {
        let walk = |w| v.walk(o, w, Moment(2), 3, r);
        let (leaf, root, pair, holders, seeds, foreign) = if r.fiction {
            ("D", "C", (7, 8), ("Cam", "Dan"), [2, 3], 1)
        } else {
            ("A", "E", (5, 6), ("Ada", "Bea"), [1, 4], 3)
        };
        let mut neighbors = [(leaf.to_owned(), 1), (root.to_owned(), 1)];
        neighbors.sort();
        assert_eq!(walk(Walk::Near("B")).await.unwrap(), neighbors);
        assert!(walk(Walk::Path("A", "C")).await.unwrap().is_empty());
        assert_eq!(
            walk(Walk::Path(leaf, root)).await.unwrap(),
            [(root.into(), 2)]
        );
        assert_eq!(
            walk(Walk::Inside("B", "location")).await.unwrap(),
            [(leaf.into(), 1)]
        );
        let mut descendants = [("B".to_owned(), 1), (leaf.to_owned(), 2)];
        descendants.sort();
        assert_eq!(
            walk(Walk::Inside(root, "location")).await.unwrap(),
            descendants
        );
        assert_eq!(v.overlaps(o, &["location"], r).await.unwrap(), [pair]);
        assert_eq!(
            v.differences(o, "topic", r).await.unwrap(),
            [(holders.0.into(), holders.1.into(), "location".into())]
        );
        assert_eq!(
            v.shared(o, &[1, 3], r).await.unwrap(),
            seeds.map(|id| (id, 1))
        );
        assert!(v.shared(o, &[foreign], r).await.unwrap().is_empty());
        let impact = v.preview(o, &line(1, 1, "").source, r).await.unwrap();
        assert_eq!(impact.fall, [1, 3]);
    }
    assert_visible_only_in(v, o, read, invented).await;
    let mut parent = edge(14, "P", "Q");
    parent.fiction = true;
    v.apply(
        o,
        &Batch {
            claims: vec![(14, parent, vec![])],
            upto: Mark {
                record: 14,
                withdrawal: 0,
            },
            ..Batch::default()
        },
    )
    .await
    .unwrap();
    assert!(v.claims(o, &[13]).await.unwrap()[0].claim.fiction);
    assert_visible_only_in(v, o, invented, read).await;
    v.clear(o).await.unwrap();
}

async fn assert_visible_only_in(v: &dyn View, o: &Owner, visible: Inspection, hidden: Inspection) {
    let near = |r| v.walk(o, Walk::Near("X"), Moment(2), 1, r);
    assert_eq!(near(visible).await.unwrap(), [("Y".into(), 1)]);
    assert!(near(hidden).await.unwrap().is_empty());
    assert_eq!(v.shared(o, &[13], visible).await.unwrap(), [(13, 1)]);
    assert!(v.shared(o, &[13], hidden).await.unwrap().is_empty());
}
