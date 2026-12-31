// SPDX-License-Identifier: AGPL-3.0-only
use super::{living, support::*};
use psys_outlets::{
    At, BoxFuture, Cancel, Owner,
    commit::*,
    model::*,
    outlets::SourceRef,
    run::{Todo, Worker},
};
use psys_runtime::{
    drive::{Disposition, Driver, DriverSeat, Outcome, Runner, seat::FileSeat},
    host::private::PrivateHost,
};
use psys_world::{Schedule, World};
use serde_json::Value;
use std::{
    env,
    io::{BufRead, BufReader, Write},
    os::unix::process::ExitStatusExt,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};
use tempfile::tempdir;

const MORNING: At = At(START + 10 * HOUR);
const END: At = At(START + DAY);
const LEASE: u64 = 720_000;

fn boundary(name: &str, detail: impl std::fmt::Display) {
    if env::var("WORLD_BOUNDARY").unwrap() == name {
        println!("\nworld:{name} {detail}");
        std::io::stdout().flush().unwrap();
        loop {
            thread::park();
        }
    }
}

struct Interrupted(fn(&Value) -> Value);
struct Stream(Option<String>);

impl Model for Interrupted {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        render(request)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async {
            let answer = (self.0)(&input(wire)).to_string();
            Ok(Box::new(Stream(Some(answer))) as Box<dyn Answering>)
        })
    }
}

impl Answering for Stream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        let Some(mut answer) = self.0.take() else {
            boundary("answering", "partial");
            panic!("unexpected stream");
        };
        answer.pop();
        Box::pin(async { Some(Ok(Piece::Text(answer))) })
    }
}

struct Watch(Arc<FileSeat>);

macro_rules! delegate {
    ($method:ident($($arg:ident: $ty:ty),*) -> $out:ty) => {
        fn $method<'a>(&'a self, $($arg: $ty),*) -> BoxFuture<'a, Result<$out, Unsure>> {
            self.0.$method($($arg),*)
        }
    };
}

