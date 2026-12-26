// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
use super::*;

#[test]
fn exhausted_meeting_stays_closed_after_restart_and_clock_rollback() {
    let mut p = start();
    advance(&p.1, 0);
    let todo = next(&p.1);
    let c = claim(&p.1, &todo, 1);
    let failed = world(&p.1).give_up(step(&todo));
    assert_eq!(failed.kind, "world_give_up");
    assert_eq!(block(p.1.commit(c, failed)).unwrap(), Committed::Written(2));
    p.reopen();
    assert!(
        block(world(&p.1).next(&owner(), At(9 * HOUR)))
            .unwrap()
            .is_none()
    );
    assert_eq!(step(&next(&p.1)).key.0, "day/reed/0/54000000");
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
    assert_eq!(p.kind, "world_absent");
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
            Committed::Written(t + 1)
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
