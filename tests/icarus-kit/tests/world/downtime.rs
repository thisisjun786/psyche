// SPDX-License-Identifier: AGPL-3.0-only
use super::support::*;
use psyche_outlets::{
    At, BoxFuture, Cancel,
    commit::{Committed, Record},
    model::*,
    outlets::SourceRef,
};
use psyche_runtime::drive::Outcome;
use psyche_world::{Activity, Day, How, Observation};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Narrator(Mutex<Vec<Value>>);

impl Model for Narrator {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let request = input(wire);
            let mut answer = tell(&request);
            if let Some(agent) = request.get("agent") {
                answer["post"] = json!({"who":agent["agent_id"],"text":"High tide."});
            }
            self.0.lock().unwrap().push(request);
            Ok(Box::new(Reply::new(&answer)) as Box<dyn Answering>)
        })
    }
}

fn body(row: &Record) -> Value {
    serde_json::from_str(&row.proposal.body.0).unwrap()
}

fn hour(h: u64) -> At {
    At(START + h * HOUR)
}

fn journal(id: &str, hours: &[u64], sleep: u64) -> Day {
    let mut day = plan(1)
        .into_iter()
        .find_map(|item| match item {
            Activity::Journal(d) if d.agent.agent_id == id => Some(d),
            _ => None,
        })
        .unwrap();
    day.name = format!("until-{sleep}");
    day.slots = hours.iter().copied().map(hour).collect();
    day.close = hour(sleep);
    day
}

#[tokio::test]
async fn one_or_four_weeks_off_cost_the_same_without_inventing_history() {
    let mut baseline = None;
    for days in [7, 28] {
        let home = tempfile::tempdir().unwrap();
        let model = Arc::new(Narrator::default());
        let village = Village::open(home.path(), plan(3 + days), model.clone()).await;
        let from = hour(48 + 10).0;
        assert_eq!(village.live(At(from - 1)).await, 40);
        model.0.lock().unwrap().clear();

        let now = from + days * DAY;
        let steps = village.settle(At(now)).await;
        let calls = model.0.lock().unwrap().len();
        let rows = village.records().await;
        let returned = &rows[40..];
        let gaps: Vec<_> = returned
            .iter()
            .filter(|r| r.proposal.kind == "world_gap")
            .map(body)
            .collect();
        let cost = (steps, calls, gaps.len());
        assert!(steps <= 16 && calls <= 12, "{days} days off: {cost:?}");
        assert_eq!(cost, *baseline.get_or_insert(cost));
        assert_eq!(returned.len(), steps);
        assert!(!gaps.is_empty());
        for row in returned {
            let event = body(row);
            if row.proposal.kind == "world_gap" {
                assert!(event["post"].is_null() && event["occurred_at"].is_null());
                continue;
            }
            let at = row.proposal.at.0;
            assert!(at > now - DAY && at <= now, "invented event at {at}");
            assert_eq!(event["occurred_at"], at);
            assert_eq!(event["post"]["posted_at"], at);
            for gap in &gaps {
                let closed = gap["from"].as_u64().unwrap()..=gap["to"].as_u64().unwrap();
                assert!(!closed.contains(&at), "{at} inside {gap}");
            }
        }
        assert_eq!(
            returned.iter().filter(|r| r.proposal.at == At(now)).count(),
            4
        );
    }
}

