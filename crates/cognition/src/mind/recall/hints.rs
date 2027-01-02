// SPDX-License-Identifier: AGPL-3.0-only
//! Local clues for the link and time paths. Neither is a restriction on other paths.
mod calendar;
mod time;

use super::{
    super::claim::{Moment, Span},
    wording,
};
use std::collections::HashSet;

pub(super) use calendar::occurrence;
pub(super) const HAPPENED: &str = "happened";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hints {
    pub names: Vec<String>,
    pub time: Option<Span>,
}

/// The host can always specify or clear this selection in Scope.
pub(super) fn edition(question: &str) -> Option<super::super::ports::Edition> {
    use super::super::ports::Edition;
    let q = question.to_lowercase();
    let words = q
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>();
    let approved = q.contains("납품 승인본")
        || q.contains("납품승인본")
        || words.windows(2).any(|w| w == ["approved", "version"])
        || words
            .windows(3)
            .any(|w| w == ["approved", "for", "delivery"]);
    let latest = q.contains("최신 수정본")
        || q.contains("최신수정본")
        || words.windows(2).any(|w| w == ["latest", "revision"]);
    match (approved, latest) {
        (true, false) => Some(Edition::Approved),
        (false, true) => Some(Edition::Latest),
        _ => None,
    }
}

fn separator(c: char) -> bool {
    !(c.is_alphanumeric() || matches!(c, '\'' | '’' | '-' | '\u{0300}'..='\u{036f}'))
}

fn candidate(word: &str, lower: &str) -> bool {
    let Some(first) = word.chars().next() else {
        return false;
    };
    if !first.is_alphabetic() || first.is_lowercase() {
        return false;
    }
    !matches!(
        lower,
        "i" | "we"
            | "you"
            | "he"
            | "she"
            | "it"
            | "they"
            | "my"
            | "our"
            | "your"
            | "a"
            | "an"
            | "the"
            | "and"
            | "or"
            | "in"
            | "on"
            | "at"
            | "to"
            | "from"
            | "what"
            | "what's"
            | "who"
            | "who's"
            | "whom"
            | "whose"
            | "where"
            | "when"
            | "which"
            | "why"
            | "how"
            | "did"
            | "do"
            | "does"
            | "was"
            | "were"
            | "is"
            | "are"
            | "has"
            | "have"
            | "had"
            | "can"
            | "could"
            | "would"
            | "should"
            | "will"
            | "tell"
            | "show"
            | "find"
            | "please"
            | "remember"
            | "remind"
            | "before"
            | "after"
            | "since"
            | HAPPENED
            | "during"
            | "until"
            | "by"
            | "last"
            | "next"
            | "this"
            | "today"
            | "tomorrow"
            | "yesterday"
            | "monday"
            | "tuesday"
            | "wednesday"
            | "thursday"
            | "friday"
            | "saturday"
            | "sunday"
    )
}

/// Capitalised words in stored text. Scripts without letter case give none,
/// so an inflected ordinary word is never taken for a name.
pub(super) fn cased_names(text: &str) -> Vec<String> {
    text.split(separator)
        .map(|w| w.trim_matches(['\'', '’', '-']))
        .map(|w| {
            w.strip_suffix("'s")
                .or_else(|| w.strip_suffix("’s"))
                .unwrap_or(w)
        })
        .filter(|w| w.starts_with(char::is_uppercase))
        .filter(|w| {
            let lower = w.to_lowercase();
            candidate(w, &lower) && time::month(&lower).is_none()
        })
        .map(str::to_owned)
        .collect()
}

/// What a question can be answered with when a claim has been superseded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tense {
    /// Only what holds now.
    Present,
    /// A state that may have ended since, but never a corrected mistake.
    Past,
    /// The versions themselves, or a question this cannot classify.
    History,
}

/// Regular past forms and the irregular ones people use about their own life.
/// Calling an adjective past only keeps an extra version.
fn past_verb(word: &str) -> bool {
    const IRREGULAR: &[&str] = &[
        "ate", "became", "began", "bought", "broke", "brought", "built", "came", "chose", "cut",
        "died", "drank", "drew", "flew", "forgot", "hit", "hurt", "put", "quit", "rang", "rode",
        "sang", "swam", "threw", "wound", "drove", "fell", "felt", "found", "gave", "got", "grew",
        "heard", "held", "kept", "knew", "left", "lent", "lost", "made", "met", "paid", "ran",
        "sat", "saw", "sent", "slept", "sold", "spent", "spoke", "stood", "taught", "thought",
        "took", "went", "woke", "won", "wore", "wrote",
    ];
    IRREGULAR.contains(&word)
        || word.len() > 4 && word.ends_with("ed") && !word.ends_with("eed") && word != "hundred"
}

