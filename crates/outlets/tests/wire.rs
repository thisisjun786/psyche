// SPDX-License-Identifier: AGPL-3.0-only
use psys_outlets::model::Wire;
fn wire(messages: &[&str], head: &str) -> Wire {
    let (mut plain, mut ends) = (head.as_bytes().to_vec(), vec![]);
    for m in messages {
        plain.extend(m.as_bytes());
        ends.push(plain.len());
    }
    Wire {
        bytes: plain.clone(),
        plain,
        ends,
        marks: vec![],
        once: false,
    }
}
#[test]
fn a_request_goes_on_only_when_it_grows() {
    let a = wire(&["one,", "two,"], "head:");
    assert!(a.is_continued_by(&wire(&["one,", "two,", "three,"], "head:")));
    assert!(a.is_continued_by(&a.clone()), "a retry sends the same");
    for (why, b) in [
        ("shorter", wire(&["one,"], "head:")),
        ("changed", wire(&["one,", "TWO,", "three,"], "head:")),
        ("put in between", wire(&["one,", "new,", "two,"], "head:")),
        ("other head", wire(&["one,", "two,", "three,"], "HEAD:")),
        ("last message grew", wire(&["one,", "two,more,"], "head:")),
    ] {
        assert!(!a.is_continued_by(&b), "{why}");
    }
    assert!(
        !wire(&[], "head:").is_continued_by(&a),
        "nothing to compare is not a pass"
    );
}
