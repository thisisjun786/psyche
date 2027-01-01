// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::commit::RecordReader;
use psys_runtime::drive::DriverSeat;
use psys_types::Block;
use psys_world::{Activity, Day, Participant, Schedule, World};

mod halted;
mod recovery;
mod refusal;

fn away(_: u64) -> Result<Piece, ModelError> {
    Err(ModelError::Fatal("gateway away".into()))
}

fn entry() -> Piece {
    Piece::Text(
        r#"{"cause":"tide","summary":"Kite logged it.","detail":"Kite saw it.","made_from":[],"post":null}"#
            .into(),
    )
}

/// How long a failed step of the world stays claimed: a request with all its retries, twice.
const LEASE_MS: u64 = 2 * 360_000;

struct Journal {
    _dir: tempfile::TempDir,
    seat: Arc<FileSeat>,
    owner: Owner,
    model: Arc<Script>,
    wall: Arc<AtomicU64>,
}

async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

impl Journal {
    fn new(answer: fn(u64) -> Result<Piece, ModelError>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            seat: Arc::new(FileSeat::open(dir.path().join("seat")).unwrap()),
            _dir: dir,
            owner: Owner::new("app", "user", "world").unwrap(),
            model: Arc::new(Script {
                calls: AtomicU64::new(0),
                answer,
            }),
            wall: Arc::new(AtomicU64::new(START)),
        }
    }

    fn world(&self, slots: u64) -> World {
        let day = Activity::Journal(Day {
            name: "day".into(),
            agent: Participant {
                agent_id: "kite".into(),
                place: "pier".into(),
                free: true,
            },
            slots: (0..slots).rev().map(|i| At(START - i)).collect(),
            close: At(START + 9_000_000),
            observations: vec![],
            basis: vec![],
        });
        World::new(
            Schedule::new(self.owner.clone(), vec![day]).unwrap(),
            self.seat.clone(),
            "script".into(),
        )
    }

    async fn start(&self, slots: u64, wait: bool) -> Background {
        let world = self.world(slots);
        let mut bg = supervise(wait);
        bg.start_with(
            &Handle::current(),
            Arc::new(PrivateHost::new(self.model.clone(), 64)),
            self.seat.clone(),
            self.owner.clone(),
            world,
            clock(&self.wall),
        );
        settle().await;
        bg
    }

    fn calls(&self) -> u64 {
        self.model.calls.load(Ordering::SeqCst)
    }

    async fn done(&self) -> usize {
        self.seat
            .done("world", &self.owner, 0, 9)
            .await
            .unwrap()
            .len()
    }
}

