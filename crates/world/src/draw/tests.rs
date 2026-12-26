// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
mod attack;
mod context;
mod support;
mod time;
use crate::*;
use contracts::{
    At, Json, Owner,
    commit::*,
    outlets::SourceRef,
    run::*,
    seat_test::{Bench, block, broken},
};
use std::sync::Arc;
use support::{seat::*, *};

fn start() -> Place {
    let p = Place::new();
    block(p.1.start("world")).unwrap();
    p
}

#[test]
fn public_commit_kit() {
    assert_eq!(broken(Place::new), Vec::<&str>::new());
}

#[test]
fn yield_replays_identical_request_and_stop_fences_the_answer() {
    let p = start();
    let seat = &p.1;
    assert_eq!(advance(seat, 0), 1);
    let first = next(seat);
    let Todo::Ask(_, a) = &first else { panic!() };
    let a = &a.first;
    assert_eq!(a.urgency, Urgency::Idle);
    assert_eq!(advance(seat, 1), 2);
    let second = next(seat);
    let Todo::Ask(_, b) = &second else { panic!() };
    let b = &b.first;
    assert_eq!(
        (&a.instructions, &a.lane, &a.shape),
        (&b.instructions, &b.lane, &b.shape)
    );
    assert_ne!(a.input, b.input);
    let c = claim(seat, &second, 2);
    let late = Claim::issue(c.step().clone(), c.generation(), c.fence());
    block(seat.release(c)).unwrap();
    let again = next(seat);
    let Todo::Ask(_, q) = &again else { panic!() };
    assert_eq!(&q.first, b);
    let fresh = claim(seat, &again, 3);
    assert_eq!(
        block(seat.commit(late, propose(seat, second))).unwrap(),
        Committed::Refused(Refusal::NotHeld)
    );
    block(seat.stop("world")).unwrap();
    block(seat.start("world")).unwrap();
    assert_eq!(
        block(seat.commit(fresh, propose(seat, again))).unwrap(),
        Committed::Refused(Refusal::Stopped)
    );
    assert_eq!(advance(seat, 4), 3);
    assert_eq!(advance(seat, 5), 4);
    let Todo::Ask(_, day) = next(seat) else {
        panic!()
    };
    assert!(day.first.input.contains("A tide mark was missing."));
    assert!(!day.first.input.contains("The coast had shifted."));
}

#[test]
fn competing_clocks_gap_once_and_cannot_go_back() {
    let p = start();
    let seat = &p.1;
    let now = At(7 * 24 * HOUR);
    let early = next(seat);
    let gap = block(world(seat).next(&owner(), now)).unwrap().unwrap();
    let a = claim(seat, &early, 0);
    let b = claim(seat, &gap, 0);
    let Todo::Ready(_, skip) = gap else { panic!() };
    assert_eq!(skip.kind, "world_gap");
    assert_eq!(block(seat.commit(b, skip)).unwrap(), Committed::Written(1));
    assert_eq!(
        block(seat.commit(a, propose(seat, early))).unwrap(),
        Committed::Refused(Refusal::Changed)
    );
    for at in [now, END] {
        assert!(block(world(seat).next(&owner(), at)).unwrap().is_none());
    }
}

#[test]
fn absence_is_final_and_never_prompts_for_an_encounter() {
    let p = start();
    let mut activities = plan();
    let Activity::Meet(m) = &mut activities[1] else {
        panic!()
    };
    m.participants[0].free = false;
    let w = World::new(
        Schedule::new(owner(), activities).unwrap(),
        Arc::new(p.1.clone()),
        "script".into(),
    );
    assert!(block(w.next(&owner(), At(0))).unwrap().is_none());
    let todo = block(w.next(&owner(), END)).unwrap().unwrap();
    let c = claim(&p.1, &todo, 0);
    let Todo::Ready(_, skip) = todo else { panic!() };
    assert_eq!(skip.kind, "world_absent");
    assert_eq!(block(p.1.commit(c, skip)).unwrap(), Committed::Written(1));
    assert!(step(&next(&p.1)).key.0.starts_with("day/"));
    assert!(block(w.next(&Owner::new("archive", "other", "world").unwrap(), END)).is_err());
}

