// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::BoxFuture;
use serde_json::{Value, json};

fn src(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

#[test]
fn day_and_meeting_windows_keep_the_later_record_at_a_tied_boundary() {
    let p = start();
    let mut activities = plan();
    let Activity::Journal(day) = &mut activities[0] else {
        panic!()
    };
    for h in 2..=8 {
        day.observations.push(Observation {
            agent_id: "reed".into(),
            source: src(&format!("outside-{h}")),
            occurred_at: At(8 * HOUR),
            learned_at: At(8 * HOUR),
            how: How::Witnessed,
            detail: format!("Outside {h}"),
        });
    }
    let schedule = Schedule::new(owner(), activities).unwrap();
    let rows: Vec<_> = (1..=9)
        .map(|seq| Record {
            seq,
            engine: "world".into(),
            owner: owner(),
            key: StepKey(format!("day/reed/0/{seq}")),
            proposal: Proposal {
                kind: "world_day".into(),
                at: At(seq.saturating_sub(1).max(1) * HOUR),
                body: Json(json!({"detail":format!("Record {seq}")}).to_string()),
                made_from: vec![],
            },
        })
        .collect();
    let input = |phase, records: &[Record]| {
        let slot = schedule.slots.iter().find(|s| s.phase == phase).unwrap();
        block(super::super::request::input(
            slot,
            &schedule.activities[slot.activity],
            records,
            &p.1,
        ))
        .unwrap()
        .0
    };
    let beat = input(Phase::Beat, &rows);
    let events = beat["history"][1]["events"].as_array().unwrap();
    assert_eq!(events.len(), 8);
    assert_eq!(events[0]["detail"], "Record 2");
    assert_eq!(events[7]["detail"], "Record 9");
    let day = input(Phase::Entry, &rows[..2]);
    let observations = day["observations"].as_array().unwrap();
    assert_eq!(observations.len(), 8);
    assert_eq!(observations[0]["event_ref"], "record:2@1");
    assert_eq!(observations[1]["detail"], "Outside 2");
    assert_eq!(observations[7]["detail"], "Outside 8");
}

#[test]
fn a_day_remembers_the_meeting_partner_without_their_impression() {
    let mut p = start();
    for t in 0..4 {
        advance(&p.1, t);
    }
    p.reopen();
    for (id, peer, own, private) in [
        (
            "reed",
            "kite",
            "A tide mark was missing.",
            "The coast had shifted.",
        ),
        (
            "kite",
            "reed",
            "The coast had shifted.",
            "A tide mark was missing.",
        ),
    ] {
        let Activity::Journal(mut day) = plan().remove(0) else {
            panic!()
        };
        day.agent.agent_id = id.into();
        let worker = World::new(
            Schedule::new(owner(), vec![Activity::Journal(day)]).unwrap(),
            Arc::new(p.1.clone()),
            "script".into(),
        );
        let Some(Todo::Ask(_, runs)) = block(worker.next(&owner(), END)).unwrap() else {
            panic!()
        };
        let input: Value = serde_json::from_str(&runs.first.input).unwrap();
        let item = &input["observations"][0];
        assert_eq!(item["detail"], own);
        assert_eq!(item["peer_agent_id"], peer);
        assert_eq!(item["place"], "blue table");
        assert_eq!(
            item["topic"],
            "Compare a smudged tide chart with tide marks."
        );
        assert_eq!(item["event_ref"], "record:4@1");
        for hidden in [private, "Careful eye.", "Quiet precision."] {
            assert!(!runs.first.input.contains(hidden));
        }
    }
}

#[test]
fn withdrawn_observation_leaves_the_other_two_for_the_next_entry() {
    let mut p = start();
    let Activity::Journal(mut day) = plan().remove(0) else {
        panic!()
    };
    for (hour, id, detail) in [
        (9, "lost", "A hidden buoy"),
        (10, "ink", "Faded ink"),
        (11, "map", "A new chart"),
    ] {
        p.put(&src(id));
        day.observations.push(Observation {
            agent_id: day.agent.agent_id.clone(),
            source: src(id),
            occurred_at: At(hour * HOUR),
            learned_at: At(hour * HOUR),
            how: How::Witnessed,
            detail: detail.into(),
        });
    }
    let schedule = Schedule::new(owner(), vec![Activity::Journal(day)]).unwrap();
    p.withdraw("lost");
    p.reopen();
    let worker = World::new(schedule, Arc::new(p.1.clone()), "script".into());
    let todo = block(worker.next(&owner(), END)).unwrap().unwrap();
    let Todo::Ask(step, runs) = &todo else {
        panic!("a withdrawn observation skipped the entire day entry")
    };
    let run = &runs.first;
    assert!(!run.input.contains("lost") && !run.input.contains("hidden buoy"));
    let input: Value = serde_json::from_str(&run.input).unwrap();
    let observations = input["observations"].as_array().unwrap();
    assert_eq!(observations.len(), 2);
    assert_eq!(observations[0]["detail"], "Faded ink");
    assert_eq!(observations[1]["detail"], "A new chart");
    assert_eq!(step.basis, [src("ink"), src("map")]);
    let c = claim(&p.1, &todo, 1);
    let answer = Json(
        json!({
            "cause":"chart","summary":"Reed read the chart.","detail":"The ink had faded.",
            "made_from":["ink@1","map@1"],"post":null
        })
        .to_string(),
    );
    let proposal = worker
        .read(
            step,
            &[Asked {
                run,
                answer: &answer,
            }],
        )
        .unwrap();
    assert!(proposal[0].made_from.is_empty());
    assert_eq!(
        block(p.1.commit(c, proposal)).unwrap(),
        Committed::Written(vec![1])
    );
    let rows = block(p.1.read("world", &owner(), 0, 1)).unwrap();
    assert_eq!(rows[0].proposal.kind, "world_day");
}

#[test]
fn a_withdrawn_plan_still_skips_a_day_or_meeting() {
    for mut activity in plan() {
        let p = start();
        let required = src("plan");
        p.put(&required);
        match &mut activity {
            Activity::Journal(d) => d.basis.push(required),
            Activity::Meet(m) => m.basis.push(required),
        }
        let worker = World::new(
            Schedule::new(owner(), vec![activity]).unwrap(),
            Arc::new(p.1.clone()),
            "script".into(),
        );
        p.withdraw("plan");
        let todo = block(worker.next(&owner(), END)).unwrap().unwrap();
        let c = claim(&p.1, &todo, 0);
        let Todo::Ready(_, skip) = todo else { panic!() };
        assert_eq!(skip[0].kind, "world_skipped");
        assert_eq!(
            block(p.1.commit(c, skip)).unwrap(),
            Committed::Written(vec![1])
        );
    }
}

#[test]
fn timeline_is_atomic_with_the_event_and_survives_outside_withdrawal() {
    let p = start();
    p.put(&src("chart"));
    let mut activities = plan();
    let Activity::Meet(m) = &mut activities[1] else {
        panic!()
    };
    m.basis.push(src("chart"));
    let w = World::new(
        Schedule::new(owner(), activities).unwrap(),
        Arc::new(p.1.clone()),
        "test".into(),
    );
    let todo = block(w.next(&owner(), END)).unwrap().unwrap();
    let c = claim(&p.1, &todo, 0);
    assert_eq!(
        block(p.1.commit(c, propose(&p.1, todo))).unwrap(),
        Committed::Written(vec![1])
    );
    for t in 1..4 {
        advance(&p.1, t);
    }
    let Todo::Ask(s, q) = next(&p.1) else {
        panic!()
    };
    let run = &q.first;
    for bad in [
        answer(&s).0.replace("A recovered tide mark.", " "),
        answer(&s).0.replace("reed", "outsider"),
    ] {
        assert!(
            w.read(
                &s,
                &[Asked {
                    run,
                    answer: &Json(bad)
                }]
            )
            .is_err()
        );
    }
    advance(&p.1, 4);
    let records = block(p.1.read("world", &owner(), 4, 1)).unwrap();
    let v: Value = serde_json::from_str(&records[0].proposal.body.0).unwrap();
    assert_eq!(v["event_key"], s.key.0);
    assert_eq!(v["witnesses"], json!(["reed"]));
    assert_eq!(v["occurred_at"], 15 * HOUR);
    assert_eq!(v["learned_at"], 15 * HOUR);
    assert_eq!(v["post"]["posted_at"], 15 * HOUR);
    p.withdraw("chart");
    let kept = block(p.1.read("world", &owner(), 0, 9)).unwrap();
    assert_eq!(kept.len(), 5);
    assert_eq!(kept[4].proposal.body, records[0].proposal.body);
    assert_eq!(block(p.1.done("world", &owner(), 0, 9)).unwrap().len(), 5);
    assert_eq!(step(&next(&p.1)).key.0, "day/reed/named/watch/close");
}

struct Recall;
impl Memories for Recall {
    fn recall<'a>(
        &'a self,
        who: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<Memory>, WorkerError>> {
        Box::pin(async move {
            if who.agent() == "kite" {
                std::future::pending().await
            } else {
                Ok(Some(Memory {
                    sources: vec![src("remembered")],
                    detail: r"An invented brass compass \ north".into(),
                }))
            }
        })
    }
}

#[test]
fn forgetting_vetoes_inflight_work_but_does_not_erase_an_event() {
    for before in [true, false] {
        let p = start();
        p.put(&src("remembered"));
        advance(&p.1, 0);
        let w = world(&p.1).with_memories(Arc::new(Recall));
        let todo = block(w.next(&owner(), END)).unwrap().unwrap();
        let c = claim(&p.1, &todo, 1);
        let Todo::Ask(s, q) = todo else { panic!() };
        assert!(s.basis.contains(&src("remembered")));
        let input: Value = serde_json::from_str(&q.first.input).unwrap();
        assert_eq!(
            input["remembers"],
            json!([{"agent_id":"reed","detail":r"An invented brass compass \ north"}])
        );
        let copied = Json(
            json!({"event":r"Reed found An invented brass compass \ north.","post":null})
                .to_string(),
        );
        assert!(
            w.read(
                &s,
                &[Asked {
                    run: &q.first,
                    answer: &copied
                }]
            )
            .is_err()
        );
        let plain = next(&p.1);
        assert_eq!(step(&plain).key, s.key);
        let proposal = w
            .read(
                &s,
                &[Asked {
                    run: &q.first,
                    answer: &answer(&s),
                }],
            )
            .unwrap();
        assert!(!proposal[0].made_from.contains(&src("remembered")));
        assert!(!proposal[0].body.0.contains("compass"));
        if before {
            p.withdraw("remembered");
        }
        let result = block(p.1.commit(c, proposal)).unwrap();
        if before {
            assert_eq!(result, Committed::Refused(Refusal::Withdrawn));
        } else {
            assert_eq!(result, Committed::Written(vec![2]));
            p.withdraw("remembered");
            assert_eq!(block(p.1.read("world", &owner(), 1, 1)).unwrap().len(), 1);
        }
        let Todo::Ask(_, after) = block(w.next(&owner(), END)).unwrap().unwrap() else {
            panic!()
        };
        assert_eq!(
            serde_json::from_str::<Value>(&after.first.input).unwrap()["remembers"],
            json!([])
        );
    }
}

#[test]
fn restarted_character_gets_recent_unposted_backstory_across_days() {
    let mut p = start();
    let mut days = Vec::new();
    for day in 0..6 {
        let Activity::Journal(mut d) = plan().remove(0) else {
            panic!()
        };
        d.name = format!("watch-{day}");
        d.slots[0].0 += day * 24 * HOUR;
        d.close.0 += day * 24 * HOUR;
        days.push(Activity::Journal(d));
    }
    for seq in 0..11 {
        p.reopen();
        let w = World::new(
            Schedule::new(owner(), days.clone()).unwrap(),
            Arc::new(p.1.clone()),
            "script".into(),
        );
        let todo = block(w.next(&owner(), At(END.0 + seq / 2 * 24 * HOUR)))
            .unwrap()
            .unwrap();
        let c = claim(&p.1, &todo, seq);
        let Todo::Ask(s, q) = todo else { panic!() };
        let input: Value = serde_json::from_str(&q.first.input).unwrap();
        let observations = input["observations"].as_array().unwrap();
        assert_eq!(observations.len(), usize::try_from(seq.min(8)).unwrap());
        if seq > 0 {
            assert_eq!(
                observations.last().unwrap()["detail"],
                format!("Tide entry {}", seq - 1)
            );
        }
        let answer=Json(json!({"summary":"The coast.","detail":format!("Tide entry {seq}"),"cause":"tide","post":null}).to_string());
        let proposal = w
            .read(
                &s,
                &[Asked {
                    run: &q.first,
                    answer: &answer,
                }],
            )
            .unwrap();
        assert_eq!(
            block(p.1.commit(c, proposal)).unwrap(),
            Committed::Written(vec![seq + 1])
        );
    }
}

#[test]
fn a_missing_late_or_unchanged_hint_leaves_the_prefix_alone() {
    let mut notes = vec![changed_hint(None, Some(("calm", src("record:1")))).unwrap()];
    let original = notes.clone();
    for mood in [None, Some("calm"), Some("quiet")] {
        notes.extend(changed_hint(
            notes.last(),
            mood.map(|m| (m, src("record:2"))),
        ));
    }
    assert_eq!(notes.len(), 2);
    assert_eq!(&notes[..1], original);
    assert_eq!(notes[1].from, [src("record:2")]);
}
