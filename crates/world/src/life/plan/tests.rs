// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::life::support::*;

type Step = (String, Ms, Body);
const SHARED: &str = "meet/1/kite+reed/close#0";
const PROMISE: &str = "promise#0";

fn next(day: u64) -> Next {
    Next {
        at: at(day, 10, 0),
        place: "pier".into(),
        what: "Read the tide.".into(),
    }
}

fn promised() -> Setting {
    let mut s = setting();
    s.promises.push(Promise {
        agents: vec!["reed".into()],
        aim: "Draw a chart.".into(),
        next: next(1),
        since: MIDNIGHT,
    });
    s
}

fn wake(agent: &str, day: u32, plans: Vec<PlanMove>) -> Step {
    let time = at(day.into(), 8, 0);
    (
        format!("life/{agent}/{day}/wake"),
        time,
        Body::Wake(Wake {
            agent: agent.into(),
            day,
            at: time,
            until: time + 14 * HOUR,
            plans,
            tries: vec![],
            read: vec![],
            comments: vec![],
            gave_up: false,
        }),
    )
}

#[test]
fn an_aim_stands_from_its_own_day_and_is_never_planted_twice() {
    let mut s = setting();
    s.seeds.push(Seed {
        agent: "reed".into(),
        day: 1,
        aim: "Mend the gauge.".into(),
    });
    let start = Life::start(&s);
    assert_eq!(start.plans["seed#0"].agents, ["reed"]);
    assert!(!start.plans.contains_key("seed#1"));
    let drop = PlanMove::Drop {
        plan: "seed#0".into(),
        why: "Enough.".into(),
    };
    let night = at(0, 23, 0);
    let sleep = Body::Sleep(Sleep {
        agent: "reed".into(),
        day: 0,
        at: night,
        next_wake: at(1, 7, 30),
        went: vec![],
        summary: None,
        post: None,
        matters: vec![],
    });
    let life = fold(
        &s,
        &[
            wake("reed", 0, vec![drop]),
            ("life/reed/0/sleep".into(), night, sleep),
        ],
    );
    assert_eq!(life.plans["seed#0"].state, PlanState::Dropped);
    assert_eq!(life.plans["seed#1"].state, PlanState::Open);
}

#[test]
fn an_aim_also_stands_when_a_gap_brings_its_day() {
    let mut s = setting();
    s.seeds.push(Seed {
        agent: "reed".into(),
        day: 1,
        aim: "Mend the gauge.".into(),
    });
    let gap = Body::Gap(Gap {
        from: at(0, 20, 0),
        to: at(1, 8, 0),
    });
    let life = fold(
        &s,
        &[wake("reed", 0, vec![]), ("gap".into(), at(1, 8, 0), gap)],
    );
    assert_eq!(life.days["reed"].day, 1);
    assert_eq!(life.plans["seed#1"].state, PlanState::Open);
}

fn again(plans: Vec<PlanMove>) -> Step {
    let time = at(1, 12, 0);
    (
        "life/reed/1/again/2".into(),
        time,
        Body::Rethink(Rethink {
            agent: "reed".into(),
            day: 1,
            at: time,
            about: vec![2],
            tries: vec![],
            plans,
            gave_up: false,
        }),
    )
}

fn new() -> PlanMove {
    PlanMove::New {
        aim: "Chart the tide.".into(),
        next: Some(next(1)),
    }
}

fn moved(plan: &str, day: u64) -> PlanMove {
    PlanMove::Next {
        plan: plan.into(),
        next: next(day),
    }
}

fn verdict(id: &str, day: u64, result: Outcome) -> Verdict {
    let n = next(day);
    Verdict {
        agent: "reed".into(),
        attempt: Attempt {
            at: n.at,
            until: n.at + HOUR,
            place: n.place,
            what: n.what,
            with: vec![],
            plan: Some(id.into()),
        },
        result,
        missed: vec![],
    }
}

fn tick(verdicts: Vec<Verdict>) -> Step {
    let at = verdicts[0].attempt.at;
    (
        format!("tick/{at}"),
        at,
        Body::Tick(Tick {
            at,
            verdicts,
            sights: vec![],
            encounters: vec![],
        }),
    )
}

