// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;
use psyche_outlets::{
    BoxFuture,
    model::{Answering, Model},
    run::{Asked, Private, Todo, WorkerError},
};
use psyche_types::{Json, ModelError, Proposal, Request, Step, StepKey, Wire};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::time::advance;

struct Offline;
impl Model for Offline {
    fn wire(&self, _: &Request) -> Result<Wire, ModelError> {
        panic!("ready step")
    }

    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        panic!("ready step")
    }
}

struct Time(Arc<AtomicU64>);
impl Clock for Time {
    fn now(&self) -> At {
        At(self.0.load(Ordering::SeqCst))
    }
}

#[derive(Clone, Copy)]
enum Plan {
    At(At),
    Pending,
    Unavailable,
    Crossing,
    Retry,
    Stale,
    Future,
}

struct Scheduled {
    plan: Plan,
    wall: Arc<AtomicU64>,
    scans: Arc<AtomicU64>,
    queries: Arc<AtomicU64>,
}

impl Worker for Scheduled {
    fn name(&self) -> &str {
        "scheduled"
    }

    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            let scan = self.scans.fetch_add(1, Ordering::SeqCst);
            let scans = if matches!(self.plan, Plan::Stale) {
                11
            } else {
                10
            };
            assert!(scan < scans, "idle worker spun without a wake");
            let due = match self.plan {
                Plan::Crossing => {
                    self.wall.store(2000, Ordering::SeqCst);
                    now >= At(2000) && scan == 1
                }
                Plan::Retry if scan == 1 => return Err(WorkerError("read failed".into())),
                Plan::Retry => scan == 2,
                Plan::At(at) => now >= at && scan == 1,
                Plan::Pending | Plan::Unavailable | Plan::Stale | Plan::Future => false,
            };
            if due {
                let step = Step {
                    engine: self.name().into(),
                    owner: owner.clone(),
                    key: StepKey("due".into()),
                    basis: vec![],
                    seen: Some(0),
                };
                let entry = Proposal {
                    kind: "scheduled".into(),
                    at: now,
                    body: Json("{}".into()),
                    made_from: vec![],
                };
                return Ok(Some(Todo::Ready(step, vec![entry])));
            }
            Ok(None)
        })
    }

    fn wake_at<'a>(
        &'a self,
        _: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        Box::pin(async move {
            let query = self.queries.fetch_add(1, Ordering::SeqCst);
            match self.plan {
                Plan::At(at) => Ok(Some(at)),
                Plan::Pending => std::future::pending().await,
                Plan::Unavailable => Err(WorkerError("schedule unavailable".into())),
                Plan::Crossing => Ok((now < At(2000)).then_some(At(2000))),
                Plan::Retry => Ok(Some(At(1100))),
                Plan::Future if query == 1 => Ok(Some(At(3000))),
                Plan::Future | Plan::Stale => Ok(Some(At(1))),
            }
        })
    }

    fn read(&self, _: &Step, _: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        panic!("ready step")
    }

    fn shorter(&self, _: &Step, _: &Private) -> Option<Private> {
        panic!("ready step")
    }

    fn give_up(&self, _: &Step) -> Vec<Proposal> {
        panic!("ready step")
    }
}

struct Scene {
    _dir: tempfile::TempDir,
    seat: Arc<dyn Commit>,
    owner: Owner,
    wall: Arc<AtomicU64>,
    scans: Arc<AtomicU64>,
    queries: Arc<AtomicU64>,
}

impl Scene {
    async fn start(plan: Plan) -> (Self, Background) {
        let dir = tempfile::tempdir().unwrap();
        let seat = Arc::new(FileSeat::open(dir.path().join("seat")).unwrap());
        let scene = Self {
            _dir: dir,
            seat: seat.clone(),
            owner: crate::index::owner(),
            wall: Arc::new(AtomicU64::new(1000)),
            scans: Arc::default(),
            queries: Arc::default(),
        };
        let mut bg = Background::new(true);
        bg.start_with(
            &tokio::runtime::Handle::current(),
            Arc::new(PrivateHost::new(Arc::new(Offline), 64)),
            seat,
            scene.owner.clone(),
            Scheduled {
                plan,
                wall: scene.wall.clone(),
                scans: scene.scans.clone(),
                queries: scene.queries.clone(),
            },
            Time(scene.wall.clone()),
        );
        tokio::task::yield_now().await;
        (scene, bg)
    }

    async fn advance(&self, wall: u64, seconds: u64) {
        self.wall.store(wall, Ordering::SeqCst);
        advance(Duration::from_secs(seconds)).await;
        tokio::task::yield_now().await;
    }

    async fn entries(&self) -> Vec<At> {
        self.seat
            .read("scheduled", &self.owner, 0, 2)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.proposal.at)
            .collect()
    }
}

