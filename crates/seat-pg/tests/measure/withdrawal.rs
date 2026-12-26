// SPDX-License-Identifier: MIT
use super::{PostgresSeat, client, config, name};
use std::time::Instant;
use tokio_postgres::{Client, NoTls};

pub async fn plan(db: &mut Client, id: i64, root: &str, expected: i64) {
    let tx = db.transaction().await.unwrap();
    tx.query_one(
        "SELECT id FROM psyche_seat.seats WHERE id=$1 FOR UPDATE",
        &[&id],
    )
    .await
    .unwrap();
    let sql = include_str!("../../src/withdraw.sql");
    println!("withdraw plan affected={expected}");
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
#[ignore = "requires disposable databases for fresh withdrawal plans"]
async fn fresh_fanout() {
    let admin = client().await;
    for descendants in [4_000_i64, 8_000, 16_000, 16_386] {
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
        println!("fresh descendants={descendants}");
        plan(&mut db, id, "journal", descendants + 1).await;
        drop(seat);
        drop(db);
        admin
            .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
            .await
            .unwrap();
    }
}
