// SPDX-License-Identifier: AGPL-3.0-only
use deadpool_postgres::{Manager, Pool};
use psys_cognition::mind::{
    claim::{Moment, Ref},
    ports::{Batch, Item, Mark, Said, Scope, View},
};
use psys_outlets::Owner;
use psys_recall_pg::PgView;
use tokio_postgres::NoTls;

#[tokio::test]
#[ignore = "requires a new empty database in RECALL_ISOLATION_URL"]
async fn rebuild_and_drop_preserve_neighbors() {
    let cfg = std::env::var("RECALL_ISOLATION_URL")
        .unwrap()
        .parse()
        .unwrap();
    let pool = Pool::builder(Manager::new(cfg, NoTls))
        .max_size(1)
        .build()
        .unwrap();
    let db = pool.get().await.unwrap();
    db.batch_execute(
        r#"
        BEGIN;
        DO $$ BEGIN
            IF pg_catalog.to_regnamespace('psyche_atropos') IS NOT NULL THEN
                RAISE EXCEPTION 'requires a fresh database';
            END IF;
        END $$;
        CREATE SCHEMA "Other Vectors";
        CREATE EXTENSION vector WITH SCHEMA "Other Vectors";
        CREATE SCHEMA seat;
        CREATE TABLE seat.docs (marker text);
        CREATE TABLE seat.marks (marker text);
        CREATE TABLE public.docs (marker text);
        CREATE TABLE public.marks (marker text);
        INSERT INTO seat.docs VALUES ('private');
        INSERT INTO seat.marks VALUES ('cursor');
        INSERT INTO public.docs VALUES ('shared');
        INSERT INTO public.marks VALUES ('public cursor');
        SET search_path = seat,public;
        COMMIT;
    "#,
    )
    .await
    .unwrap();
    drop(db);
    let owner = Owner::new("p", "isolation", "agent").unwrap();
    let source = Ref {
        id: "line".into(),
        revision: 1,
    };
    let line = Said {
        of: None,
        utc_offset_min: None,
        source: source.clone(),
        session: "s".into(),
        place: 1,
        at: Moment(1),
        speaker: "a".into(),
        person: false,
        other: false,
        text: "hello".into(),
    };
    let b = Batch {
        said: vec![(line, vec![1., 0.])],
        upto: Mark {
            record: 1,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    for _ in 0..2 {
        let view = PgView::new(pool.clone(), 2).await.unwrap();
        for _ in 0..2 {
            view.apply(&owner, &b).await.unwrap();
            for cutoff in [None, Some(Moment(1))] {
                let scope = Scope {
                    known_by: cutoff,
                    ..Scope::default()
                };
                let hits = view.by_meaning(&owner, &[1., 0.], scope, 1).await.unwrap();
                assert_eq!(hits[0].item, Item::Said(source.clone()));
            }
            view.clear(&owner).await.unwrap();
            assert_eq!(view.mark(&owner).await.unwrap(), Mark::default());
        }
        view.apply(&owner, &b).await.unwrap();
        let db = pool.get().await.unwrap();
        db.batch_execute("DROP SCHEMA psyche_atropos CASCADE")
            .await
            .unwrap();
        let row = db
            .query_one(
                "SELECT (SELECT marker FROM seat.docs),(SELECT marker FROM seat.marks),
                (SELECT marker FROM public.docs),(SELECT marker FROM public.marks),
                (SELECT n.nspname FROM pg_catalog.pg_extension e JOIN pg_catalog.pg_namespace n
                 ON n.oid=e.extnamespace WHERE e.extname='vector')",
                &[],
            )
            .await
            .unwrap();
        for (i, value) in [
            "private",
            "cursor",
            "shared",
            "public cursor",
            "Other Vectors",
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(row.get::<_, &str>(i), *value);
        }
    }
}
