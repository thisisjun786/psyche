// SPDX-License-Identifier: AGPL-3.0-only
use deadpool_postgres::{Manager, Pool};
use psys_cognition::mind::{
    claim::{Moment, Ref},
    ports::{Batch, Inspection, Mark, Said, View, Walk},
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
    vectors_outlive_the_shadow_upgrade(&pool, &migrations).await;
    korean_rows_from_before_are_found(&pool).await;
    shortened_korean_nouns_are_whole_again(&pool).await;
    rows_from_before_the_index_limits_stay_whole(&pool).await;
    an_older_pgvector_still_gets_a_shadow(&pool).await;
}

/// The version before 018, where one huge text stopped the view. What it stored keeps
/// its text, vector and search words, and only a very long name gets another key.
async fn rows_from_before_the_index_limits_stay_whole(pool: &Pool) {
    let owner = Owner::new("p", "limits", "a").unwrap();
    PgView::new(pool.clone(), 2).await.unwrap();
    let db = pool.get().await.unwrap();
    db.batch_execute(
        "DROP FUNCTION psyche_atropos.name_key(text);
         DROP FUNCTION psyche_atropos.search_words(text);
         DROP FUNCTION psyche_atropos.stem(text);",
    )
    .await
    .unwrap();
    for sql in [
        include_str!("../../storage/migrations/recall/016_korean_particles.sql"),
        include_str!("../../storage/migrations/recall/017_korean_nouns.sql"),
        // The second name fits only because it compresses well.
        r#"INSERT INTO psyche_atropos.marks(owner,record) VALUES('["p","limits","a"]',3);
           INSERT INTO psyche_atropos.docs(owner,ref,seq,body,known,names,evidence,parents,words,embedding)
           SELECT '["p","limits","a"]',jsonb_build_object('id','record:'||n,'revision',1),n,
                  jsonb_build_object('kind','fact','about',ARRAY[name],'text',text),1,
                  ARRAY[psyche_atropos.stem(name)],'{}','{}',psyche_atropos.search_words(text),'[1,0]'
           FROM (SELECT 1,'harbor',string_agg('w'||i,' ') FROM generate_series(1,30000) i
                 UNION ALL SELECT 2,repeat('quay ',2000)||'x','The quay is closed.'
                 -- Without its particle this one has no more than 128 letters.
                 UNION ALL SELECT 3,repeat('역',127)||'한테','The station is open.') AS rows(n,name,text)"#,
    ] {
        db.batch_execute(sql).await.unwrap();
    }
    let huge = "SELECT psyche_atropos.search_words(string_agg(n::text,' ')) IS NOT NULL
        FROM generate_series(1,200000) n";
    assert!(db.query_one(huge, &[]).await.is_err());
    let rows = "SELECT seq,to_jsonb(d)-'names',names FROM psyche_atropos.docs d
        WHERE owner LIKE '%limits%' ORDER BY seq";
    let before = db.query(rows, &[]).await.unwrap();
    for _ in 0..2 {
        let view = PgView::new(pool.clone(), 2).await.unwrap();
        assert!(db.query_one(huge, &[]).await.unwrap().get::<_, bool>(0));
        let after = db.query(rows, &[]).await.unwrap();
        for (old, new) in before.iter().zip(&after) {
            let text = |row: &tokio_postgres::Row| row.get::<_, serde_json::Value>(1);
            assert_eq!(text(old), text(new));
        }
        let names = |row: usize| after[row].get::<_, Vec<String>>(2);
        assert_eq!(names(0), ["harbor"]);
        assert_eq!(names(1)[0].chars().count(), 127);
        let scope = Default::default();
        // The last word lies beyond what a new text of this length is found by.
        for (word, found) in [("w30000", 1), ("closed", 2)] {
            let hits = view.by_words(&owner, word, scope, 9).await.unwrap();
            let items: Vec<_> = hits.into_iter().map(|hit| hit.item).collect();
            let claim = psys_cognition::mind::ports::Item::Claim(found);
            assert_eq!(items, [claim], "{word}");
        }
        let long = [
            (2, format!("{}x", "quay ".repeat(2_000))),
            (3, format!("{}한테", "역".repeat(127))),
        ];
        for (found, name) in long {
            let hits = view.by_links(&owner, &[], &[name], scope, 9).await.unwrap();
            let claim = psys_cognition::mind::ports::Item::Claim(found);
            assert_eq!(hits[0].item, claim);
        }
    }
    let forced = "SELECT bool_and(relrowsecurity AND relforcerowsecurity) FROM pg_class
        WHERE oid='psyche_atropos.peer_entries'::regclass";
    assert!(db.query_one(forced, &[]).await.unwrap().get::<_, bool>(0));
    db.batch_execute("DROP SCHEMA psyche_atropos CASCADE")
        .await
        .unwrap();
}

