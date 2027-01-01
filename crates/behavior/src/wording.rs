// SPDX-License-Identifier: AGPL-3.0-only
//! Recognize one correction said in slightly different words. Fixed rules in
//! English and Korean cover politeness, framing and word forms that cannot
//! change the meaning. Anything further goes to the judge, and only if
//! [`related`] finds it worth a question.
use std::collections::BTreeSet;

/// Two corrections with the same key ask for the same thing. Word order,
/// numbers, negation and inner capitals stay, because each can reverse it.
/// With a quotation in it, every word may be meant literally, so nothing is
/// dropped.
pub(crate) fn key(change: &str) -> String {
    let text = change.trim().replace(['\u{2019}', '\u{2018}'], "'");
    if quotes(&text) {
        return text.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    let mut words: Vec<String> = after_no(&text)
        .split_whitespace()
        .filter_map(word)
        .collect();
    if let Some(first) = words.first_mut() {
        *first = first.to_lowercase();
    }
    frame(&mut words);
    if text.chars().any(hangul) {
        korean(words)
    } else {
        english(words)
    }
}

/// Whether two corrections with different keys share enough words to be worth
/// asking a judge about. One that forbids and one that asks never do.
pub(crate) fn related(a: &str, b: &str) -> bool {
    let (a, b) = (parts(a), parts(b));
    let digits = |words: &BTreeSet<String>| -> BTreeSet<String> {
        let numbers = words.iter().filter(|w| w.contains(char::is_numeric));
        numbers.cloned().collect()
    };
    let shared = a.0.intersection(&b.0).count();
    a.1 == b.1
        && digits(&a.0) == digits(&b.0)
        && shared > 0
        && shared * 2 >= a.0.len().min(b.0.len())
}

/// Whether two promises name the same matter. The first line of each is the
/// promise itself and the rest is what the person asked. A promise that names
/// nothing, as in "I'll remind you at 3", stands for what the person asked. In
/// the same conversation it repeats the other one unless both were asked for.
pub(crate) fn restates(a: &str, b: &str, together: bool) -> bool {
    let matter = |text: &str| -> BTreeSet<String> {
        let low = text.to_lowercase();
        let words = low.split(|c: char| !c.is_alphanumeric() && c != ':');
        let words: Vec<&str> = words
            .map(|w| w.trim_matches(':'))
            .filter(|w| !w.is_empty())
            .collect();
        (0..words.len())
            .filter(|at| !SMALL.contains(&words[*at]) && !when(&words, *at))
            .map(|at| words[at].to_owned())
            .collect()
    };
    let digits = |text: &str| -> String { text.chars().filter(char::is_ascii_digit).collect() };
    // Korean joins particles to a word, as in "회의" and "회의를".
    let alike = |a: &String, b: &String| {
        a == b
            || (!(a.is_ascii() && b.is_ascii()) && a.chars().count().min(b.chars().count()) > 1)
                && digits(a) == digits(b)
                && (a.starts_with(b.as_str()) || b.starts_with(a.as_str()))
    };
    let within = |a: &BTreeSet<String>, b: &BTreeSet<String>| {
        a.iter()
            .all(|word| b.iter().any(|other| alike(word, other)))
    };
    // "Call Alice" and "call Bob" share a word and are two matters.
    let same = |a: &BTreeSet<String>, b: &BTreeSet<String>| within(a, b) || within(b, a);
    let asked = |text: &str| {
        let words = text
            .lines()
            .skip(1)
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let mut words = words.split(|c: char| !c.is_alphanumeric());
        words.any(|w| {
            [
                "remind", "tell", "ping", "notify", "nudge", "wake", "message",
            ]
            .contains(&w)
                || ["알려", "챙겨", "깨워", "리마인드", "말해"]
                    .iter()
                    .any(|k| w.starts_with(k))
        })
    };
    let first = |text: &str| matter(text.lines().next().unwrap_or_default());
    let (own, other) = (first(a), first(b));
    if own.is_empty() || other.is_empty() {
        let (own, other) = (matter(a), matter(b));
        let known = !own.is_empty() && !other.is_empty();
        (together && !(asked(a) && asked(b))) || (together || known) && same(&own, &other)
    } else {
        same(&own, &other)
    }
}

/// Whether this word only says when. "3pm", "20 minutes" and "on Friday" do,
/// but "AA123" and "order 123" name the matter.
fn when(words: &[&str], at: usize) -> bool {
    const UNITS: [&str; 16] = [
        "am", "pm", "minute", "minutes", "min", "mins", "hour", "hours", "hr", "hrs", "day",
        "days", "week", "weeks", "시", "분",
    ];
    const WEEK: [&str; 7] = [
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
    ];
    let word = words[at];
    let before = at.checked_sub(1).map_or("", |at| words[at]);
    let after = words.get(at + 1).copied().unwrap_or_default();
    let dotted =
        |at: usize| matches!(words.get(at), Some(&("a" | "p"))) && words.get(at + 1) == Some(&"m");
    if WEEK.contains(&word) {
        return ["on", "this"].contains(&before) || after == "at";
    }
    if word == "p" {
        return dotted(at);
    }
    let rest = word.trim_start_matches(|c: char| c.is_ascii_digit());
    if rest.len() == word.len() {
        return false;
    }
    if rest.is_empty() {
        let short = word.parse::<u8>().is_ok_and(|n| n <= 24);
        return UNITS.contains(&after)
            || after.starts_with("시간")
            || dotted(at + 1)
            || after == "o"
            || (short && ["at", "by", "around"].contains(&before))
            || ["utc", "gmt"].contains(&before);
    }
    UNITS.contains(&rest)
        || ["p", "a"].contains(&rest) && after == "m"
        || rest.starts_with(':')
        || ["시", "분", "일", "주일"].iter().any(|unit| {
            rest.strip_prefix(unit).is_some_and(|end| {
                [
                    "", "에", "간", "반", "쯤", "뒤", "뒤에", "후", "후에", "까지",
                ]
                .contains(&end)
            })
        })
}

/// Words of a promise that are not about its matter.
const SMALL: &[&str] = &[
    "please",
    "can",
    "could",
    "my",
    "that",
    "this",
    "is",
    "be",
    "yes",
    "ok",
    "okay",
    "sure",
    "don",
    "t",
    "re",
    "i",
    "ll",
    "m",
    "will",
    "going",
    "to",
    "you",
    "your",
    "the",
    "a",
    "an",
    "about",
    "at",
    "on",
    "in",
    "by",
    "for",
    "of",
    "it",
    "then",
    "and",
    "with",
    "back",
    "again",
    "let",
    "me",
    "know",
    "tell",
    "remind",
    "report",
    "check",
    "get",
    "ping",
    "message",
    "text",
    "write",
    "send",
    "update",
    "follow",
    "up",
    "ask",
    "give",
    "am",
    "pm",
    "today",
    "tomorrow",
    "tonight",
    "minute",
    "minutes",
    "hour",
    "hours",
    "days",
    "weeks",
    "min",
    "mins",
    "half",
    "noon",
    "o",
    "clock",
    "오늘",
    "내일",
    "오전",
    "오후",
    "분",
    "시",
    "시간",
    "뒤에",
    "후에",
    "이따",
    "다시",
    "꼭",
    "제가",
    "알려줄게",
    "알려줄게요",
    "알려드릴게요",
    "보고할게요",
    "말해줄게",
    "확인할게요",
];

fn hangul(c: char) -> bool {
    ('\u{ac00}'..='\u{d7a3}').contains(&c)
}

/// An apostrophe inside or after a word, as in "don't", quotes nothing.
fn quotes(text: &str) -> bool {
    text.contains(['"', '\u{201c}', '\u{201d}', '`', '「', '『'])
        || text
            .split_whitespace()
            .any(|word| word.trim_start_matches('(').starts_with('\''))
}

/// The word without the punctuation around it. A leading dot or a trailing
/// sign, as in `.env` or `C++`, belongs to a name.
fn word(raw: &str) -> Option<String> {
    let word = raw
        .trim_start_matches(['"', '\'', '(', '\u{201c}', ',', '~'])
        .trim_end_matches([
            '"', '\'', ')', '\u{201d}', ',', '.', '!', '?', ';', ':', '~', '…',
        ]);
    (!word.is_empty()).then(|| word.to_owned())
}

/// What follows a "No," that only answers the assistant. In "No emoji" the
/// word belongs to the request, so it stays.
fn after_no(text: &str) -> &str {
    let text = text.trim_start();
    let Some((first, rest)) = text.split_once(char::is_whitespace) else {
        return text;
    };
    let answers = first
        .strip_suffix([',', '.', '!', ';'])
        .is_some_and(|word| word.eq_ignore_ascii_case("no"));
    if answers { rest } else { text }
}

/// Drop what only says that it lasts or asks nicely.
fn frame(words: &mut Vec<String>) {
    const LASTING: [&[&str]; 16] = [
        &["from", "now", "on"],
        &["from", "here", "on"],
        &["from", "this", "point", "on"],
        &["going", "forward"],
        &["in", "the", "future"],
        &["in", "future"],
        &["앞으로"],
        &["앞으로는"],
        &["앞으론"],
        &["다음부터"],
        &["다음부터는"],
        &["이제부터"],
        &["이제부터는"],
        &["지금부터"],
        &["지금부터는"],
        &["다음부턴"],
    ];
    const LEADING: [&str; 6] = ["아니", "always", "항상", "언제나", "매번", "늘"];
    const ANYWHERE: [&str; 5] = ["please", "제발", "좀", "꼭", "부디"];
    words.retain(|w| !ANYWHERE.contains(&w.to_lowercase().as_str()));
    loop {
        let before = words.len();
        for phrase in LASTING {
            let is = |at: &[String]| at.iter().zip(phrase).all(|(w, p)| w.to_lowercase() == **p);
            if words.len() > phrase.len() {
                if is(&words[..phrase.len()]) {
                    words.drain(..phrase.len());
                } else if is(&words[words.len() - phrase.len()..]) {
                    words.truncate(words.len() - phrase.len());
                }
            }
        }
        if words.len() > 1 && LEADING.contains(&words[0].to_lowercase().as_str()) {
            words.remove(0);
        }
        if words.len() == before {
            break;
        }
    }
    if let Some(first) = words.first_mut() {
        *first = first.to_lowercase();
    }
}

fn english(words: Vec<String>) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut words = words.into_iter().peekable();
    while let Some(word) = words.next() {
        let word = match word.as_str() {
            "a" | "an" | "the" => continue,
            "do" if words.peek().is_some_and(|next| next == "not") => {
                words.next();
                "don't".into()
            }
            "dont" => "don't".into(),
            "never" if out.is_empty() => "don't".into(),
            _ => word,
        };
        out.push(word);
    }
    out.join(" ")
}