#[tokio::test(start_paused = true)]
async fn one_failed_model_call_does_not_end_the_world_until_a_restart() {
    let journal = Journal::new(|call| if call == 1 { away(call) } else { Ok(entry()) });
    let bg = journal.start(1, false).await;
    assert_eq!(journal.done().await, 0);
    journal.wall.store(START + 600_000, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(600)).await;
    let woke = bg.wake.send(()).is_ok();
    settle().await;
    let done = journal.done().await;
    bg.finish(false).await;
    assert_eq!(
        (woke, done),
        (true, 1),
        "the worker was gone before the next wake"
    );
    assert_eq!(journal.calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_planned_moment_wakes_the_world_without_a_conversation() {
    let journal = Journal::new(|_| Ok(entry()));
    let bg = journal.start(0, false).await;
    assert_eq!((journal.done().await, journal.calls()), (0, 0));
    // The day closes two and a half hours later. Nobody says a word until then.
    journal.wall.store(START + 9_000_000, Ordering::SeqCst);
    tokio::time::advance(Duration::from_millis(9_000_000)).await;
    settle().await;
    let done = journal.done().await;
    bg.finish(false).await;
    assert_eq!((done, journal.calls()), (1, 1), "nobody woke the world");
}

#[tokio::test(start_paused = true)]
async fn wakes_cannot_shorten_backoff_and_a_commit_resets_it() {
    let journal = Journal::new(|call| if call == 3 { Ok(entry()) } else { away(call) });
    let bg = journal.start(2, false).await;
    for seconds in [1, 2, 1] {
        let before = journal.calls();
        for _ in 0..10 {
            bg.wake.send(()).unwrap();
            tokio::task::yield_now().await;
        }
        tokio::time::advance(Duration::from_millis(seconds * 1000 - 1)).await;
        settle().await;
        assert_eq!(journal.calls(), before);
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        // The first successful entry immediately exposes the second slot.
        assert_eq!(journal.calls(), before + if before == 2 { 2 } else { 1 });
    }
    bg.finish(false).await;
    assert_eq!(journal.done().await, 1);
}

#[tokio::test(start_paused = true)]
async fn a_rate_limit_is_waited_out_and_never_counts_as_a_broken_engine() {
    // Each step asks three times, so this is four steps. A broken engine gets three.
    let journal = Journal::new(|call| match call {
        1..=12 => Err(ModelError::Later {
            after_ms: Some(10_000),
        }),
        _ => Ok(entry()),
    });
    let bg = journal.start(1, true).await;
    for calls in 1..=12 {
        assert_eq!(journal.calls(), calls);
        assert!(!bg.jobs[0].is_finished());
        tokio::time::advance(Duration::from_millis(9_999)).await;
        settle().await;
        assert_eq!(journal.calls(), calls, "asked before the named wait passed");
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
    }
    assert_eq!((journal.calls(), journal.done().await), (13, 1));
    bg.finish(false).await;

    // Closing finishes the step in hand and leaves the work for next time.
    let journal = Journal::new(|_| {
        Err(ModelError::Later {
            after_ms: Some(10_000),
        })
    });
    let bg = journal.start(1, true).await;
    let start = Instant::now();
    bg.finish(false).await;
    assert_eq!(start.elapsed(), Duration::from_secs(20));
    assert_eq!((journal.calls(), journal.done().await), (3, 0));
}

#[tokio::test(start_paused = true)]
async fn cancel_exit_and_interrupt_cut_short_a_retry_delay() {
    for (wait, interrupted) in [(true, false), (false, false), (true, true)] {
        let journal = Journal::new(away);
        let bg = journal.start(1, wait).await;
        tokio::time::advance(Duration::from_millis(500)).await;
        assert!(!bg.jobs[0].is_finished());
        let start = Instant::now();
        if wait && !interrupted {
            bg.cancel.cancel();
            settle().await;
            assert!(bg.jobs[0].is_finished());
        }
        bg.finish(interrupted).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(journal.calls(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn wait_engines_bounds_unavailable_model_calls() {
    let journal = Journal::new(away);
    let bg = journal.start(1, true).await;
    let start = Instant::now();
    tokio::time::timeout(Duration::from_secs(4), bg.finish(false))
        .await
        .unwrap();
    assert_eq!(journal.calls(), 3);
    assert_eq!(start.elapsed(), Duration::from_secs(3));
    assert_eq!(journal.done().await, 0);
}

#[tokio::test(start_paused = true)]
async fn unreadable_answers_exhaust_each_step_once_and_leave_the_owner_halted() {
    // A non-text answer is unreadable without a second shape-repair call.
    let journal = Journal::new(|_| Ok(Piece::Block(Block::inline_image("image/png", ""))));
    let bg = journal.start(3, false).await;
    for attempt in 1..=9 {
        assert_eq!(journal.calls(), attempt);
        assert_eq!(journal.done().await as u64, (attempt - 1) / 3);
        // Advance past the world's lease.
        journal.wall.fetch_add(LEASE_MS + 1000, Ordering::SeqCst);
        tokio::time::advance(Duration::from_millis(LEASE_MS + 1000)).await;
        settle().await;
    }
    assert!(bg.jobs[0].is_finished());
    bg.finish(false).await;
    let rows = journal
        .seat
        .read("world", &journal.owner, 0, 9)
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    let keys = journal
        .seat
        .halted("world", &journal.owner)
        .await
        .unwrap()
        .unwrap();
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.proposal.kind, "world_give_up");
        assert_eq!(row.key, keys[i]);
        assert!(!keys[..i].contains(&row.key));
    }
    let restarted = journal.start(3, false).await;
    assert!(restarted.jobs[0].is_finished());
    restarted.finish(false).await;
    assert_eq!(journal.calls(), 9);
    assert_eq!(journal.done().await, 3);
    assert_eq!(
        journal.seat.halted("world", &journal.owner).await.unwrap(),
        Some(keys)
    );
}

struct Reselect(Work);

impl Worker for Reselect {
    fn name(&self) -> &str {
        ENGINE
    }

    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            let Some(Todo::Ready(mut step, proposal)) = self.0.next(owner, now).await? else {
                return Ok(None);
            };
            match self.0.1.load(Ordering::SeqCst) {
                1 => return Err(WorkerError("temporary read failure".into())),
                2 => step.engine = "other".into(),
                3 => {
                    step.key = StepKey("stale".into());
                    step.seen = Some(99);
                }
                _ => {}
            }
            Ok(Some(Todo::Ready(step, proposal)))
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

#[tokio::test(start_paused = true)]
async fn worker_error_wrong_engine_and_stale_commit_allow_fresh_work() {
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("seat")).unwrap());
    let mut bg = supervise(false);
    bg.start_with(
        &Handle::current(),
        Arc::new(PrivateHost::new(Arc::new(Offline), 64)),
        seat.clone(),
        step().owner,
        Reselect(Work(seat.clone(), Arc::default())),
        clock(&Arc::new(AtomicU64::new(START))),
    );
    settle().await;
    for seconds in [1, 2, 4] {
        tokio::time::advance(Duration::from_secs(seconds)).await;
        settle().await;
    }
    bg.finish(false).await;
    let rows = seat.read(ENGINE, &step().owner, 0, 2).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, step().key);
}

#[tokio::test(start_paused = true)]
async fn an_unreachable_gateway_cannot_spin_with_the_session_still_open() {
    let journal = Journal::new(away);
    let bg = journal.start(1, false).await;
    for seconds in [1, 2, 60, 60] {
        tokio::time::advance(Duration::from_secs(seconds)).await;
        settle().await;
    }
    assert_eq!(journal.calls(), 3);
    assert!(bg.jobs[0].is_finished());
    bg.finish(false).await;
}

#[tokio::test(start_paused = true)]
async fn a_pause_after_failures_never_reads_as_a_spent_budget() {
    use psys_types::BudgetStop::{Calls, Cost, Retries, Tokens};
    const LIMIT: &str = "held back by the product's limit";
    for (answer, why) in [
        (
            (|_| Err(ModelError::BudgetDeferred(Retries))) as fn(u64) -> Result<Piece, ModelError>,
            "paused after repeated failures",
        ),
        (|_| Err(ModelError::BudgetDeferred(Tokens)), LIMIT),
        (|_| Err(ModelError::BudgetDeferred(Cost)), LIMIT),
        (|_| Err(ModelError::BudgetDeferred(Calls)), LIMIT),
    ] {
        let journal = Journal::new(answer);
        let mut bg = supervise(false);
        bg.start_with(
            &Handle::current(),
            Arc::new(PrivateHost::new(journal.model.clone(), 64)),
            journal.seat.clone(),
            journal.owner.clone(),
            journal.world(1),
            clock(&journal.wall),
        );
        settle().await;
        let now = bg.activities().of("world").unwrap();
        assert_eq!(now.doing, Doing::Waiting(why));
        // The worker stays and asks again by itself.
        let before = journal.calls();
        tokio::time::advance(Duration::from_secs(60)).await;
        settle().await;
        assert!(journal.calls() > before && !bg.jobs[0].is_finished());
        bg.finish(false).await;
    }
}
