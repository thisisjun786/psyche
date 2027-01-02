// SPDX-License-Identifier: AGPL-3.0-only
//! Which statements a correction of some original words takes back. One sentence
//! can hold several facts. Correcting one of them leaves the others standing,
//! also where a statement rests on the whole line because it is a paraphrase.
//! Doubt takes a statement back, so an old value never outlives its correction.
use crate::mind::{claim::Claim, korean::stem, recall::wording};
use crate::moirai::Correction;
use std::{collections::BTreeSet, ops::Range};

/// English words that can start another statement.
const JOINTS: &[&str] = &[
    "and", "but", "while", "whereas", "although", "though", "however",
];
/// Endings of a Korean verb that go on to another statement.
const ENDINGS: &[&str] = &[
    "고", "며", "면서", "지만", "는데", "은데", "인데", "니까", "아서", "어서", "해서",
];
/// Nouns that only end like such a verb.
const NOUNS: &[&str] = &[
    "광고",
    "창고",
    "최고",
    "재고",
    "경고",
    "신고",
    "참고",
    "보고",
    "금고",
    "원고",
    "권고",
    "냉장고",
];
/// What follows a verb in 고 that is still the same statement: "먹고 싶다".
const AUXILIARY: &[&str] = &["싶", "있", "계시", "계신", "말"];
/// Words that single out no statement.
const COMMON: &[&str] = &[
    "person",
    "user",
    "own",
    "owns",
    "나",
    "나는",
    "나도",
    "난",
    "내",
    "내가",
    "저",
    "저는",
    "저도",
    "전",
    "제",
    "제가",
    "우리",
    "그리고",
    "그래서",
    "그런데",
    "하지만",
    "근데",
    "이제",
    "지금",
    "요즘",
    "현재",
    "그",
    "이",
    "사용자",
];

/// Small numbers, which a paraphrase tends to write as digits.
const NUMBERS: &[&[&str]] = &[
    &["one", "하나", "한"],
    &["two", "둘", "두"],
    &["three", "셋", "세"],
    &["four", "넷", "네"],
    &["five", "다섯"],
    &["six", "여섯"],
    &["seven", "일곱"],
    &["eight", "여덟"],
    &["nine", "아홉"],
    &["ten", "열"],
];

fn digits(word: String) -> String {
    (NUMBERS.iter())
        .position(|names| names.contains(&word.as_str()))
        .map_or(word, |at| (at + 1).to_string())
}

/// The forms of each word that says what a text is about.
fn content(text: &str) -> Vec<BTreeSet<String>> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .filter(|word| !wording::grammar(word))
        .map(|word| stem(&word).to_owned())
        .filter(|word| !COMMON.contains(&word.as_str()))
        .map(|word| wording::forms(&digits(word)))
        .collect()
}

/// A Korean verb at the end of a statement, as in "키운다", "있다" or "삽니다".
/// A noun there, as in "시민이다", is a value.
fn verb(word: &str) -> bool {
    const COPULA: &[&str] = &["였다", "이었다", "입니다", "였습니다", "이었습니다"];
    let word = word.trim_end_matches(|c: char| !c.is_alphanumeric());
    // The final consonant of a syllable: 4 is ㄴ, 17 is ㅂ and 20 is ㅆ.
    let ends = |rest: &str, finals: &[u32]| {
        (rest.chars().next_back())
            .filter(|c| matches!(c, '가'..='힣'))
            .is_some_and(|c| finals.contains(&((c as u32 - '가' as u32) % 28)))
    };
    !COPULA.iter().any(|end| word.ends_with(end))
        && (word
            .strip_suffix("니다")
            .is_some_and(|rest| ends(rest, &[17]))
            || word
                .strip_suffix('다')
                .is_some_and(|rest| ends(rest, &[4, 20])))
}