/// Korean spacing varies, so compare without it. A request ends in one of many
/// polite forms of the same verb.
fn korean(words: Vec<String>) -> String {
    const PARTICLES: [&str; 4] = ["은", "는", "을", "를"];
    /// Forms of "do not", after "-지".
    const NOT: [&str; 12] = [
        "말아주시기바랍니다",
        "말아주십시오",
        "말아주세요",
        "말아줄래요",
        "말아줄래",
        "말아줘요",
        "말아줘",
        "말아요",
        "말아",
        "마세요",
        "마요",
        "마라",
    ];
    const ASK: [&str; 9] = [
        "주시기바랍니다",
        "주십시오",
        "주시겠어요",
        "주세요",
        "줄래요",
        "줄래",
        "줘요",
        "줘",
        "주라",
    ];
    let last = words.len().saturating_sub(1);
    let packed: String = words
        .iter()
        .enumerate()
        .map(|(i, word)| {
            let short = PARTICLES
                .iter()
                .find_map(|p| word.strip_suffix(p))
                .filter(|stem| i < last && stem.chars().count() >= 2);
            short.unwrap_or(word)
        })
        .collect();
    for end in NOT {
        if let Some(stem) = packed.strip_suffix(end).filter(|s| s.ends_with('지')) {
            return format!("{stem}마");
        }
    }
    for end in ASK {
        if let Some(stem) = packed.strip_suffix(end).filter(|s| !s.is_empty()) {
            return stem.into();
        }
    }
    match packed.strip_suffix("하세요") {
        Some(stem) => format!("{stem}해"),
        None => packed,
    }
}

