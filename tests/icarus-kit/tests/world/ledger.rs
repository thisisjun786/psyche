// SPDX-License-Identifier: AGPL-3.0-only
use super::support::*;
use psyche_outlets::{
    At, BoxFuture, Cancel, Json,
    commit::{Committed, Proposal, Record, StepKey},
    model::{Answering, Model, ModelError, Request, Wire},
};
use psyche_runtime::drive::{Driver, Outcome, Runner};
use psyche_world::{Activity, Schedule, World};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Capture(Mutex<Vec<Wire>>);

impl Model for Capture {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            self.0.lock().unwrap().push(wire.clone());
            tokio::task::yield_now().await;
            Storyteller.send(wire, cancel).await
        })
    }
}

#[tokio::test]
async fn both_journals_share_one_meeting_but_keep_views_private() {
    let home = tempfile::tempdir().unwrap();
    let model = Arc::new(Capture::default());
    let village = Village::open(home.path(), plan(1), model.clone()).await;
    let afternoon = START + 16 * HOUR;
    assert_eq!(village.live(At(afternoon)).await, 16);
    let records = village.records().await;
    let at = START + 13 * HOUR;
    let meeting = |suffix: &str| {
        let key = format!("meet/kite+moss@{at}/{suffix}");
        let mut rows = records.iter().filter(|r| r.key.0 == key);
        let row = rows.next().unwrap();
        assert!(rows.next().is_none());
        assert_eq!(row.proposal.at, At(at));
        (
            row.seq,
            serde_json::from_str::<Value>(&row.proposal.body.0).unwrap(),
        )
    };
    let (_, facts) = meeting("open");
    let (seq, close) = meeting("close");
    assert_eq!(facts["participants"], json!(["kite", "moss"]));
    assert_eq!(facts["place"], "pier");
    assert_eq!(facts["topic"], "The tide table.");
    let calls = model.0.lock().unwrap();
    for (id, peer) in [("kite", "moss"), ("moss", "kite")] {
        let journal = calls
            .iter()
            .map(input)
            .find(|i| i["agent"]["agent_id"] == id && i["occurred_at"] == afternoon)
            .unwrap();
        let observed = journal["observations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["event_ref"] == format!("record:{seq}@1"))
            .unwrap();
        assert_eq!(observed["place"], facts["place"]);
        assert_eq!(observed["topic"], facts["topic"]);
        assert_eq!(observed["occurred_at"], facts["occurred_at"]);
        assert_eq!(observed["peer_agent_id"], peer);
        assert_eq!(observed["detail"], close["participant_views"][id]);
        let update = close["peer_updates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["agent_id"] == peer)
            .unwrap();
        let text = journal.to_string();
        for private in [&close["participant_views"][peer], &update["note"]] {
            assert!(
                !text.contains(private.as_str().unwrap()),
                "{id} saw {peer}'s {private}"
            );
        }
    }
}

#[tokio::test]
async fn reopening_at_every_boundary_preserves_keys_and_requests() {
    let home = tempfile::tempdir().unwrap();
    let restart = tempfile::tempdir().unwrap();
    let baseline = Arc::new(Capture::default());
    let replay = Arc::new(Capture::default());
    let village = Village::open(home.path(), plan(2), baseline.clone()).await;
    let schedule = Schedule::new(owner(), plan(2)).unwrap();
    let world = World::new(schedule, village.seat(), "script".into());
    let driver = Driver {
        seat: village.seat(),
        host: Runner::Private(&village.host),
        owner: &owner(),
        hold_ms: 1000,
        max_tries: 3,
    };
    let mut seq = 0;
    for day in 0..2 {
        for (minutes, steps) in [(600, 4), (780, 8), (960, 4), (1350, 4)] {
            let now = At(START + day * DAY + minutes * 60_000);
            for _ in 0..steps {
                seq += 1;
                let fresh = Village::open(restart.path(), plan(2), replay.clone()).await;
                let written = Outcome::Committed(Committed::Written(vec![seq]));
                assert_eq!(
                    driver.work(&world, now, &Cancel::default()).await.outcome,
                    written
                );
                assert_eq!(fresh.wake(now).await, written);
                let rows = village.records().await;
                let expected = rows.last().unwrap();
                assert_eq!(fresh.records().await.last().unwrap().key, expected.key);
                let calls = usize::from(expected.proposal.kind != "world_open");
                let original = std::mem::take(&mut *baseline.0.lock().unwrap());
                let reopened = std::mem::take(&mut *replay.0.lock().unwrap());
                assert_eq!(original.len(), calls);
                assert_eq!(reopened.len(), calls);
                if calls == 1 {
                    assert!(
                        original[0].bytes == reopened[0].bytes,
                        "request changed at {:?}",
                        expected.key
                    );
                }
            }
        }
    }
    let end = At(START + 2 * DAY);
    let fresh = Village::open(restart.path(), plan(2), replay.clone()).await;
    assert_eq!(
        driver.work(&world, end, &Cancel::default()).await.outcome,
        Outcome::Quiet
    );
    assert_eq!(fresh.wake(end).await, Outcome::Quiet);
    assert!(baseline.0.lock().unwrap().is_empty());
    assert!(replay.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn simultaneous_wakes_write_once_in_either_order() {
    let home = tempfile::tempdir().unwrap();
    let model = Arc::new(Capture::default());
    let a = Village::open(home.path(), plan(1), model.clone()).await;
    let b = Village::open(home.path(), plan(1), model.clone()).await;
    let now = At(START + 10 * HOUR);
    for (first, second, seq) in [(&a, &b, 1), (&b, &a, 2)] {
        let mut wake = std::pin::pin!(first.wake(now));
        // Stop polling the holder inside send until the contender returns.
        std::future::poll_fn(|cx| {
            assert!(wake.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        assert_eq!(model.0.lock().unwrap().len(), 1);
        let other = second.wake(now).await;
        assert!(
            matches!(other, Outcome::Held(until) if until > now),
            "{other:?}"
        );
        assert_eq!(
            wake.await,
            Outcome::Committed(Committed::Written(vec![seq]))
        );
        let rows = second.records().await;
        let calls = std::mem::take(&mut *model.0.lock().unwrap());
        assert_eq!(calls.len(), 1);
        assert_eq!(rows.len(), usize::try_from(seq).unwrap());
        assert_eq!(rows.last().unwrap().key.0, input(&calls[0])["step"]);
        assert!(contradictions(&rows).is_empty());
    }
}

#[tokio::test]
async fn contradictions_identifies_each_impossible_record() {
    let row = |seq, key: &str, kind: &str, body: Value| Record {
        seq,
        engine: "world".into(),
        owner: owner(),
        key: StepKey(key.into()),
        proposal: Proposal {
            kind: kind.into(),
            at: At(7),
            body: Json(body.to_string()),
            made_from: vec![],
        },
    };
    let records = [
        row(
            1,
            "meet/kite+moss@7/open",
            "world_open",
            json!({"participants":["kite","moss"],"place":"pier"}),
        ),
        row(
            2,
            "meet/kite+reed@7/open",
            "world_open",
            json!({"participants":["kite","reed"],"place":"hill"}),
        ),
        row(3, "meet/kite+moss@7/1", "world_event", json!({})),
        row(4, "meet/kite+moss@7/1", "world_event", json!({})),
        row(5, "meet/moss+wren@7/1", "world_event", json!({})),
        row(
            6,
            "day/wren/named/dawn/7",
            "world_day",
            json!({"occurred_at":7,"learned_at":6}),
        ),
    ];
    assert_eq!(
        contradictions(&records),
        [
            "kite was in kite+moss@7 and kite+reed@7 at hill",
            "meet/kite+moss@7/1 happened twice",
            "meet/moss+wren@7/1 without an opening",
            "day/wren/named/dawn/7 was known before it happened",
        ]
    );

    let mut meetings: Vec<_> = plan(1)
        .into_iter()
        .filter(|a| matches!(a, Activity::Meet(_)))
        .collect();
    let [Activity::Meet(pier), Activity::Meet(hill)] = meetings.as_mut_slice() else {
        panic!("expected two meetings");
    };
    hill.participants[1] = pier.participants[0].clone();
    hill.place = "hill".into();
    for person in &mut hill.participants {
        person.place.clone_from(&hill.place);
    }
    let home = tempfile::tempdir().unwrap();
    let village = Village::open(home.path(), meetings, Arc::new(Storyteller)).await;
    village.settle(At(START + 13 * HOUR)).await;
    let rows = village.records().await;
    assert_eq!(contradictions(&rows), Vec::<String>::new());
    assert_eq!(rows.last().unwrap().proposal.kind, "world_absent");
}

#[tokio::test]
async fn four_villagers_live_three_days_without_a_contradiction() {
    let home = tempfile::tempdir().unwrap();
    let village = Village::open(home.path(), plan(3), Arc::new(Storyteller)).await;
    let end = At(START + 3 * DAY);
    // A day has four journals of three steps and two meetings of four.
    assert_eq!(village.live(end).await, 3 * (4 * 3 + 2 * 4));
    let records = village.records().await;
    assert_eq!(contradictions(&records), Vec::<String>::new());
    assert!(
        records
            .iter()
            .all(|r| r.proposal.kind != "world_gap" && r.proposal.kind != "world_absent"),
        "a lived day has no gap and no missed meeting"
    );
    assert_eq!(village.settle(end).await, 0);
}
