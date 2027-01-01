// SPDX-License-Identifier: AGPL-3.0-only
//! What holds for every text and every withdrawal, against a direct reading of
//! the rule: look at each place, for each original, one at a time.
use super::*;
use crate::cases::{Source, check};
use psys_types::output::{fit_gaps, parts, valid_gaps};

/// Few and repetitive, so that copies overlap, touch and share boundaries.
const PIECES: [&str; 14] = [
    "1234",
    "-",
    "12",
    "a",
    "A",
    " ",
    "\u{ac00}",
    "\u{b098}",
    "\u{1f34a}",
    "e\u{301}",
    "\u{df}",
    "_",
    "[",
    WITHDRAWN,
];
const NEEDLE: usize = PIECES.len() - 1;

fn needles(from: &mut Source) -> Vec<String> {
    (0..1 + from.pick(3))
        .map(|_| {
            let unit = from.text(&PIECES[..NEEDLE], 4);
            unit.repeat(1 + from.pick(3))
        })
        .filter(|needle| !needle.is_empty())
        .collect()
}

/// Any pieces, with whole and partial copies among them.
fn hay(from: &mut Source, needles: &[String]) -> String {
    let mut text = String::new();
    for _ in 0..from.pick(9) {
        match needles.get(from.pick(needles.len() + 1)) {
            Some(needle) => {
                let start = needle.floor_char_boundary(from.pick(needle.len()) / 2);
                text.push_str(&needle[start..]);
            }
            None => text.push_str(from.one(&PIECES)),
        }
    }
    text
}

type Boundary = fn(char) -> bool;
const WORD: Boundary = |c| c.is_alphanumeric() || c == '_';
const CODE: Boundary = |c| c.is_ascii_alphanumeric();

/// For every byte, whether some copy covers it.
fn covered(text: &str, needle: &str, code: bool, same: fn(&str, &str) -> bool) -> Vec<bool> {
    let joins = if code { CODE } else { WORD };
    let mut covered = vec![false; text.len()];
    let placeholder = |at: usize| {
        (1..WITHDRAWN.len())
            .any(|n| at >= n && text.as_bytes()[at - n..].starts_with(WITHDRAWN.as_bytes()))
    };
    let split = |at: usize| !(text[..at].ends_with(joins) && text[at..].starts_with(joins));
    for (start, _) in text.char_indices() {
        let end = start + needle.len();
        if text.get(start..end).is_some_and(|part| same(part, needle))
            && split(start)
            && split(end)
            && (code || !placeholder(start) && !placeholder(end))
        {
            covered[start..end].fill(true);
        }
    }
    covered
}

fn all_covered(text: &str, needles: &[String]) -> Vec<bool> {
    let mut all = vec![false; text.len()];
    for needle in needles {
        for (all, one) in all
            .iter_mut()
            .zip(covered(text, needle, false, |a, b| a == b))
        {
            *all |= one;
        }
    }
    all
}

/// The spans cover exactly those bytes, in order and in whole characters.
fn assert_exact(text: &str, spans: &[(usize, usize)], expected: &[bool]) {
    let mut found = vec![false; text.len()];
    let mut last = 0;
    for &(start, end) in spans {
        assert!(last <= start && start < end, "{spans:?} in {text:?}");
        assert!(
            text.get(start..end).is_some(),
            "{spans:?} splits a character of {text:?}"
        );
        found[start..end].fill(true);
        last = end;
    }
    assert_eq!(found, expected, "{spans:?} in {text:?}");
}

/// Without the words, as the journal stores it.
fn reopened(copies: &Copies) -> Copies {
    serde_json::from_value(serde_json::to_value(copies).unwrap()).unwrap()
}

#[test]
fn every_overlapping_copy_is_covered_and_nothing_else_is() {
    check(20_000, |from| {
        let needles = needles(from);
        let text = hay(from, &needles);
        let expected = all_covered(&text, &needles);
        let direct = quotes(&text, needles.iter().map(String::as_str));
        assert_exact(&text, &direct, &expected);

        // So do the words during a sweep, and the digests of a reopened journal.
        let mut sweep = Copies::default();
        needles.iter().for_each(|needle| sweep.remember(needle));
        let mut copies = reopened(&sweep);
        assert_eq!(sweep.spans(&text), direct, "{needles:?} in {text:?}");
        assert_eq!(copies.spans(&text), direct, "{needles:?} in {text:?}");
        // One sweep can have some of both.
        copies.remember(&needles.first().cloned().unwrap_or_default());
        assert_eq!(copies.spans(&text), direct, "{needles:?} in {text:?}");

        // No copy is left, and a second pass has nothing to do.
        let mut clean = text.clone();
        cover(&mut clean, &direct);
        assert!(
            all_covered(&clean, &needles).iter().all(|left| !left),
            "{needles:?} left in {clean:?} from {text:?}"
        );
        assert_eq!(copies.spans(&clean), []);
    });
}

