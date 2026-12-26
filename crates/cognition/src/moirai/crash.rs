// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1

use super::{Moirai, answer, fixture, seat::Seat, tests::citations};
use psyche_outlets::{
    At, Owner,
    commit::{Claimed, Commit, Committed, Proposal, Record, Step},
    run::{Asked, Runs, Todo, Worker},
    seat_test::block,
};
use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::{self, Child, Command},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const HOLD: u64 = 100;
const TRIES: u8 = 3;
const TIMEOUT: Duration = Duration::from_secs(15);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = env::current_dir()
                .unwrap()
                .join(format!(".moirai-crash-{}-{id}", process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create {path:?}: {e}"),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        // Reap even on a failed assertion, before the scratch directory goes away.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Process {
    fn spawn(dir: &Path, mode: &str, now: At) -> Self {
        // libtest omits the crate name, but includes any enclosing test modules.
        let (_, module) = module_path!().split_once("::").unwrap();
        Self(
            Command::new(env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg(format!("{module}::restart_at_each_boundary"))
                .env("MOIRAI_CRASH_DIR", dir)
                .env("MOIRAI_CRASH_MODE", mode)
                .env("MOIRAI_CRASH_TIME", now.0.to_string())
                .spawn()
                .unwrap(),
        )
    }

    fn kill_at(dir: &Path, mode: &str, now: At) {
        let marker = dir.join("paused");
        let mut child = Self::spawn(dir, mode, now);
        let start = Instant::now();
        while !marker.exists() {
            assert_eq!(child.0.try_wait().unwrap(), None, "child exited at {mode}");
            assert!(start.elapsed() < TIMEOUT, "timeout at {mode}");
            thread::sleep(Duration::from_millis(5));
        }
        child.0.kill().unwrap();
        assert!(!child.0.wait().unwrap().success());
        fs::remove_file(marker).unwrap();
    }

    fn finish(mut self) {
        let start = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert!(status.success(), "contender exited with {status}");
                return;
            }
            assert!(start.elapsed() < TIMEOUT, "contender timed out");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn pause(dir: &Path) -> ! {
    fs::File::create(dir.join("paused")).unwrap();
    thread::sleep(TIMEOUT * 2);
    panic!("parent failed to kill the child");
}

fn open(dir: &Path, pause_commit: bool) -> (Arc<Seat>, Moirai, Owner) {
    let mut seat = Seat::open(dir);
    if pause_commit {
        seat.pause_before_publish();
    }
    let seat = Arc::new(seat);
    block(seat.start("moirai")).unwrap();
    let (worker, owner, _) = fixture(seat.clone());
    (seat, worker, owner)
}

fn records(seat: &Seat, owner: &Owner) -> Vec<Record> {
    block(seat.read("moirai", owner, 0, usize::MAX)).unwrap()
}

fn next(worker: &Moirai, owner: &Owner, now: At) -> (Step, Runs) {
    let Some(Todo::Ask(step, runs)) = block(worker.next(owner, now)).unwrap() else {
        panic!("expected a private run");
    };
    (step, runs)
}

fn scripted_proposal(worker: &Moirai, step: &Step, runs: &Runs, verify: bool) -> Proposal {
    assert!(runs.others.is_empty(), "expected one run per Moirai step");
    let asked = Asked {
        run: &runs.first,
        answer: &answer(verify),
    };
    let proposal = worker.read(step, &[asked]).unwrap();
    assert_eq!(proposal.kind, if verify { "memory" } else { "draft" });
    assert_eq!(proposal.made_from, citations(step.basis[0].revision));
    proposal
}

fn run_child(dir: &Path) {
    let mode = env::var("MOIRAI_CRASH_MODE").unwrap();
    let now = At(env::var("MOIRAI_CRASH_TIME").unwrap().parse().unwrap());
    let (seat, worker, owner) = open(dir, mode == "publishing");
    let verify = !records(&seat, &owner).is_empty();
    let (step, runs) = next(&worker, &owner, now);
    let claim = match block(seat.claim(step.clone(), now, HOLD, TRIES)).unwrap() {
        Claimed::Yours(c) => c,
        Claimed::Held(until) if mode == "race" => {
            assert_eq!(until, At(now.0 + HOLD));
            fs::File::create_new(dir.join("held")).unwrap();
            return;
        }
        other => panic!("unexpected claim for {step:?}: {other:?}"),
    };
    if mode == "race" {
        // Keep the winner's lease live until the other process has tried it.
        let start = Instant::now();
        while !dir.join("held").exists() {
            assert!(start.elapsed() < TIMEOUT, "second worker never saw Held");
            thread::sleep(Duration::from_millis(5));
        }
    }
    if mode == "claimed" {
        pause(dir);
    }
    let proposal = scripted_proposal(&worker, &step, &runs, verify);
    if mode == "proposed" {
        pause(dir);
    }
    // Withhold the receipt from the driver even though the seat has published.
    let receipt = block(async {
        let result = seat.commit(claim, proposal).await.unwrap();
        if mode == "published" {
            assert!(matches!(result, Committed::Written(_)));
            pause(dir);
        }
        result
    });
    assert_eq!(mode, "race");
    assert!(matches!(receipt, Committed::Written(_)));
}

fn write_step(dir: &Path, now: At, verify: bool) {
    let (seat, worker, owner) = open(dir, false);
    let (step, runs) = next(&worker, &owner, now);
    let Claimed::Yours(claim) = block(seat.claim(step.clone(), now, HOLD, TRIES)).unwrap() else {
        panic!("could not resume {step:?}");
    };
    let proposal = scripted_proposal(&worker, &step, &runs, verify);
    assert!(matches!(
        block(seat.commit(claim, proposal)).unwrap(),
        Committed::Written(_)
    ));
}

fn check_complete(dir: &Path, attempted: Step, now: At) {
    let (seat, worker, owner) = open(dir, false);
    assert!(block(worker.next(&owner, now)).unwrap().is_none());
    assert_eq!(
        block(seat.claim(attempted, now, HOLD, TRIES)).unwrap(),
        Claimed::Already
    );
    let rows = records(&seat, &owner);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].proposal.kind, "draft");
    assert_eq!(rows[1].proposal.kind, "memory");
    for row in &rows {
        assert_eq!(row.proposal.made_from, citations(1));
        assert_eq!(row.proposal.body.0, super::tests::stored().to_string());
    }
    assert!(rows[0].seq < rows[1].seq);
    assert_ne!(rows[0].key, rows[1].key);
}

#[test]
fn restart_at_each_boundary() {
    if let Some(dir) = env::var_os("MOIRAI_CRASH_DIR") {
        return run_child(Path::new(&dir));
    }
    for verify in [false, true] {
        for mode in ["claimed", "proposed", "publishing", "published"] {
            let scratch = Scratch::new();
            let dir = &scratch.0;
            if verify {
                write_step(dir, At(0), false);
            }
            let now = At(1);
            let retry = At(now.0 + HOLD + 1);
            let (seat, worker, owner) = open(dir, false);
            let (attempted, _) = next(&worker, &owner, now);
            let before = records(&seat, &owner);
            Process::kill_at(dir, mode, now);

            let (seat, worker, owner) = open(dir, false);
            let after = records(&seat, &owner);
            let claim = block(seat.claim(attempted.clone(), now, HOLD, TRIES)).unwrap();
            if mode == "published" {
                assert_eq!(claim, Claimed::Already);
                assert_eq!(after.len(), before.len() + 1);
                assert_eq!(after.last().unwrap().key, attempted.key);
            } else {
                assert_eq!(after, before);
                assert_eq!(claim, Claimed::Held(At(now.0 + HOLD)));
                assert_eq!(next(&worker, &owner, retry).0, attempted);
                write_step(dir, retry, verify);
            }
            if !verify {
                write_step(dir, retry, true);
            }
            check_complete(dir, attempted, retry);
        }
    }
}

#[test]
fn successive_process_deaths_exhaust_the_source() {
    let scratch = Scratch::new();
    let dir = &scratch.0;
    for attempt in 0..TRIES {
        Process::kill_at(dir, "claimed", At(u64::from(attempt) * (HOLD + 1)));
    }
    let now = At(u64::from(TRIES) * (HOLD + 1));
    let (seat, worker, owner) = open(dir, false);
    assert!(records(&seat, &owner).is_empty());
    let (step, _) = next(&worker, &owner, now);
    let Claimed::GiveUp(claim) = block(seat.claim(step.clone(), now, HOLD, TRIES)).unwrap() else {
        panic!("expected GiveUp after {TRIES} deaths");
    };
    let proposal = worker.give_up(&step);
    assert_eq!(proposal.kind, "give_up");
    assert!(matches!(
        block(seat.commit(claim, proposal.clone())).unwrap(),
        Committed::Written(_)
    ));
    let (seat, worker, owner) = open(dir, false);
    assert_eq!(
        block(seat.claim(step, now, HOLD, TRIES)).unwrap(),
        Claimed::Already
    );
    assert!(block(worker.next(&owner, now)).unwrap().is_none());
    let rows = records(&seat, &owner);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].proposal, proposal);
}

#[test]
fn two_processes_contend_for_one_source() {
    let scratch = Scratch::new();
    let dir = &scratch.0;
    let (_, worker, owner) = open(dir, false);
    let (step, _) = next(&worker, &owner, At(0));
    let first = Process::spawn(dir, "race", At(0));
    let second = Process::spawn(dir, "race", At(0));
    first.finish();
    second.finish();
    assert!(dir.join("held").exists());
    write_step(dir, At(1), true);
    check_complete(dir, step, At(2));
}