/// The last word of a statement that is not an auxiliary, what comes before
/// it, and whether an auxiliary follows.
fn closing(text: &str) -> (&str, &str, bool) {
    let mut rest = text.trim_end();
    let mut auxiliary = false;
    loop {
        let (head, last) = rest.rsplit_once(char::is_whitespace).unwrap_or(("", rest));
        if head.is_empty() || !AUXILIARY.iter().any(|verb| last.starts_with(verb)) {
            return (head, last, auxiliary);
        }
        rest = head.trim_end();
        auxiliary = true;
    }
}

/// How much two Korean verbs look like the same one. The ending can change the
/// first syllable as well: 살고 and 산다, 봐 and 본다, 해 and 한다.
fn alike(a: &str, b: &str) -> usize {
    let first = |word: &str| {
        let c = word.chars().next().filter(|c| matches!(c, '가'..='힣'))?;
        let at = c as u32 - '가' as u32;
        // ㅐ comes from ㅏ, ㅕ from ㅣ, ㅘ from ㅗ and ㅝ from ㅜ.
        let vowel = match at / 28 % 21 {
            1 => 0,
            6 => 20,
            9 => 8,
            14 => 13,
            other => other,
        };
        Some((at / 588, vowel))
    };
    let same = a.chars().zip(b.chars()).take_while(|(a, b)| a == b).count();
    2 * same + usize::from(first(a).is_some() && first(a) == first(b))
}

/// What a statement says beyond who it is about, and its Korean verb. A
/// paraphrase nearly always changes the ending, so that is compared apart.
fn said(claim: &Claim) -> (Vec<BTreeSet<String>>, Option<&str>) {
    let (head, last, auxiliary) = closing(&claim.text);
    let (text, verb) = if verb(last) || (auxiliary && last.ends_with('고')) {
        (head, Some(last))
    } else if auxiliary {
        // "고양이가 있다" says no more than "고양이".
        let end = last.as_ptr() as usize - claim.text.as_ptr() as usize + last.len();
        (&claim.text[..end], None)
    } else {
        (claim.text.as_str(), None)
    };
    // "2마리" is "2 마리".
    let mut spaced = String::with_capacity(text.len());
    let mut digit = false;
    for c in text.chars() {
        if digit && matches!(c, '가'..='힣') {
            spaced.push(' ');
        }
        digit = c.is_ascii_digit();
        spaced.push(c);
    }
    (only(content(&spaced), &content(&claim.holder)), verb)
}

fn shares(a: &[BTreeSet<String>], b: &[BTreeSet<String>]) -> bool {
    a.iter().any(|a| b.iter().any(|b| !a.is_disjoint(b)))
}

/// The word a statement is built around: the first one in English, as in "live
/// in Oslo", and the verb at the end in Korean. Any other word can be a value
/// that two facts share, so it does not tell which one is meant.
fn core(text: &str) -> Option<BTreeSet<String>> {
    let hangul = |c: char| matches!(c, '가'..='힣');
    let korean = text.contains(hangul);
    let kept: Vec<_> = text
        .split_whitespace()
        .filter(|word| !korean || !AUXILIARY.iter().any(|verb| word.starts_with(verb)))
        .collect();
    let mut words = content(&kept.join(" "));
    if korean {
        words.pop()
    } else {
        (!words.is_empty()).then(|| words.swap_remove(0))
    }
}

/// The words of `a` that `b` does not have.
fn only(a: Vec<BTreeSet<String>>, b: &[BTreeSet<String>]) -> Vec<BTreeSet<String>> {
    a.into_iter()
        .filter(|word| b.iter().all(|other| word.is_disjoint(other)))
        .collect()
}

