// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::commit::RecordReader;
use psys_outlets::{
    BoxFuture,
    commit::Claimed,
    model::{Answering, Model},
    run::{Asked, Private, Todo, WorkerError},
};
use psys_types::{At, Json, ModelError, Piece, Proposal, Request, Step, StepKey, Wire};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::{runtime::Handle, time::Instant};

mod line;
mod retry;

#[test]
fn stderr_reports_only_the_first_failure_of_each_streak() {
    let line = "psyche: world could not finish its step (model unavailable). Will ask again.";
    for (test, count) in [
        (
            "one_failed_model_call_does_not_end_the_world_until_a_restart",
            1,
        ),
        ("wakes_cannot_shorten_backoff_and_a_commit_resets_it", 2),
    ] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("background::tests::retry::{test}"),
                "--nocapture",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            stderr.lines().collect::<Vec<_>>(),
            vec![line; count],
            "{test}"
        );
    }
}

#[test]
fn advice_about_the_model_follows_only_a_failure_of_the_model() {
    for reason in [MODEL_REFUSED, MODEL_UNAVAILABLE] {
        assert_eq!(about_model(reason, "Use plum."), " Use plum.");
        assert_eq!(about_model(reason, ""), "");
    }
    assert_eq!(about_model("model busy", "Use plum."), "");
}

/// The report on stderr that the first test reads back, as a program prints it.
pub(super) fn supervise(wait: bool) -> Background {
    use crate::engines::{Engine, Kinds};
    let world = Engine {
        name: "world",
        module: Module::CRADLE,
        kinds: &[Kinds::Prefix("world_")],
    };
    let engines = Engines::new(vec![world]).unwrap();
    Background::new(wait, engines, Arc::new(|line| eprintln!("psyche: {line}")))
}

pub(super) fn clock(now: &Arc<AtomicU64>) -> Arc<Clock> {
    let now = now.clone();
    Arc::new(move || At(now.load(Ordering::SeqCst)))
}

pub(super) fn alternate(path: std::path::PathBuf) -> impl DriverSeat {
    crate::seat_test::Alternate(FileSeat::open(path).unwrap())
}

const CHILD: &str = "PSYCHE_TEST_HELD_STEP";
const ENGINE: &str = "test";
const START: u64 = 100_000;
const HOLD: u64 = 30_000;

fn step() -> Step {
    Step {
        engine: ENGINE.into(),
        owner: Owner::new("app", "user", "agent").unwrap(),
        key: StepKey("one".into()),
        basis: vec![],
        seen: Some(0),
    }
}

async fn holder(path: std::ffi::OsString) {
    let seat = FileSeat::open(path).unwrap();
    seat.start(ENGINE).await.unwrap();
    let Claimed::Yours(_claim) = seat.claim(step(), At(START), HOLD, 3).await.unwrap() else {
        panic!("claim refused")
    };
    println!("\nclaimed");
    std::io::stdout().flush().unwrap();
    std::thread::park();
}

struct Offline;
impl Model for Offline {
    fn wire(&self, _: &Request) -> Result<Wire, ModelError> {
        panic!("ready step must not contact a model")
    }
    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        panic!("unexpected send")
    }
}

struct Reply(std::array::IntoIter<Piece, 2>);

impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

struct Script {
    calls: AtomicU64,
    answer: fn(u64) -> Result<Piece, ModelError>,
}

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        use psys_outlets::wire::{affinity, wire};
        wire(
            request,
            psys_outlets::model::Format::Messages,
            &affinity(request, b"asks"),
        )
    }

    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let pieces = [(self.answer)(call)?, Piece::End(psys_types::Stop::Done)];
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

