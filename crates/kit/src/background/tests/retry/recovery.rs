// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::commit::RecordReader;
use psys_outlets::store::StoreError;
use psys_runtime::{Error, EventKind, How, Icarus, Parts};
use psys_session_journal::{FileStore, Session};
use psys_types::{ChildGrant, Delivery, Entry, Format, Lane, Limits, Opening, RunId};
use tokio::{sync::Notify, time::timeout};

const LIMIT: Duration = Duration::from_secs(3);

impl Journal {
    async fn open(&self, how: How, message: Option<&str>) -> Live {
        self.open_with(self.model.clone(), how, message).await
    }

    async fn open_with(&self, model: Arc<dyn Model>, how: How, message: Option<&str>) -> Live {
        let path = self._dir.path().join("chat");
        let mut parts = Parts::new(model, crate::fixture::gate(), move |_| {
            FileStore::open(&path).map_err(|e| StoreError::Unsure(e.to_string()))
        });
        parts.world = true;
        let key = crate::fixture::key("chat");
        let opening = Opening {
            affinity: key.clone(),
            format: Format::Messages,
            model: "script".into(),
            effort: "low".into(),
            thinking: None,
            max_output: 64,
            lane: Lane("chat".into()),
            fixed: String::new(),
            tail: String::new(),
            tools: vec![],
            shape: None,
            grant: ChildGrant {
                folder: ".".into(),
                tools: vec![],
                limits: Limits {
                    turns: 2,
                    retries: 1,
                    deaths: 1,
                    all_deaths: 1,
                    ms: 30_000,
                },
            },
            parent: None,
        };
        let first = message.map(|text| (text.into(), Delivery::Immediate));
        Icarus::new(parts)
            .open(key, opening, how, first)
            .await
            .unwrap()
    }

    async fn saved(&self) -> Vec<Entry> {
        let store = FileStore::open(self._dir.path().join("chat")).unwrap();
        Session::open(
            crate::fixture::key("chat"),
            RunId(1),
            &crate::fixture::gate(),
            store,
        )
        .await
        .unwrap()
        .items()
        .unwrap()
        .iter()
        .map(|item| item.event.clone())
        .collect()
    }

    async fn reopen(&self, failures: u32, message: Option<&str>) -> Live {
        let live = self.open(How::Create, None).await;
        for count in 1..=failures {
            assert_eq!(
                live.worker_progress(Module::CRADLE, Err(Module::CRADLE))
                    .await,
                Ok(count)
            );
        }
        if failures >= Live::WORKER_FAILURE_LIMIT {
            assert_eq!(live.close().await, Err(Error::Unavailable(Module::CRADLE)));
        } else {
            live.close().await.unwrap();
        }
        let live = self.open(How::Resume, message).await;
        assert_eq!(live.pending_repair(Module::CRADLE), failures >= 3);
        live
    }

    fn launch(&self, live: &Live, worker: impl Worker + 'static) -> Background {
        let mut bg = supervise(false);
        bg.live = Some(live.clone());
        bg.launch::<true>(
            &Handle::current(),
            Arc::new(PrivateHost::new(self.model.clone(), 64)),
            self.seat.clone(),
            self.owner.clone(),
            worker,
            clock(&self.wall),
        );
        bg
    }
}

#[tokio::test]
async fn health_stop_wakes_a_sleeping_worker_without_an_event_reader() {
    let journal = Journal::new(away);
    let live = journal.open(How::Create, None).await;
    let mut bg = journal.launch(&live, journal.world(0));
    settle().await;
    live.health().stop(Module::Mnemosyne);
    timeout(LIMIT, bg.jobs.pop().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        live.close().await,
        Err(Error::Unavailable(Module::Mnemosyne))
    );
}

