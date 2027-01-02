// SPDX-License-Identifier: AGPL-3.0-only
//! Reproducible end-to-end PostgreSQL 18 benchmark for `PostgresSeat`.
//!
//! Run against a disposable PostgreSQL 18 server with production durability
//! (`fsync=on`, `synchronous_commit=on`, `full_page_writes=on`):
//!
//! ```sh
//! PGHOST=... PGUSER=... PGDATABASE=... \
//!   cargo run --locked --release -p psys-ledger-pg --example seat_speed -- --rounds 7
//! ```
use psys_ledger_pg::PostgresSeat;
use psys_outlets::commit::{Claimed, Commit, Committed, Proposal, RecordReader, Step, StepKey};
use psys_types::{At, Json, Owner, SourceRef};
use std::{
    env,
    path::Path,
    time::{Duration, Instant, SystemTime},
};
use tokio_postgres::{Client, Config, NoTls};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const ENGINE: &str = "bench";

fn pg_config() -> Config {
    let required = |key| {
        env::var(key)
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| panic!("{key} is required"))
    };
    let host = required("PGHOST");
    let mut config = Config::new();
    if Path::new(&host).is_absolute() {
        config.host_path(&host);
    } else {
        config.host(&host);
    }
    config
        .user(required("PGUSER"))
        .dbname(required("PGDATABASE"));
    if let Ok(port) = env::var("PGPORT") {
        config.port(port.parse().expect("invalid PGPORT"));
    }
    if let Ok(password) = env::var("PGPASSWORD") {
        config.password(password);
    }
    config
}

fn unique_name(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}_{}_{nanos}", std::process::id())
}

async fn verify_server(config: &Config) -> Result<Client> {
    let (client, driver) = config.connect(NoTls).await?;
    tokio::spawn(driver);
    let row = client
        .query_one(
            "SELECT current_setting('server_version_num')::integer / 10000,
                    current_setting('fsync'),
                    current_setting('synchronous_commit'),
                    current_setting('full_page_writes')",
            &[],
        )
        .await?;
    let major: i32 = row.get(0);
    assert_eq!(major, 18, "expected PostgreSQL 18, got {major}");
    for (idx, setting) in [
        (1, "fsync"),
        (2, "synchronous_commit"),
        (3, "full_page_writes"),
    ] {
        let value: String = row.get(idx);
        assert_eq!(value, "on", "expected {setting}=on, got {value}");
    }
    Ok(client)
}

fn owner() -> Owner {
    Owner::new("bench", "person", "agent").unwrap()
}

fn make_proposals(batch_size: usize, round: usize) -> Vec<Proposal> {
    let shared = SourceRef {
        id: format!("shared:{round}"),
        revision: 1,
    };
    (0..batch_size)
        .map(|i| Proposal {
            kind: "note".into(),
            at: At(1_000 + i as u64),
            body: Json(format!(
                "{{\"round\":{round},\"item\":{i},\"text\":\"benchmark payload\"}}"
            )),
            made_from: vec![
                shared.clone(),
                SourceRef {
                    id: format!("src:{round}:{i}"),
                    revision: 1,
                },
            ],
        })
        .collect()
}

fn summarize(label: &str, mut samples: Vec<Duration>, errors: usize, verified_rows: u64) {
    samples.sort_unstable();
    let n = samples.len();
    let median = samples[n / 2];
    let min = samples[0];
    let max = samples[n - 1];
    let fmt = |d: Duration| {
        let us = d.as_secs_f64() * 1_000_000.0;
        if us >= 1_000.0 {
            format!("{:.3} ms", us / 1_000.0)
        } else {
            format!("{:.1} us", us)
        }
    };
    println!(
        "{label:<22} n={n:<4} median={:<11} range=[{} .. {}] errors={errors} verified={verified_rows}",
        fmt(median),
        fmt(min),
        fmt(max),
    );
}

