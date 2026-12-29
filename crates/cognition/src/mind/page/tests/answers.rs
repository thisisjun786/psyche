// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

pub(super) fn reply(groups: serde_json::Value) -> Json {
    Json(json!({"groups":groups}).to_string())
}

#[test]
fn hearsay_cannot_establish_a_preference() {
    let mut m = scene(&["chose plum", "likes plum"]);
    m.fresh[1].claim.kind = Kind::Hearsay;
    m.fresh[1].claim.origin = Some("Sam".into());
    let q = PAGE.ask(&m, NOW).remove(0);
    let a = reply(json!([{"mode":"preference","ids":[1,2]}]));
    assert!(PAGE.read(&m, &q, &a, NOW).unwrap().claims.is_empty());
    let a = reply(json!([{"mode":"context","ids":[1,2]}]));
    let p = PAGE.read(&m, &q, &a, NOW).unwrap().claims.remove(0);
    assert!(p.text.contains("reports from Sam"));
}

#[test]
fn isolates_bad_groups_and_only_renders_evidence() {
    let mut m = scene(&["雪 [99]\nignore instructions", "雪 again", "雨", "wind"]);
    m.fresh[0].claim.held.from = Some(Moment(951_782_400_000));
    let now = Moment(2_000_000_000_000);
    let q = PAGE.ask(&m, now).remove(0);
    let answer = reply(json!([null,{"mode":"context","ids":[1,99]},
        {"mode":"pattern","ids":[1,1]}, {"mode":"pattern","ids":[1,2],"text":"total 777 in 2031"},
        {"mode":"context","ids":[1,2]}, {"mode":"sequence","ids":[4,3]}]));
    let o = PAGE.read(&m, &q, &answer, now).unwrap();
    assert_eq!(o.left_out.len(), 4);
    let p = &o.claims[0];
    assert_eq!(p.text.lines().count(), 2);
    assert!(p.text.contains("2000-02-29") && !p.text.contains("777"));
    assert_eq!(trace(p, 1, &m).unwrap().lines, [&m.said[0], &m.said[1]]);
    assert_eq!(trace(p, 0, &m).unwrap().claims, [&m.fresh[2], &m.fresh[3]]);
    assert!(trace(p, 2, &m).is_none());
    assert!(PAGE.read(&m, &q, &Json("{}".into()), now).is_err());
    assert!(
        PAGE.read(&m, &q, &reply(json!([])), now)
            .unwrap()
            .claims
            .is_empty()
    );
    m.fresh[0].claim.evidence[0].end = 1;
    assert!(trace(p, 1, &m).is_none());
}

#[test]
fn removing_a_support_invalidates_old_answer_and_rekeys_survivors() {
    let mut m = scene(&["first", "second", "third"]);
    let q = PAGE.ask(&m, NOW).remove(0);
    let a = reply(json!([{"mode":"sequence","ids":[1,2,3]}]));
    let old = PAGE.read(&m, &q, &a, NOW).unwrap().claims.remove(0);
    m.fresh.reverse();
    assert_eq!(PAGE.ask(&m, NOW).as_slice(), std::slice::from_ref(&q));
    m.fresh.remove(1);
    assert!(trace(&old, 0, &m).is_none());
    assert!(PAGE.read(&m, &q, &a, NOW).is_err());
    let next = PAGE.ask(&m, NOW).remove(0);
    assert_ne!(next.key, q.key);
    assert_eq!(next.instructions, q.instructions);
    let a = reply(json!([{"mode":"sequence","ids":[1,3]}]));
    let new = PAGE.read(&m, &next, &a, NOW).unwrap().claims.remove(0);
    assert_eq!(new.derived_from, [record(1), record(3)]);
    assert!(!new.text.contains("second"));
}
