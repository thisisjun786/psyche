// SPDX-License-Identifier: AGPL-3.0-only
use super::support::*;
use psyche_outlets::{
    At, BoxFuture, Cancel, Json,
    commit::{Commit, Committed, Refusal},
    model::*,
    outlets::SourceRef,
    run::{Host, PrivateEnd, Todo, Urgency, Worker},
};
use psyche_runtime::drive::{Driver, Outcome, Runner, seat::FileSeat};
use psyche_world::{Activity, Schedule, World};
use serde_json::Value;
use std::{pin::pin, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

const NOW: At = At(START + 13 * HOUR);
const TRIES: u8 = 3;

struct Call {
    wire: Wire,
    release: oneshot::Sender<Value>,
}

impl Call {
    fn answer(self) -> Wire {
        self.release.send(tell(&input(&self.wire))).unwrap();
        self.wire
    }
}

struct Paused(mpsc::Sender<Call>);

impl Model for Paused {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let (release, wait) = oneshot::channel();
            self.0
                .send(Call {
                    wire: wire.clone(),
                    release,
                })
                .await
                .unwrap();
            Ok(Box::new(Reply::new(&wait.await.unwrap())) as Box<dyn Answering>)
        })
    }
}

async fn bounded<T>(work: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(5), work)
        .await
        .expect("work stalled behind a pending answer")
}

async fn arrived<T: std::fmt::Debug>(
    calls: &mut mpsc::Receiver<Call>,
    work: impl Future<Output = T>,
) -> Call {
    bounded(async {
        tokio::select! {
            call = calls.recv() => call.unwrap(),
            end = work => panic!("work ended before the request: {end:?}"),
        }
    })
    .await
}

async fn meeting(home: &std::path::Path) -> (Village, mpsc::Receiver<Call>) {
    let (send, calls) = mpsc::channel(1);
    let mut pair = plan(1)
        .into_iter()
        .find_map(|item| match item {
            Activity::Meet(pair) => Some(pair),
            Activity::Journal(_) => None,
        })
        .unwrap();
    pair.basis.push(SourceRef {
        id: "tide-table".into(),
        revision: 1,
    });
    let village = Village::open(home, vec![Activity::Meet(pair)], Arc::new(Paused(send))).await;
    assert_eq!(
        bounded(village.wake(NOW)).await,
        Outcome::Committed(Committed::Written(vec![1]))
    );
    (village, calls)
}

async fn wake(village: &Village, seat: Arc<FileSeat>, cancel: &Cancel) -> Outcome {
    let schedule = Schedule::new(owner(), village.plan.clone()).unwrap();
    let world = World::new(schedule, seat.clone(), "script".into());
    Driver {
        seat,
        host: Runner::Private(&village.host),
        owner: &owner(),
        hold_ms: 1000,
        max_tries: TRIES,
    }
    .work(&world, NOW, cancel)
    .await
    .outcome
}

async fn advance(village: &Village, calls: &mut mpsc::Receiver<Call>) -> Wire {
    let mut work = pin!(village.wake(NOW));
    let wire = arrived(calls, &mut work).await.answer();
    let end = bounded(work).await;
    let records = village.records().await;
    let last = records.last().unwrap();
    assert_eq!(end, Outcome::Committed(Committed::Written(vec![last.seq])));
    assert_eq!(input(&wire)["step"], last.key.0);
    wire
}

#[tokio::test]
async fn a_busy_person_keeps_due_work_off_the_model() {
    let home = tempfile::tempdir().unwrap();
    let (village, mut calls) = meeting(home.path()).await;
    let before = village.records().await;
    let person = village.host.person();
    let end = bounded(async {
        tokio::select! {
            _ = calls.recv() => panic!("World sent a request during foreground work"),
            end = village.wake(NOW) => end,
        }
    })
    .await;
    assert_eq!(end, Outcome::Yielded);
    assert!(calls.is_empty());
    assert_eq!(village.records().await, before);
    drop(person);
    advance(&village, &mut calls).await;
    assert_eq!(village.records().await[1].proposal.kind, "world_event");
}

