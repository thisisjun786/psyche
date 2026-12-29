// SPDX-License-Identifier: AGPL-3.0-only
//! Korean date expressions. Particles attach to the last word and spacing is
//! optional, so a phrase is read with its spaces removed.
use super::{Date, Span};

pub(super) enum Reading {
    Absent,
    /// A date is meant, but not one this can place.
    Unclear,
    /// The period, the words it used and its bound, named as in English.
    Date(Span, usize, &'static str),
}

enum Phrase {
    Calendar(&'static str, i32),
    LastWeekday(i64),
    WeekdayOf(i32, i64),
    Recent(&'static str, i32),
    /// "The past 3일" is also the 3rd of the month.
    RecentOrDate(i32),
    Ago(&'static str, i32),
}

enum Ending {
    Plain,
    /// Marks a length of time, as in "for three days".
    Lasting,
    Bound(&'static str),
    Unclear,
}

/// Whether the next word, or the unit after a bare numeral, is Korean.
pub(super) fn written(words: &[&str]) -> bool {
    let hangul = |w: &str| w.contains(|c: char| ('가'..='힣').contains(&c));
    match words {
        [n, unit, ..] if n.bytes().all(|b| b.is_ascii_digit()) => hangul(unit) && n.len() < 4,
        [word, ..] => hangul(word),
        [] => false,
    }
}

fn weekday(text: &str) -> Option<(i64, &str)> {
    let mut chars = text.chars();
    let day = "월화수목금토일"
        .chars()
        .position(|c| Some(c) == chars.clone().next())?;
    chars.next();
    Some((
        i64::try_from(day).ok()?,
        chars.as_str().strip_prefix("요일")?,
    ))
}

fn native(text: &str) -> Option<(i32, &str)> {
    const ONES: &[(&str, i32)] = &[
        ("한", 1),
        ("두", 2),
        ("세", 3),
        ("석", 3),
        ("네", 4),
        ("넉", 4),
        ("다섯", 5),
        ("여섯", 6),
        ("일곱", 7),
        ("여덟", 8),
        ("아홉", 9),
    ];
    let one = |text| prefixed(text, ONES);
    if let Some(rest) = text.strip_prefix("스무") {
        return Some((20, rest));
    }
    match text.strip_prefix("열") {
        Some(rest) => Some(one(rest).map_or((10, rest), |(n, rest)| (10 + n, rest))),
        None => one(text),
    }
}

fn prefixed<'a, T: Copy>(text: &'a str, table: &[(&str, T)]) -> Option<(T, &'a str)> {
    table
        .iter()
        .find_map(|(word, value)| Some((*value, text.strip_prefix(word)?)))
}

/// A counted length of time and the text after it.
fn duration(text: &str) -> Option<(&'static str, i32, &str)> {
    const DAYS: &[(&str, i32)] = &[
        ("하루", 1),
        ("이틀", 2),
        ("사흘", 3),
        ("나흘", 4),
        ("닷새", 5),
        ("엿새", 6),
        ("이레", 7),
        ("여드레", 8),
        ("아흐레", 9),
        ("열흘", 10),
    ];
    if let Some((n, rest)) = prefixed(text, DAYS) {
        return Some(("day", n, rest));
    }
    // Longer units come first because they share a first syllable.
    if let Some((unit, rest)) = prefixed(text, &[("일주일", "week"), ("일년", "year")]) {
        return Some((unit, 1, rest));
    }
    let end = text.bytes().take_while(u8::is_ascii_digit).count();
    let (n, unit, rest) = if end > 0 {
        let (unit, rest) = prefixed(
            &text[end..],
            &[
                ("일", "day"),
                ("주일", "week"),
                ("주", "week"),
                ("개월", "month"),
                ("달", "month"),
                ("년", "year"),
            ],
        )?;
        (text[..end].parse().ok()?, unit, rest)
    } else {
        // A native number before "일" is an ordinary noun phrase.
        let (n, rest) = native(text)?;
        let (unit, rest) = prefixed(
            rest,
            &[
                ("주일", "week"),
                ("주", "week"),
                ("개월", "month"),
                ("달", "month"),
                ("해", "year"),
            ],
        )?;
        (n, unit, rest)
    };
    // "2020년" is a date rather than a count.
    (n > 0 && !(unit == "year" && n >= 1000)).then_some((unit, n, rest))
}

const NAMED: &[(&str, (&str, i32))] = &[
    ("어제", ("day", -1)),
    ("어저께", ("day", -1)),
    ("그제", ("day", -2)),
    ("그저께", ("day", -2)),
    ("오늘", ("day", 0)),
    ("작년", ("year", -1)),
    ("재작년", ("year", -2)),
    ("올해", ("year", 0)),
];

fn phrase(text: &str) -> Option<(Phrase, &str)> {
    const PERIODS: &[(&str, &str)] = &[("주", "week"), ("달", "month"), ("해", "year")];
    if let Some(((unit, offset), rest)) = prefixed(text, NAMED) {
        return Some((Phrase::Calendar(unit, offset), rest));
    }
    if let Some(rest) = text.strip_prefix("최근") {
        let (unit, n, rest) = duration(rest)?;
        return Some((Phrase::Recent(unit, n), rest));
    }
    if let Some((offset, rest)) = prefixed(
        text,
        &[("지지난", -2), ("지난", -1), ("저번", -1), ("이번", 0)],
    ) {
        if offset == -1
            && let Some((day, rest)) = weekday(rest)
        {
            return Some((Phrase::LastWeekday(day), rest));
        }
        if text.starts_with("지난")
            && let Some((unit, n, after)) = duration(rest)
        {
            let numeral = rest.starts_with(|c: char| c.is_ascii_digit());
            return Some(if unit == "day" && numeral {
                (Phrase::RecentOrDate(n), after)
            } else {
                (Phrase::Recent(unit, n), after)
            });
        }
        let (unit, rest) = prefixed(rest, PERIODS)?;
        if unit == "week"
            && let Some((day, rest)) = weekday(rest)
        {
            return Some((Phrase::WeekdayOf(offset, day), rest));
        }
        return Some((Phrase::Calendar(unit, offset), rest));
    }
    let (unit, n, rest) = duration(text)?;
    Some((Phrase::Ago(unit, n), rest.strip_prefix("전")?))
}

/// The meaning of what follows a phrase. Anything else means that the phrase
/// was part of another word.
fn ending(text: &str) -> Option<Ending> {
    let (lasting, rest) = ["동안", "이내", "사이", "간", "내"]
        .iter()
        .find_map(|s| text.strip_prefix(s))
        .map_or((false, text), |rest| (true, rest));
    Some(match rest {
        "" | "에" | "엔" | "에는" | "에도" | "에만" | "의" | "은" | "는" | "이" | "가" | "을"
        | "를" | "도" | "만" | "와" | "과" | "랑" | "이랑" | "하고" | "보다" | "처럼" => {
            if lasting {
                Ending::Lasting
            } else {
                Ending::Plain
            }
        }
        "부터" | "부터는" | "이래" | "이래로" => Ending::Bound("since"),
        "까지" | "까지는" | "까지의" => Ending::Bound("through"),
        "이후" | "이후로" | "이후에" | "이후의" => Ending::Bound("after"),
        "이전" | "이전에" | "이전의" | "전" | "전에" | "전의" => {
            Ending::Bound("before")
        }
        "나" | "이나" | "인지" | "인가" | "쯤" | "쯤에" | "경" | "경에" | "무렵" | "무렵에"
        | "즈음" | "즈음에" | "정도" | "가량" | "남짓" | "안팎" | "이상" | "이하" => {
            Ending::Unclear
        }
        _ => return None,
    })
}

/// "시험 3일 전" counts back from the exam, not from today. Only accept a
/// preceding word that cannot be such an event.
fn counts_from_today(previous: Option<&str>) -> bool {
    const FREE: &[&str] = &[
        "나",
        "너",
        "저",
        "우리",
        "저희",
        "딱",
        "바로",
        "정확히",
        "벌써",
        "이미",
        "혹시",
        "그럼",
        "그리고",
        "그런데",
        "근데",
        "지금부터",
        "지금으로부터",
        "뭐",
        "누구",
        "왜",
    ];
    // Nouns that end like a word with a particle.
    const NOUNS: &[&str] = &[
        "휴가",
        "평가",
        "참가",
        "허가",
        "증가",
        "추가",
        "사랑",
        "집들이",
        "나들이",
        "놀이",
        "맞이",
        "풀이",
    ];
    previous.is_none_or(|word| {
        FREE.contains(&word) || particle(word) && !NOUNS.iter().any(|noun| word.ends_with(noun))
    })
}

/// Whether a word ends in a particle. Some depend on whether the syllable
/// before them has a final consonant, which "아이" and "가을" get wrong.
fn particle(word: &str) -> bool {
    const AFTER_CONSONANT: &[&str] = &["은", "이", "을"];
    const AFTER_VOWEL: &[&str] = &["는", "가", "를", "와", "랑"];
    const ANYWHERE: &[&str] = &["에", "엔", "에서", "한테", "께"];
    let follows = |particles: &[&str], closed: Option<bool>| {
        particles
            .iter()
            .filter_map(|p| word.strip_suffix(p)?.chars().next_back())
            .any(|c| {
                closed.is_none_or(|closed| {
                    // The final sound of another script is unknown.
                    !('가'..='힣').contains(&c)
                        || (c as u32 - '가' as u32).is_multiple_of(28) != closed
                })
            })
    };
    follows(AFTER_CONSONANT, Some(true))
        || follows(AFTER_VOWEL, Some(false))
        || follows(ANYWHERE, None)
}

/// Whether a length of time goes on, as in "1년 3개월" or "한 달 반".
fn continues(rest: &[&str]) -> bool {
    let Some(first) = rest.first() else {
        return false;
    };
    // "하루 평균" is a daily average.
    if *first == "하루" {
        return false;
    }
    first
        .strip_prefix("반")
        .is_some_and(|tail| ending(tail).is_some())
        || (1..=rest.len().min(3)).any(|used| duration(&rest[..used].concat()).is_some())
}

pub(super) fn read(words: &[&str], i: usize, today: &Date) -> Reading {
    let rest = &words[i..];
    let matched = (1..=rest.len().min(4)).rev().find_map(|used| {
        let text = rest[..used].concat();
        // Punctuation is gone, so "2~3주" must not become 23 weeks.
        if rest[..used].windows(2).any(|pair| {
            pair[0].ends_with(|c: char| c.is_ascii_digit())
                && pair[1].starts_with(|c: char| c.is_ascii_digit())
        }) {
            return None;
        }
        // Joining "그 제" would invent a word.
        if used > 1 && prefixed(&text, NAMED).is_some() {
            return None;
        }
        let (phrase, tail) = phrase(&text)?;
        // A separate word is not a particle of this phrase.
        if tail.len() >= rest[used - 1].len() {
            return None;
        }
        Some((phrase, ending(tail)?, used, tail.is_empty()))
    });
    let Some((phrase, mut ending_found, mut used, bare)) = matched else {
        return Reading::Absent;
    };
    if bare
        && matches!(phrase, Phrase::Recent(..) | Phrase::RecentOrDate(_))
        && continues(&rest[used..])
    {
        return Reading::Unclear;
    }
    if let Some(&next) = rest.get(used) {
        if matches!(
            next,
            "또는"
                | "혹은"
                | "아니면"
                | "말고"
                | "아니라"
                | "아닌"
                | "빼고"
                | "제외하고"
                | "제외한"
        ) {
            return Reading::Unclear;
        }
        // "나" and "이" are common words when they stand alone.
        let marker = !matches!(next, "나" | "이" | "가" | "내" | "간" | "경");
        if matches!(ending_found, Ending::Plain | Ending::Lasting)
            && marker
            && let Some(next @ (Ending::Lasting | Ending::Bound(_) | Ending::Unclear)) =
                ending(next)
        {
            ending_found = next;
            used += 1;
        }
    }
    let previous = i.checked_sub(1).map(|p| words[p]);
    if matches!(
        previous,
        Some("또는" | "혹은" | "아니면" | "약" | "대략" | "거의")
    ) {
        return Reading::Unclear;
    }
    let bound = match ending_found {
        Ending::Unclear => return Reading::Unclear,
        Ending::Bound(bound) => bound,
        Ending::Plain | Ending::Lasting => "",
    };
    let span = match phrase {
        Phrase::Calendar(unit, offset) => today.relative(unit, offset),
        Phrase::LastWeekday(day) => today.last_weekday(day),
        Phrase::WeekdayOf(offset, day) => today.weekday_of(offset, day),
        // "출시 전 최근 3주" ends at the launch.
        Phrase::Recent(..) if matches!(previous, Some("전" | "이전" | "직전")) => None,
        Phrase::Recent(unit, n) if bound.is_empty() => today.recent(unit, n),
        Phrase::RecentOrDate(n) if matches!(ending_found, Ending::Lasting) => {
            today.recent("day", n)
        }
        Phrase::Ago(unit, n) if counts_from_today(previous) => today.relative(unit, -n),
        Phrase::Recent(..) | Phrase::RecentOrDate(_) | Phrase::Ago(..) => None,
    };
    span.map_or(Reading::Unclear, |span| Reading::Date(span, used, bound))
}
