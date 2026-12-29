// SPDX-License-Identifier: AGPL-3.0-only
//! Run serially under tests/live.sh. Each cut restarts the entire private server.
mod common;

use common::{client, config, name};
use psyche_outlets::{At, Json, Owner, commit::*, outlets::SourceRef};
use psyche_seat_pg::PostgresSeat;
use std::{
    env,
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime},
};
use tokio::runtime::Runtime;

const ENGINE: &str = "proof";

async fn incarnation() -> SystemTime {
    client()
        .await
        .query_one("SELECT pg_postmaster_start_time()", &[])
        .await
        .unwrap()
        .get(0)
}

fn restart() {
    assert!(
        Command::new("bash")
            .args(["tests/live.sh", "restart"])
            .status()
            .unwrap()
            .success()
    );
}

#[derive(Clone, Copy)]
enum Cut {
    Before,
    Timed(Duration),
    Returned,
    Reported,
}

enum Outcome<T> {
    Before,
    During,
    Returned,
    Reported(T, Duration),
}

impl<T> Outcome<T> {
    fn acknowledged(&self) -> bool {
        matches!(self, Self::Reported(..) | Self::Returned)
    }
}

async fn interrupt<T>(cut: Cut, write: impl Future<Output = Result<T, Unsure>>) -> Outcome<T> {
    let original = incarnation().await;
    let outcome = match cut {
        Cut::Before => {
            restart();
            Outcome::Before
        }
        Cut::Returned => {
            // Withhold the receipt even though the call succeeded.
            drop(write.await.unwrap());
            restart();
            Outcome::Returned
        }
        Cut::Reported => {
            let start = Instant::now();
            let receipt = Outcome::Reported(write.await.unwrap(), start.elapsed());
            restart();
            receipt
        }
        Cut::Timed(delay) => {
            let start = Instant::now();
            let killer = thread::spawn(move || {
                thread::sleep(delay.saturating_sub(start.elapsed()));
                restart();
            });
            let result = write.await;
            let elapsed = start.elapsed();
            killer.join().unwrap();
            // Docker startup and scheduling can let a receipt beat the kill.
            match result {
                Ok(receipt) => Outcome::Reported(receipt, elapsed),
                Err(Unsure(error)) => {
                    assert!(elapsed >= delay, "write failed before kill: {error}");
                    Outcome::During
                }
            }
        }
    };
    assert_ne!(original, incarnation().await, "same postmaster after kill");
    outcome
}

fn sweep<T>(label: &str, trial: impl AsyncFn(Cut) -> Outcome<T>) {
    let rt = Runtime::new().unwrap();
    let mut seed = env::var("SEAT_KIT_SEED").map_or(137_u64, |s| s.parse().unwrap());
    let samples = if env::var_os("SEAT_KIT_LONG").is_some() {
        80
    } else {
        8
    };
    eprintln!("{label} seed={seed} samples={samples}");
    let mut counts = [0; 4];
    let mut window = Duration::ZERO;
    for i in 0..samples + 3 {
        let cut = match i {
            0 => Cut::Reported,
            1 => Cut::Before,
            2 => Cut::Returned,
            _ => {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let fraction = (i - 3) * 1000 + (seed >> 32) % 1000;
                let delay = window.mul_f64(fraction as f64 / (samples * 1000) as f64);
                eprintln!("{label} sample={} window={window:?} delay={delay:?}", i - 3);
                Cut::Timed(delay)
            }
        };
        match rt.block_on(trial(cut)) {
            Outcome::Before => counts[0] += 1,
            Outcome::During => counts[1] += 1,
            Outcome::Returned => counts[2] += 1,
            Outcome::Reported(_, elapsed) => {
                counts[3] += 1;
                if i == 0 {
                    window = elapsed;
                }
            }
        }
    }
    for (phase, count) in ["before", "during", "returned", "reported"]
        .into_iter()
        .zip(counts)
    {
        eprintln!("{label} server SIGKILL {phase}={count}");
    }
    assert!(!counts.contains(&0), "{label} missed a phase");
}