/// Korean marks the past with a final ㅆ, as in 살았 or 했. 있 and 겠 carry the
/// same final without it.
fn past_syllable(c: char) -> bool {
    ('가'..='힣').contains(&c) && (c as u32 - '가' as u32) % 28 == 20 && !matches!(c, '있' | '겠')
}

/// Leaving out an earlier version needs positive evidence that the question
/// is about the present. Anything unrecognised keeps the whole timeline.
pub(super) fn tense(question: &str, now: Moment, offset: Option<i32>) -> Tense {
    let lower = question.to_lowercase();
    let words: Vec<_> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let any = |list: &[&str]| words.iter().any(|w| list.contains(w));
    let ended = local_hints(question, now, offset)
        .time
        .is_some_and(|span| span.to.is_some_and(|end| end <= now));
    const HISTORY: &[&str] = &[
        "ago",
        "before",
        "change",
        "changed",
        "changes",
        "corrected",
        "correction",
        "earlier",
        "ever",
        "former",
        "formerly",
        "history",
        "initial",
        "initially",
        "mistake",
        "mistaken",
        "old",
        "older",
        "original",
        "originally",
        "past",
        "previous",
        "previously",
        "prior",
        "replaced",
        "said",
        "told",
        "until",
        "used",
        "wrong",
    ];
    // Korean has no word boundaries before its endings.
    const HISTORY_KO: &[&str] = &[
        "예전",
        "이전",
        "원래",
        "처음",
        "과거",
        "바뀌",
        "바꾸",
        "변경",
        "정정",
        "잘못",
        "옛",
        "지난",
        "전에",
        "했었",
        "까지",
        "여태",
        "그동안",
    ];
    let phrases = ["so far", "over the years"];
    let today = any(&["current", "currently", "now"]);
    if ended
        || !today && any(&["first", "last"])
        || phrases.iter().any(|w| lower.contains(w))
        || any(HISTORY)
        || HISTORY_KO.iter().any(|w| lower.contains(w))
    {
        return Tense::History;
    }
    let next_to = |first: &[&str], second: &[&str]| {
        words
            .windows(2)
            .any(|pair| first.contains(&pair[0]) && second.contains(&pair[1]))
    };
    // "Have I lived", but not "do I have".
    if any(&["has", "have", "ve"]) && !any(&["do", "does"]) {
        return Tense::History;
    }
    if any(&["did", "had", "was", "were"]) || lower.chars().any(past_syllable) {
        return Tense::Past;
    }
    if ["지금", "현재", "요즘"].iter().any(|w| lower.contains(w)) {
        return Tense::Present;
    }
    // Other languages share short words with English, so ask for one that is
    // plainly English before reading its verbs.
    const ASKING: &[&str] = &[
        "how", "what", "when", "where", "which", "who", "whose", "why",
    ];
    let english = any(ASKING)
        || any(&["my", "our", "the"])
        || matches!(words.first(), Some(&("is" | "are" | "does")));
    if !english {
        return Tense::History;
    }
    if any(&["current", "currently", "latest", "now"]) {
        return Tense::Present;
    }
    // "Do you remember where I lived" asks about then.
    if words.iter().any(|w| past_verb(w)) {
        return Tense::Past;
    }
    if any(&["am", "are", "can", "do", "does", "is", "should", "will"]) || next_to(ASKING, &["s"]) {
        return Tense::Present;
    }
    Tense::History
}

/// Extract distinct name candidates in source order and at most one UTC interval.
/// Without an explicit year, calendar dates refer to the year of `now`.
#[must_use]
pub fn hints(question: &str, now: Moment) -> Hints {
    local_hints(question, now, None)
}

fn split(question: &str) -> Vec<&str> {
    question
        .split(separator)
        .map(|w| w.trim_matches(['\'', '’', '-']))
        .filter(|w| !w.is_empty())
        .collect()
}

