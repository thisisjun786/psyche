// SPDX-License-Identifier: AGPL-3.0-only
mod common;
#[path = "measure/rebuild.rs"]
mod rebuild;
#[path = "measure/withdrawal.rs"]
mod withdrawal;
use common::{client, config, name};
use psys_ledger_pg::PostgresSeat;
use psys_outlets::commit::*;
use psys_types::{At, Json, Owner, SourceRef};
use std::time::{Duration, Instant};
use tokio_postgres::{Client, NoTls};

fn report(op: &str, mut samples: Vec<Duration>) {
    samples.sort();
    println!(
        "{op} n={} median={:?} p95={:?} max={:?}",
        samples.len(),
        samples[49],
        samples[94],
        samples[99]
    );
}

async fn pages(db: &Client, seat: &PostgresSeat, id: i64, phase: &str) {
    let owner = Owner::new("bench", "p", "a").unwrap();
    let parts = &["bench", "p", "a"][..];
    for after in [0_i64, 199_999] {
        let expected: Vec<u64> = [1, 100_002, 200_003]
            .into_iter()
            .filter(|&n| n > after as u64)
            .collect();
        for (op, sql) in [
            ("read", include_str!("../src/read.sql")),
            ("done", include_str!("../src/done.sql")),
        ] {
            let label = format!("{phase} {op} after={after} limit=10");
            let plan = format!("EXPLAIN (ANALYZE, BUFFERS, TIMING OFF) {sql}");
            println!("{label}");
            for row in db
                .query(&plan, &[&id, &"sparse", &parts, &after, &10_i64])
                .await
                .unwrap()
            {
                println!("{}", row.get::<_, String>(0));
            }
        }
        let mut reads = Vec::new();
        let mut completions = Vec::new();
        for _ in 0..100 {
            let start = Instant::now();
            let rows = seat.read("sparse", &owner, after as u64, 10).await.unwrap();
            reads.push(start.elapsed());
            let start = Instant::now();
            let done = seat.done("sparse", &owner, after as u64, 10).await.unwrap();
            completions.push(start.elapsed());
            assert!(rows.iter().map(|r| r.seq).eq(expected.iter().copied()));
            assert!(done.iter().map(|d| d.0).eq(expected.iter().copied()));
        }
        report(&format!("{phase} read after={after}"), reads);
        report(&format!("{phase} done after={after}"), completions);
    }
}

#[tokio::test]
#[ignore = "requires a disposable database and 200000 background records"]
async fn sparse_owner_pages() {
    // Only change indexes in a database created exclusively for this comparison.
    let admin = client().await;
    let database = name("pages");
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .await
        .unwrap();
    let mut cfg = config();
    cfg.dbname(&database);
    let (db, driver) = cfg.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    let seat = PostgresSeat::open(cfg, "pages").await.unwrap();
    seat.start("sparse").await.unwrap();
    seat.start("other").await.unwrap();
    let id: i64 = db
        .query_one("SELECT id FROM psyche_seat.seats WHERE name='pages'", &[])
        .await
        .unwrap()
        .get(0);
    db.batch_execute("DROP INDEX psyche_seat.record_stream, psyche_seat.completion_stream")
        .await
        .unwrap();
    // Keep the sparse rows and their cursors identical as the background grows.
    for (engine, person, predicate, count) in [
        ("sparse", "p", "IN", 3),
        ("other", "other", "NOT IN", 200_000),
    ] {
        let loaded = db
            .execute(
                &format!(
                    "WITH batch AS (
                INSERT INTO psyche_seat.completions
                SELECT {id},'{engine}',ARRAY['bench','{person}','a'],'step:'||n,n,ARRAY[n::bigint]
                FROM generate_series(1,200003) n WHERE n {predicate} (1,100002,200003)
                RETURNING seat,cursor,engine,owner,key
             ), sources AS (
                INSERT INTO psyche_seat.sources(seat,id,revision)
                SELECT seat,'record:'||cursor,1 FROM batch
             )
             INSERT INTO psyche_seat.records
             SELECT seat,cursor,engine,owner,key,'note',1,'{{}}','{{}}','{{}}' FROM batch"
                ),
                &[],
            )
            .await
            .unwrap();
        assert_eq!(loaded, count);
        db.batch_execute("UPDATE psyche_seat.seats SET last_record=200003; ANALYZE")
            .await
            .unwrap();
        pages(
            &db,
            &seat,
            id,
            &format!(
                "unindexed background={}",
                if engine == "sparse" { 0 } else { count }
            ),
        )
        .await;
    }
    db.batch_execute(include_str!("../../storage/migrations/seat/002.sql"))
        .await
        .unwrap();
    db.batch_execute("ANALYZE psyche_seat.records; ANALYZE psyche_seat.completions")
        .await
        .unwrap();
    pages(&db, &seat, id, "indexed background=200000").await;
    drop(seat);
    drop(db);
    admin
        .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .await
        .unwrap();
}