fn agreement() -> Step {
    let time = at(0, 14, 0);
    (
        "meet/1/kite+reed/close".into(),
        time,
        Body::Close(Close {
            meeting: "meet/1/kite+reed".into(),
            at: time,
            until: time + HOUR,
            ending: Ending::Left,
            what: None,
            sides: vec![],
            agreed: vec![Offer {
                plan: None,
                over: false,
                aim: "Copy the marks.".into(),
                next: Some(next(1)),
                basis: None,
            }],
            proposed: vec![],
            joined: vec![],
        }),
    )
}

#[test]
fn an_aim_that_leans_on_its_day_says_which_day_that_was() {
    let s = setting();
    let own = |aim: &str| PlanMove::New {
        aim: aim.into(),
        next: None,
    };
    let plans = vec![own("오늘 고친 조끼를 입어 본다."), own("Mend the vest.")];
    let mut talk = agreement();
    if let Body::Close(c) = &mut talk.2 {
        c.agreed[0].aim = "Pass today's mark".into();
        // They said it before midnight and parted after it.
        (c.at, c.until) = (at(0, 23, 50), at(1, 0, 20));
    }
    let life = fold(&s, &[wake("reed", 0, plans), talk]);
    let told = |id: &str| life.plans[id].told(&s);
    assert_eq!(
        told("life/reed/0/wake#0"),
        "오늘 고친 조끼를 입어 본다. (Written on 2026-03-02 Monday 08:00.)"
    );
    assert_eq!(told("life/reed/0/wake#1"), "Mend the vest.");
    assert_eq!(
        told(SHARED),
        "Pass today's mark (Written on 2026-03-02 Monday 23:50.)"
    );
}

#[test]
fn four_days_from_miss_to_kept_and_done() {
    let id = "life/reed/0/wake#0";
    let steps = [
        wake("reed", 0, vec![new()]),
        wake("reed", 1, vec![]),
        tick(vec![verdict(id, 1, Outcome::Closed)]),
        wake("reed", 2, vec![moved(id, 2)]),
        tick(vec![verdict(id, 2, Outcome::Went)]),
        wake("reed", 3, vec![PlanMove::Done { plan: id.into() }]),
    ];
    assert_eq!(unanswered(&fold(&setting(), &steps[..3]), "reed"), [id]);
    let kept = fold(&setting(), &steps[..5]);
    assert!(today(&kept, "reed", 0, Ms::MAX).is_empty());
    let life = fold(&setting(), &steps);
    let plan = &life.plans[id];
    assert_eq!(plan.state, PlanState::Done);
    assert_eq!(plan.kept, [5]);
    assert_eq!(plan.trail, [1, 3, 4, 5, 6]);
    assert!(!plan.ended.as_ref().unwrap().is_empty());
}

#[test]
fn done_needs_a_kept_step() {
    let life = fold(
        &promised(),
        &[wake(
            "reed",
            0,
            vec![PlanMove::Done {
                plan: PROMISE.into(),
            }],
        )],
    );
    assert_eq!(life.plans[PROMISE].state, PlanState::Open);
    assert_eq!(today(&life, "reed", next(1).at, next(1).at + HOUR).len(), 1);
}

#[test]
fn one_absence_misses_the_agreement_for_both() {
    let mut absent = verdict(SHARED, 1, Outcome::Went);
    absent.agent = "kite".into();
    absent.missed.push("reed".into());
    let went = verdict(SHARED, 1, Outcome::Went);
    for pair in [vec![went.clone(), absent.clone()], vec![absent, went]] {
        let life = fold(&setting(), &[agreement(), tick(pair)]);
        for agent in ["reed", "kite"] {
            let ids = unanswered(&life, agent);
            assert_eq!(ids, [SHARED]);
            assert_eq!(life.plans[&ids[0]].trail, [1, 2]);
        }
        assert!(life.plans[SHARED].kept.is_empty());
    }
}

