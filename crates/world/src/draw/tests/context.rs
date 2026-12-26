// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
use super::*;
use contracts::BoxFuture;
use serde_json::{Value, json};

fn src(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

#[test]
fn timeline_is_atomic_with_the_event_and_inherits_withdrawal() {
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
        Committed::Written(1)
    );
    for t in 1..4 {
        advance(&p.1, t);
    }
    let Todo::Ask(s, q) = next(&p.1) else {
        panic!()
    };
    let run = &q.first;
    for bad in [
        answer(&s).0.replace("54000100", "53000000"),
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
    assert_eq!(v["post"]["posted_at"], 15 * HOUR + 100);
    p.withdraw("chart");
    assert!(block(p.1.read("world", &owner(), 0, 9)).unwrap().is_empty());
    assert_eq!(block(p.1.done("world", &owner(), 0, 9)).unwrap().len(), 5);
    assert_eq!(step(&next(&p.1)).key.0, "day/reed/0/close");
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
                    source: src("remembered"),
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
        assert!(!proposal.made_from.contains(&src("remembered")));
        assert!(!proposal.body.0.contains("compass"));
        if before {
            p.withdraw("remembered");
        }
        let result = block(p.1.commit(c, proposal)).unwrap();
        if before {
            assert_eq!(result, Committed::Refused(Refusal::Withdrawn));
        } else {
            assert_eq!(result, Committed::Written(2));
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
            Committed::Written(seq + 1)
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
