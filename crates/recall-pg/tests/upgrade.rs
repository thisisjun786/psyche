// SPDX-License-Identifier: AGPL-3.0-only
use deadpool_postgres::{Manager, Pool};
use psys_cognition::mind::{
    claim::{Moment, Ref},
    ports::{Inspection, Mark, View, Walk},
};
use psys_outlets::Owner;
use psys_recall_pg::PgView;
use tokio_postgres::NoTls;

#[tokio::test]
#[ignore = "requires a new empty database in RECALL_UPGRADE_URL"]
async fn earlier_documents_are_traversable_without_replay() {
    let config = std::env::var("RECALL_UPGRADE_URL")
        .unwrap()
        .parse()
        .unwrap();
    let pool = Pool::builder(Manager::new(config, NoTls))
        .max_size(2)
        .build()
        .unwrap();
    let db = pool.get().await.unwrap();
    db.batch_execute("CREATE EXTENSION vector").await.unwrap();
    drop(db);
    let migrations = [
        include_str!("../../storage/migrations/recall/001.sql"),
        include_str!("../../storage/migrations/recall/002.sql"),
        include_str!("../../storage/migrations/recall/003.sql"),
        include_str!("../../storage/migrations/recall/004.sql"),
        include_str!("../../storage/migrations/recall/005.sql"),
        include_str!("../../storage/migrations/recall/006.sql"),
        include_str!("../../storage/migrations/recall/007.sql"),
        include_str!("../../storage/migrations/recall/008.sql"),
        include_str!("../../storage/migrations/recall/009.sql"),
        include_str!("../../storage/migrations/recall/010_lineage_visibility.sql"),
        include_str!("../../storage/migrations/recall/011_authority_hypothesis.sql"),
        include_str!("../../storage/migrations/recall/012_peer_entries.sql"),
    ];
    for version in 1..=migrations.len() {
        upgrade(&pool, &migrations[..version]).await;
        // A program from before the rename can open the database once more.
        let db = pool.get().await.unwrap();
        db.batch_execute(&migrations[0].replace("@vector@", "public"))
            .await
            .unwrap();
        drop(db);
        PgView::new(pool.clone(), 2).await.unwrap();
        let db = pool.get().await.unwrap();
        let left = "SELECT to_regnamespace('psyche_recall') IS NULL
                    AND (SELECT count(*) = 4 FROM psyche_atropos.docs WHERE owner LIKE '%older%')";
        let only_the_new_view: bool = db.query_one(left, &[]).await.unwrap().get(0);
        assert!(only_the_new_view, "version {version}");
        db.batch_execute("DROP SCHEMA psyche_atropos CASCADE")
            .await
            .unwrap();
    }
    asking_during_the_rename_finds_the_view(&pool, &migrations).await;
}

/// A caller that asks during the rename learns of the view. `None` would tell it
/// that there are no words to erase.
async fn asking_during_the_rename_finds_the_view(pool: &Pool, migrations: &[&str]) {
    let rename = include_str!("../../storage/migrations/recall/013_atropos.sql");
    let mut db = pool.get().await.unwrap();
    for sql in migrations {
        db.batch_execute(&sql.replace("@vector@", "public"))
            .await
            .unwrap();
    }
    db.batch_execute("INSERT INTO psyche_recall.config(dims) VALUES(2)")
        .await
        .unwrap();
    let install = db.transaction().await.unwrap();
    install
        .batch_execute("SELECT pg_advisory_xact_lock(733621904)")
        .await
        .unwrap();
    install.batch_execute(rename).await.unwrap();
    let other = pool.clone();
    let asked = tokio::spawn(async move { PgView::installed(&other).await });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!asked.is_finished());
    install.commit().await.unwrap();
    assert_eq!(asked.await.unwrap().unwrap(), Some(2));
    db.batch_execute("DROP SCHEMA psyche_atropos CASCADE")
        .await
        .unwrap();
}