#[tokio::test(start_paused = true)]
async fn a_deadline_crossed_during_selection_is_not_lost() {
    let (scene, bg) = Scene::start(Plan::Crossing).await;
    bg.finish(false).await;
    assert_eq!(scene.entries().await, [At(2000)]);
}

#[tokio::test(start_paused = true)]
async fn a_previous_plan_cannot_shorten_retry_backoff() {
    let (scene, bg) = Scene::start(Plan::Retry).await;
    bg.wake.send(()).unwrap();
    tokio::task::yield_now().await;
    scene.wall.store(1100, Ordering::SeqCst);
    advance(Duration::from_millis(999)).await;
    tokio::task::yield_now().await;
    assert_eq!(scene.scans.load(Ordering::SeqCst), 2);
    assert_eq!(scene.queries.load(Ordering::SeqCst), 1);
    advance(Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    bg.finish(false).await;
    assert_eq!(scene.entries().await, [At(1100)]);
}

#[tokio::test(start_paused = true)]
async fn cancellation_interrupts_the_plan_with_the_sender_open() {
    let (scene, mut bg) = Scene::start(Plan::At(At(u64::MAX))).await;
    let start = Instant::now();
    bg.cancel.cancel();
    bg.jobs.pop().unwrap().await.unwrap();
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert_eq!(scene.queries.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn rollback_defers_the_step_until_its_wall_time() {
    let (scene, bg) = Scene::start(Plan::At(At(6000))).await;
    scene.advance(2000, 5).await;
    assert_eq!(scene.scans.load(Ordering::SeqCst), 1);
    scene.advance(6000, 4).await;
    bg.finish(false).await;
    assert_eq!(scene.entries().await, [At(6000)]);
}

#[tokio::test(start_paused = true)]
async fn a_forward_jump_is_seen_without_waiting_the_original_hour() {
    let (scene, bg) = Scene::start(Plan::At(At(3_601_000))).await;
    scene.advance(4_000_000, 60).await;
    bg.finish(false).await;
    assert_eq!(scene.entries().await, [At(4_000_000)]);
}

#[tokio::test(start_paused = true)]
async fn a_stale_deadline_yields_before_retrying() {
    let (scene, bg) = Scene::start(Plan::Stale).await;
    for delay in [1, 2, 4, 8, 16, 32, 60, 60] {
        let before = scene.scans.load(Ordering::SeqCst);
        scene.advance(1000, delay - 1).await;
        assert_eq!(scene.scans.load(Ordering::SeqCst), before);
        scene.advance(1000, 1).await;
        assert_eq!(scene.scans.load(Ordering::SeqCst), before + 1);
    }
    bg.wake.send(()).unwrap();
    tokio::task::yield_now().await;
    assert_eq!(scene.scans.load(Ordering::SeqCst), 10);
    scene.advance(1000, 1).await;
    assert_eq!(scene.scans.load(Ordering::SeqCst), 11);
    let start = Instant::now();
    bg.finish(false).await;
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn a_commit_resets_the_overdue_delay() {
    let (scene, bg) = Scene::start(Plan::At(At(1))).await;
    scene.advance(2000, 1).await;
    tokio::task::yield_now().await;
    assert_eq!(scene.scans.load(Ordering::SeqCst), 3);
    scene.advance(3000, 1).await;
    bg.finish(false).await;
    assert_eq!(scene.scans.load(Ordering::SeqCst), 4);
    assert_eq!(scene.entries().await, [At(2000)]);
}

#[tokio::test(start_paused = true)]
async fn a_future_plan_resets_the_overdue_delay() {
    let (scene, bg) = Scene::start(Plan::Future).await;
    for wall in [2000, 3000, 4000] {
        scene.advance(wall, 1).await;
    }
    bg.finish(false).await;
    assert_eq!(scene.scans.load(Ordering::SeqCst), 4);
}

#[tokio::test(start_paused = true)]
async fn wake_and_shutdown_interrupt_both_lookup_and_timer() {
    for plan in [Plan::Pending, Plan::At(At(u64::MAX))] {
        let (scene, bg) = Scene::start(plan).await;
        let start = Instant::now();
        bg.wake.send(()).unwrap();
        tokio::task::yield_now().await;
        assert_eq!(scene.scans.load(Ordering::SeqCst), 2);
        tokio::time::timeout(Duration::from_secs(1), bg.finish(false))
            .await
            .unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(scene.queries.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn lookup_failures_back_off_and_cancel_with_the_sender_open() {
    let (scene, mut bg) = Scene::start(Plan::Unavailable).await;
    scene.advance(2000, 1).await;
    scene.advance(3000, 1).await;
    assert_eq!(scene.scans.load(Ordering::SeqCst), 2);
    let start = Instant::now();
    bg.cancel.cancel();
    bg.jobs.pop().unwrap().await.unwrap();
    assert_eq!(start.elapsed(), Duration::ZERO);
}