/// The words that carry meaning, and whether the correction forbids something.
fn parts(change: &str) -> (BTreeSet<String>, bool) {
    const NOT: [&str; 14] = [
        "not", "don't", "dont", "never", "no", "without", "avoid", "stop", "skip", "drop",
        "except", "omit", "remove", "leave",
    ];
    const FILL: [&str; 14] = [
        "a", "an", "the", "in", "on", "of", "to", "for", "with", "and", "my", "your", "me", "it",
    ];
    /// Korean says "do not" and "without" inside the last words.
    const DENIED: [&str; 7] = ["지마", "지말", "않", "없이", "빼", "말고", "금지"];
    let text = change.replace('\u{2019}', "'");
    let mut words: Vec<String> = after_no(&text)
        .split_whitespace()
        .filter_map(word)
        .collect();
    frame(&mut words);
    let packed = words.concat().to_lowercase();
    let mut denied = DENIED.iter().any(|d| packed.contains(d));
    let mut kept = BTreeSet::new();
    for word in words {
        let word = word.to_lowercase();
        if word == "안" || NOT.contains(&word.as_str()) {
            denied = true;
        } else if !FILL.contains(&word.as_str()) {
            let stem = ["은", "는", "을", "를", "에", "로", "s"]
                .iter()
                .find_map(|p| word.strip_suffix(p))
                .filter(|stem| stem.chars().count() >= 2);
            kept.insert(stem.unwrap_or(&word).to_owned());
        }
    }
    (kept, denied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn politeness_framing_and_spacing_do_not_make_another_correction() {
        for same in [
            &[
                "From now on, don't use emoji.",
                "Do not use emoji",
                "Please never use emoji from now on",
                "don\u{2019}t use emoji!",
            ][..],
            &[
                "Put the total first",
                "put total first.",
                "Always put the total first",
                "No, put the total first",
            ],
            &[
                "앞으로 이모지는 쓰지 마",
                "이모지 쓰지 말아 주세요",
                "이제부터 이모지를 쓰지 마세요.",
                "이모지 좀 쓰지말아줘",
            ],
            &[
                "앞으로 존댓말로 답해줘",
                "존댓말로 답해 주세요",
                "항상 존댓말로 답해 줘요",
            ],
        ] {
            for text in same {
                assert_eq!(key(text), key(same[0]), "{text}");
            }
        }
    }

    #[test]
    fn whatever_can_change_the_meaning_stays() {
        for (a, b) in [
            ("Write totals with commas", "Write totals without commas"),
            ("Use emoji", "Don't use emoji"),
            ("No emoji", "Emoji"),
            ("No more tables", "More tables"),
            ("From now on, no tables", "Tables"),
            ("Don't always use tables", "Don't use tables"),
            ("Put totals before notes", "Put notes before totals"),
            ("Write NASA, not Nasa", "Write Nasa, not NASA"),
            ("Round to 2 digits", "Round to 3 digits"),
            ("Translate 'a' as 'one'", "Translate 'the' as 'one'"),
            (
                "Write \u{2018}the\u{2019} here",
                "Write \u{2018}a\u{2019} here",
            ),
            ("Answer \"Yes, please\"", "Answer \"Yes\""),
            ("Edit .env", "Edit env"),
            ("이모지 써줘", "이모지 쓰지 마"),
            ("표로 정리해줘", "글로 정리해줘"),
            ("나를 준이라고 불러줘", "나를 진이라고 불러줘"),
        ] {
            assert_ne!(key(a), key(b), "{a} / {b}");
        }
    }

    #[test]
    fn only_a_plausible_paraphrase_is_worth_a_question() {
        assert!(related(
            "Put commas in every total.",
            "Use commas in totals"
        ));
        assert!(related("숫자에 쉼표를 넣어줘", "쉼표로 숫자를 끊어줘"));
        for (a, b) in [
            ("Write totals with commas", "Write totals without commas"),
            ("No more tables", "More tables"),
            ("Use commas in totals", "Answer in Korean"),
            ("Round totals to 2 digits", "Round totals to 3 digits"),
            ("이모지 써줘", "이모지 쓰지 마"),
        ] {
            assert!(!related(a, b), "{a} / {b}");
        }
    }
}
