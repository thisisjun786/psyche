// SPDX-License-Identifier: MIT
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
        for delta in [&fall, &batch, &delayed] {
            view.apply(owner, delta).await.unwrap();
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