#[tokio::test]
async fn each_meeting_step_yields_without_spending_a_try_or_changing_the_request() {
    let home = tempfile::tempdir().unwrap();
    let (village, mut calls) = meeting(home.path()).await;
    let schedule = Schedule::new(owner(), village.plan.clone()).unwrap();
    let world = World::new(schedule, village.seat(), "script".into());
    let Some(Todo::Ask(_, runs)) = world.next(&owner(), NOW).await.unwrap() else {
        panic!("expected the first beat");
    };
    let mut person = *runs.first;
    person.urgency = Urgency::Person;
    person.input = r#"{"question":"What changed at the pier?"}"#.into();
    let answer = serde_json::json!({"event":"The tide turned.","post":null});
    let cancel = Cancel::default();
    let prefix = format!("meet/kite+moss@{}", NOW.0);
    for step in ["1", "2", "close"] {
        let before = village.records().await;
        let mut seat = village.seat();
        let mut first = None;
        for attempt in 0..=TRIES {
            if attempt == TRIES {
                seat = village.seat();
            }
            let mut work = pin!(wake(&village, seat.clone(), &cancel));
            let call = arrived(&mut calls, &mut work).await;
            assert_eq!(input(&call.wire)["step"], format!("{prefix}/{step}"));
            let bytes = first.get_or_insert_with(|| call.wire.bytes.clone());
            assert_eq!(&call.wire.bytes, bytes);

            let request = village.host.private(person.clone(), None, &cancel);
            let mut request = pin!(async { request.await.end });
            let foreground = arrived(&mut calls, &mut request).await;
            foreground.release.send(answer.clone()).unwrap();
            assert_eq!(
                bounded(request).await,
                PrivateEnd::Answer(Json(answer.to_string()))
            );
            assert_eq!(bounded(work).await, Outcome::Yielded);
            assert!(call.release.is_closed());
            assert!(!cancel.is_cancelled());
            assert_eq!(village.records().await, before);
        }
        assert_eq!(advance(&village, &mut calls).await.bytes, first.unwrap());
    }
    let records = village.records().await;
    assert_eq!(records.len(), 4);
    assert_eq!(records[3].proposal.kind, "world_views");
    let body: Value = serde_json::from_str(&records[3].proposal.body.0).unwrap();
    assert_eq!(
        body["participant_views"],
        serde_json::json!({
            "kite": format!("kite trusted {prefix}."),
            "moss": format!("moss trusted {prefix}.")
        })
    );
    assert_eq!(bounded(village.wake(NOW)).await, Outcome::Quiet);
}

#[tokio::test]
async fn a_late_answer_cannot_cross_a_stop_even_after_restart() {
    for restart in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let (village, mut calls) = meeting(home.path()).await;
        let before = village.records().await;
        let mut work = pin!(village.wake(NOW));
        let call = arrived(&mut calls, &mut work).await;
        let seat = village.seat();
        seat.stop("world").await.unwrap();
        if restart {
            seat.start("world").await.unwrap();
        }
        call.answer();
        assert_eq!(
            bounded(work).await,
            Outcome::Committed(Committed::Refused(Refusal::Stopped)),
            "restart={restart}"
        );
        assert_eq!(village.records().await, before);
    }
}

#[tokio::test]
async fn withdrawing_a_plan_blocks_the_pending_beat_but_keeps_the_first() {
    let home = tempfile::tempdir().unwrap();
    let (village, mut calls) = meeting(home.path()).await;
    advance(&village, &mut calls).await;
    let before = village.records().await;
    assert_eq!(before[1].proposal.kind, "world_event");
    let mut work = pin!(village.wake(NOW));
    let call = arrived(&mut calls, &mut work).await;
    village.seat().withdraw("tide-table").unwrap();
    call.answer();
    assert_eq!(
        bounded(work).await,
        Outcome::Committed(Committed::Refused(Refusal::Withdrawn))
    );
    assert_eq!(village.records().await, before);
}

#[tokio::test]
async fn cancelling_one_wake_leaves_the_same_beat_due() {
    let home = tempfile::tempdir().unwrap();
    let (village, mut calls) = meeting(home.path()).await;
    let before = village.records().await;
    let cancel = Cancel::default();
    let mut work = pin!(wake(&village, village.seat(), &cancel));
    let call = arrived(&mut calls, &mut work).await;
    cancel.cancel();
    let wire = call.answer();
    assert_eq!(bounded(work).await, Outcome::Cancelled);
    assert_eq!(village.records().await, before);
    assert_eq!(advance(&village, &mut calls).await.bytes, wire.bytes);
    assert_eq!(village.records().await[1].proposal.kind, "world_event");
}