/// Rows from the first particle rules, which cut 고속도로 down to 고속.
async fn shortened_korean_nouns_are_whole_again(pool: &Pool) {
    let owner = Owner::new("p", "nouns", "a").unwrap();
    PgView::new(pool.clone(), 2).await.unwrap();
    let db = pool.get().await.unwrap();
    db.batch_execute(
        "DROP FUNCTION psyche_atropos.name_key(text);
         DROP FUNCTION psyche_atropos.search_words(text); DROP FUNCTION psyche_atropos.stem(text);",
    )
    .await
    .unwrap();
    db.batch_execute(include_str!(
        "../../storage/migrations/recall/016_korean_particles.sql"
    ))
    .await
    .unwrap();
    db.batch_execute(
        r#"INSERT INTO psyche_atropos.marks(owner,record) VALUES('["p","nouns","a"]',3);
           INSERT INTO psyche_atropos.docs(owner,ref,seq,body,known,names,evidence,parents,words,subject,object)
           SELECT '["p","nouns","a"]',jsonb_build_object('id','record:'||n,'revision',1),n,body,1,
                  ARRAY(SELECT DISTINCT psyche_atropos.stem(n) FROM unnest(ARRAY[body#>>'{about,0}',body#>>'{relation,object}']) n),
                  '{}','{}',psyche_atropos.search_words(body->>'text'),
                  psyche_atropos.stem(body#>>'{relation,subject}'),psyche_atropos.stem(body#>>'{relation,object}')
           FROM (VALUES
               (1,'{"kind":"fact","about":["고속도로"],"text":"고속도로를 탔다.","relation":{"subject":"준","predicate":"in","object":"강원도"}}'::jsonb),
               (2,'{"kind":"fact","about":["고속"],"text":"고속 충전이 된다.","relation":{"subject":"준","predicate":"has","object":"충전기"}}'::jsonb),
               (3,'{"kind":"fact","about":["해상도"],"text":"해상도가 낮다.","relation":{"subject":"화면","predicate":"has","object":"해상도"}}'::jsonb)
           ) AS rows(n,body)"#,
    )
    .await
    .unwrap();
    let keys = "SELECT seq,names,object,body::text FROM psyche_atropos.docs
        WHERE owner LIKE '%nouns%' ORDER BY seq";
    let before = db.query(keys, &[]).await.unwrap();
    let mut cut: Vec<String> = before[0].get(1);
    cut.sort();
    assert_eq!(cut, ["강원", "고속"]);
    for _ in 0..2 {
        let view = PgView::new(pool.clone(), 2).await.unwrap();
        let after = db.query(keys, &[]).await.unwrap();
        let bodies = |rows: &[tokio_postgres::Row]| -> Vec<String> {
            rows.iter().map(|row| row.get(3)).collect()
        };
        assert_eq!(bodies(&after), bodies(&before));
        let mut names: Vec<String> = after[0].get(1);
        names.sort();
        assert_eq!(names, ["강원도", "고속도로", "준"]);
        assert_eq!(after[0].get::<_, String>(2), "강원도");
        assert_eq!(
            after[1].get::<_, Vec<String>>(1),
            before[1].get::<_, Vec<String>>(1)
        );
        let scope = Default::default();
        for (question, found) in [("고속도로에서", 1), ("고속", 2), ("해상도는", 3)] {
            let hits = view.by_words(&owner, question, scope, 9).await.unwrap();
            let items: Vec<_> = hits.into_iter().map(|hit| hit.item).collect();
            let claim = psys_cognition::mind::ports::Item::Claim(found);
            assert_eq!(items, [claim], "{question}");
        }
        for (name, found) in [("고속도로", 1), ("강원도", 1), ("고속", 2)] {
            let name = [name.to_owned()];
            let hits = view.by_links(&owner, &[], &name, scope, 9).await.unwrap();
            let items: Vec<_> = hits.into_iter().map(|hit| hit.item).collect();
            let claim = psys_cognition::mind::ports::Item::Claim(found);
            assert_eq!(items, [claim], "{name:?}");
        }
    }
    db.batch_execute("DROP SCHEMA psyche_atropos CASCADE")
        .await
        .unwrap();
}

/// Rows from before the particle rules get new search keys and keep the rest.
async fn korean_rows_from_before_are_found(pool: &Pool) {
    let owner = Owner::new("p", "korean", "a").unwrap();
    PgView::new(pool.clone(), 2).await.unwrap();
    let db = pool.get().await.unwrap();
    db.batch_execute(
        r#"DROP FUNCTION psyche_atropos.name_key(text);
           DROP FUNCTION psyche_atropos.search_words(text);
           DROP FUNCTION psyche_atropos.stem(text);
           INSERT INTO psyche_atropos.marks(owner,record) VALUES('["p","korean","a"]',1);
           INSERT INTO psyche_atropos.docs(owner,ref,seq,body,known,names,evidence,parents,words)
           SELECT '["p","korean","a"]','{"id":"record:1","revision":1}',1,body,1,'{프시케를}','{}','{}',
                  to_tsvector('simple',body->>'text')
           FROM (SELECT '{"kind":"fact","about":["프시케를"],"text":"어제 프시케를 켰다."}'::jsonb AS body) b"#,
    )
    .await
    .unwrap();
    let body = "SELECT body::text,known FROM psyche_atropos.docs WHERE owner LIKE '%korean%'";
    let before = db.query_one(body, &[]).await.unwrap();
    for _ in 0..2 {
        let view = PgView::new(pool.clone(), 2).await.unwrap();
        let scope = Default::default();
        let words = view.by_words(&owner, "프시케가", scope, 9).await.unwrap();
        let name = ["프시케".to_owned()];
        let links = view.by_links(&owner, &[], &name, scope, 9).await.unwrap();
        assert_eq!((words.len(), links.len()), (1, 1));
        let after = db.query_one(body, &[]).await.unwrap();
        assert_eq!(before.get::<_, String>(0), after.get::<_, String>(0));
        assert_eq!(before.get::<_, i64>(1), after.get::<_, i64>(1));
    }
    db.batch_execute("DROP SCHEMA psyche_atropos CASCADE")
        .await
        .unwrap();
}

/// pgvector before 0.7 has no `halfvec`. The shadow then takes full numbers, and
/// goes on with them after an update of the extension.
async fn an_older_pgvector_still_gets_a_shadow(pool: &Pool) {
    let db = pool.get().await.unwrap();
    let rename = async |from: &str, to: &str| {
        let sql = format!("ALTER TYPE public.{from} RENAME TO {to}");
        db.batch_execute(&sql).await.unwrap();
    };
    rename("halfvec", "not_yet").await;
    let owner = Owner::new("p", "older-extension", "a").unwrap();
    let mut asked = vec![0.; 384];
    asked[3] = 1.;
    let mut line = Batch::default();
    let said = Said {
        source: Ref {
            id: "one".into(),
            revision: 1,
        },
        of: None,
        utc_offset_min: None,
        session: "s".into(),
        place: 1,
        speaker: "A".into(),
        person: false,
        other: false,
        at: Moment(1),
        text: "word".into(),
    };
    line.said.push((said, vec![]));
    line.upto.record = 1;
    for updated in [false, true] {
        if updated {
            rename("not_yet", "halfvec").await;
        }
        let view = PgView::new(pool.clone(), 2).await.unwrap();
        view.apply(&owner, &line).await.unwrap();
        let gaps = view.missing_shadow(&owner, None, 9).await.unwrap();
        assert_eq!(gaps.len(), usize::from(!updated));
        let filled: Vec<_> = gaps.into_iter().map(|gap| (gap, asked.clone())).collect();
        let filled = view.fill_shadow(&owner, line.upto, &filled).await;
        assert!(filled.unwrap());
        let hits = view.by_shadow(&owner, &asked, Default::default(), 9).await;
        assert_eq!(hits.unwrap().len(), 1);
    }
}

/// The version before the shadow index, with vectors and a withdrawn line in it.
/// The upgrade keeps every row and vector, and lists what the shadow lacks.
async fn vectors_outlive_the_shadow_upgrade(pool: &Pool, migrations: &[&str]) {
    let db = pool.get().await.unwrap();
    for sql in migrations {
        db.batch_execute(&sql.replace("@vector@", "public"))
            .await
            .unwrap();
    }
    db.batch_execute("INSERT INTO psyche_recall.config(dims) VALUES(2)")
        .await
        .unwrap();
    for sql in [
        include_str!("../../storage/migrations/recall/013_atropos.sql"),
        include_str!("../../storage/migrations/recall/014_owner_width.sql"),
        r#"INSERT INTO psyche_atropos.marks(owner,record,withdrawal,embedding_model,embedding_dims)
           VALUES('["p","filled","a"]',0,1,'service',2);
           INSERT INTO psyche_atropos.docs(owner,ref,body,known,uttered,names,evidence,parents,words,embedding)
           SELECT '["p","filled","a"]',source,
                  jsonb_build_object('source',source,'speaker','A','at',1,'place',n,'session','s','text','word'),
                  1,1,'{}','{}','{}','word','[1,0]'
           FROM generate_series(1,3) n,
                LATERAL (SELECT jsonb_build_object('id','line-'||n,'revision',1) AS source) s;
           UPDATE psyche_atropos.docs SET fallen=true WHERE ref->>'id'='line-3';"#,
    ] {
        db.batch_execute(sql).await.unwrap();
    }
    let rows = "SELECT string_agg((to_jsonb(d)-'shadowed')::text,E'\n' ORDER BY ref)
        FROM psyche_atropos.docs d";
    let before: String = db.query_one(rows, &[]).await.unwrap().get(0);
    let owner = Owner::new("p", "filled", "a").unwrap();
    for _ in 0..2 {
        let view = PgView::new(pool.clone(), 2).await.unwrap();
        let after: String = db.query_one(rows, &[]).await.unwrap().get(0);
        assert_eq!(after, before);
        assert_eq!(view.bound(&owner).await.unwrap().unwrap().name, "service");
        let hits = view.by_meaning(&owner, &[1., 0.], Default::default(), 9);
        assert_eq!(hits.await.unwrap().len(), 2);
        assert!(view.missing(&owner, None, 9).await.unwrap().is_empty());
        let gaps = view.missing_shadow(&owner, None, 9).await.unwrap();
        assert_eq!(gaps.len(), 2);
    }
    db.batch_execute("DROP SCHEMA psyche_atropos CASCADE")
        .await
        .unwrap();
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