#[tokio::test]
async fn health_stop_cancels_a_model_retry_and_releases_the_claim() {
    let journal = Journal::new(|_| {
        Err(ModelError::Later {
            after_ms: Some(60_000),
        })
    });
    let live = journal.open(How::Create, None).await;
    let mut bg = journal.launch(&live, journal.world(1));
    settle().await;
    assert_eq!(journal.calls(), 1);
    let now = At(START);
    let Some(Todo::Ask(step, _)) = journal.world(1).next(&journal.owner, now).await.unwrap() else {
        panic!("expected the unfinished journal entry")
    };
    assert!(matches!(
        journal
            .seat
            .claim(step.clone(), now, HOLD, 3)
            .await
            .unwrap(),
        Claimed::Held(_)
    ));
    live.health().stop(Module::Mnemosyne);
    timeout(LIMIT, bg.jobs.pop().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(journal.calls(), 1);
    assert!(matches!(
        journal.seat.claim(step, now, HOLD, 3).await.unwrap(),
        Claimed::Yours(_)
    ));
    assert_eq!(
        live.close().await,
        Err(Error::Unavailable(Module::Mnemosyne))
    );
}

#[tokio::test(start_paused = true)]
async fn a_model_that_stays_away_never_stops_a_conversation_that_outlives_it() {
    let journal = Journal::new(away);
    let live = journal.open(How::Create, None).await;
    let mut bg = supervise(true);
    bg.live = Some(live.clone());
    bg.outlive_outage = true;
    bg.launch::<true>(
        &Handle::current(),
        Arc::new(PrivateHost::new(journal.model.clone(), 64)),
        journal.seat.clone(),
        journal.owner.clone(),
        journal.world(1),
        clock(&journal.wall),
    );
    let twice = u64::from(Live::WORKER_FAILURE_LIMIT) * 2;
    timeout(Duration::from_secs(600), async {
        while journal.calls() < twice {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(live.health().cause(), None);
    // Closing does not wait for the model either, and nothing is held back.
    timeout(Duration::from_secs(60), bg.finish(false))
        .await
        .unwrap();
    assert!(!live.pending_repair(Module::CRADLE));
    live.close().await.unwrap();
}

#[tokio::test]
async fn panic_stops_the_run_before_background_shutdown() {
    let journal = Journal::new(|_| panic!("worker crashed"));
    let live = journal.open(How::Create, None).await;
    let bg = journal.launch(&live, journal.world(1));
    assert_eq!(
        timeout(LIMIT, live.health().stopped()).await.unwrap(),
        Module::CRADLE
    );
    bg.finish(false).await;
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::CRADLE)));
}

#[tokio::test]
async fn a_quiet_scan_or_committed_repair_releases_the_first_message_on_resume() {
    for slots in [0, 1] {
        let journal = Journal::new(|_| Ok(entry()));
        let live = journal.reopen(3, Some("hello")).await;
        let mut events = live.events();
        let bg = journal.launch(&live, journal.world(slots));
        timeout(LIMIT, async {
            while !matches!(events.recv().await.unwrap().kind, EventKind::Ended { .. }) {}
        })
        .await
        .unwrap();
        assert_eq!(journal.calls(), slots + 1);
        assert_eq!(journal.done().await as u64, slots);
        assert_eq!(
            live.worker_progress(Module::CRADLE, Err(Module::CRADLE))
                .await,
            Ok(1)
        );
        bg.finish(false).await;
        live.close().await.unwrap();
    }
}

struct FaultyWorld(World);

impl Worker for FaultyWorld {
    fn name(&self) -> &str {
        "world"
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            let mut todo = self.0.next(owner, now).await?;
            if let Some(Todo::Ask(_, runs)) = &mut todo {
                runs.first.limits.ms = 0;
            }
            Ok(todo)
        })
    }
    fn wake_at<'a>(
        &'a self,
        _: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        Box::pin(async { Err(WorkerError("schedule unavailable".into())) })
    }
    fn read(&self, _: &Step, _: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        unreachable!()
    }
    fn shorter(&self, _: &Step, _: &Private) -> Option<Private> {
        unreachable!()
    }
    fn give_up(&self, _: &Step) -> Vec<Proposal> {
        unreachable!()
    }
}

#[tokio::test]
async fn a_timeout_exhausts_the_remaining_attempt_after_reopen() {
    let journal = Journal::new(away);
    let live = journal.reopen(2, None).await;
    let bg = journal.launch(&live, FaultyWorld(journal.world(1)));
    assert_eq!(
        timeout(LIMIT, live.health().stopped()).await.unwrap(),
        Module::CRADLE
    );
    assert_eq!(journal.calls(), 0);
    bg.finish(false).await;
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::CRADLE)));
}

#[tokio::test]
async fn a_wake_cannot_clear_a_failed_schedule_probe() {
    let journal = Journal::new(away);
    let live = journal.reopen(3, Some("hello")).await;
    let bg = journal.launch(&live, FaultyWorld(journal.world(0)));
    bg.wake.send(()).unwrap();
    assert_eq!(
        timeout(LIMIT, live.health().stopped()).await.unwrap(),
        Module::CRADLE
    );
    assert_eq!(journal.calls(), 0);
    bg.finish(false).await;
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::CRADLE)));
}

#[tokio::test]
async fn even_a_counted_model_refusal_fails_the_only_repair_probe() {
    let journal = Journal::new(|_| Err(ModelError::Refused("policy".into())));
    let live = journal.reopen(3, Some("hello")).await;
    let bg = journal.launch(&live, journal.world(1));
    assert_eq!(
        timeout(LIMIT, live.health().stopped()).await.unwrap(),
        Module::CRADLE
    );
    assert_eq!(journal.calls(), 1);
    bg.finish(false).await;
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::CRADLE)));
}

#[tokio::test]
async fn a_deferred_repair_cannot_release_the_waiting_message() {
    let journal = Journal::new(|_| Err(ModelError::BudgetDeferred(psys_types::BudgetStop::Tokens)));
    let live = journal.reopen(3, Some("hello")).await;
    let bg = journal.launch(&live, journal.world(1));
    assert_eq!(
        timeout(LIMIT, live.health().stopped()).await.unwrap(),
        Module::CRADLE
    );
    assert_eq!(journal.calls(), 1);
    assert_eq!(journal.done().await, 0);
    bg.finish(false).await;
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::CRADLE)));
}