#[test]
fn only_visible_evidence_can_be_cited_even_after_shortening() {
    let p = start();
    let mut activities = plan();
    activities.truncate(1);
    let Activity::Journal(d) = &mut activities[0] else {
        panic!()
    };
    for (id, hour, who) in [
        ("future", 16, "reed"),
        ("recent", 12, "reed"),
        ("old", 10, "reed"),
        ("other", 11, "kite"),
    ] {
        let source = SourceRef {
            id: id.into(),
            revision: 1,
        };
        p.put(&source);
        d.observations.push(Observation {
            source,
            agent_id: who.into(),
            occurred_at: At(HOUR),
            learned_at: At(hour * HOUR),
            how: How::Heard {
                from: "kite".into(),
            },
            detail: id.into(),
        });
    }
    let w = World::new(
        Schedule::new(owner(), activities).unwrap(),
        Arc::new(p.1.clone()),
        "script".into(),
    );
    let todo = block(w.next(&owner(), END)).unwrap().unwrap();
    let c = claim(&p.1, &todo, 0);
    let Todo::Ask(s, q) = todo else { panic!() };
    let q = q.first;
    assert!(!q.input.contains("future") && !q.input.contains("other"));
    let short = w.shorter(&s, &q).unwrap();
    let cite = |id: &str| {
        Json(format!(
            r#"{{"cause":"map","summary":"Chart.","detail":"Ink.","made_from":["{id}@1"]}}"#
        ))
    };
    assert!(
        w.read(
            &s,
            &[Asked {
                run: &short,
                answer: &cite("old")
            }]
        )
        .is_err()
    );
    assert!(
        w.read(
            &s,
            &[Asked {
                run: &q,
                answer: &cite("future")
            }]
        )
        .is_err()
    );
    let proposal = w
        .read(
            &s,
            &[Asked {
                run: &short,
                answer: &cite("recent"),
            }],
        )
        .unwrap();
    p.withdraw("recent");
    assert_eq!(
        block(p.1.commit(c, proposal)).unwrap(),
        Committed::Refused(Refusal::Withdrawn)
    );
}

#[test]
fn private_outputs_cannot_grant_authority_or_add_participants() {
    let p = start();
    let seat = &p.1;
    for t in 0..3 {
        advance(seat, t);
    }
    let todo = next(seat);
    let c = claim(seat, &todo, 4);
    let Todo::Ask(s, q) = &todo else { panic!() };
    let good = answer(s).0;
    let schema: serde_json::Value = serde_json::from_str(&q.first.shape.schema.0).unwrap();
    let views = &schema["properties"]["participant_views"];
    assert_eq!(views["type"], "array");
    assert_eq!(views["items"]["additionalProperties"], false);
    for bad in [
        good.replace(
            "\"participant_views\":[",
            r#""participant_views":[{"agent_id":"reed","view":"Duplicate."},"#,
        ),
        good.replace("kite", "outsider"),
        good.replace("closer", "approved"),
        good.replace("\"note\":", "\"score\":1,\"note\":"),
        good.replace("\"tags\":", "\"calendar\":true,\"tags\":"),
        good.replace("\"tags\":", "\"transcript\":[],\"tags\":"),
        good.replace("A tide mark was missing.", " "),
    ] {
        assert!(
            world(seat)
                .read(
                    s,
                    &[Asked {
                        run: &q.first,
                        answer: &Json(bad)
                    }]
                )
                .is_err()
        );
    }
    let mut bad = propose(seat, todo);
    bad.kind = "calendar".into();
    assert_eq!(
        block(seat.commit(c, bad)).unwrap(),
        Committed::Refused(Refusal::NotAllowed)
    );
}

mod recovery;
use recovery::two_calls;
