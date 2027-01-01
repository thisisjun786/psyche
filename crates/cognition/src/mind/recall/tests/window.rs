// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

fn range(id: u64, start: u32, end: u32) -> Quote {
    Quote {
        line: line(id, "").source,
        start,
        end,
    }
}

#[test]
fn visible_ranges_are_per_request_and_preserve_equal_text_at_another_address() {
    let view = load(
        vec![line(1, "same"), line(2, "same"), line(3, "same")],
        vec![],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "same", Moment(0));
    q.per_path = 1;
    let first = [range(1, 0, 4), range(2, 0, 4)];
    q.given = &first;
    let answer = run(recall(&view, &q)).unwrap();
    assert_eq!(answer.delivered, [range(3, 0, 4)]);
    assert_eq!(answer.note.unwrap().text.matches("same").count(), 1);
    let after_compaction = [range(2, 0, 4), range(3, 0, 4)];
    q.given = &after_compaction;
    assert_eq!(run(recall(&view, &q)).unwrap().delivered, [range(1, 0, 4)]);
}

#[test]
fn partial_overlap_removes_exact_utf8_bytes_from_claim_and_neighbours() {
    let text = "orchid 水字 end";
    let view = load(
        vec![line(1, text), line(2, "secret edge")],
        vec![(1, claim(1, text))],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "orchid", Moment(0));
    let given = [
        range(1, 10, 13),
        range(1, 7, 10),
        range(1, 7, 13),
        range(2, 0, 7),
    ];
    q.given = &given;
    let result = run(recall(&view, &q)).unwrap();
    let note = result.note.unwrap();
    assert!(!note.text.contains("水字") && !note.text.contains("secret"));
    assert_eq!(note.text.matches("orchid").count(), 1);
    assert!(note.text.contains("end") && note.text.contains("edge"));
    assert_eq!(
        result.delivered,
        [range(1, 0, 7), range(1, 13, 17), range(2, 7, 11)]
    );
    let split = [range(1, 8, 10)];
    q.given = &split;
    assert!(run(recall(&view, &q)).is_err());
}

#[test]
fn covered_quote_drops_paraphrase_at_that_revision_only() {
    let mut c = claim(1, "flower");
    c.evidence[0].end = 6;
    let view = load(vec![line(1, "orchid")], vec![(1, c)]);
    let o = owner("a");
    let mut q = Query::new(&o, "flower", Moment(0));
    let given = [range(1, 0, 6)];
    q.given = &given;
    assert!(run(recall(&view, &q)).unwrap().note.is_none());
    let mut other = [range(1, 0, 6)];
    other[0].line.revision = 2;
    q.given = &other;
    assert!(
        run(recall(&view, &q))
            .unwrap()
            .note
            .unwrap()
            .text
            .contains("flower")
    );
}

#[test]
fn a_told_record_stays_told_and_a_new_revision_does_not() {
    let mut c = claim(1, "flower");
    c.evidence[0].end = 6;
    let view = load(vec![line(1, "orchid")], vec![(1, c)]);
    let o = owner("a");
    let mut q = Query::new(&o, "flower", Moment(0));
    let whole = |line: Ref| Quote {
        line,
        start: 0,
        end: 6,
    };
    let told = [whole(record(1)), whole(line(1, "").source)];
    q.given = &told[..1];
    let shows = |q: &Query<'_>| {
        let note = run(recall(&view, q)).unwrap().note;
        note.is_some_and(|note| note.text.contains("flower"))
    };
    // A direct search does not take a note for something it must not repeat.
    assert!(shows(&q));
    q.once = true;
    assert!(!shows(&q));
    // The words are told at another revision, and the record is another one.
    let mut other = told.clone();
    other[0].line = record(2);
    other[1].line.revision = 2;
    q.given = &other;
    let answer = run(recall(&view, &q)).unwrap();
    assert!(answer.note.unwrap().text.contains("flower"));
    assert!(answer.delivered.iter().any(|q| q.line == record(1)));
}

#[test]
fn a_rest_of_nothing_but_marks_is_no_piece() {
    let text = "orchid. lily! 🎉";
    let view = load(vec![line(1, text)], vec![(1, claim(1, text))]);
    let o = owner("a");
    let mut q = Query::new(&o, "orchid lily", Moment(0));
    // Only ". " and "! 🎉" are left, and the emoji says something.
    let given = [range(1, 0, 6), range(1, 8, 12)];
    q.given = &given;
    let result = run(recall(&view, &q)).unwrap();
    assert_eq!(result.delivered, [range(1, 12, 18)]);
    assert!(!result.note.unwrap().text.contains("\". "));

    let text = "orchid. lily.";
    let view = load(vec![line(1, text)], vec![(1, claim(1, text))]);
    let result = run(recall(&view, &q)).unwrap();
    assert_eq!(result.delivered, []);
    assert!(result.note.is_none(), "{:?}", result.note);

    // An original that nobody has seen stays as it is.
    let view = load(vec![line(2, "…?")], vec![]);
    let found = ask(&view, "…?");
    assert!(found.delivered.is_empty() || found.delivered == [range(2, 0, 4)]);
}

#[test]
fn a_greeting_finds_nothing_that_is_merely_nearest() {
    // Lines lie at a cosine of 0.8 from the question, and statements at 0.6.
    let view = load(
        (1..20)
            .map(|n| line(n, &format!("Orchid {n} blooms")))
            .collect(),
        vec![(1, claim(1, "Mira likes flowers"))],
    );
    let o = owner("a");
    let mut q = Query::new(&o, "hello", Moment(0));
    q.vector = &[0.6, 0.8];
    assert!(run(recall(&view, &q)).unwrap().note.is_some());
    q.floor = Some(0.7);
    let found = run(recall(&view, &q)).unwrap();
    assert_eq!(found.ranking.paths[&Path::Meaning], Status::Complete);
    assert!(
        found
            .ranking
            .hits
            .iter()
            .all(|hit| matches!(hit.item, Item::Said(_)))
    );
    q.floor = Some(0.9);
    assert!(run(recall(&view, &q)).unwrap().note.is_none());
    // The words of a question still find their text.
    q.question = "Which orchid blooms?";
    assert!(run(recall(&view, &q)).unwrap().note.is_some());
}