async fn bench_commits(config: &Config, db: &Client, sizes: &[usize], rounds: usize) -> Result<()> {
    let who = owner();
    for &size in sizes {
        let seat_name = unique_name(&format!("commit_{size}"));
        let seat = PostgresSeat::open(config.clone(), &seat_name)
            .await
            .map_err(|e| e.0)?;
        seat.start(ENGINE).await.map_err(|e| e.0)?;
        let seat_id = seat.product_seat_id();

        let mut errors = 0usize;
        let mut samples = Vec::with_capacity(rounds);
        let mut expected_records = 0u64;
        let mut expected_edges = 0u64;

        // Warmup rounds to settle caches and generic plans.
        let warmup = 3;
        for round in 0..(warmup + rounds) {
            let proposals = make_proposals(size, round);
            let step = Step {
                engine: ENGINE.into(),
                owner: who.clone(),
                key: StepKey(format!("step:{size}:{round}")),
                basis: vec![SourceRef {
                    id: format!("basis:{round}"),
                    revision: 1,
                }],
                seen: None,
            };
            let Claimed::Yours(claim) = seat
                .claim(step, At(100), 60_000, 3)
                .await
                .map_err(|e| e.0)?
            else {
                errors += 1;
                continue;
            };
            let start = Instant::now();
            let outcome = seat.commit(claim, proposals).await;
            let elapsed = start.elapsed();
            match outcome {
                Ok(Committed::Written(seqs)) if seqs.len() == size => {
                    expected_records += size as u64;
                    expected_edges += (size as u64) * 2;
                    if round >= warmup {
                        samples.push(elapsed);
                    }
                }
                Ok(other) => {
                    eprintln!("unexpected commit outcome for size={size} round={round}: {other:?}");
                    errors += 1;
                }
                Err(err) => {
                    eprintln!("commit error for size={size} round={round}: {err:?}");
                    errors += 1;
                }
            }
        }

        // Verify actual persisted rows in PostgreSQL (Check #4 & Check #7).
        let row = db
            .query_one(
                "SELECT (SELECT count(*) FROM psyche_seat.records WHERE seat=$1),
                        (SELECT count(*) FROM psyche_seat.edges WHERE seat=$1),
                        (SELECT count(*) FROM psyche_seat.completions WHERE seat=$1)",
                &[&seat_id],
            )
            .await?;
        let actual_records: i64 = row.get(0);
        let actual_edges: i64 = row.get(1);
        let actual_completions: i64 = row.get(2);
        assert_eq!(
            actual_records as u64, expected_records,
            "record count mismatch"
        );
        assert_eq!(actual_edges as u64, expected_edges, "edge count mismatch");
        assert_eq!(
            actual_completions as usize,
            warmup + rounds - errors,
            "completion count mismatch"
        );
        assert_eq!(errors, 0, "benchmark observed errors");
        summarize(
            &format!("commit(size={size})"),
            samples,
            errors,
            expected_records,
        );
    }
    Ok(())
}