struct Work(Arc<FileSeat>, Arc<AtomicU64>);
impl Worker for Work {
    fn name(&self) -> &str {
        ENGINE
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            self.1.fetch_add(1, Ordering::SeqCst);
            if !self.0.done(ENGINE, owner, 0, 1).await.unwrap().is_empty() {
                return Ok(None);
            }
            Ok(Some(Todo::Ready(
                step(),
                vec![Proposal {
                    kind: "result".into(),
                    at: now,
                    body: Json("{}".into()),
                    made_from: vec![],
                }],
            )))
        })
    }
    fn read(&self, _: &Step, _: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        panic!("unexpected read")
    }
    fn shorter(&self, _: &Step, _: &Private) -> Option<Private> {
        panic!("unexpected shortening")
    }
    fn give_up(&self, _: &Step) -> Vec<Proposal> {
        panic!("unexpected give-up")
    }
}

struct Restart {
    _dir: tempfile::TempDir,
    seat: Arc<FileSeat>,
    scans: Arc<AtomicU64>,
    wall: Arc<AtomicU64>,
}

impl Restart {
    async fn after_kill(wait: bool) -> (Self, Background) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seat");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "background::tests::wait_engines_drains_a_killed_claim_after_the_sender_closes",
                "--nocapture",
            ])
            .env(CHILD, &path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        assert!(output.lines().any(|line| line.unwrap() == "claimed"));
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        let scene = Self {
            _dir: dir,
            seat: Arc::new(FileSeat::open(path).unwrap()),
            scans: Arc::default(),
            wall: Arc::new(AtomicU64::new(START)),
        };
        let mut background = supervise(wait);
        background.start_with(
            &Handle::current(),
            Arc::new(PrivateHost::new(Arc::new(Offline), 64)),
            scene.seat.clone(),
            step().owner,
            Work(scene.seat.clone(), scene.scans.clone()),
            clock(&scene.wall),
        );
        tokio::task::yield_now().await;
        assert_eq!(scene.scans.load(Ordering::SeqCst), 1);
        (scene, background)
    }

    async fn committed_once(&self) {
        let rows = self.seat.read(ENGINE, &step().owner, 0, 2).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, step().key);
        assert_eq!(rows[0].proposal.kind, "result");
    }
}

#[tokio::test(start_paused = true)]
async fn wait_engines_drains_a_killed_claim_after_the_sender_closes() {
    if let Some(path) = std::env::var_os(CHILD) {
        return holder(path).await;
    }
    let (scene, bg) = Restart::after_kill(true).await;
    let start = Instant::now();
    let drain = tokio::spawn(bg.finish(false));
    tokio::task::yield_now().await;
    scene.wall.store(START + HOLD, Ordering::SeqCst);
    drain.await.unwrap();
    assert_eq!(start.elapsed(), Duration::from_millis(HOLD));
    scene.committed_once().await;
}

#[tokio::test(start_paused = true)]
async fn open_application_rechecks_without_another_conversation() {
    let (scene, bg) = Restart::after_kill(false).await;
    tokio::time::advance(Duration::from_millis(HOLD - 1)).await;
    assert_eq!(scene.scans.load(Ordering::SeqCst), 1);
    scene.wall.store(START + HOLD, Ordering::SeqCst);
    tokio::time::advance(Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    scene.committed_once().await;
    bg.finish(false).await;
}

#[tokio::test(start_paused = true)]
async fn cancel_interrupts_wait_even_with_the_sender_open() {
    let (_scene, mut bg) = Restart::after_kill(true).await;
    let start = Instant::now();
    bg.cancel.cancel();
    let job = bg.jobs.pop().unwrap();
    tokio::time::timeout(Duration::from_millis(1), job)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn ordinary_run_never_waits_for_the_lease() {
    let (_scene, bg) = Restart::after_kill(false).await;
    let start = Instant::now();
    bg.finish(false).await;
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn wake_after_a_forward_jump_reclaims_at_once() {
    let (scene, bg) = Restart::after_kill(true).await;
    let start = Instant::now();
    scene.wall.store(START + HOLD + 1, Ordering::SeqCst);
    bg.wake.send(()).unwrap();
    bg.finish(false).await;
    assert_eq!(start.elapsed(), Duration::ZERO);
    scene.committed_once().await;
}

#[tokio::test(start_paused = true)]
async fn wake_rechecks_immediately_and_clock_rollback_cannot_extend_the_wait() {
    let (scene, bg) = Restart::after_kill(true).await;
    let start = Instant::now();
    tokio::time::advance(Duration::from_secs(5)).await;
    scene.wall.store(START - 5000, Ordering::SeqCst);
    bg.wake.send(()).unwrap();
    tokio::task::yield_now().await;
    assert_eq!(scene.scans.load(Ordering::SeqCst), 2);
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    tokio::time::timeout(Duration::from_millis(HOLD), bg.finish(false))
        .await
        .unwrap();
    assert_eq!(start.elapsed(), Duration::from_millis(HOLD));
    scene.committed_once().await;
}

/// Commits nothing and fails whenever it is asked, or has nothing to do.
struct Room {
    name: &'static str,
    broken: bool,
    asked: Arc<AtomicU64>,
}

impl Worker for Room {
    fn name(&self) -> &str {
        self.name
    }
    fn next<'a>(&'a self, _: &'a Owner, _: At) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async {
            self.asked.fetch_add(1, Ordering::SeqCst);
            match self.broken {
                true => Err(WorkerError("the room is on fire".into())),
                false => Ok(None),
            }
        })
    }
    fn read(&self, _: &Step, _: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        panic!("unexpected read")
    }
    fn shorter(&self, _: &Step, _: &Private) -> Option<Private> {
        panic!("unexpected shortening")
    }
    fn give_up(&self, _: &Step) -> Vec<Proposal> {
        panic!("unexpected give-up")
    }
}