async fn upgrade(pool: &Pool, migrations: &[&str]) {
    let db = pool.get().await.unwrap();
    for sql in migrations {
        db.batch_execute(&sql.replace("@vector@", "public"))
            .await
            .unwrap();
    }
    db.batch_execute(r#"
      INSERT INTO psyche_recall.config(dims) VALUES(2);
      INSERT INTO psyche_recall.marks(owner,record) VALUES('["p","older","a"]',3);
      INSERT INTO psyche_recall.docs(owner,ref,seq,body,known,names,evidence,parents,subject,object,words)
      VALUES('["p","older","a"]','{"id":"record:1","revision":1}',1,
             '{"kind":"fact","relation":{"subject":"Hill","predicate":"in","object":"Port"}}',
             1,'{hill,port}','{}','{}','hill','port',''),
            ('["p","older","a"]','{"id":"record:2","revision":1}',2,
             '{"kind":"event","about":["Port"]}',1,'{port}','{}','{}',NULL,NULL,''),
            ('["p","older","a"]','{"id":"record:3","revision":1}',3,
             '{"kind":"fact","fiction":true,"relation":{"subject":"Tower","predicate":"in","object":"Port"}}',
             1,'{tower,port}','{}','{}','tower','port','');
      INSERT INTO psyche_recall.docs(owner,ref,body,known,names,evidence,parents,words)
      VALUES('["p","older","a"]','{"id":"old","revision":1}',
             '{"source":{"id":"old","revision":1},"speaker":"A","at":1,"place":1,"session":"s","text":"original"}',
             1,'{}','{}','{}','');
    "#).await.unwrap();
    if migrations.len() == 9 {
        // Old projections trusted the arrival order in a changed verdict.
        db.batch_execute(r#"
            INSERT INTO psyche_recall.marks(owner,record) VALUES('["p","reversed","a"]',3);
            INSERT INTO psyche_recall.docs(owner,ref,seq,body,known,starts,names,evidence,parents,words,replaced_by,replaced_at,closed_at)
            VALUES ('["p","reversed","a"]','{"id":"record:1","revision":1}',1,
                    '{"kind":"fact","fiction":false}',10,6,'{}','{}','{}','',2,30,1),
                   ('["p","reversed","a"]','{"id":"record:2","revision":1}',2,
                    '{"kind":"fact","fiction":false}',20,1,'{}','{}','{}','',NULL,NULL,NULL);
            INSERT INTO psyche_recall.verdicts(owner,ref,earlier,later,standing,boundary,learned_at)
            VALUES ('["p","reversed","a"]','{"id":"record:3","revision":1}',
                    '{"id":"record:1","revision":1}','{"id":"record:2","revision":1}',
                    '{"replaces":"changed"}',1,30);
        "#).await.unwrap();
    }
    drop(db);
    let o = Owner::new("p", "older", "a").unwrap();
    let read = Inspection {
        fiction: false,
        minimum: Mark {
            record: 3,
            withdrawal: 0,
        },
        known_by: None,
        limit: 1,
    };
    for _ in 0..2 {
        let v = PgView::new(pool.clone(), 2).await.unwrap();
        assert_eq!(v.peer_entries(&o, "a").await.unwrap(), Some(vec![]));
        if migrations.len() == 9 {
            let owner = Owner::new("p", "reversed", "a").unwrap();
            let hits = v
                .by_time(&owner, Default::default(), Default::default(), 10)
                .await
                .unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].item, psys_cognition::mind::ports::Item::Claim(1));
            let verdict = v.verdicts(&owner, &[1]).await.unwrap();
            assert_eq!(verdict[0].1.boundary, Some(Moment(6)));
            assert_eq!(verdict[0].1.learned_at, Moment(30));
        }
        let old = v
            .lines(
                &o,
                &[Ref {
                    id: "old".into(),
                    revision: 1,
                }],
                0,
            )
            .await
            .unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].of, None);
        assert_eq!(v.missing(&o, None, 10).await.unwrap().len(), 4);
        use psys_cognition::mind::ports::EmbeddingSpace::{Compatible, RebuildRequired};
        assert_eq!(
            v.bind_embedding(&o, "original", 2).await.unwrap(),
            Compatible
        );
        assert_eq!(
            v.bind_embedding(&o, "different", 2).await.unwrap(),
            RebuildRequired
        );
        let invented = Inspection {
            fiction: true,
            ..read
        };
        assert_eq!(
            v.walk(&o, Walk::Near("Port"), Moment(2), 1, invented)
                .await
                .unwrap(),
            [("Tower".into(), 1)]
        );
        assert_eq!(v.shared(&o, &[2, 3], invented).await.unwrap(), [(3, 1)]);
        assert_eq!(
            v.walk(&o, Walk::Near("Port"), Moment(2), 1, read)
                .await
                .unwrap(),
            [("Hill".into(), 1)]
        );
        assert_eq!(
            v.shared(&o, &[2], Inspection { limit: 2, ..read })
                .await
                .unwrap(),
            [(1, 1), (2, 1)],
            "version {}",
            migrations.len()
        );
    }
}