fn owner() -> Owner {
    Owner::new("test", "person", "agent").unwrap()
}

fn step(key: &str) -> Step {
    Step {
        engine: ENGINE.into(),
        owner: owner(),
        key: StepKey(key.into()),
        basis: vec![],
        seen: None,
    }
}

fn source(id: impl Into<String>) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

fn note(text: &str, made_from: Vec<SourceRef>) -> Proposal {
    Proposal {
        kind: "note".into(),
        at: At(1),
        body: Json(format!("\"{text}\"")),
        made_from,
    }
}

async fn open(id: &str) -> PostgresSeat {
    assert_eq!(
        env::var("SEAT_DISPOSABLE_HOST").as_deref(),
        Ok("1"),
        "set SEAT_DISPOSABLE_HOST=1 on a host where this script may create and kill its own container"
    );
    let run = std::path::PathBuf::from(env::var_os("SEAT_RUN_DIR").unwrap());
    assert!(run.join("container").is_file());
    assert_eq!(
        run.join("socket").as_os_str(),
        env::var_os("PGHOST").unwrap()
    );
    PostgresSeat::open(config(), id).await.unwrap()
}

async fn acquire(seat: &PostgresSeat, key: &str, now: u64) -> Claim {
    match seat.claim(step(key), At(now), 100, 3).await.unwrap() {
        Claimed::Yours(c) => c,
        other => panic!("expected fresh claim for {key}, got {other:?}"),
    }
}

async fn rows(seat: &PostgresSeat) -> Vec<Record> {
    seat.read(ENGINE, &owner(), 0, 100_000).await.unwrap()
}

async fn done(seat: &PostgresSeat) -> Vec<(u64, StepKey)> {
    seat.done(ENGINE, &owner(), 0, 100).await.unwrap()
}

async fn check_batch(seat: &PostgresSeat, expected: &[Proposal], numbers: &[u64]) {
    let records = rows(seat).await;
    assert_eq!(records.len(), expected.len(), "partial or duplicate batch");
    for ((row, proposal), &seq) in records.iter().zip(expected).zip(numbers) {
        assert_eq!(row.seq, seq);
        assert_eq!(row.engine, ENGINE);
        assert_eq!(row.owner, owner());
        assert_eq!(row.key, step("once").key);
        assert!(&row.proposal == proposal, "incomplete or reordered record");
    }
    assert_eq!(
        done(seat).await,
        [(*numbers.last().unwrap(), step("once").key)]
    );
}

async fn commit_trial(cut: Cut, count: usize) -> Outcome<Committed> {
    let id = name("commit");
    let seat = open(&id).await;
    seat.start(ENGINE).await.unwrap();
    let claim = acquire(&seat, "once", 0).await;
    let fence = claim.fence();
    let mut expected: Vec<_> = (0..count)
        .map(|i| {
            let body = format!("{i} {}", "x".repeat(24 * 1024 * 1024 / count));
            note(&body, vec![source(format!("input-{i}"))])
        })
        .collect();
    let numbers: Vec<_> = (1..=count as u64).collect();
    let outcome = interrupt(cut, seat.commit(claim, expected.clone())).await;
    let recovered = open(&id).await;
    if let Outcome::Reported(receipt, _) = &outcome {
        assert_eq!(receipt, &Committed::Written(numbers.clone()));
    }
    if outcome.acknowledged() {
        check_batch(&recovered, &expected, &numbers).await;
    }
    match recovered
        .claim(step("once"), At(101), 100, 3)
        .await
        .unwrap()
    {
        Claimed::Already => assert!(!matches!(outcome, Outcome::Before)),
        Claimed::Yours(retry) => {
            assert!(!outcome.acknowledged(), "lost successful commit");
            assert!(retry.fence() > fence);
            assert!(rows(&recovered).await.is_empty() && done(&recovered).await.is_empty());
            for proposal in &mut expected {
                proposal.at = At(101);
            }
            assert_eq!(
                recovered.commit(retry, expected.clone()).await.unwrap(),
                Committed::Written(numbers.clone())
            );
        }
        other => panic!("unexpected claim after recovery: {other:?}"),
    }
    let again = open(&id).await;
    assert_eq!(
        again.claim(step("once"), At(202), 100, 3).await.unwrap(),
        Claimed::Already
    );
    check_batch(&again, &expected, &numbers).await;
    outcome
}

