// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::recall::{Query, recall};
use psyche_outlets::outlets::SourceRef;

async fn rows(v: &dyn View, o: &Owner, ids: &[u64], time: i64) -> Vec<Kept> {
    v.claims_at(o, ids, Some(Moment(time))).await.unwrap()
}

fn version(kind: Kind, id: u64, time: i64, old: Option<u64>) -> Claim {
    Claim {
        kind,
        replaces: old.map(|n| Replaces {
            claim: record(n),
            why: Why::Reread,
        }),
        ..depot(&line(id, time, "dispatch"), "Rome", time)
    }
}

pub(super) async fn check(v: &dyn View, o: &Owner) {
    let mut observed = Vec::new();
    let mut reverse = Vec::new();
    for kind in [Kind::Page, Kind::Reading] {
        v.clear(o).await.unwrap();
        let mut batch = Batch::default();
        for (id, time, old) in [
            (1, 10, None),
            (2, 20, None),
            (3, 30, Some(1)),
            (4, 40, Some(3)),
            (5, 10, None),
            (6, 30, Some(5)),
            (7, 20, None),
            (8, 10, None),
            (9, 60, Some(8)),
            (10, 30, Some(8)),
        ] {
            let mut c = version(kind, id, time, old);
            if id == 10 {
                c.holder = "Bea".into();
            }
            batch.claims.push((id, c, vec![]));
        }
        batch.verdicts = vec![
            (11, replacement([1, 2], Why::Reread, (20, 50))),
            (12, replacement([5, 7], Why::Reread, (20, 20))),
        ];
        for (id, standing) in [(13, Standing::Undecided), (14, Standing::Repeats)] {
            batch.verdicts.push((
                id,
                Verdict {
                    earlier: record(2),
                    later: record(id - 6),
                    standing,
                    boundary: None,
                    learned_at: Moment(50),
                },
            ));
        }
        batch.upto.record = 14;
        v.apply(o, &batch).await.unwrap();
        assert_eq!(rows(v, o, &[8], 60).await[0].replaced_by, Some(9));
        assert!(rows(v, o, &[10], 30).await[0].claim.replaces.is_none());
        for t in [10, 30, 40, 50] {
            let state = rows(v, o, &[1, 3, 4, 8], t).await;
            observed.push(
                state
                    .into_iter()
                    .map(|r| (r.seq, r.replaced_by))
                    .collect::<Vec<_>>(),
            );
        }
        for t in [20, 30] {
            reverse.push(rows(v, o, &[5], t).await[0].replaced_by);
        }
        let before = rows(v, o, &[2], 49).await;
        assert!(before[0].undecided.is_empty() && before[0].repeats.is_empty());
        let after = rows(v, o, &[2, 7, 8], 50).await;
        assert_eq!(after[0].undecided, [7]);
        assert_eq!(after[0].repeats, [8]);
        assert_eq!(after[1].undecided, [2]);
        assert_eq!(after[2].repeats, [2]);
        v.apply(
            o,
            &Batch {
                fallen: vec![record(9)],
                upto: Mark {
                    record: 14,
                    withdrawal: 1,
                },
                ..Batch::default()
            },
        )
        .await
        .unwrap();
        let present = v.claims(o, &[8, 9]).await.unwrap();
        assert_eq!(present.len(), 1);
        assert_eq!(present[0].replaced_by, None);
        assert_eq!(rows(v, o, &[8, 9], 60).await, present);
    }
    let quoted = older_page(v, o).await;
    let expected = [
        vec![(1, None), (8, None)],
        vec![(1, Some(3)), (3, None), (8, None)],
        vec![(1, Some(3)), (3, Some(4)), (4, None), (8, None)],
        vec![(1, Some(2)), (3, Some(4)), (4, None), (8, None)],
    ];
    assert_eq!(
        (observed, quoted),
        ([expected.clone(), expected].concat(), true)
    );
    assert_eq!(reverse, [Some(7), Some(6), Some(7), Some(6)]);
    v.clear(o).await.unwrap();
}

async fn older_page(v: &dyn View, o: &Owner) -> bool {
    v.clear(o).await.unwrap();
    let mut b = Batch::default();
    for (id, word) in [(1, "first"), (2, "last")] {
        let said = line(id, 1, &format!("Silver Arch {word}"));
        let mut c = depot(&said, word, 1);
        c.text.clone_from(&said.text);
        c.about = vec!["Silver Arch".into()];
        b.said.push((said, vec![]));
        b.claims.push((id, c, vec![]));
    }
    for (id, time, old, title) in [(3, 10, None, "History"), (4, 20, Some(3), "Update")] {
        let mut c = version(Kind::Page, id, time, old);
        c.text = format!("{title} — Silver Arch first [@1]\n{title} — Silver Arch last [@2]");
        c.evidence.clear();
        c.derived_from = vec![record(1), record(2)];
        c.about = vec!["Silver Arch".into()];
        c.relation = None;
        b.claims.push((id, c, vec![]));
    }
    b.upto.record = 4;
    v.apply(o, &b).await.unwrap();
    let mut q = Query::new(o, "Silver Arch", Moment(30));
    q.scope.known_by = Some(Moment(10));
    let note = recall(v, &q).await.unwrap().note.unwrap();
    note.from.contains(&SourceRef::from(&record(3)))
        && note.text.contains("History — Silver Arch first")
        && !note.text.contains("Update")
}
