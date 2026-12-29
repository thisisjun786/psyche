// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

fn named(id: u64, names: &[&str]) -> Claim {
    Claim {
        relation: None,
        about: names.iter().map(|name| (*name).into()).collect(),
        ..edge(id, "", "")
    }
}

pub(super) async fn check(v: &dyn View, o: &Owner, other: &Owner) {
    for owner in [o, other] {
        v.clear(owner).await.unwrap();
    }
    let mut link = edge(2, "Port", "Hill");
    link.about = vec!["Extra".into()];
    let batch = Batch {
        claims: vec![
            (1, named(1, &[" port ", "Port", "Bay"]), vec![]),
            (2, link, vec![]),
            (3, named(3, &["Hill", "Port", "Port"]), vec![]),
            (4, named(4, &["Bay"]), vec![]),
            (5, named(5, &["Extra"]), vec![]),
            (6, named(6, &["Port"]), vec![]),
            (7, named(7, &["Port"]), vec![]),
            (8, named(8, &[" ", ""]), vec![]),
        ],
        verdicts: vec![(9, replacement([6, 5], Why::Corrected, (2, 5)))],
        fallen: vec![record(7)],
        upto: Mark {
            record: 9,
            withdrawal: 1,
        },
        ..Batch::default()
    };
    v.apply(o, &batch).await.unwrap();
    v.apply(
        other,
        &Batch {
            claims: vec![
                (1, named(1, &["Harbor"]), vec![]),
                (9, named(9, &["Port"]), vec![]),
            ],
            upto: batch.upto,
            ..Batch::default()
        },
    )
    .await
    .unwrap();
    let read = Inspection {
        fiction: false,
        minimum: batch.upto,
        known_by: None,
        limit: 10,
    };
    assert_eq!(
        v.shared(o, &[1], read).await.unwrap(),
        [(1, 1), (2, 1), (3, 1), (4, 1)]
    );
    assert_eq!(
        v.shared(o, &[2, 1, 1, 6, 7, 8], read).await.unwrap(),
        [(1, 2), (2, 2), (3, 2), (4, 1)]
    );
    assert_eq!(v.shared(o, &[5], read).await.unwrap(), [(5, 1)]);
    assert_eq!(v.shared(other, &[1], read).await.unwrap(), [(1, 1)]);
    let past = Inspection {
        known_by: Some(Moment(4)),
        ..read
    };
    assert_eq!(
        v.shared(o, &[6, 7], past).await.unwrap(),
        [(1, 1), (2, 1), (3, 1), (6, 1)]
    );
    assert_eq!(
        v.shared(o, &[1, 2], Inspection { limit: 2, ..read })
            .await
            .unwrap(),
        [(1, 2), (2, 2)]
    );
}
