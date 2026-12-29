// SPDX-License-Identifier: AGPL-3.0-only
use super::{PostgresSeat, client, config, name};
use psyche_outlets::commit::{Claimed, Commit, RecordReader, Step, StepKey};
use psyche_types::{At, Owner};
use std::time::{Duration, Instant};
use tokio_postgres::{Client, Config, NoTls, Transaction};

async fn blocked(tx: &Transaction<'_>, pid: i32, blocker: i32) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let row = tx
                .query_one(
                    "SELECT $2::integer = ANY(pg_blocking_pids($1))",
                    &[&pid, &blocker],
                )
                .await
                .unwrap();
            if row.get::<_, bool>(0) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("writer did not queue behind its predecessor");
}

async fn with_waiter(db: &mut Client, cfg: &Config, id: i64) {
    let writer = async |app: &str| {
        let mut cfg = cfg.clone();
        cfg.application_name(app);
        let seat = PostgresSeat::open(cfg, "fanout").await.unwrap();
        let pid: i32 = db.query_one(
            "SELECT pid FROM pg_stat_activity WHERE datname=current_database() AND application_name=$1",
            &[&app]
        ).await.unwrap().get(0);
        (seat, pid)
    };
    let (first, a) = writer("withdraw").await;
    let (second, b) = writer("waiter").await;
    second.start("waiting").await.unwrap();
    let step = Step {
        engine: "waiting".into(),
        owner: Owner::new("test", "person", "agent").unwrap(),
        key: StepKey("wait".into()),
        basis: vec![],
        seen: None,
    };
    // Queue both writers before releasing the row. The second backend must
    // actually wait for the first, even if the operation is very short.
    let gate = db.transaction().await.unwrap();
    let locker: i32 = gate
        .query_one(
            "SELECT pg_backend_pid() FROM psyche_seat.seats WHERE id=$1 FOR UPDATE",
            &[&id],
        )
        .await
        .unwrap()
        .get(0);
    let (finished, ((result, elapsed), released)) = tokio::join!(
        async {
            first.withdraw("journal").await.unwrap();
            Instant::now()
        },
        async {
            blocked(&gate, a, locker).await;
            tokio::join!(
                async {
                    let start = Instant::now();
                    let result = second.claim(step, At(1), 100, 3).await;
                    (result, start.elapsed())
                },
                async {
                    blocked(&gate, b, a).await;
                    let released = Instant::now();
                    gate.commit().await.unwrap();
                    released
                }
            )
        }
    );
    let granted = matches!(result, Ok(Claimed::Yours(_)));
    println!(
        "descendants=16000 withdrawal={:?} waiting_claim={elapsed:?} granted={granted} lock_timeout=3s",
        finished.duration_since(released)
    );
    assert!(granted, "waiting claim failed: {result:?}");
    assert!(elapsed < Duration::from_secs(3), "claim took {elapsed:?}");
}

pub async fn plan(db: &mut Client, id: i64, root: &str, expected: i64) {
    if expected == 3 {
        // The isolated benchmark and the full sweep leave different data
        // distributions. Compare the original plan on this very same seat.
        explain(
            db,
            id,
            root,
            expected,
            "baseline",
            include_str!("baseline.sql"),
        )
        .await;
    }
    explain(
        db,
        id,
        root,
        expected,
        "current",
        include_str!("../../../storage/migrations/withdraw.sql"),
    )
    .await;
}

