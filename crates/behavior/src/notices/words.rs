// SPDX-License-Identifier: AGPL-3.0-only
//! The few words about news that need no judge. They tell whether to ask one at all, and when a
//! wish such as "every 30 minutes" comes round again. What a message means is not settled here.
use crate::promise;
use psys_types::At;

const MINUTE: u64 = 60_000;
const DAY_MIN: i64 = 24 * 60;
/// A longer message is a task and not a wish about news.
const LONGEST: usize = 200;

const TELL: [&str; 19] = [
    "tell me",
    "let me know",
    "notif",
    "update me",
    "updates",
    "report",
    "brief",
    "digest",
    "news",
    "ping me",
    "알려",
    "알림",
    "보고",
    "소식",
    "브리핑",
    "요약해",
    "정리해",
    "얘기해",
    "말해",
];
const WHEN: [&str; 30] = [
    "every",
    "daily",
    "hourly",
    "morning",
    "evening",
    "once a",
    "right away",
    "immediately",
    "at once",
    "often",
    "less",
    "fewer",
    "only when",
    "only if",
    "quiet",
    "bundle",
    "마다",
    "매일",
    "매시간",
    "매주",
    "아침",
    "저녁",
    "한 번",
    "한번",
    "바로",
    "즉시",
    "모아서",
    "묶어",
    "자주",
    "조용",
];
const NO_MORE: [&str; 18] = [
    "no longer",
    "no need",
    "don't",
    "do not",
    "stop",
    "never mind",
    "not anymore",
    "cancel",
    "않아도",
    "안 해도",
    "안해도",
    "하지 마",
    "하지마",
    "지 말",
    "그만",
    "필요 없",
    "필요없",
    "됐어",
];
const ASKS: [&str; 17] = [
    "anything new",
    "any news",
    "what's new",
    "what is new",
    "did i miss",
    "what changed",
    "any updates",
    "새 소식",
    "새로운 소식",
    "새로운 거",
    "바뀐 거",
    "바뀐 게",
    "달라진",
    "놓친",
    "밀린 알림",
    "안 알려",
    "알림 있",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Plain {
    /// Wants news at a clear interval or hour of each day.
    Every,
    /// Wants no more of that.
    NoMore,
}

fn has(low: &str, words: &[&str]) -> bool {
    words.iter().any(|word| low.contains(word))
}

fn low(words: &str) -> Option<String> {
    let quoted = words.contains(['"', '\u{201c}', '\u{300c}', '`', '\n']);
    (!quoted && words.chars().count() <= LONGEST)
        .then(|| words.to_lowercase().replace('\u{2019}', "'"))
}

/// What the words say beyond doubt.
pub(super) fn plain(words: &str) -> Option<Plain> {
    let low = low(words).filter(|low| has(low, &TELL) && !low.contains('?'))?;
    if has(&low, &NO_MORE) {
        return has(&low, &WHEN).then_some(Plain::NoMore);
    }
    every(&low).map(|_| Plain::Every)
}

/// Whether it is worth asking a judge what the words mean.
pub(super) fn about_news(words: &str) -> bool {
    low(words).is_some_and(|low| has(&low, &TELL) && (has(&low, &WHEN) || has(&low, &NO_MORE)))
}

pub(super) fn asks_for_news(words: &str) -> bool {
    low(words).is_some_and(|low| has(&low, &ASKS))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Every {
    Ms(u64),
    /// Local minutes after midnight.
    DayAt(i64),
}

fn every(low: &str) -> Option<Every> {
    let words: Vec<_> = low
        .split(|c: char| c.is_whitespace() || ",.!".contains(c))
        .filter(|word| !word.is_empty())
        .collect();
    let english = words
        .iter()
        .position(|word| *word == "every")
        .and_then(|at| match &words[at + 1..] {
            ["hour", ..] => Some(60 * MINUTE),
            ["half", "hour", ..] | ["half", "an", "hour", ..] => Some(30 * MINUTE),
            rest => promise::length(rest),
        });
    let packed: String = low.split_whitespace().collect();
    let korean = packed.match_indices("마다").find_map(|(at, _)| {
        let (_, count, unit) = promise::counted(&packed[..at])?;
        count.checked_mul(unit)
    });
    let hourly = has(low, &["hourly", "매시간", "매 시간", "시간마다"]).then_some(60 * MINUTE);
    if let Some(ms) = english.or(korean).or(hourly) {
        return (ms >= MINUTE).then_some(Every::Ms(ms));
    }
    let daily = has(
        low,
        &[
            "every day",
            "daily",
            "every morning",
            "every evening",
            "매일",
            "날마다",
        ],
    );
    match promise::clock(low).as_slice() {
        [(minute, _)] if daily => Some(Every::DayAt(minute.rem_euclid(DAY_MIN))),
        _ => None,
    }
}

/// When a wish comes round after `last`. `None` if the words name no clear time, which leaves it
/// to the judge, who reads them together with the clock.
pub(super) fn next(words: &str, last: At, offset: Option<i32>) -> Option<At> {
    match every(&words.to_lowercase())? {
        Every::Ms(ms) => Some(At(last.0.saturating_add(ms))),
        Every::DayAt(minute) => {
            let offset = i64::from(offset?);
            let local = i64::try_from(last.0 / MINUTE).ok()? + offset;
            let today = local.div_euclid(DAY_MIN) * DAY_MIN + minute;
            let at = if today > local {
                today
            } else {
                today + DAY_MIN
            };
            Some(At(u64::try_from(at - offset).ok()? * MINUTE))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clear_interval_or_hour_comes_round() {
        let noon = At(crate::fixture::NOON);
        let after = |words: &str, minutes: u64| {
            let at = next(words, noon, Some(0)).unwrap_or_else(|| panic!("{words}"));
            assert_eq!((at.0 - noon.0) / MINUTE, minutes, "{words}");
            assert_eq!(plain(words), Some(Plain::Every), "{words}");
        };
        after("30분마다 정리해서 알려줘", 30);
        after("두 시간마다 소식 알려줘", 120);
        after("매시간 보고해줘", 60);
        after("Give me a digest every 30 minutes", 30);
        after("Tell me the news every two hours.", 120);
        after("Let me know every hour", 60);
        after("매일 오전 9시에 알려줘", 21 * 60);
        after("Brief me every day at 5pm", 5 * 60);
    }

    #[test]
    fn other_words_are_left_to_the_judge_or_to_nobody() {
        // These name no clear time, and a judge reads them.
        for words in [
            "아침에 한 번만 알려줘",
            "이건 바로 알려줘",
            "Tell me less often",
        ] {
            assert_eq!(plain(words), None, "{words}");
            assert!(about_news(words), "{words}");
        }
        for words in [
            "30분마다 알려주지 않아도 돼",
            "No need to brief me every hour",
        ] {
            assert_eq!(plain(words), Some(Plain::NoMore), "{words}");
        }
        // Ordinary requests cost no judge.
        for words in [
            "이 함수가 뭐 하는지 알려줘",
            "Tell me what this error means",
            "30분 뒤에 회의야",
            "How often does the cron job report every 5 minutes?",
            "Fix the test that runs daily",
        ] {
            assert_eq!(plain(words), None, "{words}");
        }
        assert!(!about_news("이 함수가 뭐 하는지 알려줘"));
        assert!(!about_news("Fix the test that runs every night"));
        assert!(asks_for_news("혹시 놓친 거 있어?") && !asks_for_news("고쳐줘"));
    }
}
