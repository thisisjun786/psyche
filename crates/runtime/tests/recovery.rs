// SPDX-License-Identifier: AGPL-3.0-only
//! Pipes order the processes. Each uses a paused clock and explicit seat times.
#[path = "recovery/receipts.rs"]
mod receipts;
use psys_outlets::{
    At, BoxFuture, Cancel, Json, Owner,
    commit::{Commit, Committed, Proposal, RecordReader, Refusal, Step, StepKey},
    model::Usage,
    run::*,
    seat_test::block,
};
use psys_runtime::drive::{Driver, Outcome, Runner, Work, seat::FileSeat};
use std::{
    env,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::Arc,
};

const ENGINE: &str = "recovery";
const CHILD_PATH: &str = "RECOVERY_DRIVER_PATH";
const PAUSE: &str = "RECOVERY_DRIVER_PAUSE";
const EXPIRES: u64 = 2 * 100;

fn written() -> Outcome {
    Outcome::Committed(Committed::Written(vec![1]))
}

fn owner() -> Owner {
    Owner::new("app", "reader", "agent").unwrap()
}

fn fresh() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let seat = FileSeat::open(dir.path().join("state")).unwrap();
    block(seat.start(ENGINE)).unwrap();
    dir
}

fn checkpoint(point: &str) {
    if env::var(PAUSE).as_deref() == Ok(point) {
        let mut output = io::stdout().lock();
        writeln!(output, "\npaused {point}").unwrap();
        output.flush().unwrap();
        let mut byte = [0];
        io::stdin().read_exact(&mut byte).unwrap();
        assert_eq!(byte, [1]);
    }
}

fn paused(dir: &Path, point: &str) -> Child {
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "death_at_each_boundary", "--nocapture"])
        .env(CHILD_PATH, dir)
        .env(PAUSE, point)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let marker = format!("paused {point}");
    let output = BufReader::new(child.stdout.as_mut().unwrap());
    if !output.lines().any(|line| line.unwrap() == marker) {
        panic!("child missed {point}: {}", child.wait().unwrap());
    }
    child
}

fn resume(mut child: Child) {
    child.stdin.take().unwrap().write_all(&[1]).unwrap();
    assert!(child.wait().unwrap().success());
}

struct Script {
    seat: Arc<FileSeat>,
    answer: &'static str,
}

impl Host for Script {
    fn private<'a>(
        &'a self,
        _: Private,
        _: Option<(&'a Step, &'a dyn Looks)>,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Finished> {
        Box::pin(async move {
            checkpoint("private");
            checkpoint("restart");
            Finished {
                end: PrivateEnd::Answer(Json(self.answer.into())),
                usage: vec![Usage::default()],
            }
        })
    }
}

fn proposal(kind: &str, body: Json) -> Proposal {
    Proposal {
        kind: kind.into(),
        at: At(0),
        body,
        made_from: vec![],
    }
}

impl Worker for Script {
    fn name(&self) -> &str {
        ENGINE
    }

    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            if !self
                .seat
                .done(ENGINE, owner, 0, 1)
                .await
                .unwrap()
                .is_empty()
            {
                return Ok(None);
            }
            let step = Step {
                engine: ENGINE.into(),
                owner: owner.clone(),
                key: StepKey("one".into()),
                basis: vec![],
                seen: Some(0),
            };
            let run = Private {
                attempt_ms: None,
                call: Some(psys_types::CallKind::Extract),
                thinking: None,
                max_output: None,
                owner: owner.clone(),
                label: "check".into(),
                lane: Lane("check".into()),
                model: "script".into(),
                effort: String::new(),
                instructions: String::new(),
                input: "one".into(),
                looks: vec![],
                files: vec![],
                shape: Shape {
                    name: "number".into(),
                    schema: Json(r#"{"type":"integer"}"#.into()),
                    tries: 1,
                },
                urgency: Urgency::Work,
                limits: Limits {
                    turns: 1,
                    retries: 1,
                    deaths: 0,
                    all_deaths: 0,
                    ms: 100,
                },
            };
            checkpoint("next");
            Ok(Some(Todo::Ask(step, Runs::one(run))))
        })
    }

    // The driver asks for a reader after the durable claim and before private.
    fn looks(&self) -> Option<&dyn Looks> {
        checkpoint("claim");
        None
    }

    fn read(&self, _: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        checkpoint("read");
        let [answer] = asked else {
            panic!("expected one answer")
        };
        if answer.answer.0 == "0" {
            return Err(WorkerError("zero is outside the worker's range".into()));
        }
        Ok(vec![proposal("answer", answer.answer.clone())])
    }

    fn shorter(&self, _: &Step, asked: &Private) -> Option<Private> {
        checkpoint("receipt");
        let mut run = asked.clone();
        run.input.pop()?;
        Some(run)
    }

    fn give_up(&self, _: &Step) -> Vec<Proposal> {
        vec![proposal("gave-up", Json("null".into()))]
    }
}

fn drive(dir: &Path, now: u64, answer: &'static str) -> Work {
    drive_with_tries(dir, now, answer, 1)
}

