// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::life::support::*;

const TIE: &str = "tie/reed+kite";

fn open(to: &str) -> MatterMove {
    MatterMove::Open {
        toward: to.into(),
        text: "A page is missing.".into(),
    }
}

fn settle(id: &str) -> MatterMove {
    MatterMove::Settle { matter: id.into() }
}

fn sleep(day: u32, matters: Vec<MatterMove>) -> (String, Ms, Body) {
    let time = at(day.into(), 23, 0);
    (
        format!("life/reed/{day}/sleep"),
        time,
        Body::Sleep(Sleep {
            agent: "reed".into(),
            day,
            at: time,
            next_wake: time + 8 * HOUR,
            went: vec![],
            summary: None,
            post: None,
            matters,
        }),
    )
}

fn apology() -> (String, Ms, Body) {
    let time = at(0, 14, 0);
    let side = |agent: &str, other: &str| Side {
        agent: agent.into(),
        spoke: None,
        took: None,
        told: vec![],
        heard: vec![],
        matters: vec![if agent == "kite" {
            settle(TIE)
        } else {
            open(other)
        }],
    };
    (
        "meet/1/kite+reed/close".into(),
        time,
        Body::Close(Close {
            meeting: "meet/1/kite+reed".into(),
            at: time,
            until: time + HOUR,
            ending: Ending::Left,
            what: Some("Kite apologized.".into()),
            agreed: vec![],
            sides: vec![side("kite", "reed"), side("reed", "kite")],
            proposed: vec![],
            joined: vec![],
        }),
    )
}

#[test]
fn a_matter_needs_another_person_and_a_single_concrete_line() {
    let life = Life::start(&setting());
    let mut attempts = vec![open("ghost"), open("reed"), open("fern")];
    for text in [" ".into(), "two\nlines".into(), "x".repeat(2049)] {
        attempts.push(MatterMove::Open {
            toward: "fern".into(),
            text,
        });
    }
    assert_eq!(
        admit(&life, "reed", &["fern".into()], attempts),
        [open("fern")]
    );
}

#[test]
fn an_apology_cannot_settle_the_other_persons_matter() {
    let life = fold(&setting(), &[apology()]);
    assert_eq!(life.matters[TIE].settled, None);
    assert!(admit(&life, "kite", &[], vec![settle(TIE)]).is_empty());
    let view = toward(&setting(), &life, &minds(), "reed", "kite");
    assert_eq!(view["closeness"], "Trusts the eye, not the promises.");
    assert_eq!(view["matters"][0]["id"], "meet/1/kite+reed/close#reed#0");
    assert_eq!(view["matters"][1]["id"], TIE);
    assert_eq!(
        toward(&setting(), &life, &minds(), "kite", "reed")["matters"],
        json!([])
    );
}

#[test]
fn owner_can_settle_an_existing_matter_once() {
    let life = Life::start(&setting());
    let moves = admit(
        &life,
        "reed",
        &[],
        vec![settle("missing"), settle(TIE), settle(TIE)],
    );
    assert_eq!(moves, [settle(TIE)]);
    let life = fold(&setting(), &[sleep(0, moves), sleep(1, vec![settle(TIE)])]);
    assert_eq!(life.matters[TIE].settled, Some(1));
    assert!(admit(&life, "reed", &[], vec![settle(TIE)]).is_empty());
    assert_eq!(
        toward(&setting(), &life, &minds(), "reed", "kite")["matters"],
        json!([])
    );
}

#[test]
fn only_a_held_matter_said_to_be_over_is_settled() {
    let answer = json!({
        "held":[{"matter":"a","over":true},{"matter":"b","over":false},{"matter":"c"}],
        "new":[{"toward":"kite","text":"A page is missing."},{"toward":"kite"}]
    });
    assert_eq!(moves(&answer), [settle("a"), open("kite")]);
    assert!(moves(&json!(null)).is_empty());
}

#[test]
fn the_same_matter_opens_again_only_after_it_is_settled() {
    let opened = |life: &Life, moves| admit(life, "reed", &[], moves);
    let start = Life::start(&setting());
    let once = opened(&start, vec![open("kite"), open("kite")]);
    assert_eq!(once, [open("kite")]);
    let mut life = fold(&setting(), &[sleep(0, once)]);
    assert!(opened(&life, vec![open("kite")]).is_empty());
    for matter in life.matters.values_mut() {
        matter.settled = Some(1);
    }
    assert_eq!(opened(&life, vec![open("kite")]), [open("kite")]);
}

#[test]
fn trace_includes_only_shared_meetings_and_own_matter_history_once_in_order() {
    let life = fold(
        &setting(),
        &[
            apology(),
            sleep(0, vec![open("fern")]),
            sleep(1, vec![]),
            sleep(2, vec![settle(TIE)]),
        ],
    );
    assert_eq!(trace(&life, "reed", "kite"), [1, 4]);
    assert_eq!(trace(&life, "kite", "reed"), [1]);
    assert_eq!(trace(&life, "reed", "fern"), [2]);
    let view = toward(&setting(), &life, &minds(), "reed", "kite");
    assert!(view.get("shifts").is_none());
}

#[test]
fn view_bounds_open_matters_but_trace_keeps_older_evidence() {
    let mut steps = vec![apology()];
    steps.extend((0..10).map(|day| sleep(day, vec![open("kite")])));
    let life = fold(&setting(), &steps);
    let view = toward(&setting(), &life, &minds(), "reed", "kite");
    assert!(view.get("shifts").is_none());
    assert_eq!(view["matters"].as_array().unwrap().len(), 8);
    assert_eq!(view["matters"][0]["id"], "life/reed/9/sleep#reed#0");
    assert_eq!(trace(&life, "reed", "kite"), (1..=11).collect::<Vec<_>>());
}
