// SPDX-License-Identifier: AGPL-3.0-only
use super::{Client, databases, plan, seed};

async fn index_files(db: &Client) -> Vec<u32> {
    db.query(
        "SELECT pg_relation_filenode(indexrelid) FROM pg_index
         WHERE indrelid='app.memories'::regclass ORDER BY indexrelid",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|row| row.get(0))
    .collect()
}

#[tokio::test]
async fn restore_builds_word_and_vector_indexes_after_replaying_forgets() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, _) = seed(&mut source, &dir).await;
        // The source has no full-text or vector index to copy.
        source.batch_execute(
            r#"INSERT INTO psyche_seat.memories VALUES
             (1,'owner','shop','record:2',1,false,true,'{"memory":{"text":"secret"}}'),
             (1,'owner','shop','record:3',1,false,false,'{"memory":{"text":"blue_anchor"}}');
             INSERT INTO psyche_seat.memories
             SELECT 1,'owner','project'||n,'record:3',1,false,false,'{"memory":{"text":"filler"}}'
             FROM generate_series(1,256) n;
             -- More withdrawn near neighbours than HNSW's default search budget.
             INSERT INTO app.memories
             SELECT 1,'record:2','withdrawn',ARRAY[0.001*n,1]::vector FROM generate_series(1,80) n;
             INSERT INTO app.memories VALUES (1,'record:3','blue anchor','[0.8,0.6]')"#,
        ).await.unwrap();
        let set = dir.0.join("set");
        plan().capture(&mut source, &files, &set, &log).await.unwrap();
        log.withdraw(&log.id().to_string(), "one", "message").unwrap();

        // The host supplies its own index definitions on the clean target.
        target.batch_execute(
            "CREATE INDEX words ON app.memories USING gin(to_tsvector('simple',words));
             CREATE INDEX \"Vector index\" ON app.memories USING hnsw(embedding vector_cosine_ops)"
        ).await.unwrap();
        let old = index_files(&target).await;
        plan().restore(&mut target, &set, &dir.0.join("out"), &log).await.unwrap();
        let new = index_files(&target).await;
        assert_eq!(new.len(), 2);
        assert!(new.iter().all(|file| !old.contains(file)));

        target.batch_execute(
            "ANALYZE psyche_seat.memories; SET enable_seqscan=off;
             SET hnsw.ef_search=40; SET hnsw.iterative_scan=off"
        ).await.unwrap();
        let terms = include_str!("../../migrations/memory_terms.sql")
            .replace("@text@", "payload->'memory'->>'text'");
        let query = format!("SELECT source FROM psyche_seat.memories WHERE payload IS NOT NULL
            AND to_tsvector('simple',{terms}) @@ plainto_tsquery('simple',$1)");
        let explain = target.query(&format!("EXPLAIN {query}"), &[&"anchor"]).await.unwrap();
        assert!(explain.iter().any(|r| r.get::<_, &str>(0).contains("memory_words")));
        assert!(target.query(&query, &[&"secret"]).await.unwrap().is_empty());
        assert_eq!(target.query_one(&query, &[&"blue anchor"]).await.unwrap().get::<_, &str>(0), "record:3");

        // The withdrawn vector was closest. Compare the complete order of the
        // remaining records, including the other seat sharing the original ID.
        let nearest = "SELECT seat,words FROM app.memories ORDER BY embedding <=> '[0,1]' LIMIT 3";
        let explain = target.query(&format!("EXPLAIN {nearest}"), &[]).await.unwrap();
        assert!(explain.iter().any(|r| r.get::<_, &str>(0).contains("Vector index")));
        let rows = target.query(nearest, &[]).await.unwrap();
        let hits: Vec<_> = rows.iter().map(|r| (r.get::<_, i64>(0), r.get::<_, &str>(1))).collect();
        assert_eq!(hits, [(1,"blue anchor"),(2,"kept")]);
        assert!(target.query(
            "SELECT FROM app.memories WHERE to_tsvector('simple',words) @@ to_tsquery('simple','withdrawn')",
            &[],
        ).await.unwrap().is_empty());
    }).await;
}

#[tokio::test]
async fn failed_search_build_rolls_back_before_publication_and_can_be_retried() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, _) = seed(&mut source, &dir).await;
        let set = dir.0.join("set");
        let dest = dir.0.join("out");
        plan()
            .capture(&mut source, &files, &set, &log)
            .await
            .unwrap();
        // An unrelated index already owns our name. Recovery must leave it intact.
        target.batch_execute(
            "CREATE INDEX memory_words ON psyche_seat.records USING gin(to_tsvector('simple',body))"
        ).await.unwrap();
        assert!(
            plan()
                .restore(&mut target, &set, &dest, &log)
                .await
                .is_err()
        );
        assert!(!dest.exists());
        assert!(
            target
                .query("TABLE psyche_seat.seats", &[])
                .await
                .unwrap()
                .is_empty()
        );
        target
            .batch_execute(
                "DROP INDEX psyche_seat.memory_words;
             CREATE INDEX memory_words ON psyche_seat.memories
               USING gin(to_tsvector('simple',payload->>'legacy'))",
            )
            .await
            .unwrap();
        plan()
            .restore(&mut target, &set, &dest, &log)
            .await
            .unwrap();
        let index: String = target
            .query_one(
                "SELECT pg_get_indexdef('psyche_seat.memory_words'::regclass)",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert!(!index.contains("legacy"));
    })
    .await;
}

