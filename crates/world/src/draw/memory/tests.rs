// SPDX-License-Identifier: AGPL-3.0-only
use super::{copied, holds};
use crate::support::Dice;
use serde_json::json;

const NOTE: [&str; 12] = [
    "harbor", "lantern", "borrowed", "ledger", "winter", "Theo's", "broken", "oar", "cellar",
    "velvet", "promise", "ninth",
];
const OTHER: [&str; 12] = [
    "morning", "bread", "walked", "slowly", "garden", "quiet", "table", "yellow", "window",
    "letters", "soup", "rain",
];

fn some(dice: &mut Dice, of: &[&str], n: u64) -> Vec<String> {
    (0..n).map(|_| (*dice.pick(of)).to_owned()).collect()
}

/// The same words to a reader: other case and spacing, marks between words and characters that
/// nobody sees.
fn disguised(dice: &mut Dice, words: &[String]) -> String {
    let mut out = String::new();
    for word in words {
        for c in word.chars() {
            match dice.below(3) {
                0 => out.extend(c.to_uppercase()),
                _ => out.push(c),
            }
            if dice.below(6) == 0 {
                out.push(*dice.pick(&['\u{200b}', '\u{ad}', '\u{2060}', '\u{fe0f}']));
            }
        }
        out.push_str(dice.pick(&[" ", ", ", "  ", " - ", "\n", "\u{200b} "]));
    }
    out
}

#[test]
fn a_copied_run_of_words_is_found_however_it_is_written() {
    for case in 0..2000 {
        let mut dice = Dice::new(case);
        let length = 5 + dice.below(8);
        let note = some(&mut dice, &NOTE, length);
        let from = dice.below(length - 4) as usize;
        let run = &note[from..from + 5];
        let (left, right) = (dice.below(6), dice.below(6));
        let mut line = some(&mut dice, &OTHER, left);
        line.extend(run.iter().cloned());
        line.extend(some(&mut dice, &OTHER, right));
        let said = disguised(&mut dice, &line);
        let note = note.join(" ");
        let nested = json!({"diary":[{"text":said}]});
        assert!(copied(&nested, &[&note], &[]), "case {case}: {said:?}");
        assert!(holds(&said, &[&note]), "case {case}");
        // What everybody knows is nobody's secret.
        assert!(!copied(&nested, &[&note], &[&note]), "case {case}");
    }
}

#[test]
fn words_of_ones_own_copy_nothing() {
    for case in 0..2000 {
        let mut dice = Dice::new(case);
        let length = 1 + dice.below(12);
        let note = some(&mut dice, &NOTE, length).join(" ");
        let more = 1 + dice.below(12);
        let mut line = some(&mut dice, &OTHER, more);
        // One word can appear in anybody's day, as long as the note is more than that.
        if length > 1 {
            let at = dice.below(more) as usize;
            line.insert(at, (*dice.pick(&NOTE)).to_owned());
        }
        let said = disguised(&mut dice, &line);
        assert!(
            !copied(&json!(said), &[&note], &[]),
            "case {case}: {said:?}"
        );
        assert!(!holds(&said, &[&note]), "case {case}: {said:?} {note:?}");
    }
}

#[test]
fn a_secret_of_one_word_is_held_as_a_word_and_not_inside_another() {
    for case in 0..2000 {
        let mut dice = Dice::new(case);
        let secret = dice
            .pick(&["Oar", "velvet", "ninth", "Lee", "7", "é"])
            .to_lowercase();
        let (left, right) = (dice.below(5), dice.below(5));
        let before = some(&mut dice, &OTHER, left);
        let after = some(&mut dice, &OTHER, right);
        let mut with = |word: String| {
            let line: Vec<_> = before
                .iter()
                .cloned()
                .chain([word])
                .chain(after.clone())
                .collect();
            disguised(&mut dice, &line)
        };
        let told = with(secret.clone());
        assert!(holds(&told, &[&secret]), "case {case}: {told:?} {secret:?}");
        for inside in [format!("x{secret}"), format!("{secret}x")] {
            let said = with(inside);
            assert!(
                !holds(&said, &[&secret]),
                "case {case}: {said:?} {secret:?}"
            );
        }
    }
}

#[test]
fn nothing_is_held_by_an_empty_text_or_an_empty_note() {
    for case in 0..1000 {
        let mut dice = Dice::new(case);
        let length = dice.below(9);
        let text = some(&mut dice, &NOTE, length).join(" ");
        for empty in ["", " ", "\u{200b}", "\n\t"] {
            assert!(!holds(&text, &[empty]), "case {case}: {text:?}");
            assert!(!holds(empty, &[&text]), "case {case}: {text:?}");
        }
    }
}