/// Spaces of one engine, and something else beside them.
fn rooms(broken: &[&str]) -> (tempfile::TempDir, Background, [Arc<AtomicU64>; 3]) {
    use crate::engines::{Engine, Kinds};
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("seat")).unwrap());
    let engine = |name, module| Engine {
        name,
        module,
        kinds: &[Kinds::Prefix("space_")],
    };
    let names = ["space/one", "space/two", "notes"];
    let engines = Engines::new(vec![
        engine(names[0], Module::CRADLE),
        engine(names[1], Module::CRADLE),
        engine(names[2], Module::MOIRAI),
    ]);
    let mut background = Background::new(false, engines.unwrap(), Arc::new(|_| {}));
    let asked = names.map(|name| {
        let asked = Arc::<AtomicU64>::default();
        let room = Room {
            name,
            broken: broken.contains(&name),
            asked: asked.clone(),
        };
        background.start_with(
            &Handle::current(),
            Arc::new(PrivateHost::new(Arc::new(Offline), 64)),
            seat.clone(),
            step().owner,
            room,
            clock(&Arc::new(AtomicU64::new(START))),
        );
        asked
    });
    (dir, background, asked)
}

async fn a_minute() {
    for _ in 0..60 {
        tokio::time::advance(Duration::from_secs(1)).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_space_that_fails_or_is_closed_leaves_the_others_running() {
    for closed in [false, true] {
        let broken: &[&str] = if closed { &[] } else { &["space/one"] };
        let (_dir, bg, asked) = rooms(broken);
        a_minute().await;
        if closed {
            bg.stop("space/one");
            a_minute().await;
        }
        assert!(bg.jobs[0].is_finished());
        assert!(!bg.jobs[1].is_finished() && !bg.jobs[2].is_finished());
        assert!(!bg.cancel.is_cancelled());
        // They still hear a wake.
        let before = asked.each_ref().map(|n| n.load(Ordering::SeqCst));
        bg.wake.send(()).unwrap();
        a_minute().await;
        let after = asked.each_ref().map(|n| n.load(Ordering::SeqCst));
        assert_eq!(after, [before[0], before[1] + 1, before[2] + 1]);
        // A stop of the whole run reaches every one of them.
        bg.cancel.cancel();
        a_minute().await;
        assert!(bg.jobs.iter().all(JoinHandle::is_finished));
    }
}

#[tokio::test(start_paused = true)]
async fn the_last_space_of_an_engine_to_fail_ends_the_run() {
    let (_dir, bg, _) = rooms(&["space/one", "space/two"]);
    a_minute().await;
    assert!(bg.cancel.is_cancelled());
    assert!(bg.jobs.iter().all(JoinHandle::is_finished));
}