#[tokio::test]
async fn interrupted_final_index_pass_must_finish_before_a_committed_restore_opens() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, _) = seed(&mut source, &dir).await;
        let set = dir.0.join("set");
        let dest = dir.0.join("out");
        plan()
            .capture(&mut source, &files, &set, &log)
            .await
            .unwrap();
        // Fail only in the fresh snapshot, after the import receipt is visible.
        target
            .batch_execute(
                "CREATE FUNCTION app.terms(text) RETURNS tsvector LANGUAGE plpgsql IMMUTABLE AS $$
             BEGIN
               IF to_regclass('psyche_seat.restore_receipt') IS NOT NULL THEN
                 RAISE EXCEPTION 'interrupted indexing';
               END IF;
               RETURN to_tsvector('simple',$1);
             END $$;
             CREATE INDEX words ON app.memories USING gin(app.terms(words))",
            )
            .await
            .unwrap();
        let marker = dest.join(".psyche-restore-pending");
        for _ in 0..2 {
            assert!(
                plan()
                    .restore(&mut target, &set, &dest, &log)
                    .await
                    .is_err()
            );
            assert!(marker.exists());
            #[cfg(unix)]
            assert!(matches!(
                plan().review(&mut target, None, &log, None).await,
                Err(super::Error::ReviewRequired)
            ));
            target
                .query_one("TABLE psyche_seat.restore_receipt", &[])
                .await
                .unwrap();
        }
        let moved = dir.0.join("moved");
        std::fs::rename(&dest, &moved).unwrap();
        assert!(matches!(
            plan().review(&mut target, None, &log, None).await,
            Err(super::Error::ReviewRequired)
        ));
        std::fs::rename(&moved, &dest).unwrap();
        // A newer sealed branch can reserve record numbers without a forget.
        source
            .batch_execute("UPDATE psyche_seat.seats SET last_record=42 WHERE name='one'")
            .await
            .unwrap();
        plan()
            .capture(&mut source, &files, &dir.0.join("later"), &log)
            .await
            .unwrap();
        target
            .batch_execute(
                "CREATE OR REPLACE FUNCTION app.terms(text) RETURNS tsvector LANGUAGE sql IMMUTABLE
             AS $$ SELECT to_tsvector('simple',$1) $$",
            )
            .await
            .unwrap();
        let review = plan()
            .restore(&mut target, &set, &dest, &log)
            .await
            .unwrap();
        assert_eq!(log.pending_review().unwrap(), Some(review));
        assert!(!marker.exists());
        assert_eq!(
            target
                .query_one(
                    "SELECT last_record FROM psyche_seat.seats WHERE name='one'",
                    &[]
                )
                .await
                .unwrap()
                .get::<_, i64>(0),
            42
        );
    })
    .await;
}

#[tokio::test]
async fn forget_after_an_interrupted_commit_requires_replay_before_opening() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, hashes) = seed(&mut source, &dir).await;
        let folder = dir.0.join("sets");
        std::fs::create_dir(&folder).unwrap();
        let mut sets = psyche_storage::recovery::Backups::open(
            &folder,
            plan(),
            log.clone(),
            1.try_into().unwrap(),
            2.try_into().unwrap(),
        )
        .unwrap();
        let set = sets.run(&mut source, &files, true).await.unwrap().unwrap();
        let dest = dir.0.join("out");
        target
            .batch_execute(
                "CREATE FUNCTION app.terms(text) RETURNS tsvector LANGUAGE plpgsql IMMUTABLE AS $$
             BEGIN
               IF to_regclass('psyche_seat.restore_receipt') IS NOT NULL THEN
                 RAISE EXCEPTION 'interrupted indexing';
               END IF;
               RETURN to_tsvector('simple',$1);
             END $$;
             CREATE INDEX words ON app.memories USING gin(app.terms(words))",
            )
            .await
            .unwrap();
        assert!(sets.restore(&mut target, &set, &dest).await.is_err());
        assert!(dest.join(".psyche-restore-pending").exists());
        log.withdraw(&log.id().to_string(), "one", "message")
            .unwrap();
        target
            .batch_execute("DROP INDEX app.words; UPDATE app.work SET progress=36")
            .await
            .unwrap();
        assert!(sets.restore(&mut target, &set, &dest).await.is_err());
        assert_eq!(
            target
                .query_one("SELECT progress FROM app.work", &[])
                .await
                .unwrap()
                .get::<_, i32>(0),
            36
        );
        target
            .batch_execute("UPDATE app.work SET progress=35")
            .await
            .unwrap();
        sets.restore(&mut target, &set, &dest).await.unwrap();
        assert!(!dest.join(".psyche-restore-pending").exists());
        assert!(!dest.join("files").join(hashes[0].to_string()).exists());
        assert_eq!(
            target
                .query_one("SELECT body FROM app.chat", &[])
                .await
                .unwrap()
                .get::<_, String>(0),
            "other seat"
        );
    })
    .await;
}