/// The parts of a text that can each state something. A part needs two words
/// of its own, so "Tom and Ana" and a list stay with the verb they share.
fn clauses(text: &str) -> Vec<Range<usize>> {
    let tokens: Vec<_> = text
        .split_whitespace()
        .map(|token| {
            let start = token.as_ptr() as usize - text.as_ptr() as usize;
            (start..start + token.len(), token)
        })
        .collect();
    let mut cuts = Vec::new();
    for pair in tokens.windows(2) {
        let [(_, before), (next, after)] = pair else {
            continue;
        };
        let joint = after.trim_matches(|c: char| !c.is_alphanumeric());
        let goes_on = ENDINGS.iter().any(|end| before.ends_with(end))
            && before.chars().count() > 1
            && !NOUNS.iter().any(|noun| before.ends_with(noun))
            && !AUXILIARY.iter().any(|verb| after.starts_with(verb));
        if before.ends_with(['.', '!', '?', ',', ';', '。', '！', '？', '、'])
            || JOINTS.contains(&joint.to_lowercase().as_str())
            || goes_on
        {
            cuts.push(next.start);
        }
    }
    cuts.push(text.len());
    let mut parts: Vec<Range<usize>> = Vec::new();
    let mut start = 0;
    for cut in cuts {
        if content(&text[start..cut]).len() > 1 {
            parts.push(start..cut);
            start = cut;
        }
    }
    match parts.last_mut() {
        Some(last) => last.end = text.len(),
        None => parts.push(0..text.len()),
    }
    parts
}