#[test]
#[ignore = "requires managed disposable PostgreSQL"]
fn single_record() {
    sweep("commit", async |cut| commit_trial(cut, 1).await);
}

#[test]
#[ignore = "requires managed disposable PostgreSQL"]
fn multi_record() {
    sweep("batch", async |cut| commit_trial(cut, 3).await);
}

async fn append(seat: &PostgresSeat, key: &str, proposals: Vec<Proposal>, first: u64) {
    let claim = acquire(seat, key, 0).await;
    let expected = first..first + proposals.len() as u64;
    let Committed::Written(receipt) = seat.commit(claim, proposals).await.unwrap() else {
        panic!("failed to append {key}")
    };
    assert!(receipt.into_iter().eq(expected));
}

async fn check_hidden(seat: &PostgresSeat, chain: &[SourceRef], live: &[Record]) {
    assert!(rows(seat).await == live, "withdrawn content readable");
    assert!(seat.fallen(chain).await.unwrap() == chain);
    let falls = seat.fallen_since(0, chain.len() + 1).await.unwrap();
    assert!(falls.iter().map(|(n, s)| (*n, s)).eq((1..).zip(chain)));
    for index in [0, 1, 2, chain.len() - 1] {
        let mut reuse = step("reuse");
        reuse.basis.push(chain[index].clone());
        assert_eq!(
            seat.claim(reuse, At(101), 100, 3).await.unwrap(),
            Claimed::No(Refusal::Withdrawn)
        );
    }
}

async fn check_bodies(id: &str, original: &[Record], fallen: bool) {
    let raw = client()
        .await
        .query(
            "SELECT seq, body FROM psyche_seat.records r
             JOIN psyche_seat.seats s ON r.seat=s.id WHERE s.name=$1 ORDER BY seq",
            &[&id],
        )
        .await
        .unwrap();
    assert_eq!(raw.len(), original.len());
    for (index, (row, record)) in raw.iter().zip(original).enumerate() {
        assert_eq!(row.get::<_, i64>(0) as u64, record.seq);
        let expected = if fallen && index + 1 < original.len() {
            ""
        } else {
            record.proposal.body.0.as_str()
        };
        assert!(row.get::<_, &str>(1) == expected, "body at {}", record.seq);
    }
}

async fn withdrawal_trial(cut: Cut) -> Outcome<()> {
    const LAST: u64 = 16_386;
    let id = name("withdraw");
    let seat = open(&id).await;
    seat.start(ENGINE).await.unwrap();
    let root = source("journal");
    seat.register_source(&root).await.unwrap();
    append(&seat, "line", vec![note("line", vec![root.clone()])], 1).await;
    append(
        &seat,
        "copy",
        vec![note("copy", vec![source("record:1")])],
        2,
    )
    .await;
    let leaves = (3..=LAST)
        .map(|i| note(&format!("summary {i}"), vec![source("record:2")]))
        .collect();
    append(&seat, "summaries", leaves, 3).await;
    append(&seat, "independent", vec![note("live", vec![])], LAST + 1).await;
    let original = rows(&seat).await;
    assert_eq!(original.len(), LAST as usize + 1);
    let completions = done(&seat).await;
    assert_eq!(completions.len(), 4);
    let mut chain = vec![root];
    chain.extend((1..=LAST).map(|i| source(format!("record:{i}"))));
    let outcome = interrupt(cut, seat.withdraw("journal")).await;
    let recovered = open(&id).await;
    let mut live = original[LAST as usize..].to_vec();
    // Inspect both streams before an idempotent retry could hide a torn update.
    let standing = recovered.fallen_since(0, 1).await.unwrap().is_empty();
    check_bodies(&id, &original, !standing).await;
    if standing {
        assert!(!outcome.acknowledged(), "lost successful withdrawal");
        assert!(rows(&recovered).await == original);
        assert!(recovered.fallen(&chain).await.unwrap().is_empty());
    } else {
        assert!(!matches!(outcome, Outcome::Before));
        check_hidden(&recovered, &chain, &live).await;
    }
    recovered.withdraw("journal").await.unwrap();
    check_bodies(&id, &original, true).await;
    check_hidden(&recovered, &chain, &live).await;
    assert_eq!(done(&recovered).await, completions);
    let later = note("later", vec![]);
    append(&recovered, "later", vec![later.clone()], LAST + 2).await;
    live.push(Record {
        seq: LAST + 2,
        engine: ENGINE.into(),
        owner: owner(),
        key: step("later").key,
        proposal: later,
    });
    check_hidden(&open(&id).await, &chain, &live).await;
    outcome
}

