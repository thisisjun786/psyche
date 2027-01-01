// SPDX-License-Identifier: AGPL-3.0-only

use super::{Moirai, answer, fixture, seat::Seat, tests::citations};
use psys_outlets::{
    At, Owner,
    commit::{Claimed, Commit, Committed, Proposal, Record, RecordReader, Step, StepKey},
    run::{Asked, Runs, Todo, Worker},
    seat_test::block,
};
use std::{
    env, fs,
    io::{BufRead, BufReader, ErrorKind},
    path::{Path, PathBuf},
    process::{self, Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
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
        let mut command = Command::new(env::current_exe().unwrap());
        if mode == "corrections" {
            // The pair harness scripts only the ordinary two-line conversation.
            command.env_remove("MOIRAI_TEST_PAIR");
        }
        if mode != "race" {
            command.stdout(Stdio::piped());
        }
        Self(
            command
                .args(["--exact", "--nocapture"])
                .arg(format!("{module}::restart_at_each_boundary"))
                .env("MOIRAI_CRASH_DIR", dir)
                .env("MOIRAI_CRASH_MODE", mode)
                .env("MOIRAI_CRASH_TIME", now.0.to_string())
                .spawn()
                .unwrap(),
        )
    }

    fn events(&mut self) -> Receiver<String> {
        let stdout = self.0.stdout.take().unwrap();
        let (send, events) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let line = line.unwrap();
                if let Some(event) = line.strip_prefix("moirai: ")
                    && send.send(event.to_owned()).is_err()
                {
                    break;
                }
            }
        });
        events
    }

    fn kill_at(dir: &Path, mode: &str, now: At) {
        let mut child = Self::spawn(dir, mode, now);
        let events = child.events();
        wait_for_pause(&events, mode, now, TIMEOUT, "no journal growth yet".into())
            .unwrap_or_else(|error| panic!("{error}"));
        let marker = dir.join("paused");
        assert!(marker.exists(), "missing pause marker at {mode}");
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

fn wait_for_pause(
    events: &Receiver<String>,
    mode: &str,
    now: At,
    limit: Duration,
    mut progress: String,
) -> Result<(), String> {
    loop {
        match events.recv_timeout(limit) {
            Ok(event) if event == "paused" => return Ok(()),
            Ok(growth) => progress = growth,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(format!(
                    "child exited at {mode} step {} after {progress}",
                    now.0
                ));
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(format!(
                    "{mode} step {}: no journal growth for {limit:?}, last progress: {progress}",
                    now.0
                ));
            }
        }
    }
}

pub(super) fn pause(dir: &Path) -> ! {
    fs::File::create(dir.join("paused")).unwrap();
    println!("\nmoirai: paused");
    thread::sleep(TIMEOUT * 2);
    panic!("parent failed to kill the child");
}

// Only a child whose parent reads its output reports progress.
fn open_seat(dir: &Path) -> Seat {
    let mut seat = Seat::open(dir);
    seat.report_progress = env::var("MOIRAI_CRASH_MODE").is_ok_and(|mode| mode != "race");
    seat
}

