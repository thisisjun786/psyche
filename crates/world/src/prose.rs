// SPDX-License-Identifier: MIT
//! Whether an account reads to its end. A model can stop in the middle of a
//! sentence and still close the JSON around it, and a committed account is
//! what both people remember from then on.

/// `finished` as a JSON schema pattern, so that a private run asks again at once.
/// Thai, Lao, Khmer and Burmese end sentences without a mark.
pub(crate) const FINISHED: &str = "([^.…]\\.|[!?。！？｡।؟۔։።\u{e00}-\u{eff}\u{1000}-\u{109f}\u{1780}-\u{17ff}])[\"'”’»›」』）)\\]】》*_\\s]*$";

const CLOSERS: &[char] = &[
    '"', '\'', '”', '’', '»', '›', '」', '』', '）', ')', ']', '】', '》', '*', '_',
];

pub(crate) fn finished(text: &str) -> bool {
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
    use super::finished;

    #[test]
    fn an_account_that_stops_midway_is_not_finished() {
        for whole in [
            "They nodded at each other.",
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
}