#[tokio::test]
async fn a_week_later_the_second_beat_and_both_views_come_first() {
    let home = tempfile::tempdir().unwrap();
    let model = Arc::new(Narrator::default());
    let village = Village::open(home.path(), plan(8), model.clone()).await;
    assert_eq!(village.live(hour(10)).await, 4);
    for seq in [5, 6] {
        assert_eq!(
            village.wake(hour(13)).await,
            Outcome::Committed(Committed::Written(vec![seq]))
        );
    }
    let later = hour(7 * 24 + 13);
    village.settle(later).await;
    let rows = village.records().await;
    let meeting = format!("meet/kite+moss@{}", hour(13).0);
    for (row, suffix) in rows[4..8].iter().zip(["open", "1", "2", "close"]) {
        assert_eq!(row.key.0, format!("{meeting}/{suffix}"));
    }
    let close = body(&rows[7]);
    for id in ["kite", "moss"] {
        assert!(!close["participant_views"][id].as_str().unwrap().is_empty());
    }
    let calls = model.0.lock().unwrap();
    let first = body(&rows[5]);
    let second = body(&rows[6]);
    assert_ne!(first["event"], second["event"]);
    assert_eq!(calls[5]["observations"], json!([{"event":first["event"]}]));
    assert_eq!(
        calls[6]["observations"],
        json!([{"event":first["event"]},{"event":second["event"]}])
    );
}

#[tokio::test]
async fn sleep_starts_the_next_named_day_even_after_two_midnights() {
    let home = tempfile::tempdir().unwrap();
    let days = [
        journal("kite", &[23, 25], 26),
        journal("moss", &[22, 49], 50),
        journal("kite", &[34], 44),
        journal("moss", &[58], 68),
    ];
    let plan = days.clone().map(Activity::Journal).into();
    let village = Village::open(home.path(), plan, Arc::new(Storyteller)).await;
    assert_eq!(village.live(hour(68)).await, 10);
    let rows = village.records().await;
    for day in days {
        let prefix = format!("day/{}/named/{}/", day.agent.agent_id, day.name);
        let mut entries = rows.iter().filter(|r| r.key.0.starts_with(&prefix));
        for at in day.slots {
            assert_eq!(entries.next().unwrap().proposal.at, at);
        }
        let close = entries.next().unwrap();
        assert_eq!(close.key.0, format!("{prefix}close"));
        assert_eq!(close.proposal.at, day.close);
    }
}

#[tokio::test]
async fn rollback_cannot_reopen_a_gap_or_replay_a_lived_hour() {
    let home = tempfile::tempdir().unwrap();
    let day = journal("reed", &[6, 7, 34], 36);
    let village = Village::open(
        home.path(),
        vec![Activity::Journal(day)],
        Arc::new(Storyteller),
    )
    .await;
    village.settle(hour(34)).await;
    let before = village.records().await;
    assert!(before.iter().any(|r| r.proposal.kind == "world_gap"));
    assert_eq!(before.last().unwrap().proposal.at, hour(34));
    for h in [7, 33, 34] {
        assert_eq!(village.wake(hour(h)).await, Outcome::Quiet);
    }
    assert_eq!(village.settle(hour(36)).await, 1);
    let after = village.records().await;
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(after.last().unwrap().proposal.at, hour(36));
    assert!(contradictions(&after).is_empty());
}

#[tokio::test]
async fn observations_arrive_in_learned_order_at_world_time() {
    let home = tempfile::tempdir().unwrap();
    let model = Arc::new(Narrator::default());
    let mut day = journal("wren", &[10, 12], 22);
    for (id, occurred, learned) in [("fog", 6, 12), ("bell", 8, 9)] {
        day.observations.push(Observation {
            agent_id: "wren".into(),
            occurred_at: hour(occurred),
            learned_at: hour(learned),
            source: SourceRef {
                id: id.into(),
                revision: 1,
            },
            how: How::Heard {
                from: "reed".into(),
            },
            detail: id.into(),
        });
    }
    let village = Village::open(
        home.path(),
        vec![Activity::Journal(day.clone())],
        model.clone(),
    )
    .await;
    for o in day.observations {
        village.seat().put(&o.source).unwrap();
    }
    assert_eq!(village.settle(hour(10)).await, 1);
    assert_eq!(village.wake(At(hour(12).0 - 1)).await, Outcome::Quiet);
    assert_eq!(village.settle(hour(12)).await, 1);
    let calls = model.0.lock().unwrap();
    let refs = |i: usize| {
        calls[i]["observations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["event_ref"].as_str().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(refs(0), ["bell@1"]);
    assert_eq!(refs(1), ["bell@1", "record:1@1", "fog@1"]);
}
