// SPDX-License-Identifier: AGPL-3.0-only
//! Moves between the two indexes, and what stays when a withdrawal fails.
use super::{fact, line, pool};
use psys_cognition::mind::ports::{
    Batch,
    EmbeddingSpace::{Compatible, RebuildRequired},
    Item, Mark, Scope, View,
};
use psys_outlets::{Owner, embed::Space};
use psys_recall_pg::PgView;

fn vector(dims: usize, at: usize) -> Vec<f32> {
    let mut vector = vec![0.; dims];
    vector[at] = 1.;
    vector
}

fn local() -> Space {
    Space {
        name: "local".into(),
        dims: 384,
    }
}

/// A line and a claim on it, with vectors of this width.
fn batch(dims: usize) -> Batch {
    Batch {
        said: vec![(line("one", 1), vector(dims, 0))],
        claims: vec![(1, fact("Rome", "one"), vector(dims, 1))],
        upto: Mark {
            record: 1,
            withdrawal: 0,
        },
        ..Batch::default()
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn a_new_main_model_leaves_the_local_vectors_and_every_text() {
    let pool = pool();
    let small = PgView::new(pool.clone(), 384).await.unwrap();
    let large = PgView::new(pool.clone(), 2048).await.unwrap();
    let owner = &Owner::new("p", "shadow-moves", "a").unwrap();
    let key = r#"["p","shadow-moves","a"]"#;
    let now = Scope::default();
    small.clear(owner).await.unwrap();
    let bound = small.bind_embedding(owner, "local", 384).await.unwrap();
    assert_eq!(bound, Compatible);
    small.apply(owner, &batch(384)).await.unwrap();
    let before = small
        .by_meaning(owner, &vector(384, 0), now, 9)
        .await
        .unwrap();
    assert_eq!(before.len(), 2);

    // The local vectors move, the texts and the mark stay.
    large
        .replace_model(owner, "service", Some(&local()))
        .await
        .unwrap();
    assert_eq!(large.bound(owner).await.unwrap().unwrap().dims, 2048);
    assert_eq!(large.shadow(owner).await.unwrap(), Some(local()));
    assert_eq!(large.mark(owner).await.unwrap().record, 1);
    assert_eq!(large.claims(owner, &[1]).await.unwrap().len(), 1);
    assert_eq!(large.missing(owner, None, 9).await.unwrap().len(), 2);
    assert!(
        large
            .missing_shadow(owner, None, 9)
            .await
            .unwrap()
            .is_empty()
    );
    let moved = large
        .by_shadow(owner, &vector(384, 0), now, 9)
        .await
        .unwrap();
    assert_eq!(moved, before);
    let hits = large.by_meaning(owner, &vector(2048, 0), now, 9).await;
    assert!(hits.unwrap().is_empty());
    let filled = [(Item::Claim(1), vector(2048, 3))];
    let upto = batch(2048).upto;
    assert!(large.supplement(owner, upto, &[], &filled).await.unwrap());

    // Another model of the service drops its vectors only.
    large
        .replace_model(owner, "service-2", Some(&local()))
        .await
        .unwrap();
    assert_eq!(large.missing(owner, None, 9).await.unwrap().len(), 2);
    let kept = large
        .by_shadow(owner, &vector(384, 0), now, 9)
        .await
        .unwrap();
    assert_eq!(kept, before);
    assert!(large.supplement(owner, upto, &[], &filled).await.unwrap());

    // Another local model drops the shadow only.
    let bound = large.bind_shadow(owner, "local-2", 384).await.unwrap();
    assert_eq!(bound, RebuildRequired);
    large.replace_shadow(owner, "local-2").await.unwrap();
    let bound = large.bind_shadow(owner, "local-2", 384).await.unwrap();
    assert_eq!(bound, Compatible);
    assert_eq!(large.missing_shadow(owner, None, 9).await.unwrap().len(), 2);
    assert_eq!(large.missing(owner, None, 9).await.unwrap().len(), 1);

    // The column takes half the room where pgvector can.
    let db = pool.get().await.unwrap();
    let kind = "SELECT format_type(atttypid,atttypmod) FROM pg_attribute
        WHERE attrelid='psyche_atropos.shadow_vectors'::regclass AND attname='embedding'";
    let kind: String = db.query_one(kind, &[]).await.unwrap().get(0);
    assert!(kind.ends_with("halfvec(384)"), "{kind}");
    // Large numbers keep their direction in it.
    let mut loud = vector(384, 5);
    loud[5] = 1e30;
    let fill = [(Item::Claim(1), loud)];
    assert!(large.fill_shadow(owner, upto, &fill).await.unwrap());
    let hits = large
        .by_shadow(owner, &vector(384, 5), now, 9)
        .await
        .unwrap();
    assert!((hits[0].score - 1.).abs() < 1e-5, "{hits:?}");
    large.clear(owner).await.unwrap();
    let left = "SELECT count(*) FROM psyche_atropos.shadow_vectors WHERE owner=$1";
    let left: i64 = db.query_one(left, &[&key]).await.unwrap().get(0);
    assert_eq!(left, 0);
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn a_withdrawal_erases_both_vectors_in_one_transaction_or_neither() {
    let pool = pool();
    let view = PgView::new(pool.clone(), 2).await.unwrap();
    let owner = &Owner::new("p", "shadow-falls", "a").unwrap();
    let key = r#"["p","shadow-falls","a"]"#;
    view.clear(owner).await.unwrap();
    let _ = view.bind_shadow(owner, "local", 384).await.unwrap();
    let first = batch(2);
    view.apply(owner, &first).await.unwrap();
    let items = [
        (Item::Said(first.said[0].0.source.clone()), vector(384, 0)),
        (Item::Claim(1), vector(384, 1)),
    ];
    assert!(view.fill_shadow(owner, first.upto, &items).await.unwrap());
    let db = pool.get().await.unwrap();
    let count = async || {
        let sql = "SELECT (SELECT count(*) FROM psyche_atropos.live_vectors WHERE owner=$1),
            (SELECT count(*) FROM psyche_atropos.docs WHERE owner=$1 AND embedding IS NOT NULL),
            (SELECT count(*) FROM psyche_atropos.shadow_vectors WHERE owner=$1),
            (SELECT withdrawal FROM psyche_atropos.marks WHERE owner=$1)";
        let row = db.query_one(sql, &[&key]).await.unwrap();
        [0, 1, 2, 3].map(|column| row.get::<_, i64>(column))
    };
    assert_eq!(count().await, [2, 2, 2, 0]);
    let withdrawal = Batch {
        fallen: vec![first.said[0].0.source.clone()],
        upto: Mark {
            record: 1,
            withdrawal: 1,
        },
        ..Batch::default()
    };
    // The last statement of the transaction fails.
    db.batch_execute(
        r#"CREATE FUNCTION public.refuse_mark() RETURNS trigger LANGUAGE plpgsql AS
            $$ BEGIN RAISE EXCEPTION 'no mark'; END $$;
        CREATE TRIGGER refuse_mark BEFORE UPDATE ON psyche_atropos.marks FOR EACH ROW
            WHEN (NEW.withdrawal=1 AND NEW.owner='["p","shadow-falls","a"]')
            EXECUTE FUNCTION public.refuse_mark();"#,
    )
    .await
    .unwrap();
    let refused = view.apply(owner, &withdrawal).await;
    db.batch_execute("DROP FUNCTION public.refuse_mark() CASCADE")
        .await
        .unwrap();
    assert!(refused.is_err());
    assert_eq!(count().await, [2, 2, 2, 0]);
    view.apply(owner, &withdrawal).await.unwrap();
    assert_eq!(count().await, [0, 0, 0, 1]);
    view.clear(owner).await.unwrap();
}
