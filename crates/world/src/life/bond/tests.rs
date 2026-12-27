// SPDX-License-Identifier: MIT
use super::*;
use crate::life::support::*;

const TIE: &str = "tie/reed+kite";

fn shift(to: &str, because: Vec<Cause>) -> Shift {
    Shift {
        toward: to.into(),
        way: Way::Closer,
        note: "Returned the book.".into(),
        because,
    }
}

fn open(to: &str) -> MatterMove {
    MatterMove::Open {
        toward: to.into(),
        text: "A page is missing.".into(),
    }
}

fn settle(id: &str) -> MatterMove {
    MatterMove::Settle { matter: id.into() }
}

fn sleep(day: u32, shifts: Vec<Shift>, matters: Vec<MatterMove>) -> (String, Ms, Body) {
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
            shifts,
            matters,
        }),
    )
}

fn apology() -> (String, Ms, Body) {
    let time = at(0, 14, 0);
    let side = |agent: &str, other: &str| Side {
        agent: agent.into(),
        felt: "Hopeful.".into(),
        manner: None,
        told: vec![],
        heard: vec![],
        shifts: vec![shift(other, vec![Cause::This])],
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
        }),
    )
}

#[test]
fn only_shifts_with_entirely_known_causes_survive() {
    let mut life = Life::start(&setting());
    life.known.insert(
        "reed".into(),
        vec![Known {
            seq: 7,
            event: 3,
            how: How::Heard {
                from: "fern".into(),
                about: 3,
            },
            occurred: at(0, 10, 0),
            learned: at(1, 11, 0),
            place: None,
            with: vec!["fern".into()],
            what: "Fern found the book.".into(),
            felt: None,
        }],
    );
    let seen = shift("fern", vec![Cause::Record(3), Cause::Record(7)]);
    let unseen = shift("fern", vec![Cause::Record(8)]);
    let mixed = shift("fern", vec![Cause::Record(3), Cause::Record(8)]);
    let (shifts, matters) = admit(
        &life,
        "reed",
        &[],
        vec![
            unseen,
            seen.clone(),
            mixed,
            shift("ghost", vec![Cause::Record(3)]),
        ],
        vec![open("fern")],
    );
    assert_eq!(shifts, [seen]);
    assert_eq!(matters, [open("fern")]);
}

#[test]
fn this_needs_a_present_other_and_valid_text() {
    let life = Life::start(&setting());
    let valid = shift("fern", vec![Cause::This]);
    let mut shifts = vec![
        valid.clone(),
        shift("reed", vec![Cause::This]),
        shift("kite", vec![Cause::This]),
        shift("fern", vec![]),
    ];
    for note in [" ".into(), "two\nlines".into(), "x".repeat(2049)] {
        shifts.push(Shift {
            note,
            ..valid.clone()
        });
    }
    let answer = admit(
        &life,
        "reed",
        &["fern".into(), "reed".into()],
        shifts,
        vec![open("ghost"), open("reed"), open("fern")],
    );
    assert_eq!(answer, (vec![valid], vec![open("fern")]));
}

#[test]
fn an_apology_cannot_settle_the_other_persons_matter() {
    let life = fold(&setting(), &[apology()]);
    assert_eq!(life.matters[TIE].settled, None);
    assert!(
        admit(&life, "kite", &[], vec![], vec![settle(TIE)])
            .1
            .is_empty()
    );
    let view = toward(&setting(), &life, "reed", "kite");
    assert_eq!(view["stance"], "Trusts the eye, not the promises.");
    assert_eq!(view["matters"][0]["id"], "meet/1/kite+reed/close#reed#0");
    assert_eq!(view["matters"][1]["id"], TIE);
    assert_eq!(
        toward(&setting(), &life, "kite", "reed")["matters"],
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
        vec![],
        vec![settle("missing"), settle(TIE), settle(TIE)],
    )
    .1;
    assert_eq!(moves, [settle(TIE)]);
    let life = fold(
        &setting(),
        &[sleep(0, vec![], moves), sleep(1, vec![], vec![settle(TIE)])],
    );
    assert_eq!(life.matters[TIE].settled, Some(1));
    assert!(
        admit(&life, "reed", &[], vec![], vec![settle(TIE)])
            .1
            .is_empty()
    );
    assert_eq!(
        toward(&setting(), &life, "reed", "kite")["matters"],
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
    let opened = |life: &Life, moves| admit(life, "reed", &[], vec![], moves).1;
    let start = Life::start(&setting());
    let once = opened(&start, vec![open("kite"), open("kite")]);
    assert_eq!(once, [open("kite")]);
    let mut life = fold(&setting(), &[sleep(0, vec![], once)]);
    assert!(opened(&life, vec![open("kite")]).is_empty());
    for matter in life.matters.values_mut() {
        matter.settled = Some(1);
    }
    assert_eq!(opened(&life, vec![open("kite")]), [open("kite")]);
}

#[test]
fn trace_includes_changes_causes_and_matter_history_once_in_order() {
    let life = fold(
        &setting(),
        &[
            apology(),
            sleep(0, vec![], vec![open("fern")]),
            sleep(1, vec![], vec![]),
            sleep(2, vec![], vec![settle(TIE)]),
            sleep(
                3,
                vec![Shift {
                    way: Way::Cooler,
                    note: "The page is gone.".into(),
                    ..shift("kite", vec![Cause::Record(3), Cause::Record(1)])
                }],
                vec![],
            ),
        ],
    );
    assert_eq!(life.bonds[0].because, [1]);
    assert_eq!(life.bonds[1].at, at(0, 14, 0));
    assert_eq!(trace(&life, "reed", "kite"), [1, 3, 4, 5]);
    assert_eq!(trace(&life, "kite", "reed"), [1]);
    assert_eq!(trace(&life, "reed", "fern"), [2]);
    let view = toward(&setting(), &life, "reed", "kite");
    assert_eq!(view["shifts"][1]["way"], "cooler");
    assert_eq!(view["shifts"][1]["note"], "The page is gone.");
    assert_eq!(view["shifts"][1]["because"], json!([3, 1]));
}

#[test]
fn view_bounds_both_lists_but_trace_keeps_older_evidence() {
    let mut steps = vec![apology()];
    steps.extend((0..10).map(|day| {
        sleep(
            day,
            vec![shift("kite", vec![Cause::Record(1)])],
            vec![open("kite")],
        )
    }));
    let life = fold(&setting(), &steps);
    let view = toward(&setting(), &life, "reed", "kite");
    assert_eq!(view["shifts"].as_array().unwrap().len(), 8);
    assert_eq!(view["shifts"][0]["seq"], 4);
    assert_eq!(view["shifts"][7]["seq"], 11);
    assert_eq!(view["matters"].as_array().unwrap().len(), 8);
    assert_eq!(view["matters"][0]["id"], "life/reed/9/sleep#reed#0");
    assert_eq!(trace(&life, "reed", "kite"), (1..=11).collect::<Vec<_>>());
}
