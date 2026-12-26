// SPDX-License-Identifier: MIT
mod common;
use common::{client, config, name};
use psyche_outlets::commit::*;
use psyche_seat_pg::PostgresSeat;
use psyche_types::{At, Json, Owner, SourceRef};
use std::time::{Duration, Instant};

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

#[tokio::test]
#[ignore = "requires a disposable database and 200000 records"]
async fn indexed_withdrawal_at_scale() {
    let db = client().await;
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
    // Load the same tables and indexes as a one-record commit, without
    // including setup round trips in operation timings.
    db.batch_execute(&format!(
        "BEGIN;
         UPDATE psyche_seat.seats SET last_record=200000 WHERE id={id};
         INSERT INTO psyche_seat.completions
         SELECT {id},'measure',ARRAY['bench','p','a'],'step:'||n,n,ARRAY[n::bigint]
         FROM generate_series(1,200000) n;
         INSERT INTO psyche_seat.sources(seat,id,revision)
         SELECT {id}, prefix||n,1 FROM generate_series(1,200000) n
         CROSS JOIN unnest(ARRAY['record:','source:']) prefix;
         INSERT INTO psyche_seat.records
         SELECT {id},n,'measure',ARRAY['bench','p','a'],'step:'||n,'note',1,'{{}}',
                ARRAY['source:'||n],ARRAY[1::bigint] FROM generate_series(1,200000) n;
         INSERT INTO psyche_seat.edges
         SELECT {id},'source:'||n,n FROM generate_series(1,200000) n;
         COMMIT;
         ANALYZE psyche_seat.sources; ANALYZE psyche_seat.records;
         ANALYZE psyche_seat.completions; ANALYZE psyche_seat.edges;"
    ))
    .await
    .unwrap();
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
