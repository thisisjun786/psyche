// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;
use psyche_outlets::store::StoreError;
use psyche_record::FileStore;
use psyche_runtime::{Error, EventKind, How, Icarus, Parts};
use psyche_types::{ChildGrant, Delivery, Format, Lane, Limits, Opening};
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(3);

impl Journal {
    async fn open(&self, how: How, message: Option<&str>) -> Live {
        let path = self._dir.path().join("chat");
        let mut parts = Parts::new(self.model.clone(), crate::hands::gate(), move |_| {
            FileStore::open(&path).map_err(|e| StoreError::Unsure(e.to_string()))
        });
        parts.world = true;
        let key = crate::index::key("chat");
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
                    ms: 5000,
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

    async fn reopen(&self, failures: u32, message: Option<&str>) -> Live {
        let live = self.open(How::Create, None).await;
        for count in 1..=failures {
            assert_eq!(
                live.worker_progress(Module::Cradle, Err(Module::Cradle))
                    .await,
                Ok(count)
            );
        }
        if failures >= Live::WORKER_FAILURE_LIMIT {
            assert_eq!(live.close().await, Err(Error::Unavailable(Module::Cradle)));
        } else {
            live.close().await.unwrap();
        }
        let live = self.open(How::Resume, message).await;
        assert_eq!(live.pending_repair(Module::Cradle), failures >= 3);
        live
    }

    fn launch(&self, live: &Live, worker: impl Worker + 'static) -> Background {
        let mut bg = Background::new(false);
        bg.live = Some(live.clone());
        bg.launch::<true>(
            &Handle::current(),
            Arc::new(PrivateHost::new(self.model.clone(), 64)),
            self.seat.clone(),
            self.owner.clone(),
            worker,
            Time(self.wall.clone()),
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

#[tokio::test]
async fn panic_stops_the_run_before_background_shutdown() {
    let journal = Journal::new(|_| panic!("worker crashed"));
    let live = journal.open(How::Create, None).await;
    let bg = journal.launch(&live, journal.world(1));
    assert_eq!(
        timeout(LIMIT, live.health().stopped()).await.unwrap(),
        Module::Cradle
    );
    bg.finish(false).await;
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::Cradle)));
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
            live.worker_progress(Module::Cradle, Err(Module::Cradle))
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
        Module::Cradle
    );
    assert_eq!(journal.calls(), 0);
    bg.finish(false).await;
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::Cradle)));
}

#[tokio::test]
async fn a_wake_cannot_clear_a_failed_schedule_probe() {
    let journal = Journal::new(away);
    let live = journal.reopen(3, Some("hello")).await;
    let bg = journal.launch(&live, FaultyWorld(journal.world(0)));
    bg.wake.send(()).unwrap();
    assert_eq!(
        timeout(LIMIT, live.health().stopped()).await.unwrap(),
        Module::Cradle
    );
    assert_eq!(journal.calls(), 0);
    bg.finish(false).await;
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::Cradle)));
}

#[tokio::test]
async fn even_a_counted_model_refusal_fails_the_only_repair_probe() {
    let journal = Journal::new(|_| Err(ModelError::Refused("policy".into())));
    let live = journal.reopen(3, Some("hello")).await;
    let bg = journal.launch(&live, journal.world(1));
    assert_eq!(
        timeout(LIMIT, live.health().stopped()).await.unwrap(),
        Module::Cradle
    );
    assert_eq!(journal.calls(), 1);
    bg.finish(false).await;
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::Cradle)));
}

#[tokio::test]
async fn a_deferred_repair_cannot_release_the_waiting_message() {
    let journal =
        Journal::new(|_| Err(ModelError::BudgetDeferred(psyche_types::BudgetStop::Tokens)));
    let live = journal.reopen(3, Some("hello")).await;
    let bg = journal.launch(&live, journal.world(1));
    assert_eq!(
        timeout(LIMIT, live.health().stopped()).await.unwrap(),
        Module::Cradle
    );
    assert_eq!(journal.calls(), 1);
    assert_eq!(journal.done().await, 0);
    bg.finish(false).await;
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::Cradle)));
}

#[tokio::test]
async fn a_clean_idle_scan_clears_a_partial_failure_streak_across_restarts() {
    for failures in [1, 2] {
        let journal = Journal::new(away);
        let live = journal.reopen(failures, None).await;
        let bg = journal.launch(&live, journal.world(0));
        settle().await;
        bg.finish(false).await;
        live.close().await.unwrap();

        let live = journal.open(How::Resume, None).await;
        assert_eq!(
            live.worker_progress(Module::Cradle, Err(Module::Cradle))
                .await,
            Ok(1)
        );
        assert_eq!(journal.calls(), 0);
        live.close().await.unwrap();
    }
}
