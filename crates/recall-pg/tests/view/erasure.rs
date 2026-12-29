// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_cognition::mind::{
    claim::Replaces,
    recall::{Query, Withdrawals, recall},
};
use psyche_outlets::{BoxFuture, commit::Unsure, outlets::SourceRef};

struct Withdrawn(SourceRef);

impl Withdrawals for Withdrawn {
    fn fallen<'a>(
        &'a self,
        refs: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async move { Ok(refs.iter().filter(|r| **r == self.0).cloned().collect()) })
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn retiring_one_revision_erases_its_dependents_and_keeps_the_next_revision() {
    let owner = &Owner::new("p", "revision", "a").unwrap();
    let other = &Owner::new("p", "revision", "b").unwrap();
    let old = line("address", 1);
    let safe = line("meeting", 2);
    let mut mixed = fact("obsolete", "address");
    mixed.evidence.extend(fact("other", "meeting").evidence);
    let child = |parent| {
        let mut c = fact("obsolete", "meeting");
        c.derived_from.push(reference(parent));
        c
    };
    let mut batch = Batch {
        said: vec![(old.clone(), vec![1., 0.]), (safe.clone(), vec![])],
        claims: vec![
            (1, fact("survivor", "meeting"), vec![0., 1.]),
            (2, mixed.clone(), vec![1., 0.]),
            (3, child("record:2"), vec![]),
            (4, child("record:3"), vec![]),
            (6, child("record:5"), vec![1., 0.]),
            (7, fact("explicit", "meeting"), vec![]),
        ],
        verdicts: vec![(
            5,
            Verdict {
                earlier: reference("record:1"),
                later: reference("record:4"),
                standing: Standing::Replaces(Why::Corrected),
                boundary: None,
                learned_at: Moment(2),
            },
        )],
        upto: Mark {
            record: 7,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    let view = PgView::new(pool(), 2).await.unwrap();
    for o in [owner, other] {
        view.clear(o).await.unwrap();
        view.apply(o, &batch).await.unwrap();
    }
    drop(view);
    let view = PgView::new(pool(), 2).await.unwrap();
    let sources = [old.source.clone(), reference("record:7")];
    assert!(!view.retire(owner, Mark::default(), &sources).await.unwrap());
    assert_eq!(
        view.indexed_lines(owner).await.unwrap(),
        [
            (old.source.clone(), old.session.clone(), None),
            (safe.source.clone(), safe.session.clone(), None)
        ]
    );
    assert_eq!(
        view.claims(owner, &[1]).await.unwrap()[0].replaced_by,
        Some(4)
    );
    assert_eq!(view.verdicts(owner, &[1]).await.unwrap(), batch.verdicts);
    for _ in 0..2 {
        assert!(view.retire(owner, batch.upto, &sources).await.unwrap());
        assert_eq!(view.mark(owner).await.unwrap(), batch.upto);
        assert_eq!(
            view.indexed_lines(owner).await.unwrap(),
            [(safe.source.clone(), safe.session.clone(), None)]
        );
        let kept = view.claims(owner, &[1, 2, 3, 4, 6, 7]).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].seq, 1);
        assert_eq!(kept[0].replaced_by, None);
        assert!(view.verdicts(owner, &[1]).await.unwrap().is_empty());
        let hits = view
            .by_meaning(owner, &[1., 0.], Scope::default(), 10)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item, Item::Claim(1));
    }

    let mut new = old.clone();
    new.source.revision = 2;
    new.text = "current".into();
    assert!(
        view.supplement(owner, batch.upto, &[old.clone(), new.clone()], &[])
            .await
            .unwrap()
    );
    let lines = [old.source.clone(), new.source.clone()];
    assert_eq!(view.lines(owner, &lines, 0).await.unwrap(), [new.clone()]);

    // Replay stale rows with an advancing mark, alongside a fresh claim and a late stale citation.
    batch.upto.record = 9;
    batch.claims.push((8, mixed, vec![]));
    let mut fresh = fact("current", "address");
    fresh.evidence[0].line = new.source.clone();
    batch.claims.push((9, fresh, vec![]));
    batch.said.push((new.clone(), vec![]));
    view.apply(owner, &batch).await.unwrap();
    assert_eq!(view.lines(owner, &lines, 0).await.unwrap(), [new]);
    assert!(
        view.by_words(owner, "obsolete", Scope::default(), 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        view.by_words(owner, "current", Scope::default(), 10)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        view.claims(owner, &[1, 2, 3, 4, 6, 7, 8, 9])
            .await
            .unwrap()
            .iter()
            .map(|k| k.seq)
            .collect::<Vec<_>>(),
        [1, 9]
    );
    assert_eq!(view.lines(other, &lines, 0).await.unwrap(), [old]);
    assert_eq!(view.claims(other, &[2, 3, 4, 6, 7]).await.unwrap().len(), 5);
    for o in [owner, other] {
        view.clear(o).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn retiring_before_delivery_allows_new_revisions_until_withdrawal() {
    let owner = &Owner::new("p", "late-revision", "a").unwrap();
    let view = PgView::new(pool(), 2).await.unwrap();
    view.clear(owner).await.unwrap();
    let old = line("letter", 1);
    let mut current = old.clone();
    current.source.revision = 2;
    let sources = [
        old.source.clone(),
        old.source.clone(),
        reference("record:1"),
    ];
    assert!(view.retire(owner, Mark::default(), &sources).await.unwrap());

    let mut fresh = fact("new", "letter");
    fresh.evidence[0].line = current.source.clone();
    let mut late = fresh.clone();
    late.derived_from.push(reference("record:3"));
    let batch = Batch {
        said: vec![(old.clone(), vec![]), (current.clone(), vec![])],
        claims: vec![(2, fresh, vec![]), (4, late, vec![])],
        verdicts: vec![(
            3,
            Verdict {
                earlier: reference("record:1"),
                later: reference("record:2"),
                standing: Standing::Undecided,
                boundary: None,
                learned_at: Moment(5),
            },
        )],
        upto: Mark {
            record: 4,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    view.apply(owner, &batch).await.unwrap();
    assert_eq!(
        view.indexed_lines(owner).await.unwrap(),
        [(current.source.clone(), current.session.clone(), None)]
    );
    assert_eq!(view.claims(owner, &[2]).await.unwrap().len(), 1);
    assert!(view.claims(owner, &[4]).await.unwrap().is_empty());

    let withdrawal = Batch {
        fallen: vec![old.source],
        upto: Mark {
            record: 4,
            withdrawal: 1,
        },
        ..Batch::default()
    };
    view.apply(owner, &withdrawal).await.unwrap();
    current.source.revision = 3;
    assert!(
        view.supplement(owner, withdrawal.upto, &[current], &[])
            .await
            .unwrap()
    );
    assert!(view.indexed_lines(owner).await.unwrap().is_empty());
    assert!(view.claims(owner, &[2]).await.unwrap().is_empty());
    view.clear(owner).await.unwrap();
}

// The verdict has no text field. Its unique learning time is its marker.
const TOKENS: [&str; 5] = [
    "umberlark",
    "violetcrest",
    "saffronpage",
    "8765432198765",
    "latepetal",
];

async fn copies(pool: &Pool) -> [i64; 5] {
    let db = pool.get().await.unwrap();
    let tables = db
        .query(
            "SELECT format('%I.%I',schemaname,tablename) FROM pg_catalog.pg_tables
         WHERE schemaname='psyche_recall'",
            &[],
        )
        .await
        .unwrap();
    assert!(!tables.is_empty());
    let mut counts = [0; 5];
    for table in tables {
        let name: String = table.get(0);
        let sql = format!("SELECT count(*) FROM ONLY {name} t WHERE strpos(lower(t::text),$1)>0");
        for (i, token) in TOKENS.iter().enumerate() {
            counts[i] += db.query_one(&sql, &[token]).await.unwrap().get::<_, i64>(0);
        }
    }
    counts
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn stale_recall_is_blocked_then_every_copy_is_erased() {
    let pool = pool();
    let view = PgView::new(pool.clone(), 2).await.unwrap();
    let owner = &Owner::new("p", "erasure", "a").unwrap();
    let mut root = line("root", 1);
    root.text = TOKENS[0].into();
    let mut survivor = fact("greenfield", "safe");
    survivor.kind = Kind::Page;
    let mut page = fact(TOKENS[2], "root");
    page.kind = Kind::Page;
    page.evidence.clear();
    page.derived_from.push(reference("record:1"));
    page.replaces = Some(Replaces {
        claim: reference("record:2"),
        why: Why::Reread,
    });
    let verdict = Verdict {
        earlier: reference("record:2"),
        later: reference("record:3"),
        standing: Standing::Undecided,
        boundary: None,
        learned_at: Moment(TOKENS[3].parse().unwrap()),
    };
    let batch = Batch {
        said: vec![
            (root.clone(), vec![1., 0.]),
            (line("safe", 2), vec![0., 1.]),
        ],
        claims: vec![
            (1, fact(TOKENS[1], "root"), vec![1., 0.]),
            (2, survivor.clone(), vec![0., 1.]),
            (3, page.clone(), vec![1., 0.]),
        ],
        verdicts: vec![(4, verdict.clone())],
        upto: Mark {
            record: 4,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    let fall = Batch {
        fallen: vec![root.source.clone(), reference("absent")],
        upto: Mark {
            record: 4,
            withdrawal: 2,
        },
        ..Batch::default()
    };
    let mut late = line("absent", 3);
    late.text = TOKENS[4].into();
    page.derived_from = vec![reference("record:3")];
    let delayed = Batch {
        said: vec![(late, vec![1., 0.])],
        claims: vec![
            (5, page, vec![1., 0.]),
            (6, fact(TOKENS[4], "absent"), vec![1., 0.]),
        ],
        verdicts: vec![(7, verdict)],
        upto: Mark {
            record: 7,
            withdrawal: 2,
        },
        ..Batch::default()
    };
    for _ in 0..2 {
        view.clear(owner).await.unwrap();
        view.apply(owner, &batch).await.unwrap();
        assert!(copies(&pool).await[..4].iter().all(|&n| n > 0));
        let query = || Query::new(owner, TOKENS[2], Moment(9_000_000_000_000));
        let note = recall(&view, &query()).await.unwrap().note.unwrap();
        assert!(note.text.contains(TOKENS[2]));
        for r in [&root.source, &reference("record:3"), &reference("record:4")] {
            let seat = Withdrawn(r.into());
            let q = Query {
                seat: Some(&seat),
                ..query()
            };
            assert_eq!(
                recall(&view, &q).await.unwrap_err().0,
                "withdrawn during recall"
            );
        }
        for (delta, stale) in [(&fall, false), (&batch, true), (&delayed, false)] {
            let result = view.apply(owner, delta).await;
            if stale {
                assert_eq!(result.unwrap_err().0, STALE_MARK);
            } else {
                result.unwrap();
            }
            assert_eq!(copies(&pool).await, [0; 5]);
            let kept = view.claims(owner, &[1, 2, 3, 5, 6]).await.unwrap();
            assert_eq!(kept.len(), 1);
            assert_eq!(kept[0].claim, survivor);
            assert!(kept[0].undecided.is_empty());
            assert_eq!(kept[0].replaced_by, None);
            assert_eq!(
                view.by_meaning(owner, &[0., 1.], Scope::default(), 2)
                    .await
                    .unwrap()[0]
                    .item,
                Item::Claim(2)
            );
        }
    }
    view.clear(owner).await.unwrap();
}