async fn bench_reads_and_claims(config: &Config, db: &Client, rounds: usize) -> Result<()> {
    let who = owner();
    let seat_name = unique_name("reads");
    let seat = PostgresSeat::open(config.clone(), &seat_name)
        .await
        .map_err(|e| e.0)?;
    seat.start(ENGINE).await.map_err(|e| e.0)?;

    // Populate 200 records across 20 commits (10 each) and withdraw 1 source.
    for round in 0..20 {
        let step = Step {
            engine: ENGINE.into(),
            owner: who.clone(),
            key: StepKey(format!("seed:{round}")),
            basis: vec![],
            seen: None,
        };
        let Claimed::Yours(claim) = seat
            .claim(step, At(100), 60_000, 3)
            .await
            .map_err(|e| e.0)?
        else {
            panic!("seed claim failed");
        };
        let Committed::Written(seqs) = seat
            .commit(claim, make_proposals(10, round))
            .await
            .map_err(|e| e.0)?
        else {
            panic!("seed commit failed");
        };
        assert_eq!(seqs.len(), 10);
    }
    seat.withdraw("shared:0").await.map_err(|e| e.0)?;
    // Refresh planner statistics as autovacuum does in steady state.
    db.batch_execute(
        "ANALYZE psyche_seat.records; ANALYZE psyche_seat.completions;
         ANALYZE psyche_seat.sources; ANALYZE psyche_seat.edges;",
    )
    .await?;

    let read_rounds = rounds.max(100);
    let warmup = 10;

    // 1. read(limit=20)
    let mut read_samples = Vec::with_capacity(read_rounds);
    let mut read_errors = 0usize;
    let mut total_rows = 0u64;
    for i in 0..(warmup + read_rounds) {
        let start = Instant::now();
        match seat.read(ENGINE, &who, 100, 20).await {
            Ok(rows) if rows.len() == 20 && rows[0].seq == 101 && rows[19].seq == 120 => {
                total_rows += rows.len() as u64;
                if i >= warmup {
                    read_samples.push(start.elapsed());
                }
            }
            other => {
                eprintln!("unexpected read result: {other:?}");
                read_errors += 1;
            }
        }
    }
    assert_eq!(read_errors, 0);
    summarize("read(limit=20)", read_samples, read_errors, total_rows);

    // 2. done(limit=20)
    let mut done_samples = Vec::with_capacity(read_rounds);
    let mut done_errors = 0usize;
    let mut total_done = 0u64;
    for i in 0..(warmup + read_rounds) {
        let start = Instant::now();
        match seat.done(ENGINE, &who, 0, 20).await {
            Ok(rows) if rows.len() == 20 => {
                total_done += rows.len() as u64;
                if i >= warmup {
                    done_samples.push(start.elapsed());
                }
            }
            other => {
                eprintln!("unexpected done result: {other:?}");
                done_errors += 1;
            }
        }
    }
    assert_eq!(done_errors, 0);
    summarize("done(limit=20)", done_samples, done_errors, total_done);

    // 3. fallen(10 refs)
    let probe: Vec<SourceRef> = (0..10)
        .map(|i| SourceRef {
            id: format!("record:{}", i + 1),
            revision: 1,
        })
        .collect();
    let mut fallen_samples = Vec::with_capacity(read_rounds);
    let mut fallen_errors = 0usize;
    let mut total_fallen = 0u64;
    for i in 0..(warmup + read_rounds) {
        let start = Instant::now();
        match seat.fallen(&probe).await {
            Ok(found) if found.len() == 10 => {
                total_fallen += found.len() as u64;
                if i >= warmup {
                    fallen_samples.push(start.elapsed());
                }
            }
            other => {
                eprintln!("unexpected fallen result: {other:?}");
                fallen_errors += 1;
            }
        }
    }
    assert_eq!(fallen_errors, 0);
    summarize(
        "fallen(10 refs)",
        fallen_samples,
        fallen_errors,
        total_fallen,
    );

    // 4. claim (fresh steps)
    let claim_rounds = rounds.max(25);
    let mut claim_samples = Vec::with_capacity(claim_rounds);
    let mut claim_errors = 0usize;
    let mut claims_ok = 0u64;
    for i in 0..(warmup + claim_rounds) {
        let step = Step {
            engine: ENGINE.into(),
            owner: who.clone(),
            key: StepKey(format!("claim-bench:{i}")),
            basis: vec![SourceRef {
                id: format!("claim-src:{i}"),
                revision: 1,
            }],
            seen: None,
        };
        let start = Instant::now();
        match seat.claim(step, At(100), 60_000, 3).await {
            Ok(Claimed::Yours(_)) => {
                claims_ok += 1;
                if i >= warmup {
                    claim_samples.push(start.elapsed());
                }
            }
            other => {
                eprintln!("unexpected claim result: {other:?}");
                claim_errors += 1;
            }
        }
    }
    assert_eq!(claim_errors, 0);
    summarize("claim(1 basis)", claim_samples, claim_errors, claims_ok);

    Ok(())
}

/// Separate unreported diagnostic measuring the WAL fsync floor on this host.
async fn profile_wal_floor(config: &Config) -> Result<()> {
    let (mut client, driver) = config.connect(NoTls).await?;
    tokio::spawn(driver);
    let seat_name = unique_name("wal_floor");
    let seat = PostgresSeat::open(config.clone(), &seat_name)
        .await
        .map_err(|e| e.0)?;
    let seat_id = seat.product_seat_id();
    let stmt = client
        .prepare("UPDATE psyche_seat.seats SET fence = fence + 1 WHERE id = $1 RETURNING fence")
        .await?;
    let mut samples = Vec::with_capacity(50);
    for i in 0..55 {
        let start = Instant::now();
        let tx = client.transaction().await?;
        tx.batch_execute("SET LOCAL synchronous_commit=on").await?;
        let _: i64 = tx.query_one(&stmt, &[&seat_id]).await?.get(0);
        tx.commit().await?;
        if i >= 5 {
            samples.push(start.elapsed());
        }
    }
    summarize("wal_floor(1-row tx)", samples, 0, 50);
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut rounds: usize = 7;
    let mut sizes: Vec<usize> = vec![1, 2, 10, 100, 1000];
    let mut profile = false;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--rounds" => {
                rounds = args.next().expect("missing --rounds value").parse()?;
            }
            "--sizes" => {
                let raw = args.next().expect("missing --sizes value");
                sizes = raw
                    .split(',')
                    .map(|s| s.trim().parse::<usize>())
                    .collect::<std::result::Result<Vec<_>, _>>()?;
            }
            "--profile" => {
                profile = true;
            }
            other => {
                return Err(format!("unknown argument: {other}").into());
            }
        }
    }

    let config = pg_config();
    let db = verify_server(&config).await?;
    if profile {
        profile_wal_floor(&config).await?;
    }
    bench_commits(&config, &db, &sizes, rounds).await?;
    bench_reads_and_claims(&config, &db, rounds).await?;
    Ok(())
}
