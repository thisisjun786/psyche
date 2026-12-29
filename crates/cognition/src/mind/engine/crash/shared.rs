// SPDX-License-Identifier: AGPL-3.0-only
//! `bash live.sh --measure` stops at the pending pair. One process builds the
//! shared projection, another reads it without ever running a follower.
use super::*;
use deadpool_postgres::{Manager, Pool};
use psyche_recall_pg::PgView;
use tokio_postgres::{Config, NoTls};

pub(super) async fn run(mode: &str) {
    let config: Config = env::var("PG_TEST").unwrap().parse().unwrap();
    let pool = Pool::builder(Manager::new(config.clone(), NoTls))
        .max_size(4)
        .build()
        .unwrap();
    let view = Arc::new(PgView::new(pool, 3).await.unwrap());
    let seat = Arc::new(PostgresSeat::open(config.clone(), "test").await.unwrap());
    let owner = Owner::new("app", "Ada", "agent").unwrap();
    let mut past = talk("kept", OLD);
    past.0.source.revision = 2;
    let past = Arc::new(past);
    let open = || Engine::new(seat.clone(), past.clone(), view.clone(), "test".into());
    let (db, driver) = config.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    if mode == "load" {
        // Preserve the actual old coverage, link and redraw at the beginning,
        // followed by 199,998 independent claims with distinct roots.
        db.batch_execute("
            INSERT INTO psyche_seat.records
            SELECT seat,n,engine,owner,'seed/1/'||n,kind,at_ms,
                replace(replace(body,'kept','line-'||n),'I live in Oslo.','Entry number '||n),
                ARRAY['line-'||n],revisions
            FROM psyche_seat.records CROSS JOIN generate_series(8,200005) n WHERE seq=6;
            INSERT INTO psyche_seat.sources
            SELECT seat, 'record:'||seq,1,NULL::bigint FROM psyche_seat.records WHERE seq>=8
            UNION ALL SELECT seat,parents[1],1,NULL FROM psyche_seat.records WHERE seq>=8;
            INSERT INTO psyche_seat.edges SELECT seat,parents[1],seq FROM psyche_seat.records WHERE seq>=8;
            INSERT INTO psyche_seat.completions SELECT seat,engine,owner,key,seq,ARRAY[seq]
                FROM psyche_seat.records WHERE seq>=8;
            UPDATE psyche_seat.seats SET last_record=200005;
            ANALYZE;").await.unwrap();
        open().follow(&owner, &Cancel::default()).await.unwrap();
        db.batch_execute("ANALYZE").await.unwrap();
        return;
    }
    let count: i64 = db
        .query_one(
            "SELECT count(*) FROM psyche_recall.docs WHERE seq IS NOT NULL AND NOT fallen",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 200_000);
    let mut samples = Vec::new();
    for _ in 0..20 {
        let reader = open();
        let start = Instant::now();
        let projected = reader.recall_view(&owner).await.unwrap();
        let rows = projected.claims(&owner, &[3, 6]).await.unwrap();
        samples.push(start.elapsed());
        assert_eq!(rows[0].undecided, [6]);
        assert_eq!(rows[1].undecided, [3]);
    }
    samples.sort();
    println!(
        "shared claims={count} n={} p50={:?} p95={:?} max={:?}",
        samples.len(),
        samples[9],
        samples[18],
        samples[19]
    );
    assert!(samples[18] < Duration::from_millis(20));
}