impl RecordReader for Watch {
    delegate!(fallen(s: &'a [SourceRef]) -> Vec<SourceRef>);
    delegate!(fallen_since(n: u64, l: usize) -> Vec<(u64, SourceRef)>);
    delegate!(read(e: &'a str, o: &'a Owner, n: u64, l: usize) -> Vec<Record>);
    delegate!(done(e: &'a str, o: &'a Owner, n: u64, l: usize) -> Vec<(u64, StepKey)>);
}

impl Commit for Watch {
    delegate!(start(engine: &'a str) -> u64);
    delegate!(stop(engine: &'a str) -> u64);
    delegate!(release(c: Claim) -> ());
    delegate!(commit(c: Claim, p: Vec<Proposal>) -> Committed);

    fn claim(
        &self,
        step: Step,
        now: At,
        hold: u64,
        tries: u8,
    ) -> BoxFuture<'_, Result<Claimed, Unsure>> {
        Box::pin(async move {
            let result = self.0.claim(step, now, hold, tries).await?;
            if let Claimed::Yours(c) = &result {
                boundary("claimed", format_args!("{} {}", c.generation(), c.fence()));
            }
            Ok(result)
        })
    }
}

impl DriverSeat for Watch {
    delegate!(halted(e: &'a str, o: &'a Owner) -> Option<[StepKey; 3]>);
    delegate!(give_ups(e: &'a str, o: &'a Owner) -> u32);
    delegate!(resume(e: &'a str, o: &'a Owner) -> ());
    delegate!(retry_allowed(c: &'a Claim) -> bool);

    fn finish_step(
        &self,
        c: Claim,
        p: Vec<Proposal>,
        d: Disposition,
    ) -> BoxFuture<'_, Result<Committed, Unsure>> {
        Box::pin(async move {
            boundary("prepared", &c.step().key.0);
            let result = self.0.finish_step(c, p, d).await?;
            if let Committed::Written(seqs) = &result {
                boundary("written", format_args!("{seqs:?}"));
            }
            Ok(result)
        })
    }
}

fn child(home: &Path, phase: &str, now: At) -> String {
    child_of("kills::after_claim", home, phase, now)
}

fn child_of(test: &str, home: &Path, phase: &str, now: At) -> String {
    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.args(["--exact", test, "--nocapture"])
        .env("WORLD_HOME", home)
        .env("WORLD_BOUNDARY", phase)
        .env("WORLD_NOW", now.0.to_string())
        .stdout(Stdio::piped());
    let (send, recv) = mpsc::channel();
    thread::scope(|scope| {
        let (pipe, stdout) = mpsc::channel::<std::process::ChildStdout>();
        scope.spawn(move || {
            for line in BufReader::new(stdout.recv().unwrap()).lines() {
                if let Some(mark) = line.unwrap().strip_prefix("world:") {
                    send.send(mark.to_owned()).unwrap();
                }
            }
        });
        let mut process = cmd.spawn().unwrap();
        pipe.send(process.stdout.take().unwrap()).unwrap();
        let line = recv.recv_timeout(Duration::from_secs(10));
        let resume = phase == "resume" && line.is_ok();
        let killed = if resume { Ok(()) } else { process.kill() };
        let status = process.wait().unwrap();
        let mark = line.unwrap_or_else(|e| panic!("{phase} at {now:?}: {e}, {status}"));
        killed.unwrap();
        if resume {
            assert!(status.success());
        } else {
            assert_eq!(status.signal(), Some(9));
        }
        mark.strip_prefix(&format!("{phase} ")).unwrap().to_owned()
    })
}

#[tokio::test]
async fn after_claim() {
    let Some(home) = env::var_os("WORLD_HOME") else {
        return replay("claimed").await;
    };
    let phase = env::var("WORLD_BOUNDARY").unwrap();
    let now = At(env::var("WORLD_NOW").unwrap().parse().unwrap());
    let model: Arc<dyn Model> = match phase.as_str() {
        "answering" => Arc::new(Interrupted(tell)),
        _ => Arc::new(Storyteller),
    };
    let v = Village::open(Path::new(&home), plan(1), model).await;
    if phase == "resume" {
        report(v.wake(now).await);
        return;
    }
    let schedule = Schedule::new(owner(), v.plan.clone()).unwrap();
    let world = World::new(schedule, v.seat(), "script".into());
    interrupt(&world, v.seat(), &v.host, now, &phase).await;
}

fn report(end: Outcome) {
    match end {
        Outcome::Committed(Committed::Written(seqs)) => {
            let [seq] = seqs[..] else {
                panic!("one record per step: {seqs:?}")
            };
            println!("\nworld:resume {seq}");
        }
        Outcome::Held(until) => println!("\nworld:resume held {}", until.0),
        Outcome::Quiet => println!("\nworld:resume quiet"),
        other => panic!("unexpected wake: {other:?}"),
    }
}

/// Works one step. The process parks at the boundary in question and never comes back.
async fn interrupt(
    worker: &dyn Worker,
    seat: Arc<FileSeat>,
    host: &PrivateHost,
    now: At,
    phase: &str,
) {
    let driver = Driver {
        seat: Arc::new(Watch(seat)),
        host: Runner::Private(host),
        owner: &owner(),
        hold_ms: 1000,
        max_tries: 3,
    };
    let work = driver.work(worker, now, &Cancel::default()).await;
    panic!("missed {phase}: {:?}", work.outcome);
}

#[tokio::test]
async fn mid_answer() {
    replay("answering").await;
}

#[tokio::test]
async fn before_commit() {
    replay("prepared").await;
}

#[tokio::test]
async fn after_commit() {
    replay("written").await;
}

async fn uninterrupted() -> Vec<Record> {
    let home = tempdir().unwrap();
    let v = Village::open(home.path(), plan(1), Arc::new(Storyteller)).await;
    assert_eq!(v.live(END).await, 20);
    v.records().await
}

async fn replay(phase: &str) {
    let home = tempdir().unwrap();
    let v = Village::open(home.path(), plan(1), Arc::new(Storyteller)).await;
    let expected = uninterrupted().await;
    let mut now = MORNING;
    for row in &expected {
        now = now.max(row.proposal.at);
        // Openings have a ready proposal and never enter the model.
        let mode = match (phase, row.proposal.kind.as_str()) {
            ("answering", "world_open") => "claimed",
            _ => phase,
        };
        child(home.path(), mode, now);
        if mode != "written" {
            assert_eq!(
                v.records().await.len() + 1,
                usize::try_from(row.seq).unwrap()
            );
            now.0 += LEASE;
            assert_eq!(child(home.path(), "resume", now), row.seq.to_string());
        }
        assert_eq!(v.records().await.last(), Some(row));
    }
    assert_eq!(child(home.path(), "resume", END), "quiet");
    assert_eq!(v.records().await, expected);
}

#[tokio::test]
async fn takeover_fences_the_dead_holder() {
    let home = tempdir().unwrap();
    let mark = child(home.path(), "claimed", MORNING);
    let (generation, fence) = mark.split_once(' ').unwrap();
    let until = MORNING.0 + LEASE;
    for now in [MORNING, At(until - 1)] {
        assert_eq!(child(home.path(), "resume", now), format!("held {until}"));
    }
    let seat = Arc::new(FileSeat::open(home.path().join("seat")).unwrap());
    let schedule = Schedule::new(owner(), plan(1)).unwrap();
    let world = World::new(schedule, seat.clone(), "script".into());
    let Some(Todo::Ask(step, _)) = world.next(&owner(), At(until)).await.unwrap() else {
        panic!("missing journal");
    };
    let late = Claim::issue(
        step.clone(),
        generation.parse().unwrap(),
        fence.parse().unwrap(),
    );
    let Claimed::Yours(next) = seat.claim(step, At(until), LEASE, 3).await.unwrap() else {
        panic!("no takeover at expiry");
    };
    let proposal = uninterrupted().await.remove(0).proposal;
    assert_eq!(
        seat.commit(late, vec![proposal.clone()]).await.unwrap(),
        Committed::Refused(Refusal::NotHeld)
    );
    assert_eq!(
        seat.commit(next, vec![proposal]).await.unwrap(),
        Committed::Written(vec![1])
    );
}

#[tokio::test]
async fn three_deaths_give_up_only_one_step() {
    let home = tempdir().unwrap();
    let v = Village::open(home.path(), plan(1), Arc::new(Storyteller)).await;
    let mut now = MORNING;
    for _ in 0..3 {
        child(home.path(), "answering", now);
        now.0 += LEASE;
    }
    assert_eq!(child(home.path(), "resume", now), "1");
    assert_eq!(v.settle(now).await, 3);
    assert_eq!(v.live(END).await, 16);
    let rows = v.records().await;
    let mut expected = uninterrupted().await;
    assert_eq!(rows[0].proposal.kind, "world_give_up");
    expected[0].proposal.kind = "world_give_up".into();
    expected[0].proposal.body.0 = "{}".into();
    // A missing journal cannot be a source for later entries or meetings.
    for row in &mut expected[1..] {
        row.proposal.made_from.retain(|s| s.id != "record:1");
    }
    assert_eq!(rows, expected);
}

#[tokio::test]
async fn partial_pending_preserves_commits() {
    let home = tempdir().unwrap();
    let v = Village::open(home.path(), plan(1), Arc::new(Storyteller)).await;
    assert_eq!(v.live(At(START + 13 * HOUR)).await, 12);
    let before = v.records().await;
    // Snapshot has no public hook between staging and rename.
    std::fs::write(home.path().join("seat.pending"), b"{\"engines\":").unwrap();
    assert_eq!(v.records().await, before);
    assert_eq!(child(home.path(), "resume", At(START + 16 * HOUR)), "13");
    assert_eq!(v.live(END).await, 7);
    assert_eq!(v.records().await, uninterrupted().await);
}

#[tokio::test]
async fn a_life_killed_after_each_claim() {
    let Some(home) = env::var_os("WORLD_HOME") else {
        return relive("claimed").await;
    };
    let phase = env::var("WORLD_BOUNDARY").unwrap();
    let now = env::var("WORLD_NOW").unwrap().parse().unwrap();
    let model: Arc<dyn Model> = match phase.as_str() {
        "answering" => Arc::new(Interrupted(living::act)),
        _ => Arc::new(living::Players::default()),
    };
    let town = living::Town::open(Path::new(&home), model, vec![]).await;
    if phase == "resume" {
        return report(town.wake(now).await);
    }
    let worker = town.worker(town.seat());
    interrupt(&worker, town.seat(), &town.host, At(now), &phase).await;
}

#[tokio::test]
async fn a_life_killed_in_each_answer() {
    relive("answering").await;
}

#[tokio::test]
async fn a_life_killed_before_each_commit() {
    relive("prepared").await;
}

#[tokio::test]
async fn a_life_killed_after_each_commit() {
    relive("written").await;
}

/// One day with meetings, killed once at every step.
async fn relive(phase: &str) {
    let players = || Arc::new(living::Players::default());
    let whole = tempdir().unwrap();
    let steady = living::Town::open(whole.path(), players(), vec![]).await;
    steady.live(START, START + DAY).await;
    let expected = steady.records().await;
    assert!(expected.iter().any(|r| r.proposal.kind == "life_close"));

    let home = tempdir().unwrap();
    let town = living::Town::open(home.path(), players(), vec![]).await;
    let run = |phase: &str, now| {
        child_of(
            "kills::a_life_killed_after_each_claim",
            home.path(),
            phase,
            now,
        )
    };
    let mut now = At(START);
    for row in &expected {
        now = now.max(row.proposal.at);
        // Code alone decides these. No model is asked.
        let mode = match (phase, row.proposal.kind.as_str()) {
            ("answering", "life_tick" | "life_open") => "claimed",
            _ => phase,
        };
        run(mode, now);
        if mode != "written" {
            assert_eq!(town.records().await.len() as u64 + 1, row.seq);
            // The dead worker keeps its step until the lease ends.
            let held = run("resume", now);
            now.0 = held.strip_prefix("held ").unwrap().parse().unwrap();
            assert_eq!(run("resume", now), row.seq.to_string());
        }
        assert_eq!(town.records().await.last(), Some(row));
    }
    assert_eq!(run("resume", At(START + DAY)), "quiet");
    assert_eq!(town.records().await, expected);
    assert_eq!(town.life().await, steady.life().await);
}
