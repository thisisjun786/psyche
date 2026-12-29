// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

#[test]
fn different_retellings_keep_their_own_words_in_report_order() {
    for (earlier, later) in [
        (
            "The garage code is 7718.",
            "The garage code is the same as before.",
        ),
        ("The violin belongs to Nara.", "It is hers as mentioned."),
        ("Meet upstairs at the cobalt gate.", "Meet upstairs."),
        (
            "The launch is on Friday.",
            "The launch is on Friday at dawn.",
        ),
        ("Use C.", "Use C++."),
    ] {
        // Record order can differ from report order. A source can also be
        // outside the view, so neighbours must not be needed to pass this.
        let view = load(vec![], vec![(1, claim(2, later)), (2, claim(1, earlier))]);
        decide(&view, 1, 2, Standing::Repeats, None);
        let note = ask(&view, "Mira").note.unwrap();
        let first = note.text.find(earlier).unwrap();
        let second = note.text.find(later).unwrap();
        assert!(first < second);
    }
}

#[test]
fn ten_reports_pay_once_per_distinct_wording() {
    let reports = (1..=10)
        .map(|n| {
            let words = match n {
                4 => "Linden  depot",
                9 => "Linden depot, bay 39",
                _ => "Linden depot",
            };
            (n, claim(n, words))
        })
        .collect();
    let view = load(vec![], reports);
    for n in 2..=10 {
        decide(&view, n - 1, n, Standing::Repeats, None);
    }
    let note = ask(&view, "Linden").note.unwrap();
    assert_eq!(note.text.matches("Linden").count(), 2);
    assert_eq!(note.text.matches("bay 39").count(), 1);
    for n in 1..=10 {
        assert!(note.from.contains(&SourceRef::from(&record(n))));
    }
}

#[test]
fn an_oversized_repeat_group_keeps_the_original_with_the_value() {
    let view = load(
        vec![line(1, "locker unchanged"), line(2, "locker B61")],
        vec![
            (1, claim(1, "locker unchanged")),
            (2, claim(2, "locker B61")),
        ],
    );
    decide(&view, 1, 2, Standing::Repeats, None);
    let o = owner("a");
    let mut q = Query::new(&o, "locker", Moment(3));
    q.chars = 200;
    let answer = run(recall(&view, &q)).unwrap();
    assert!(answer.note.unwrap().text.contains("B61"));
    assert!(
        answer
            .delivered
            .iter()
            .any(|q| q.line == line(2, "").source)
    );
}

#[test]
fn duplicate_originals_do_not_spend_the_room_for_a_distinct_last_report() {
    let mut lines = Vec::new();
    let mut claims = Vec::new();
    for n in 1..=10 {
        let text = if n == 10 {
            "locker at gate 19"
        } else {
            "locker at gate"
        };
        lines.push(line(n, text));
        claims.push((n, claim(n, text)));
    }
    let view = load(lines, claims);
    for n in 2..=10 {
        decide(&view, 1, n, Standing::Repeats, None);
    }
    let o = owner("a");
    let mut q = Query::new(&o, "locker", Moment(20));
    q.chars = 230;
    let answer = run(recall(&view, &q)).unwrap();
    let note = answer.note.unwrap();
    assert_eq!(note.text.matches("locker at gate").count(), 2);
    assert!(note.text.contains("gate 19"));
    assert!(
        answer
            .delivered
            .iter()
            .any(|q| q.line == line(10, "").source)
    );
}
