// SPDX-License-Identifier: AGPL-3.0-only
//! A product passes these as tool arguments and results, so their JSON counts.
use psys_surface::{Act, Button, Completeness, ElementId, Error, Lost, Missed, Target, Want};
use serde_json::{from_value, json, to_value};

#[test]
fn an_act_needs_only_what_is_particular_to_it() {
    let click: Act = from_value(json!({"act": "click", "at": {"element": "D1:7"}})).unwrap();
    assert_eq!(
        click,
        Act::Click {
            at: Target::Element(ElementId("D1:7".into())),
            button: Button::Left,
            count: 1
        }
    );
    let scroll: Act = from_value(json!({"act": "scroll", "down": 300.0})).unwrap();
    assert_eq!(
        scroll,
        Act::Scroll {
            at: None,
            right: 0.0,
            down: 300.0
        }
    );
    assert_eq!(from_value::<Want>(json!({})).unwrap(), Want::default());
}

#[test]
fn a_look_in_part_never_passes_for_a_whole_one() {
    let mut part = Completeness {
        read: 2,
        found: 2,
        missed: vec![],
    };
    assert!(part.whole());
    part.missed.push(Missed::Elements { left: 3 });
    assert!(!part.whole());
    assert_eq!(
        to_value(&part).unwrap()["missed"],
        json!([{"kind": "elements", "left": 3}])
    );
}

#[test]
fn only_an_uncertain_act_asks_for_a_look_before_it_is_repeated() {
    let yielded = |begun| Error::Yielded {
        why: Lost::Person,
        begun,
    };
    assert!(Error::Unknown("lost".into()).may_have_acted());
    assert!(yielded(true).may_have_acted());
    assert!(!yielded(false).may_have_acted());
    assert!(!Error::Gone.may_have_acted());
}