/// What a question about a period asks for, without the words that name the
/// period. `None` if it asks for the period as a whole, as in "What did I do
/// yesterday?".
pub(super) fn topic(question: &str, now: Moment, offset: Option<i32>) -> Option<String> {
    /// Words that ask for anything at all.
    const ANY: &[&str] = &[
        "during",
        "since",
        "through",
        "until",
        "happen",
        "happened",
        "happening",
        "happens",
        "doing",
        "done",
        "anything",
        "everything",
        "something",
        "thing",
        "things",
        "else",
        "please",
        "can't",
        "won't",
        "뭐",
        "뭘",
        "뭐를",
        "무엇을",
        "무슨",
        "일",
        "일이",
        "나",
        "난",
        "나는",
        "내가",
        "우리",
        "했지",
        "했어",
        "했니",
        "했나",
        "했더라",
        "있었지",
        "있었어",
        "있었니",
        "있었나",
        "있었더라",
    ];
    let words = split(question);
    let lower: Vec<_> = words
        .iter()
        .map(|w| w.to_lowercase().replace('’', "'"))
        .collect();
    let tokens: Vec<_> = lower.iter().map(String::as_str).collect();
    let (_, named) = time::parse(&tokens, &calendar::Date::at(now.local(offset)))?;
    // "Tell me about yesterday" asks for a reply, wherever it stands. "What
    // did you tell me yesterday?" asks about the telling. "The list" is a noun.
    let request = |at: usize| {
        let asked = |word: &&str| matches!(*word, "did" | "didn't" | "what" | "who" | "which");
        let verb = match tokens[at] {
            "tell" | "show" | "remind" | "give" => {
                matches!(tokens.get(at + 1), Some(&("me" | "us")))
            }
            "describe" | "list" | "recap" | "summarize" | "summarise" => at
                .checked_sub(1)
                .is_none_or(|p| named.contains(&p) || matches!(tokens[p], "you" | "please")),
            _ => false,
        };
        verb && !tokens[..at].iter().any(asked)
    };
    let kept: Vec<_> = (0..words.len())
        .filter(|at| !named.contains(at) && !ANY.contains(&tokens[*at]) && !request(*at))
        .map(|at| words[at])
        .collect();
    let topic = kept.join(" ");
    (!wording::subjects(&topic).is_empty()).then_some(topic)
}

pub(super) fn local_hints(question: &str, now: Moment, offset: Option<i32>) -> Hints {
    let question = question.trim();
    let words = split(question);
    let lower: Vec<_> = words.iter().map(|w| w.to_lowercase()).collect();
    let tokens: Vec<_> = lower.iter().map(String::as_str).collect();
    let time = time::parse(&tokens, &calendar::Date::at(now.local(offset)))
        .and_then(|(span, _)| span.into_utc(offset));
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    for (i, (&word, &token)) in words.iter().zip(&tokens).enumerate() {
        let name = word
            .strip_suffix("'s")
            .or_else(|| word.strip_suffix("’s"))
            .unwrap_or(word);
        if time::month(token).is_some() && (token != "may" || time.is_some() || i == 0) {
            continue;
        }
        if candidate(name, token) && seen.insert(name.to_lowercase()) {
            names.push(name.to_owned());
        }
    }
    for token in question.split_whitespace() {
        let path = token.trim_matches(|c: char| !c.is_alphanumeric() && c != '/');
        if path
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && ext.chars().any(char::is_alphabetic))
            && seen.insert(path.to_lowercase())
        {
            names.push(path.to_owned());
        }
    }
    Hints { names, time }
}

/// Whether the answer is spread over the period that the question names. A word
/// such as "today" in a remark about the present names none, as in "My knee
/// hurts today", but "what did I do today?" does.
pub(in crate::mind) fn gathers_period(question: &str, now: Moment, offset: Option<i32>) -> bool {
    const DAY: i64 = 86_400_000;
    let Some(span) = local_hints(question, now, offset).time else {
        return false;
    };
    let today = matches!((span.from, span.to), (Some(from), Some(to))
        if from <= now && now < to && to.0 - from.0 <= DAY);
    let lower = question.to_lowercase();
    let words = split(&lower);
    let past = lower.contains(past_syllable)
        || words
            .iter()
            .any(|word| matches!(*word, "did" | "was" | "were") || past_verb(word));
    !today || topic(question, now, offset).is_none() || past && asks(&lower, &words)
}

/// Whether the words ask for an answer. "I was tired today" only tells.
fn asks(lower: &str, words: &[&str]) -> bool {
    const ENGLISH: &[&str] = &[
        "how",
        "list",
        "recall",
        "recap",
        "remind",
        "show",
        "summarise",
        "summarize",
        "summary",
        "tell",
        "what",
        "when",
        "where",
        "which",
        "who",
        "whom",
        "whose",
        "why",
    ];
    const KOREAN: &[&str] = &[
        "뭐",
        "뭘",
        "무엇",
        "무슨",
        "언제",
        "어디",
        "어느",
        "어떤",
        "어떻",
        "누구",
        "누가",
        "몇",
        "왜",
        "줘",
        "주세요",
        "알려",
        "말해",
        "보여",
        "정리",
        "요약",
    ];
    lower.contains(['?', '？'])
        || words
            .first()
            .is_some_and(|word| matches!(*word, "did" | "was" | "were"))
        || words.iter().any(|word| ENGLISH.contains(word))
        || KOREAN.iter().any(|word| lower.contains(word))
}

pub(super) fn timestamp(moment: Moment, offset: Option<i32>) -> String {
    calendar::render(moment.local(offset), offset)
}

#[cfg(test)]
mod tests;