async fn fill(db: &Client, id: i64, first: i64) {
    // Load the same tables and indexes as a one-record commit, without
    // including setup round trips in operation timings.
    db.batch_execute(&format!(
        "BEGIN;
         UPDATE psyche_seat.seats SET last_record=200000 WHERE id={id};
         INSERT INTO psyche_seat.completions
         SELECT {id},'measure',ARRAY['bench','p','a'],'step:'||n,n,ARRAY[n::bigint]
         FROM generate_series({first},200000) n;
         INSERT INTO psyche_seat.sources(seat,id,revision)
         SELECT {id}, prefix||n,1 FROM generate_series({first},200000) n
         CROSS JOIN unnest(ARRAY['record:','source:']) prefix;
         INSERT INTO psyche_seat.records
         SELECT {id},n,'measure',ARRAY['bench','p','a'],'step:'||n,'note',1,'{{}}',
                ARRAY['source:'||n],ARRAY[1::bigint] FROM generate_series({first},200000) n;
         INSERT INTO psyche_seat.edges
         SELECT {id},'source:'||n,n FROM generate_series({first},200000) n;
         COMMIT;"
    ))
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable database and 200000 records"]
async fn indexed_withdrawal_at_scale() {
    let mut db = client().await;
    let fixture = name("measure");
    let seat = PostgresSeat::open(config(), &fixture).await.unwrap();
    seat.start("measure").await.unwrap();
    let id: i64 = db
        .query_one(
            "SELECT id FROM psyche_seat.seats WHERE name=$1",
            &[&fixture],
        )
        .await
        .unwrap()
        .get(0);
    fill(&db, id, 1).await;
    db.batch_execute(
        "ANALYZE psyche_seat.sources; ANALYZE psyche_seat.records;
         ANALYZE psyche_seat.completions; ANALYZE psyche_seat.edges;",
    )
    .await
    .unwrap();
    for row in db
        .query(
            "SELECT tablename,attname,n_distinct,most_common_freqs[1] FROM pg_stats
         WHERE schemaname='psyche_seat' AND tablename IN ('edges','sources')
         AND attname IN ('id','parent','seat','fallen') ORDER BY 1,2",
            &[],
        )
        .await
        .unwrap()
    {
        println!(
            "{}.{} n_distinct={} top_frequency={:?}",
            row.get::<_, String>(0),
            row.get::<_, String>(1),
            row.get::<_, f32>(2),
            row.get::<_, Option<f32>>(3)
        );
    }
    let who = Owner::new("bench", "p", "a").unwrap();
    assert_eq!(
        seat.read("measure", &who, 199999, 2).await.unwrap().len(),
        1
    );
    let mut claims = Vec::new();
    let mut commits = Vec::new();
    let mut withdrawals = Vec::new();
    for n in 1..=100 {
        let parent = SourceRef {
            id: format!("source:{}", n * 1999),
            revision: 1,
        };
        let step = Step {
            engine: "measure".into(),
            owner: who.clone(),
            key: StepKey(format!("new:{n}")),
            basis: vec![parent.clone()],
            seen: None,
        };
        let batch = vec![Proposal {
            kind: "note".into(),
            at: At(1),
            body: Json("{}".into()),
            made_from: vec![parent.clone()],
        }];
        let start = Instant::now();
        let Claimed::Yours(c) = seat.claim(step, At(1), 100, 3).await.unwrap() else {
            panic!("claim")
        };
        claims.push(start.elapsed());
        let start = Instant::now();
        let receipt = seat.commit(c, batch).await.unwrap();
        commits.push(start.elapsed());
        assert_eq!(receipt, Committed::Written(vec![200000 + n]));
        if n == 1 {
            withdrawal::plan(&mut db, id, &parent.id, 3).await;
        }
        let start = Instant::now();
        seat.withdraw(&parent.id).await.unwrap();
        withdrawals.push(start.elapsed());
        assert_eq!(seat.fallen_since((n - 1) * 3, 4).await.unwrap().len(), 3);
    }
    println!("initial_records=200000 affected_per_withdrawal=3 (source and two records)");
    report("claim", claims);
    report("commit", commits);
    report("withdraw", withdrawals);
}