#[test]
fn a_week_off_holds_until_redated() {
    let mut steps = vec![(
        "gap".into(),
        at(7, 0, 0),
        Body::Gap(Gap {
            from: MIDNIGHT,
            to: at(7, 0, 0),
        }),
    )];
    steps.extend((7..=10).map(|d| wake("reed", d, vec![])));
    let life = fold(&promised(), &steps);
    assert_eq!(life.plans[PROMISE].state, PlanState::Held);
    assert_eq!(unanswered(&life, "reed"), [PROMISE]);
    assert!(today(&life, "reed", 0, Ms::MAX).is_empty());
    steps.push(wake("reed", 11, vec![moved(PROMISE, 11)]));
    assert_eq!(
        today(&fold(&promised(), &steps), "reed", 0, Ms::MAX)[0].at,
        next(11).at
    );
}

#[test]
fn only_the_third_unanswered_owner_wake_ends_it() {
    let steps = [
        agreement(),
        tick(vec![verdict(SHARED, 1, Outcome::NotFree)]),
        wake("reed", 2, vec![]),
        wake("kite", 2, vec![]),
        wake("kite", 3, vec![]),
        wake("kite", 4, vec![]),
    ];
    let life = fold(&setting(), &steps[..5]);
    assert_eq!(life.plans[SHARED].unanswered, Some(2));
    let life = fold(&setting(), &steps);
    assert_eq!(life.plans[SHARED].state, PlanState::Failed);
    assert_eq!(life.plans[SHARED].trail, [1, 2, 6]);
    assert!(life.plans[SHARED].ended.is_some());
    assert!(unanswered(&life, "reed").is_empty());
}

#[test]
fn shared_move_replaces_the_old_step_even_on_replay() {
    let steps = [
        agreement(),
        wake("reed", 1, vec![moved(SHARED, 2)]),
        tick(vec![verdict(SHARED, 1, Outcome::Went)]),
    ];
    let mut live = fold(&setting(), &steps[..2]);
    live.apply(&setting(), &record(3, &steps[2].0, steps[2].1, &steps[2].2))
        .unwrap();
    for life in [live, fold(&setting(), &steps)] {
        for (who, other) in [("reed", "kite"), ("kite", "reed")] {
            assert!(today(&life, who, 0, next(2).at).is_empty());
            let attempts = today(&life, who, 0, Ms::MAX);
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].at, next(2).at);
            assert_eq!(attempts[0].with, [other]);
        }
    }
}

#[test]
fn hearsay_and_an_outsider_cannot_move_an_agreement() {
    let (_, time, Body::Close(mut close)) = agreement() else {
        unreachable!()
    };
    close.meeting = "meet/2/fern+reed".into();
    close.agreed.clear();
    close.sides.push(Side {
        agent: "reed".into(),
        spoke: None,
        took: None,
        told: vec![],
        matters: vec![],
        heard: vec![Heard {
            from: "fern".into(),
            about: 1,
            text: "Noon tomorrow.".into(),
        }],
    });
    let life = fold(
        &setting(),
        &[
            agreement(),
            ("other".into(), time, Body::Close(close)),
            wake("fern", 1, vec![moved(SHARED, 3)]),
        ],
    );
    assert_eq!(life.plans[SHARED].next, Some(next(1)));
    assert_eq!(life.plans[SHARED].trail, [1]);
    assert!(today(&life, "fern", 0, Ms::MAX).is_empty());
}

#[test]
fn dropped_steps_cannot_be_revived() {
    let life = fold(
        &promised(),
        &[
            wake(
                "reed",
                0,
                vec![PlanMove::Drop {
                    plan: PROMISE.into(),
                    why: "The chart was lost.".into(),
                }],
            ),
            wake("reed", 1, vec![moved(PROMISE, 3)]),
        ],
    );
    assert_eq!(life.plans[PROMISE].state, PlanState::Dropped);
    assert_eq!(
        life.plans[PROMISE].ended.as_deref(),
        Some("The chart was lost.")
    );
    assert!(today(&life, "reed", 0, Ms::MAX).is_empty());
}

