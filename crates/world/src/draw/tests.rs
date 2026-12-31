// SPDX-License-Identifier: AGPL-3.0-only
mod attack;
mod context;
mod days;
mod history;
mod memory;
pub(crate) mod support;
mod time;
use crate::*;
use psys_outlets::{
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

fn claim_source(p: &Place, key: &str, id: &str, revision: u64) -> Claimed {
    let step = Step {
        engine: "world".into(),
        owner: owner(),
        key: StepKey(key.into()),
        basis: vec![SourceRef {
            id: id.into(),
            revision,
        }],
        seen: None,
    };
    block(p.1.claim(step, At(0), 10, 3)).unwrap()
}

#[test]
fn first_claim_remembers_an_unregistered_source_across_restart() {
    let mut p = start();
    let line = SourceRef {
        id: "line/1".into(),
        revision: 5,
    };
    assert!(block(p.1.fallen(&[line])).unwrap().is_empty());
    assert!(matches!(
        claim_source(&p, "a", "line/1", 2),
        Claimed::Yours(_)
    ));
    p.reopen();
    assert_eq!(
        claim_source(&p, "b", "line/1", 1),
        Claimed::No(Refusal::Changed)
    );
}

#[test]
fn a_higher_claim_invalidates_a_pending_older_revision() {
    let p = start();
    let Claimed::Yours(old) = claim_source(&p, "old", "line/2", 1) else {
        panic!()
    };
    assert!(matches!(
        claim_source(&p, "new", "line/2", 2),
        Claimed::Yours(_)
    ));
    let proposal = world(&p.1).give_up(old.step());
    assert_eq!(
        block(p.1.commit(old, proposal)).unwrap(),
        Committed::Refused(Refusal::Changed)
    );
}

#[test]
fn proposal_alone_registers_an_outside_revision() {
    let mut p = start();
    let todo = next(&p.1);
    let c = claim(&p.1, &todo, 0);
    let mut proposal = propose(&p.1, todo);
    proposal[0].made_from.push(SourceRef {
        id: "line/3".into(),
        revision: 2,
    });
    assert_eq!(
        block(p.1.commit(c, proposal)).unwrap(),
        Committed::Written(vec![1])
    );
    p.reopen();
    assert_eq!(
        claim_source(&p, "old", "line/3", 1),
        Claimed::No(Refusal::Changed)
    );
    assert!(matches!(
        claim_source(&p, "new", "line/3", 3),
        Claimed::Yours(_)
    ));
    assert!(
        block(p.1.read("world", &owner(), 0, 10))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_newer_proposal_revision_retires_the_previous_record() {
    let mut p = start();
    for rev in 1..=2 {
        // Independent steps: the second must not depend on the row it retires.
        let Claimed::Yours(c) = claim_source(&p, &format!("step/{rev}"), "plan", 1) else {
            panic!()
        };
        let mut proposal = world(&p.1).give_up(c.step());
        proposal[0].made_from = vec![SourceRef {
            id: "line/5".into(),
            revision: rev,
        }];
        assert_eq!(
            block(p.1.commit(c, proposal)).unwrap(),
            Committed::Written(vec![rev])
        );
    }
    p.reopen();
    let records = block(p.1.read("world", &owner(), 0, 10)).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].seq, 2);
    p.withdraw("record:2");
    p.reopen();
    assert!(
        block(p.1.read("world", &owner(), 0, 10))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        claim_source(&p, "gone", "record:2", 1),
        Claimed::No(Refusal::Withdrawn)
    );
}

#[test]
fn withdrawal_before_first_use_is_permanent_and_unknown_records_never_stand() {
    let mut p = start();
    p.withdraw("line/4");
    p.reopen();
    assert_eq!(
        claim_source(&p, "missing", "record:99", 1),
        Claimed::No(Refusal::Withdrawn)
    );
    assert_eq!(
        claim_source(&p, "first", "line/4", 1),
        Claimed::No(Refusal::Withdrawn)
    );
    p.put(&SourceRef {
        id: "line/4".into(),
        revision: 2,
    });
    assert_eq!(
        claim_source(&p, "later", "line/4", 2),
        Claimed::No(Refusal::Withdrawn)
    );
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
    assert_eq!(skip[0].kind, "world_gap");
    assert_eq!(
        block(seat.commit(b, skip)).unwrap(),
        Committed::Written(vec![1])
    );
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
    assert_eq!(skip[0].kind, "world_absent");
    assert_eq!(
        block(p.1.commit(c, skip)).unwrap(),
        Committed::Written(vec![1])
    );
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
    let bare = w.shorter(&s, &short).unwrap();
    assert!(!bare.input.contains("recent"));
    assert!(w.shorter(&s, &bare).is_none());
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
    bad[0].kind = "calendar".into();
    assert_eq!(
        block(seat.commit(c, bad)).unwrap(),
        Committed::Refused(Refusal::NotAllowed)
    );
}

mod recovery;
use recovery::two_calls;