#[test]
fn every_overlapping_code_is_covered_in_any_case() {
    check(20_000, |from| {
        let pieces = ["1234", "-", "12", "aB", "Ab", "."];
        let mut copies = Copies::default();
        let codes: Vec<String> = needles_of(from, &pieces);
        copies.codes.extend(codes.iter().cloned());
        let mut text = hay(from, &codes);
        if from.pick(2) == 1 {
            text.make_ascii_uppercase();
        }
        let mut expected = vec![false; text.len()];
        for code in &codes {
            let one = covered(&text, code, true, |a, b| a.eq_ignore_ascii_case(b));
            expected
                .iter_mut()
                .zip(one)
                .for_each(|(all, one)| *all |= one);
        }
        assert_exact(&text, &copies.reply_spans(&text), &expected);
    });
}

fn needles_of(from: &mut Source, pieces: &[&str]) -> Vec<String> {
    (0..1 + from.pick(2))
        .map(|_| from.text(pieces, 3).repeat(1 + from.pick(3)))
        // A code never begins or ends with punctuation.
        .map(|code| code.trim_matches(|c| !CODE(c)).to_owned())
        .filter(|code| code.len() >= 4)
        .collect()
}

fn range(from: &mut Source, len: usize) -> Range<usize> {
    let (a, b) = (from.pick(len + 2), from.pick(len + 2));
    a.min(b)..a.max(b)
}

/// For every byte of `text`, whether a request shows it.
fn shown(text: &str, view: &Range<usize>, gaps: &[Range<usize>]) -> Vec<bool> {
    let mut shown = vec![false; text.len()];
    for part in parts(view, gaps) {
        shown[part].fill(true);
    }
    shown
}

#[test]
fn a_withdrawal_shows_no_byte_that_a_view_or_gap_left_out() {
    check(20_000, |from| {
        let needles = needles(from);
        let text = hay(from, &needles);
        let mut view = range(from, text.len());
        view.start = text.floor_char_boundary(view.start);
        view.end = text.ceil_char_boundary(view.end);
        let mut gaps: Vec<_> = (0..from.pick(5)).map(|_| range(from, text.len())).collect();
        fit_gaps(&text, &view, &mut gaps);

        // What is shown and what is left out make up the text once.
        assert!(valid_gaps(&text, &view, &gaps));
        let mut pieces = parts(&view, &gaps);
        pieces.extend(gaps.iter().cloned());
        pieces.extend([0..view.start, view.end..text.len()]);
        pieces.retain(|piece| !piece.is_empty());
        pieces.sort_by_key(|piece| piece.start);
        let whole: String = pieces.iter().map(|piece| &text[piece.clone()]).collect();
        assert_eq!(whole, text, "{pieces:?}");

        let mut copies = Copies::default();
        needles.iter().for_each(|needle| copies.remember(needle));
        let spans = copies.result_spans(&text);
        let before = shown(&text, &view, &gaps);
        let mut event = Entry::ToolResult {
            id: "call".into(),
            text: text.clone(),
            how: How::Done,
            view,
            from: vec![],
            gaps,
            repeats: vec![],
            files: vec![],
        };
        copies.scrub(&mut event);
        let Entry::ToolResult {
            text: clean,
            view,
            gaps,
            ..
        } = event
        else {
            unreachable!()
        };
        assert!(clean.get(view.clone()).is_some() && valid_gaps(&clean, &view, &gaps));
        assert!(all_covered(&clean, &needles).iter().all(|left| !left));
        // Every surviving byte is shown exactly if it was shown before.
        let after = shown(&clean, &view, &gaps);
        let (mut old, mut new) = (0, 0);
        for (start, end) in spans.into_iter().chain([(text.len(), text.len())]) {
            let kept = start - old;
            assert_eq!(text[old..start], clean[new..new + kept]);
            assert_eq!(
                before[old..start],
                after[new..new + kept],
                "{text:?} became {clean:?} with {view:?} without {gaps:?}"
            );
            old = end;
            new += kept + WITHDRAWN.len();
        }
    });
}

#[test]
fn a_code_or_phrase_that_overlaps_itself_leaves_no_part_behind() {
    let mut copies = Copies::default();
    copies.remember_message("Use 1234-1234 today.");
    for (text, clean) in [
        ("x1234-1234-1234", format!("x1234-{WITHDRAWN}")),
        ("1234-1234-1234", WITHDRAWN.into()),
        ("(1234-1234-1234-1234)", format!("({WITHDRAWN})")),
    ] {
        let mut text = text.to_owned();
        assert!(copies.redact_reply(&mut text));
        assert_eq!(text, clean);
    }
}
