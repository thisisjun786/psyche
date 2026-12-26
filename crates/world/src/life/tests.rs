// SPDX-License-Identifier: MIT
use super::{ledger::*, support::*};
use contracts::Json;
use serde_json::{Value, json};

fn gap() -> Body {
    Body::Gap(Gap {
        from: at(0, 9, 0),
        to: at(2, 9, 0),
    })
}

#[test]
fn a_body_reads_back_as_it_was_recorded() {
    let close = Body::Close(Close {
        meeting: "meet/1/kite+reed".into(),
        at: at(0, 14, 0),
        until: at(0, 14, 30),
        ending: Ending::Left,
        what: Some("Kite admitted the loss.".into()),
        agreed: vec![Offer {
            aim: "Copy the lost pages.".into(),
            next: Some(Next {
                at: at(1, 10, 0),
                place: "pier".into(),
                what: "Read the old marks.".into(),
            }),
        }],
        sides: vec![Side {
            agent: "reed".into(),
            felt: "Relieved.".into(),
            told: vec![],
            heard: vec![],
            shifts: vec![Shift {
                toward: "kite".into(),
                way: Way::Closer,
                because: vec![Cause::This, Cause::Record(3)],
                note: "Said it plainly.".into(),
            }],
            matters: vec![MatterMove::Settle {
                matter: "tie/reed+kite".into(),
            }],
        }],
    });
    let recorded = record(1, "meet/1/kite+reed/close", at(0, 14, 0), &close);
    assert_eq!(super::body(&recorded).unwrap(), Some(close));
}

#[test]
fn an_unknown_version_stops_the_reader() {
    let mut recorded = record(1, "gap/1/2", at(0, 9, 0), &gap());
    let mut body: Value = serde_json::from_str(&recorded.proposal.body.0).unwrap();
    body["v"] = json!(VERSION + 1);
    recorded.proposal.body = Json(body.to_string());
    assert!(
        Life::default().apply(&setting(), &recorded).is_err(),
        "a newer record must not be skipped in silence"
    );
}

#[test]
fn records_apply_once_and_in_order() {
    let setting = setting();
    let mut life = Life::default();
    let recorded = record(2, "gap/1/2", at(0, 9, 0), &gap());
    life.apply(&setting, &recorded).unwrap();
    let after = life.clone();
    assert!(life.apply(&setting, &recorded).is_err());
    let earlier = record(1, "gap/0/1", at(0, 8, 0), &gap());
    assert!(life.apply(&setting, &earlier).is_err());
    assert_eq!(life, after);
}

#[test]
fn records_from_the_older_schedule_only_move_the_position() {
    let mut recorded = record(1, "meet/kite+reed@1/open", at(0, 9, 0), &gap());
    recorded.proposal.kind = "world_open".into();
    recorded.proposal.body = Json("{}".into());
    let mut life = Life::default();
    life.apply(&setting(), &recorded).unwrap();
    assert_eq!(
        life,
        Life {
            seq: 1,
            now: at(0, 9, 0),
            ..Life::default()
        }
    );
}

#[test]
fn local_minutes_follow_the_offset_and_the_next_one_is_always_ahead() {
    let setting = setting();
    assert_eq!(setting.minute(at(0, 0, 0)), 0);
    assert_eq!(setting.minute(at(3, 23, 59)), 1439);
    assert_eq!(setting.upcoming(at(0, 7, 0), 7 * 60), at(1, 7, 0));
    assert_eq!(setting.upcoming(at(0, 23, 30), 30), at(1, 0, 30));
}