#[test]
#[ignore = "requires managed disposable PostgreSQL"]
fn permanent_withdrawal() {
    sweep("withdraw", withdrawal_trial);
}

async fn publish(seat: &PostgresSeat, claim: Claim, body: &str) -> Committed {
    seat.commit(claim, vec![note(body, vec![])]).await.unwrap()
}

#[test]
#[ignore = "requires managed disposable PostgreSQL"]
fn pending_and_superseded_claims() {
    Runtime::new().unwrap().block_on(async {
        let id = name("fences");
        let seat = open(&id).await;
        seat.start(ENGINE).await.unwrap();
        let stopped = acquire(&seat, "stopped", 0).await;
        let generation = seat.stop(ENGINE).await.unwrap();
        assert!(generation > stopped.generation());
        seat.start(ENGINE).await.unwrap();
        let expired = acquire(&seat, "takeover", 0).await;
        let successor = acquire(&seat, "takeover", 101).await;
        let finished = acquire(&seat, "done", 101).await;
        let replay = Claim::issue(
            finished.step().clone(),
            finished.generation(),
            finished.fence(),
        );
        assert_eq!(
            publish(&seat, finished, "original").await,
            Committed::Written(vec![1])
        );
        let pending = acquire(&seat, "pending", 101).await;
        assert!(stopped.fence() < expired.fence());
        assert!(expired.fence() < successor.fence());
        assert!(successor.fence() < replay.fence());
        assert!(replay.fence() < pending.fence());
        seat.register_source(&source("first")).await.unwrap();
        seat.withdraw("first").await.unwrap();
        let original = incarnation().await;
        restart();
        assert_ne!(original, incarnation().await);

        let recovered = open(&id).await;
        assert_eq!(
            publish(&recovered, stopped, "stale generation").await,
            Committed::Refused(Refusal::Stopped)
        );
        assert_eq!(
            publish(&recovered, expired, "stale fence").await,
            Committed::Refused(Refusal::NotHeld)
        );
        assert_eq!(
            publish(&recovered, replay, "replacement").await,
            Committed::Already(vec![1])
        );
        let next = acquire(&recovered, "next", 102).await;
        assert!(next.fence() > pending.fence());
        for (claim, body, seq) in [
            (pending, "pending", 2),
            (successor, "winner", 3),
            (next, "next", 4),
        ] {
            assert_eq!(
                publish(&recovered, claim, body).await,
                Committed::Written(vec![seq])
            );
        }
        recovered.register_source(&source("second")).await.unwrap();
        recovered.withdraw("second").await.unwrap();
        let again = open(&id).await;
        assert_eq!(
            again.fallen_since(0, 3).await.unwrap(),
            [(1, source("first")), (2, source("second"))]
        );
        let records = rows(&again).await;
        assert_eq!(records.len(), 4);
        for (row, body) in records
            .iter()
            .zip(["original", "pending", "winner", "next"])
        {
            assert_eq!(row.proposal, note(body, vec![]));
        }
        assert_eq!(
            done(&again).await,
            [
                (1, step("done").key),
                (2, step("pending").key),
                (3, step("takeover").key),
                (4, step("next").key)
            ]
        );
    });
}