async fn explain(db: &mut Client, id: i64, root: &str, expected: i64, label: &str, sql: &str) {
    let tx = db.transaction().await.unwrap();
    tx.query_one(
        "SELECT id FROM psyche_seat.seats WHERE id=$1 FOR UPDATE",
        &[&id],
    )
    .await
    .unwrap();
    println!("withdraw plan {label} affected={expected}");
    let explain = format!("EXPLAIN (ANALYZE, BUFFERS) {sql}");
    let start = Instant::now();
    let rows = tx.query(&explain, &[&id, &root]).await.unwrap();
    println!(
        "withdraw affected={expected} explain_elapsed={:?}",
        start.elapsed()
    );
    for row in rows {
        println!("{}", row.get::<_, String>(0));
    }
    let changed: i64 = tx
        .query_one(
            "SELECT last_fall FROM psyche_seat.seats WHERE id=$1",
            &[&id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(changed, expected);
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable databases for withdrawal plans"]
async fn fanout() {
    let admin = client().await;
    for descendants in [2_i64, 4_000, 8_000, 16_000, 16_386] {
        for stats in ["fresh", "analyzed"] {
            compare(&admin, descendants, stats).await;
        }
    }
}

async fn compare(admin: &Client, descendants: i64, stats: &str) {
    let database = name("fanout");
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .await
        .unwrap();
    let mut cfg = config();
    cfg.dbname(&database);
    let (mut db, driver) = cfg.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    let seat = PostgresSeat::open(cfg.clone(), "fanout").await.unwrap();
    let id: i64 = db
        .query_one("SELECT id FROM psyche_seat.seats WHERE name='fanout'", &[])
        .await
        .unwrap()
        .get(0);
    // Same root, line, copy, fan-out and independent record as the server
    // sweep. Prevent an automatic statistics refresh racing the first query.
    db.batch_execute(&format!(
            "ALTER TABLE psyche_seat.sources SET (autovacuum_enabled=false);
             ALTER TABLE psyche_seat.edges SET (autovacuum_enabled=false);
             ALTER TABLE psyche_seat.records SET (autovacuum_enabled=false);
             ALTER TABLE psyche_seat.seats SET (autovacuum_enabled=false);
             BEGIN;
             UPDATE psyche_seat.seats SET last_record={descendants}+1, fence=4 WHERE id={id};
             INSERT INTO psyche_seat.engines VALUES ({id},'proof',1,true);
             INSERT INTO psyche_seat.sources(seat,id,revision) VALUES ({id},'journal',1);
             INSERT INTO psyche_seat.sources(seat,id,revision)
             SELECT {id},'record:'||n,1 FROM generate_series(1,{descendants}+1) n;
             INSERT INTO psyche_seat.records
             SELECT {id},n,'proof',ARRAY['test','person','agent'],
               CASE n WHEN 1 THEN 'line' WHEN 2 THEN 'copy' WHEN {descendants}+1 THEN 'independent' ELSE 'summaries' END,
               'note',1,'{{}}',
               CASE n WHEN 1 THEN ARRAY['journal'] WHEN 2 THEN ARRAY['record:1']
                    WHEN {descendants}+1 THEN '{{}}' ELSE ARRAY['record:2'] END,
               CASE n WHEN {descendants}+1 THEN '{{}}' ELSE ARRAY[1::bigint] END
             FROM generate_series(1,{descendants}+1) n;
             INSERT INTO psyche_seat.completions
             SELECT seat,engine,owner,key,max(seq),array_agg(seq ORDER BY seq)
             FROM psyche_seat.records GROUP BY seat,engine,owner,key;
             INSERT INTO psyche_seat.edges
             SELECT seat,parents[1],seq FROM psyche_seat.records WHERE seq<={descendants};
             COMMIT;"
        )).await.unwrap();
    if descendants == 2 {
        seat.start("measure").await.unwrap();
        super::fill(&db, id, 4).await;
        println!("three affected rows among 200000 records");
    }
    if stats == "analyzed" {
        db.batch_execute(
            "ANALYZE psyche_seat.sources; ANALYZE psyche_seat.edges; ANALYZE psyche_seat.seats;
             ANALYZE psyche_seat.records",
        )
        .await
        .unwrap();
    }
    println!("{stats} descendants={descendants}");
    plan(&mut db, id, "journal", descendants + 1).await;
    if descendants == 16_000 {
        with_waiter(&mut db, &cfg, id).await;
    } else {
        let start = Instant::now();
        seat.withdraw("journal").await.unwrap();
        println!("descendants={descendants} withdrawal={:?}", start.elapsed());
    }
    let falls = seat
        .fallen_since(0, descendants as usize + 2)
        .await
        .unwrap();
    assert_eq!(falls.len(), descendants as usize + 1);
    assert_eq!(falls[0].1.id, "journal");
    for (i, (cursor, source)) in falls.iter().enumerate().skip(1) {
        assert_eq!(*cursor, i as u64 + 1);
        assert_eq!(source.id, format!("record:{i}"));
    }
    drop(seat);
    drop(db);
    admin
        .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .await
        .unwrap();
}