#[tokio::test]
async fn a_clean_idle_scan_clears_a_partial_failure_streak_across_restarts() {
    for failures in [1, 2] {
        let journal = Journal::new(away);
        let live = journal.reopen(failures, None).await;
        let chat = journal._dir.path().join("chat");
        let size = || std::fs::metadata(&chat).unwrap().len();
        let before = size();
        let bg = journal.launch(&live, journal.world(0));
        // The scan reads the seat on another thread. Wait for its record.
        timeout(LIMIT, async {
            while size() == before {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        bg.finish(false).await;
        live.close().await.unwrap();

        let live = journal.open(How::Resume, None).await;
        assert_eq!(
            live.worker_progress(Module::CRADLE, Err(Module::CRADLE))
                .await,
            Ok(1)
        );
        assert_eq!(journal.calls(), 0);
        live.close().await.unwrap();
    }
}

struct Draft(bool, Arc<Notify>);

impl Answering for Draft {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        if std::mem::take(&mut self.0) {
            Box::pin(async { Some(Ok(Piece::Text("unfinished".into()))) })
        } else {
            self.1.notify_one();
            Box::pin(std::future::pending())
        }
    }
}

struct Waiting(Arc<Notify>);
impl Model for Waiting {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        use psys_outlets::wire::{affinity, wire};
        wire(
            request,
            psys_outlets::model::Format::Messages,
            &affinity(request, b"waiting"),
        )
    }

    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async { Ok(Box::new(Draft(true, self.0.clone())) as Box<dyn Answering>) })
    }
}

#[tokio::test]
async fn a_failed_world_stops_the_turn_until_repair_and_commits_once() {
    let journal = Journal::new(|call| {
        Ok(if call == 1 {
            entry()
        } else {
            Piece::Text("repaired".into())
        })
    });
    let drafted = Arc::new(Notify::new());
    let live = journal
        .open_with(
            Arc::new(Waiting(drafted.clone())),
            How::Create,
            Some("hello"),
        )
        .await;
    let mut events = live.events();
    timeout(LIMIT, drafted.notified()).await.unwrap();
    // A schedule for a different owner fails selection on every attempt.
    let mut other = Journal::new(away);
    other.owner = Owner::new("app", "other", "world").unwrap();
    let bg = journal.launch(&live, other.world(1));
    assert_eq!(
        timeout(Duration::from_secs(8), live.health().stopped())
            .await
            .unwrap(),
        Module::CRADLE
    );
    assert!(live.say("later", Delivery::Immediate).await.is_err());
    let mut stopped = false;
    while let Some(event) = events.recv().await {
        match event.kind {
            EventKind::Failure(cause) => stopped |= cause == Module::CRADLE.cause(),
            EventKind::Text(_) | EventKind::Ended { .. } => panic!("published while stopped"),
            _ => {}
        }
    }
    assert!(stopped);
    bg.finish(false).await;
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::CRADLE)));
    assert_eq!(journal.done().await, 0);
    assert!(
        journal
            .seat
            .read("world", &journal.owner, 0, 9)
            .await
            .unwrap()
            .is_empty()
    );

    let saved = journal.saved().await;
    let words: Vec<_> = saved
        .iter()
        .filter_map(|event| match event {
            Entry::Words(message) => Some(message.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(words, ["hello"]);
    assert!(
        !saved
            .iter()
            .any(|event| matches!(event, Entry::Answer { .. } | Entry::Ended { .. }))
    );

    // The original message must wait for a successful probe of the repaired world.
    let live = journal.open(How::Resume, None).await;
    assert!(live.pending_repair(Module::CRADLE));
    let mut events = live.events();
    let bg = journal.launch(&live, journal.world(1));
    timeout(LIMIT, async {
        loop {
            if let EventKind::Ended { answer, .. } = events.recv().await.unwrap().kind {
                assert_eq!(answer.as_deref(), Some("repaired"));
                break;
            }
        }
    })
    .await
    .unwrap();
    bg.finish(false).await;
    live.close().await.unwrap();
    let rows = journal
        .seat
        .read("world", &journal.owner, 0, 9)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(journal.done().await, 1);

    let live = journal.open(How::Resume, None).await;
    let bg = journal.launch(&live, journal.world(1));
    settle().await;
    bg.finish(false).await;
    live.close().await.unwrap();
    assert_eq!(journal.calls(), 2);
    assert_eq!(
        journal
            .saved()
            .await
            .iter()
            .filter(|event| matches!(event, Entry::Ended { .. }))
            .count(),
        1
    );
    assert_eq!(
        journal
            .seat
            .read("world", &journal.owner, 0, 9)
            .await
            .unwrap(),
        rows
    );
}