fn drive_with_tries(dir: &Path, now: u64, answer: &'static str, max_tries: u8) -> Work {
    let seat = FileSeat::open(dir.join("state"))
        .unwrap()
        .with_kind_policy(|_, _, _| {
            checkpoint("commit");
            true
        });
    let script = Script {
        seat: Arc::new(seat),
        answer,
    };
    let driver = Driver {
        seat: script.seat.clone(),
        host: Runner::Other(&script),
        owner: &owner(),
        hold_ms: 10,
        max_tries,
    };
    block(driver.work(&script, At(now), &Cancel::default()))
}

fn assert_finished(dir: &Path, expected: Proposal) {
    let seat = FileSeat::open(dir.join("state")).unwrap();
    let done = block(seat.done(ENGINE, &owner(), 0, 10)).unwrap();
    assert_eq!(done, [(1, StepKey("one".into()))]);
    let records = block(seat.read(ENGINE, &owner(), 0, 10)).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].proposal, expected);
    let next = drive(dir, 100, "3");
    assert_eq!(next.outcome, Outcome::Quiet);
    assert!(next.usage.is_empty());
}

#[tokio::test(start_paused = true)]
async fn death_at_each_boundary() {
    if let Some(path) = env::var_os(CHILD_PATH) {
        if env::var(PAUSE).unwrap() == "receipt" {
            receipts::child(Path::new(&path)).await;
            panic!("expected process kill");
        }
        let result = drive(Path::new(&path), 0, "1");
        let expected = if env::var(PAUSE).unwrap() == "restart" {
            Outcome::Committed(Committed::Refused(Refusal::Stopped))
        } else {
            written()
        };
        assert_eq!(result.outcome, expected);
        checkpoint("after-commit");
        return;
    }

    for point in ["next", "claim", "private", "read", "commit", "after-commit"] {
        let dir = fresh();
        let path = dir.path();
        let mut child = paused(path, point);
        child.kill().unwrap();
        let status = child.wait().unwrap();
        assert!(!status.success(), "{point}");
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(9)
        );

        let recovery = drive(path, 1, "2");
        let expected = match point {
            "next" => {
                assert_eq!(recovery.outcome, written());
                assert_eq!(recovery.usage.len(), 1);
                proposal("answer", Json("2".into()))
            }
            "after-commit" => {
                assert_eq!(recovery.outcome, Outcome::Quiet);
                assert!(recovery.usage.is_empty());
                proposal("answer", Json("1".into()))
            }
            _ => {
                assert_eq!(recovery.outcome, Outcome::Held(At(EXPIRES)), "{point}");
                assert!(recovery.usage.is_empty());
                let expired = drive(path, EXPIRES, "2");
                assert_eq!(expired.outcome, written(), "{point}");
                assert!(expired.usage.is_empty());
                proposal("gave-up", Json("null".into()))
            }
        };
        assert_finished(path, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn killed_during_call_can_be_reclaimed_at_twice_the_run_limit() {
    let dir = fresh();
    let mut child = paused(dir.path(), "private");
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    let held = drive_with_tries(dir.path(), EXPIRES - 1, "2", 2);
    assert_eq!(held.outcome, Outcome::Held(At(EXPIRES)));
    assert!(held.usage.is_empty());
    let recovered = drive_with_tries(dir.path(), EXPIRES, "2", 2);
    assert_eq!(recovered.outcome, written());
    assert_eq!(recovered.usage.len(), 1);
    assert_finished(dir.path(), proposal("answer", Json("2".into())));
}

#[tokio::test(start_paused = true)]
async fn concurrent_driver_does_not_run_the_model_for_a_held_step() {
    let dir = fresh();
    let child = paused(dir.path(), "private");
    let contender = drive(dir.path(), 0, "2");
    assert_eq!(contender.outcome, Outcome::Held(At(EXPIRES)));
    assert!(contender.usage.is_empty());
    resume(child);
    assert_finished(dir.path(), proposal("answer", Json("1".into())));
}

#[tokio::test(start_paused = true)]
async fn restart_during_answer_fences_the_old_driver() {
    let dir = fresh();
    let child = paused(dir.path(), "restart");
    let seat = FileSeat::open(dir.path().join("state")).unwrap();
    block(seat.stop(ENGINE)).unwrap();
    block(seat.start(ENGINE)).unwrap();
    resume(child);
    assert!(block(seat.done(ENGINE, &owner(), 0, 1)).unwrap().is_empty());
    let replacement = drive(dir.path(), 1, "2");
    assert_eq!(replacement.outcome, written());
    assert_eq!(replacement.usage.len(), 1);
    assert_finished(dir.path(), proposal("answer", Json("2".into())));
}

#[tokio::test(start_paused = true)]
async fn worker_read_error_keeps_usage_and_spends_the_try() {
    let dir = fresh();
    let invalid = drive(dir.path(), 0, "0");
    assert_eq!(invalid.outcome, Outcome::Unreadable);
    assert_eq!(invalid.usage.len(), 1);
    let expired = drive(dir.path(), EXPIRES, "2");
    assert_eq!(expired.outcome, written());
    assert!(expired.usage.is_empty());
    assert_finished(dir.path(), proposal("gave-up", Json("null".into())));
}