fn open(dir: &Path, pause_commit: bool) -> (Arc<Seat>, Moirai, Owner) {
    let mut seat = open_seat(dir);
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

fn scripted_proposal(worker: &Moirai, step: &Step, runs: &Runs, verify: bool) -> Vec<Proposal> {
    assert!(runs.others.is_empty(), "expected one run per Moirai step");
    let asked = Asked {
        run: &runs.first,
        answer: &answer(verify),
    };
    let proposals = worker.read(step, &[asked]).unwrap();
    let [proposal] = proposals.as_slice() else {
        panic!("expected one proposal")
    };
    assert_eq!(proposal.kind, if verify { "memory" } else { "draft" });
    assert_eq!(proposal.made_from, citations(step.basis[0].revision));
    proposals
}

fn run_child(dir: &Path) {
    let mode = env::var("MOIRAI_CRASH_MODE").unwrap();
    let now = At(env::var("MOIRAI_CRASH_TIME").unwrap().parse().unwrap());
    if mode == "stalled" {
        block(open_seat(dir).start("moirai")).unwrap();
        loop {
            thread::park();
        }
    }
    if mode == "corrections" {
        corrections::commit_and_pause(dir, now);
    }
    if matches!(mode.as_str(), "keep" | "replace") {
        immediate(dir, &mode, true);
        panic!("the immediate write returned before the kill");
    }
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

fn immediate(dir: &Path, mode: &str, child: bool) {
    use super::{FactPlace, Remember};
    use psys_outlets::{
        outlets::SourceRef,
        past::{By, Line, What},
    };

    let mut seat = open_seat(dir);
    seat.pause_after_commit = child;
    let seat = Arc::new(seat);
    block(seat.start("moirai")).unwrap();
    let owner = Owner::new("app", "person", "agent").unwrap();
    let tool = Remember::new(seat.clone());
    let old = FactPlace {
        record: 1,
        line: "one".into(),
        start: 3,
        end: 9,
    };
    let (id, quote) = if mode == "keep" {
        ("one", "Monday")
    } else {
        ("two", "Tuesday")
    };
    let line = Line {
        utc_offset_min: None,
        of: None,
        source: SourceRef {
            id: id.into(),
            revision: 1,
        },
        at: At(0),
        what: What::Said {
            by: By::Person,
            text: format!("é {quote}"),
        },
    };
    let write = |tool: &Remember| {
        if mode == "keep" {
            block(tool.keep(&owner, &line, quote, At(1))).unwrap()
        } else {
            block(tool.replace(&owner, old.clone(), &line, quote, At(1))).unwrap()
        }
    };
    if child {
        write(&tool);
        return;
    }
    let key = if mode == "keep" {
        Remember::keep_key(&line, quote).unwrap()
    } else {
        Remember::replace_key(&old, &line, quote).unwrap()
    };
    assert!(!block(tool.done(&owner, &key)).unwrap());
    Process::kill_at(dir, mode, At(1));
    let reopened = Arc::new(Seat::open(dir));
    let resumed = Remember::new(reopened.clone());
    assert!(block(resumed.done(&owner, &key)).unwrap());
    let before = records(&reopened, &owner);
    assert_eq!(before.len(), if mode == "keep" { 1 } else { 2 });
    assert_eq!(before.last().unwrap().key, key);
    assert_eq!(write(&resumed), key);
    assert_eq!(records(&reopened, &owner), before);
}

#[test]
fn immediate_keys_recover_after_commit_before_return() {
    let scratch = Scratch::new();
    immediate(&scratch.0, "keep", false);
    immediate(&scratch.0, "replace", false);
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

// A seat that cannot write must say so to its caller, who can then retry or stop.
#[test]
fn a_seat_without_storage_returns_an_error() {
    let scratch = Scratch::new();
    let good = Seat::open(&scratch.0.join("good"));
    block(good.start("moirai")).unwrap();
    let source = citations(1)[0].clone();
    let step = Step {
        engine: "moirai".into(),
        owner: Owner::new("app", "person", "agent").unwrap(),
        key: StepKey("one".into()),
        basis: vec![source.clone()],
        seen: None,
    };
    let claim = || match block(good.claim(step.clone(), At(0), 0, u8::MAX)).unwrap() {
        Claimed::Yours(claim) => claim,
        other => panic!("unexpected claim: {other:?}"),
    };

    // One directory cannot be created. The other holds a journal cut short.
    let file = scratch.0.join("file");
    fs::write(&file, "").unwrap();
    let cut = scratch.0.join("cut");
    fs::create_dir(&cut).unwrap();
    fs::write(cut.join("seat.json"), "[").unwrap();
    for dir in [file.join("seat"), cut.clone()] {
        let seat = Seat::open(&dir);
        assert!(seat.put(&source).is_err());
        assert!(seat.withdraw(&source.id).is_err());
        assert!(block(seat.start("moirai")).is_err());
        assert!(block(seat.claim(step.clone(), At(0), HOLD, TRIES)).is_err());
        assert!(block(seat.release(claim())).is_err());
        assert!(block(seat.commit(claim(), vec![])).is_err());
    }
    assert_eq!(fs::read(cut.join("seat.json")).unwrap(), b"[");
}

#[test]
fn stalled_writer_reports_the_last_durable_progress() {
    let scratch = Scratch::new();
    let mut child = Process::spawn(&scratch.0, "stalled", At(4));
    let events = child.events();
    // Startup and the real sync have their own budget, even on a busy disk.
    let progress = events.recv_timeout(TIMEOUT).unwrap();
    let size = fs::metadata(scratch.0.join("seat.json")).unwrap().len();
    assert_eq!(progress, format!("{size} bytes, 0 records"));
    let limit = Duration::from_millis(50);
    let start = Instant::now();
    let error = wait_for_pause(&events, "stalled", At(4), limit, progress.clone()).unwrap_err();
    eprintln!("{error}");
    assert!(start.elapsed() >= limit);
    assert_eq!(child.0.try_wait().unwrap(), None);
    assert!(
        error.contains("stalled step 4")
            && error.contains("no journal growth")
            && error.contains(&progress),
        "{error}"
    );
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
    assert_eq!(proposal[0].kind, "give_up");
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
    assert_eq!(rows[0].proposal, proposal[0]);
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

mod corrections {
    use super::*;
    use crate::moirai::{Recall, Remember};
    use psys_outlets::{
        BoxFuture, Cancel, Json,
        commit::Unsure,
        outlets::{Cx, Heard, HeardIn, Note, Plug, SourceRef},
        past::{By, Line, Past, Stretch, What},
    };
    use serde_json::{Value, json};

    const OLD: [(&str, &str); 2] = [("a", "Ferry Monday."), ("b", "Train Friday.")];
    const NEW: [(&str, &str); 3] = [
        ("c", "Ferry Tuesday."),
        ("d", "Train Saturday."),
        ("e", "I play chess."),
    ];

    struct Trip(Stretch);

    impl Past for Trip {
        fn ended<'a>(
            &'a self,
            _: &'a Owner,
        ) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
            Box::pin(async move { Ok(vec![(self.0.source.clone(), At(1))]) })
        }

        fn stretch<'a>(
            &'a self,
            _: &'a Owner,
            source: &'a SourceRef,
        ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
            assert_eq!(source, &self.0.source);
            Box::pin(async move { Ok(Some(self.0.clone())) })
        }
    }

    fn open_trip(dir: &Path) -> (Arc<Seat>, Owner) {
        let seat = Arc::new(open_seat(dir));
        block(seat.start("moirai")).unwrap();
        (seat, Owner::new("app", "person", "agent").unwrap())
    }

    fn heard(seat: &Arc<Seat>, owner: &Owner, words: &str) -> Vec<Note> {
        let input = HeardIn {
            owner: owner.clone(),
            session: "trip".into(),
            words: words.into(),
        };
        let cx = Cx {
            utc_offset_min: None,
            now: At(1),
            deadline: At(1000),
            cancel: Cancel::default(),
        };
        block(Plug::<Heard>::at(&Recall::new(seat.clone()), &input, &cx)).unwrap()
    }

    fn write(seat: &Seat, step: Step, proposal: Vec<Proposal>, now: At) {
        let Claimed::Yours(claim) = block(seat.claim(step, now, HOLD, TRIES)).unwrap() else {
            panic!("expected a fresh claim");
        };
        assert!(matches!(
            block(seat.commit(claim, proposal)).unwrap(),
            Committed::Written(_)
        ));
    }

    pub(super) fn commit_and_pause(dir: &Path, now: At) -> ! {
        let (seat, owner) = open_trip(dir);
        let worker = Moirai::new(seat.clone(), "model".into(), "low".into());
        if records(&seat, &owner).is_empty() {
            let source = |id: &str| {
                let source = SourceRef {
                    id: id.into(),
                    revision: 1,
                };
                seat.put(&source).unwrap();
                source
            };
            let said = |(id, text): (&str, &str)| Line {
                utc_offset_min: None,
                source: source(id),
                of: None,
                at: At(0),
                what: What::Said {
                    by: By::Person,
                    text: text.into(),
                },
            };
            let remember = Remember::new(seat.clone());
            for old in OLD {
                block(remember.keep(&owner, &said(old), old.1, At(0))).unwrap();
            }
            let previous = heard(&seat, &owner, "Monday Friday").remove(0);
            let mut lines = vec![Line {
                utc_offset_min: None,
                source: source("given"),
                of: None,
                at: At(0),
                what: What::Noted {
                    plug: "moirai.heard".into(),
                    text: previous.text,
                    from: previous.from,
                },
            }];
            lines.extend(NEW.map(said));
            let worker = worker.with_past(Arc::new(Trip(Stretch {
                source: source("trip"),
                session: "trip".into(),
                lines,
            })));
            let mut facts = NEW.map(|(id, text)| {
                json!({"message":id,"date":"1970-01-01","text":text,"quote":text,"standing":false})
            });
            facts[0]["replaces"] = json!([1, 0]);
            facts[1]["replaces"] = json!([2, 0]);
            for reply in [json!({"facts":facts}), json!({"keep":[0,1,2]})] {
                let (step, runs) = next(&worker, &owner, now);
                let asked = Asked {
                    run: &runs.first,
                    answer: &Json(reply.to_string()),
                };
                let proposal = worker.read(&step, &[asked]).unwrap();
                write(&seat, step, proposal, now);
            }
        } else {
            let Some(Todo::Ready(step, proposal)) = block(worker.next(&owner, now)).unwrap() else {
                panic!("expected pending work after restart");
            };
            write(&seat, step, proposal, now);
        }
        pause(dir);
    }

    #[test]
    fn restart_after_selection_publish_and_each_replacement() {
        let scratch = Scratch::new();
        let keys = [
            "told/a/0-13",
            "told/b/0-13",
            "draw/1/trip/1",
            "verify/1/trip/1",
            "publish/1/trip/1",
            "replace/a/0-13/c",
            "replace/b/0-13/d",
        ];
        for count in 4..=keys.len() {
            Process::kill_at(&scratch.0, "corrections", At(count as u64));
            let (seat, owner) = open_trip(&scratch.0);
            let done = block(seat.done("moirai", &owner, 0, usize::MAX)).unwrap();
            assert_eq!(
                done.iter().map(|(_, k)| k.0.as_str()).collect::<Vec<_>>(),
                keys[..count]
            );
            let rows = records(&seat, &owner);
            assert_eq!(rows.len(), count);
            assert_eq!(rows[3].proposal.kind, "selection");
            assert!(heard(&seat, &owner, "Monday Friday").is_empty());
            for row in rows.iter().skip(3).filter(|r| r.key.0 != keys[4]) {
                assert!(row.proposal.made_from.is_empty());
                for (_, text) in OLD.into_iter().chain(NEW) {
                    assert!(!row.proposal.body.0.contains(text));
                }
            }
            if count == 4 {
                assert!(heard(&seat, &owner, "Tuesday Saturday chess").is_empty());
                continue;
            }
            assert_eq!(rows[4].proposal.kind, "memory");
            for row in &rows[5..] {
                assert_eq!(row.proposal.kind, "replace");
            }
            let notes = heard(&seat, &owner, "Ferry Train chess");
            assert_eq!(notes.len(), 1);
            let note: Value = serde_json::from_str(&notes[0].text).unwrap();
            let expected = NEW.map(|(id, text)| {
                json!({"message":id,"date":"1970-01-01","text":text,"quote":text,
                    "standing":false,"start":0,"end":text.len()})
            });
            assert_eq!(note["facts"], json!(expected));
            if count == keys.len() {
                let worker = Moirai::new(seat, "model".into(), "low".into());
                assert!(block(worker.next(&owner, At(10))).unwrap().is_none());
            }
        }
    }
}