/// Whether a correction takes back what `claim` says. `line` is the corrected
/// original, if it can still be read.
pub(super) fn corrected(claim: &Claim, (change, words): &Correction, line: Option<&str>) -> bool {
    let quotes: Vec<_> = (claim.evidence.iter())
        .map(|quote| (quote, quote.start as usize..quote.end as usize))
        .filter(|(quote, at)| change.covers(&quote.line.id, at.start, at.end))
        .collect();
    if quotes.is_empty() {
        return false;
    }
    let Some(line) = line else { return true };
    let parts = clauses(line);
    let mut touched: Vec<_> = (parts.iter())
        .filter(|part| part.start < change.end && change.start < part.end)
        .collect();
    // A saved fact can quote the whole sentence. A new statement built around
    // the same word tells which part it is about. Two new statements could each
    // be about another part, so only a single one counts.
    if touched.len() > 1
        && clauses(words).len() == 1
        && let Some(new) = core(words)
    {
        let meant: Vec<_> = (touched.iter().copied())
            .filter(|part| core(&line[(*part).clone()]).is_some_and(|old| !old.is_disjoint(&new)))
            .collect();
        if !meant.is_empty() {
            touched = meant;
        }
    }
    let words = |chosen: bool| -> Vec<_> {
        (parts.iter())
            .filter(|part| touched.contains(part) == chosen)
            .flat_map(|part| content(&line[part.clone()]))
            .collect()
    };
    let (taken, left) = (words(true), words(false));
    if left.is_empty() {
        return true;
    }
    // A statement in the person's own words names its place exactly.
    if quotes
        .iter()
        .all(|(_, at)| line.get(at.clone()) == Some(claim.text.as_str()))
    {
        return quotes.iter().any(|(_, at)| {
            (touched.iter()).any(|part| at.start < part.end && part.start < at.end)
        });
    }
    // A paraphrase stands only if the other facts account for every word of it.
    // Any other word may be the old value in other words, as Norway is for Oslo.
    let (says, verb) = said(claim);
    // The verb can be what was corrected: 싫어하고 to 좋아하고.
    let near = |verb: &str, chosen: bool| {
        (parts.iter())
            .filter(|part| touched.contains(part) == chosen)
            .map(|part| alike(verb, closing(&line[part.clone()]).1))
            .max()
            .unwrap_or_default()
    };
    let (kept, fell) = verb.map_or((0, 0), |verb| (near(verb, false), near(verb, true)));
    if verb.is_some() && (kept == 0 || kept < fell) {
        return true;
    }
    // Both facts can be about the same thing. Then only the verb tells them apart.
    !only(says.clone(), &left).is_empty() || (kept <= fell && !shares(&says, &only(left, &taken)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        mind::claim::{Kind, Moment, Quote, Ref, Span},
        moirai::Replaced,
    };

    fn claim(line: &str, text: &str) -> Claim {
        let at = line
            .find(text)
            .map_or(0..line.len(), |at| at..at + text.len());
        Claim {
            kind: Kind::Fact,
            confidence: None,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            holder: "me".into(),
            other: false,
            origin: None,
            text: text.into(),
            relation: None,
            about: vec![],
            held: Span::default(),
            said_at: None,
            utc_offset_min: None,
            held_utc_offset_min: None,
            learned_at: Moment(1),
            fiction: false,
            evidence: vec![Quote {
                line: Ref {
                    id: "line".into(),
                    revision: 1,
                },
                start: at.start as u32,
                end: at.end as u32,
            }],
            derived_from: vec![],
            replaces: None,
        }
    }

    fn falls(line: &str, old: &str, new: &str, text: &str) -> bool {
        let start = line.find(old).unwrap();
        let change = Replaced {
            line: "line".into(),
            start,
            end: start + old.len(),
            by: "new".into(),
        };
        corrected(&claim(line, text), &(change, new.into()), Some(line))
    }

    #[test]
    fn a_correction_takes_back_only_the_fact_it_is_about() {
        let english = "I live in Oslo and have two cats.";
        let korean = "나는 서울에 살고 고양이를 두 마리 키워.";
        let feeling = "나는 고양이를 싫어하고 고양이 두 마리를 키워.";
        let drinks = "나는 커피를 좋아하고 고양이를 좋아해.";
        let value = "I live in Oslo and I work in Rome.";
        let value_ko = "나는 서울에 살고 부산에서 일해.";
        for (line, old, new, text, expected) in [
            (english, "Oslo", "Rome", "The person lives in Norway.", true),
            (
                english,
                "Oslo",
                "Rome",
                "The person resides up north.",
                true,
            ),
            (english, "Oslo", "Rome", "The person has 2 cats.", false),
            (english, "Oslo", "Rome", "have two cats", false),
            (english, "Oslo", "Rome", "I live in Oslo", true),
            (
                english,
                "two cats",
                "three cats",
                "The person has 2 cats.",
                true,
            ),
            (
                english,
                "two cats",
                "three cats",
                "The person lives in Oslo.",
                false,
            ),
            // A word that no other fact accounts for may be the old value.
            (
                english,
                "Oslo",
                "Rome",
                "The person resides in Norway with 2 cats.",
                true,
            ),
            (english, "Oslo", "Rome", "The person owns two cats.", false),
            (english, "Oslo", "Rome", "me: has two cats", false),
            (
                korean,
                "서울",
                "부산",
                "사용자는 수도에 살며 고양이 2마리를 키운다.",
                true,
            ),
            (
                korean,
                "서울",
                "부산",
                "사용자는 고양이 2마리를 키우는 수도권 시민이다.",
                true,
            ),
            // The verb itself was corrected.
            (
                feeling,
                "싫어하고",
                "좋아하고",
                "사용자는 고양이 두 마리를 싫어한다.",
                true,
            ),
            (
                feeling,
                "싫어하고",
                "좋아하고",
                "사용자는 고양이 두 마리를 미워한다.",
                true,
            ),
            (
                feeling,
                "싫어하고",
                "좋아하고",
                "사용자는 고양이 두 마리를 키우고 있다.",
                false,
            ),
            (
                feeling,
                "키워",
                "키웠어",
                "사용자는 고양이를 싫어한다.",
                false,
            ),
            (drinks, "커피", "홍차", "사용자는 고양이를 좋아한다.", false),
            (drinks, "커피", "홍차", "사용자는 커피를 좋아한다.", true),
            (korean, "서울", "부산", "사용자는 고양이가 있다.", false),
            // It says both, so it is half wrong.
            (english, "Oslo", "Rome", "The cats live in Oslo.", true),
            (
                korean,
                "서울",
                "부산",
                "사용자는 고양이 2마리를 키운다.",
                false,
            ),
            (korean, "서울", "부산", "사용자는 서울 시민이다.", true),
            (korean, "서울", "부산", "사용자는 수도에 산다.", true),
            (
                korean,
                "고양이를 두 마리",
                "세 마리",
                "사용자는 서울에 산다.",
                false,
            ),
            // The saved fact quoted everything. The new words tell which part.
            (
                english,
                english,
                "I live in Rome now.",
                "The person has 2 cats.",
                false,
            ),
            (
                english,
                english,
                "I live in Rome now.",
                "The person lives in Oslo.",
                true,
            ),
            (
                english,
                english,
                "I moved to Rome.",
                "The person has 2 cats.",
                true,
            ),
            (
                english,
                english,
                "I live in Rome now.",
                "The person lives up north.",
                true,
            ),
            (
                korean,
                korean,
                "이제 부산에 살고 있어",
                "사용자는 고양이 2마리를 키운다.",
                false,
            ),
            (
                korean,
                korean,
                "이제 부산에 살고 있어",
                "사용자는 서울에 거주한다.",
                true,
            ),
            // The new value is also that of another fact.
            (
                value,
                value,
                "I moved to Rome.",
                "The person lives in Oslo.",
                true,
            ),
            (
                value,
                value,
                "I live in Rome.",
                "The person lives in Oslo.",
                true,
            ),
            (
                value,
                value,
                "I live in Rome.",
                "The person works in Rome.",
                false,
            ),
            (
                value_ko,
                value_ko,
                "부산으로 이사했어",
                "사용자는 서울에 산다.",
                true,
            ),
            (
                value_ko,
                value_ko,
                "이제 부산에 살고 있어",
                "사용자는 서울에 산다.",
                true,
            ),
            (english, english, "", "The person has 2 cats.", true),
            (
                english,
                english,
                "I have three cats, and we all moved to Rome.",
                "The person lives in Oslo.",
                true,
            ),
        ] {
            assert_eq!(
                falls(line, old, new, text),
                expected,
                "{line} {old} {new} {text}"
            );
        }
    }

    #[test]
    fn a_line_that_cannot_be_read_or_says_one_thing_is_taken_back_whole() {
        let line = "Tom and Ana live in Oslo.";
        assert!(falls(line, "Oslo", "Rome", "Tom resides in the capital."));
        let change = Replaced {
            line: "line".into(),
            start: 0,
            end: 3,
            by: "new".into(),
        };
        let ana = claim(line, "Ana");
        assert!(!corrected(&ana, &(change.clone(), String::new()), None));
        assert!(corrected(
            &claim(line, "Somebody"),
            &(change, String::new()),
            None
        ));
    }

    #[test]
    fn a_closing_verb_is_not_a_noun() {
        for word in ["키운다.", "산다", "있다", "일했다", "삽니다", "먹었습니다"]
        {
            assert!(verb(word), "{word}");
        }
        for word in [
            "시민이다",
            "의사다",
            "시민이었다",
            "의사였다",
            "시민입니다",
            "cats",
        ] {
            assert!(!verb(word), "{word}");
        }
    }

    #[test]
    fn clauses_need_a_statement_of_their_own() {
        for (text, count) in [
            ("I live in Oslo and have two cats.", 2),
            ("I like salt and pepper.", 1),
            ("Tom and Ana live in Oslo.", 1),
            ("서울에 살고 고양이를 키워.", 2),
            ("비빔밥을 먹고 싶어 했다.", 1),
            ("강남 창고 옆에 산다.", 1),
            ("회사는 판교인데 집은 수원이야. 차는 없어.", 3),
            ("", 1),
        ] {
            assert_eq!(clauses(text).len(), count, "{text}: {:?}", clauses(text));
        }
    }
}
