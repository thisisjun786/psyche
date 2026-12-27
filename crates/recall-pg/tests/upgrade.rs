// SPDX-License-Identifier: MIT
use deadpool_postgres::{Manager, Pool};
use psyche_cognition::mind::{
    claim::{Moment, Ref},
    ports::{Inspection, Mark, View, Walk},
};
use psyche_outlets::Owner;
use psyche_recall_pg::PgView;
use tokio_postgres::NoTls;

#[tokio::test]
#[ignore = "requires a new empty database in RECALL_UPGRADE_URL"]
async fn earlier_documents_are_traversable_without_replay() {
    let config = std::env::var("RECALL_UPGRADE_URL")
        .unwrap()
        .parse()
        .unwrap();
    let pool = Pool::builder(Manager::new(config, NoTls))
        .max_size(1)
        .build()
        .unwrap();
    let db = pool.get().await.unwrap();
    db.batch_execute("CREATE EXTENSION vector").await.unwrap();
    drop(db);
    let migrations = [
        include_str!("../migrations/001.sql"),
        include_str!("../migrations/002.sql"),
        include_str!("../migrations/003.sql"),
        include_str!("../migrations/004.sql"),
        include_str!("../migrations/005.sql"),
        include_str!("../migrations/006.sql"),
        include_str!("../migrations/007.sql"),
        include_str!("../migrations/008.sql"),
        include_str!("../migrations/009.sql"),
    ];
    for version in 1..=migrations.len() {
        upgrade(&pool, &migrations[..version]).await;
        pool.get()
            .await
            .unwrap()
            .batch_execute("DROP SCHEMA psyche_recall CASCADE")
            .await
            .unwrap();
    }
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
        use psyche_cognition::mind::ports::EmbeddingSpace::{Compatible, RebuildRequired};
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
