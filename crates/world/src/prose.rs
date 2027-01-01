// SPDX-License-Identifier: AGPL-3.0-only
//! Whether an account reads to its end. A model can stop in the middle of a
//! sentence and still close the JSON around it, and a committed account is
//! what both people remember from then on.

/// How `finished` judges the end, as a JSON schema pattern, so that a private run asks again
/// at once. A provider that decodes under the schema matches a pattern against the whole
/// string, whatever the standard says. Without the free start it can write only one letter
/// and a full stop. Thai, Lao, Khmer and Burmese end sentences without a mark.
pub(crate) const FINISHED: &str = "^[\\s\\S]*([^.…]\\.|[!?。！？｡।؟۔։።\u{e00}-\u{eff}\u{1000}-\u{109f}\u{1780}-\u{17ff}])[\"'”’»›」』）)\\]】》*_\\s]*$";

const CLOSERS: &[char] = &[
    '"', '\'', '”', '’', '»', '›', '」', '』', '）', ')', ']', '】', '》', '*', '_',
];

/// The least an account can say, in UTF-8 bytes of letters and digits. Bytes, because a
/// syllable or an ideograph says more than a Latin letter.
const LEAST: usize = 8;

pub(crate) fn finished(text: &str) -> bool {
    let letters = text.chars().filter(|c| c.is_alphanumeric());
    if letters.map(char::len_utf8).sum::<usize>() < LEAST {
        return false;
    }
    let text = text.trim_end_matches(|c: char| c.is_whitespace() || CLOSERS.contains(&c));
    let mut last = text.chars().rev();
    match last.next() {
        // An ellipsis trails off.
        Some('.') => !matches!(last.next(), None | Some('.' | '…')),
        Some('!' | '?' | '。' | '！' | '？' | '｡' | '।' | '؟' | '۔' | '։' | '።') => {
            true
        }
        Some(c) => {
            matches!(c, '\u{e00}'..='\u{eff}' | '\u{1000}'..='\u{109f}' | '\u{1780}'..='\u{17ff}')
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{FINISHED, finished};
    use serde_json::json;

    #[test]
    fn an_account_that_stops_midway_is_not_finished() {
        for whole in [
            "They nodded at each other.",
            "They waved.",
            "手を振った。",
            "Mina gave the book back. Theo thanked her, and both left for the pier.",
            "Mina asked, \"Is it yours?\"",
            "미나가 책을 돌려주었다.",
            "二人は手を振った。」",
            "They laughed (twice.) ",
            "ทั้งสองคนโบกมือให้กัน",
        ] {
            assert!(finished(whole), "{whole}");
        }
        for cut in [
            "",
            " ",
            ".",
            "Sophia waved Eli over and asked why Eli Dawson... ",
            "Sophia waved Eli over and asked why Eli Dawson…",
            "Sophia waved Eli over and asked why",
            "They agreed to,",
            "미나가 책을 돌려주",
        ] {
            assert!(!finished(cut), "{cut}");
        }
    }

    #[test]
    fn a_letter_and_a_full_stop_are_no_account() {
        // Answers a provider gave when the pattern had no free start.
        for stub in [
            "S.",
            "S.  ",
            "E. \u{3000}\u{3000}",
            "J. \u{a0}",
            "在.\n\n",
            "在。",
            "ท",
        ] {
            assert!(!finished(stub), "{stub}");
        }
    }

    /// A provider asks by the pattern and the code judges by the function.
    #[test]
    fn the_pattern_and_the_code_agree_on_any_text() {
        let schema = json!({"type":"string","pattern":FINISHED});
        let schema = jsonschema::validator_for(&schema).unwrap();
        let parts = [
            "Mina",
            "gave it back",
            "돌려주었다",
            "手を振った",
            "ทั้งสอง",
            "မင်္ဂလာ",
            ".",
            "..",
            "…",
            "!",
            "?",
            "。",
            "！",
            "؟",
            "។",
            "｡",
            "।",
            "۔",
            "։",
            "ｱ",
            "\"",
            "”",
            "」",
            ")",
            "*",
            "_",
            " ",
            "\n",
            "\u{3000}",
            ",",
            ":",
            "-",
            "7",
            "é",
        ];
        let mut ends = [0, 0];
        for case in 0..4000 {
            let mut dice = crate::support::Dice::new(case);
            let text: String = (0..dice.below(9)).map(|_| *dice.pick(&parts)).collect();
            let whole = finished(&text);
            let letters: usize = text
                .chars()
                .filter(|c| c.is_alphanumeric())
                .map(char::len_utf8)
                .sum();
            let asked = schema.is_valid(&json!(text)) && letters >= super::LEAST;
            assert_eq!(whole, asked, "case {case}: {text:?}");
            ends[usize::from(whole)] += 1;
        }
        assert!(ends.iter().all(|&n| n > 500), "{ends:?}");
    }

    #[test]
    fn the_pattern_leaves_room_for_the_whole_account() {
        // As a constrained decoder reads it, the pattern has to cover the string from its start.
        assert!(FINISHED.starts_with("^[\\s\\S]*(") && FINISHED.ends_with('$'));
        let schema = jsonschema::validator_for(&json!({"type":"string","pattern":FINISHED}));
        let schema = schema.unwrap();
        for whole in [
            "Mina gave the book back.\nTheo thanked her, and both left for the pier.",
            "미나가 책을 돌려주었다. 테오가 웃었다.",
            "Mina asked, \"Is it yours?\"",
        ] {
            assert!(schema.is_valid(&json!(whole)), "{whole}");
        }
        for cut in ["Mina gave the book back. Theo", "Mina asked why Theo... "] {
            assert!(!schema.is_valid(&json!(cut)), "{cut}");
        }
    }
}
