// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use serde_json::Value;

#[test]
fn a_return_meeting_can_retry_even_before_its_first_beat() {
    let p = start();
    for t in 0..5 {
        advance(&p.1, t);
    }
    let Activity::Meet(mut meeting) = plan().remove(1) else {
        panic!()
    };
    meeting.at = At(17 * HOUR);
    let worker = World::new(
        Schedule::new(owner(), vec![Activity::Meet(meeting)]).unwrap(),
        Arc::new(p.1.clone()),
        "script".into(),
    );
    let next = || block(worker.next(&owner(), END)).unwrap().unwrap();
    let opening = next();
    let c = claim(&p.1, &opening, 5);
    let Todo::Ready(_, proposal) = opening else {
        panic!()
    };
    assert_eq!(
        block(p.1.commit(c, proposal)).unwrap(),
        Committed::Written(vec![6])
    );
    for (t, event) in [(6, "A chart unfolded."), (7, "A mark emerged.")] {
        let todo = next();
        let c = claim(&p.1, &todo, t);
        let Todo::Ask(step, runs) = todo else {
            panic!()
        };
        let run = &runs.first;
        let short = worker.shorter(&step, run).expect("history can be removed");
        let before: Value = serde_json::from_str(&run.input).unwrap();
        let after: Value = serde_json::from_str(&short.input).unwrap();
        assert_eq!(short.instructions, run.instructions);
        for key in ["place", "topic", "participants", "observations"] {
            assert_eq!(after[key], before[key]);
        }
        assert_eq!(after["history"][0]["events"], serde_json::json!([]));
        assert_eq!(
            after["history"][1]["events"],
            serde_json::json!([before["history"][1]["events"][1]])
        );
        for i in 0..2 {
            assert_eq!(
                after["history"][i]["peer_update"],
                before["history"][i]["peer_update"]
            );
        }
        let minimal = worker.shorter(&step, &short).unwrap();
        assert!(worker.shorter(&step, &minimal).is_none());
        let answer = Json(serde_json::json!({"event":event,"post":null}).to_string());
        let proposal = worker
            .read(
                &step,
                &[Asked {
                    run: &short,
                    answer: &answer,
                }],
            )
            .unwrap();
        assert_eq!(
            block(p.1.commit(c, proposal)).unwrap(),
            Committed::Written(vec![t + 1])
        );
    }
    let Todo::Ask(step, runs) = next() else {
        panic!()
    };
    let first = worker.shorter(&step, &runs.first).unwrap();
    let short = worker.shorter(&step, &first).unwrap();
    let history_removed: Value = serde_json::from_str(&short.input).unwrap();
    assert_eq!(history_removed["observations"].as_array().unwrap().len(), 2);
    let minimal = worker.shorter(&step, &short).unwrap();
    let input: Value = serde_json::from_str(&minimal.input).unwrap();
    assert_eq!(
        input["observations"],
        serde_json::json!([{"event":"A mark emerged."}])
    );
    assert!(worker.shorter(&step, &minimal).is_none());
}

#[test]
fn exhausted_meeting_stays_closed_after_restart_and_clock_rollback() {
    let mut p = start();
    advance(&p.1, 0);
    let todo = next(&p.1);
    let c = claim(&p.1, &todo, 1);
    let failed = world(&p.1).give_up(step(&todo));
    assert_eq!(failed[0].kind, "world_give_up");
    assert_eq!(
        block(p.1.commit(c, failed)).unwrap(),
        Committed::Written(vec![2])
    );
    p.reopen();
    assert!(
        block(world(&p.1).next(&owner(), At(9 * HOUR)))
            .unwrap()
            .is_none()
    );
    assert_eq!(step(&next(&p.1)).key.0, "day/reed/named/watch/54000000");
}

#[test]
fn simultaneous_encounters_cannot_double_book_one_agent() {
    let p = start();
    for t in 0..4 {
        advance(&p.1, t);
    }
    let mut schedule = plan();
    let mut other = schedule[1].clone();
    let Activity::Meet(m) = &mut other else {
        panic!()
    };
    m.participants[1].agent_id = "wren".into();
    schedule.push(other);
    let w = World::new(
        Schedule::new(owner(), schedule).unwrap(),
        Arc::new(p.1.clone()),
        "script".into(),
    );
    let Some(Todo::Ready(s, p)) = block(w.next(&owner(), END)).unwrap() else {
        panic!()
    };
    assert!(s.key.0.contains("reed+wren"));
    assert_eq!(p[0].kind, "world_absent");
}

#[test]
fn after_a_week_an_open_meeting_finishes_before_one_gap() {
    let p = start();
    advance(&p.1, 0);
    let later = At(7 * 24 * HOUR);
    for t in 1..=4 {
        let todo = block(world(&p.1).next(&owner(), later)).unwrap().unwrap();
        let c = claim(&p.1, &todo, t);
        let proposal = propose(&p.1, todo);
        assert_eq!(
            block(p.1.commit(c, proposal)).unwrap(),
            Committed::Written(vec![t + 1])
        );
    }
    let rows = block(p.1.read("world", &owner(), 1, 9)).unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r.proposal.kind.as_str())
            .collect::<Vec<_>>(),
        ["world_event", "world_event", "world_views", "world_gap"]
    );
    assert!(block(world(&p.1).next(&owner(), later)).unwrap().is_none());
}