#[test]
fn rethink_moves_and_numbers_only_new_plans_under_its_key() {
    let life = fold(&promised(), &[again(vec![moved(PROMISE, 2), new(), new()])]);
    assert_eq!(life.plans[PROMISE].next, Some(next(2)));
    assert_eq!(life.plans["life/reed/1/again/2#0"].trail, [1]);
    assert_eq!(life.plans["life/reed/1/again/2#1"].agents, ["reed"]);
}

#[test]
fn rethink_is_not_an_unanswered_wake() {
    let life = fold(
        &promised(),
        &[
            tick(vec![verdict(PROMISE, 1, Outcome::TooFar)]),
            again(vec![]),
        ],
    );
    assert_eq!(life.plans[PROMISE].unanswered, Some(0));
}

#[test]
fn sleep_catches_an_unjudged_step_before_the_next_wake() {
    let time = at(1, 23, 0);
    let steps = [
        (
            "life/reed/1/sleep".into(),
            time,
            Body::Sleep(Sleep {
                agent: "reed".into(),
                day: 1,
                at: time,
                next_wake: at(2, 8, 0),
                went: vec![],
                summary: None,
                post: None,
                matters: vec![],
            }),
        ),
        wake("reed", 2, vec![]),
    ];
    let life = fold(&promised(), &steps[..1]);
    assert_eq!(unanswered(&life, "reed"), [PROMISE]);
    assert_eq!(life.plans[PROMISE].next, None);
    let life = fold(&promised(), &steps);
    assert_eq!(life.plans[PROMISE].unanswered, Some(1));
    assert_eq!(life.plans[PROMISE].trail, [1]);
}

#[test]
fn discovering_wake_can_redate_but_does_not_age_the_miss() {
    let steps = [
        wake("fern", 2, vec![]),
        wake("reed", 2, vec![]),
        wake("reed", 3, vec![]),
    ];
    let life = fold(&promised(), &steps[..2]);
    assert_eq!(life.plans[PROMISE].unanswered, Some(0));
    assert_eq!(life.plans[PROMISE].trail, [2]);
    assert_eq!(fold(&promised(), &steps).plans[PROMISE].unanswered, Some(1));
    let redated = fold(&promised(), &[wake("reed", 2, vec![moved(PROMISE, 3)])]);
    assert_eq!(redated.plans[PROMISE].next, Some(next(3)));
    assert_eq!(redated.plans[PROMISE].trail, [1]);
    assert!(unanswered(&redated, "reed").is_empty());
}

#[test]
fn rephrased_step_counts_across_utc_midnight_on_the_same_local_day() {
    let mut s = promised();
    s.promises[0].next.at = at(1, 8, 59);
    let mut v = verdict(PROMISE, 1, Outcome::Went);
    v.attempt.at = at(1, 9, 1);
    v.attempt.what = "Check the water level.".into();
    let life = fold(&s, &[tick(vec![v])]);
    assert_eq!(life.plans[PROMISE].kept, [1]);
    assert_eq!(life.plans[PROMISE].next, None);
}

#[test]
fn other_days_or_places_touch_only_the_trail() {
    let mut s = promised();
    s.promises[0].next.at = at(1, 0, 1);
    let mut early = verdict(PROMISE, 0, Outcome::Went);
    early.attempt.at = at(0, 23, 59);
    early.attempt.until = at(1, 0, 0);
    let mut elsewhere = verdict(PROMISE, 1, Outcome::Closed);
    elsewhere.attempt.place = "cafe".into();
    let life = fold(&s, &[tick(vec![early]), tick(vec![elsewhere])]);
    let plan = &life.plans[PROMISE];
    assert_eq!(plan.trail, [1, 2]);
    assert_eq!(plan.next.as_ref(), Some(&s.promises[0].next));
    assert!(plan.kept.is_empty());
    assert_eq!(plan.unanswered, None);
}

#[test]
fn keeping_an_undated_retry_clears_the_miss() {
    let life = fold(
        &promised(),
        &[
            tick(vec![verdict(PROMISE, 1, Outcome::Closed)]),
            tick(vec![verdict(PROMISE, 2, Outcome::Went)]),
        ],
    );
    assert_eq!(life.plans[PROMISE].kept, [2]);
    assert!(unanswered(&life, "reed").is_empty());
}
