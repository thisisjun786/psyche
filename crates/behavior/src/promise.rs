// SPDX-License-Identifier: AGPL-3.0-only
//! A promise the agent makes in plain words, with a clear time. Fixed rules in
//! English and Korean read it, so that booking never waits for a model. An
//! unclear time or promise books nothing.
use crate::{speech::sentences, wording::restates};
use psys_types::At;
use serde::{Deserialize, Serialize};

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
/// A later promise is a plan. Book it on purpose.
const FARTHEST: u64 = 62 * DAY;
const LONGEST: usize = 240;

/// One promise with its time, in the agent's own words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spoken {
    pub due: At,
    pub text: String,
}

/// The promises in one answer, made at `now`. `offset` is the person's minutes
/// east of UTC. Without it only "in ten minutes" is clear.
pub fn spoken(answer: &str, now: At, offset: Option<i32>) -> Vec<Spoken> {
    timed(answer, now, offset, |low| english(low) || korean(low))
}

/// Other statements with one clear time. Whether they promise anything is for a
/// judge: "5분 뒤에 다시 볼게요" does, and "the train leaves at 3pm" does not.
pub(crate) fn unclear(answer: &str, now: At, offset: Option<i32>) -> Vec<Spoken> {
    timed(answer, now, offset, |low| !(english(low) || korean(low)))
}

/// What keeping a promise takes once it is due.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// "I'll remind you at 3": its words are delivered as they are.
    #[default]
    Reminder,
    /// "I'll check the build at 3": the agent has to do it first.
    Action,
}

impl Kind {
    pub(crate) fn reminds(&self) -> bool {
        *self == Self::Reminder
    }
}

/// Which kind `promise` is. `asked` is the person's message before it: after
/// "check the build in a minute", "I'll let you know in a minute" means the
/// result. If neither names any work, it only reminds.
pub fn kind(promise: &str, asked: &str) -> Kind {
    let low = |text: &str| text.to_lowercase().replace('\u{2019}', "'");
    let promise = low(promise);
    let own = works(&promise);
    let action = own.unwrap_or_else(|| {
        asked
            .lines()
            .filter(|line| !line.trim_start().starts_with('>'))
            .flat_map(|line| sentences(&joined(line)))
            .map(|(sentence, _)| low(&sentence.replace(JOINED, ".")))
            // Work asked for now is done already. Only work with a time waits.
            .filter(|said| !relative(said).is_empty() || !clock(said).is_empty())
            .any(|said| works(&said) == Some(true))
    });
    if action { Kind::Action } else { Kind::Reminder }
}

/// Whether the words name work of the agent, `Some(false)` if they only remind
/// the person, and `None` if they do not say.
fn works(low: &str) -> Option<bool> {
    let korean = low.contains(|c: char| ('가'..='힣').contains(&c));
    if korean {
        works_korean(low)
    } else {
        works_english(low)
    }
}

/// The first word that decides: "check the build and ping you" is work, and
/// "remind you to check the build" is not.
fn works_english(low: &str) -> Option<bool> {
    const WORK: [&str; 37] = [
        "check",
        "recheck",
        "look",
        "verify",
        "review",
        "inspect",
        "test",
        "run",
        "rerun",
        "build",
        "rebuild",
        "deploy",
        "investigate",
        "analyze",
        "analyse",
        "monitor",
        "compare",
        "measure",
        "summarize",
        "summarise",
        "fetch",
        "search",
        "find",
        "read",
        "see",
        "query",
        "update",
        "prepare",
        "write",
        "draft",
        "generate",
        "create",
        "fix",
        "finish",
        "confirm",
        "report",
        "follow",
    ];
    const REMIND: [&str; 10] = [
        "remind", "reminder", "nudge", "wake", "ping", "ask", "hello", "hi", "greet", "notify",
    ];
    /// What the agent can only tell after it has looked.
    const FINDINGS: [&str; 17] = [
        "whether", "how", "what", "which", "result", "results", "outcome", "status", "update",
        "summary", "report", "findings", "progress", "numbers", "news", "list", "draft",
    ];
    const TELL: [&str; 9] = [
        "tell", "know", "send", "give", "share", "post", "message", "text", "write",
    ];
    // What stands before a word that is a verb here. "The check" and "to check"
    // after "you" are not the agent's work.
    const LEADS: [&str; 20] = [
        "i", "i'll", "will", "then", "also", "and", "me", "please", "again", "now", "back", "go",
        "just", "you", "can", "could", "quickly", "going", "first", "once",
    ];
    let words: Vec<&str> = low
        .split(|c: char| c.is_whitespace() || ",;:()!?".contains(c))
        .map(|word| word.trim_matches(|c: char| ".\"".contains(c)))
        .filter(|word| !word.is_empty())
        .collect();
    let mut told = false;
    for (at, word) in words.iter().enumerate() {
        let before = at.checked_sub(1).map(|at| words[at]);
        let next = words.get(at + 1).copied();
        // "I'll check in" and "check back with you" only make contact. "I'll check
        // in 10 minutes" says when.
        let object = words.get(at + 2).is_some_and(|word| {
            [
                "on", "a", "an", "half", "about", "one", "two", "three", "five", "ten",
            ]
            .contains(word)
                || word.starts_with(|c: char| c.is_ascii_digit())
        });
        let contact = *word == "check"
            && (next == Some("in") && !object
                || next == Some("back") && words.get(at + 2) == Some(&"with"));
        let going = before == Some("to") && at > 1 && words[at - 2] == "going";
        // "Tell you to check", "let you know to check".
        let leads = before.is_none_or(|before| LEADS.contains(&before)) || going;
        if REMIND.contains(word) && leads {
            return Some(false);
        }
        // "Once I've checked it", "after checking it".
        let done = before.is_some_and(|before| {
            match before {
                "i've" | "have" | "i" => word.strip_suffix("ed"),
                "after" | "i'm" | "by" => word.strip_suffix("ing"),
                _ => None,
            }
            .is_some_and(|stem| WORK.contains(&stem))
        });
        if done {
            return Some(true);
        }
        if WORK.contains(word) && leads && !contact {
            // "Write you", "text you" and "update you" are ways to tell.
            if next != Some("you") || *word == "update" {
                return Some(true);
            }
        }
        if told && FINDINGS.contains(word) {
            return Some(true);
        }
        if told && ["to", "reminder"].contains(word) {
            return Some(false);
        }
        told |= TELL.contains(word) && leads;
    }
    None
}

/// "확인해서 알려드릴게요" is work. "확인하시라고 알려드릴게요" tells the person to.
fn works_korean(low: &str) -> Option<bool> {
    /// Nouns that become work with 하다 or 드리다.
    const WORK: [&str; 29] = [
        "확인",
        "점검",
        "검토",
        "조사",
        "검사",
        "분석",
        "실행",
        "파악",
        "측정",
        "테스트",
        "빌드",
        "정리",
        "작성",
        "비교",
        "체크",
        "검색",
        "업데이트",
        "보고",
        "공유",
        "요약",
        "배포",
        "수정",
        "처리",
        "진행",
        "준비",
        "모니터링",
        "조회",
        "계산",
        "재시도",
    ];
    /// What follows such a noun if the agent does it.
    const OURS: [&str; 15] = [
        "해",
        "하고",
        "하겠",
        "할게",
        "한뒤",
        "한후",
        "한다음",
        "한결과",
        "후",
        "뒤",
        "드리",
        "드릴",
        "하여",
        "을해",
        "를해",
    ];
    /// What makes it the person's after all: "확인해달라고", "확인해야 한다고".
    const THEIRS: [&str; 7] = [
        "해달라고",
        "해야",
        "해주시",
        "해주세",
        "해주라",
        "해라",
        "해요",
    ];
    /// Verbs that take the words of trying.
    const VERBS: [&str; 15] = [
        "살펴보고",
        "살펴봐",
        "살펴볼",
        "살펴보겠",
        "찾아보고",
        "찾아봐",
        "찾아볼",
        "찾아서",
        "알아보고",
        "알아봐",
        "알아볼",
        "들여다보",
        "들여다볼",
        "돌려보고",
        "만들어",
    ];
    const LOOKS: [&str; 6] = [
        "다시볼게",
        "다시보겠",
        "다시봐",
        "가서볼",
        "돌려볼",
        "돌려서",
    ];
    const REMIND: [&str; 14] = [
        "리마인드",
        "챙겨",
        "깨워",
        "깨우",
        "잊지",
        "라고",
        "도록",
        "물어",
        "인사",
        "알림",
        "자고",
        "시간이라",
        "시간임을",
        "때가됐",
    ];
    let packed: String = low.split_whitespace().collect();
    let first = |found: Vec<usize>| found.into_iter().min();
    let nouns = WORK.iter().flat_map(|noun| {
        packed.match_indices(noun).filter_map(|(at, _)| {
            let rest = packed[at + noun.len()..].trim_start_matches(['을', '를']);
            // In "확인해보고" and "살펴보고" it is only an ending.
            let ending =
                *noun == "보고" && packed[..at].ends_with(['해', '펴', '아', '려', '어', '다']);
            (!ending
                && OURS.iter().any(|ours| rest.starts_with(ours))
                && !THEIRS.iter().any(|theirs| rest.starts_with(theirs)))
            .then_some(at)
        })
    });
    let verbs = VERBS.iter().chain(&LOOKS).filter_map(|verb| {
        let at = packed.find(verb)?;
        // "살펴보시라고" has another ending, and "찾아보라고" as well.
        let rest = &packed[at + verb.len()..];
        (!rest.starts_with("라고") && !rest.starts_with("달라")).then_some(at)
    });
    let work = first(nouns.chain(verbs).collect());
    let remind = first(REMIND.iter().filter_map(|word| packed.find(word)).collect());
    match (work, remind) {
        (Some(work), Some(remind)) => Some(work < remind),
        (Some(_), None) => Some(true),
        (None, Some(_)) => Some(false),
        // "결과를 알려드릴게요": nobody knows it before.
        (None, None) => packed.contains("결과").then_some(true),
    }
}

fn timed(answer: &str, now: At, offset: Option<i32>, wanted: impl Fn(&str) -> bool) -> Vec<Spoken> {
    let mut found: Vec<Spoken> = vec![];
    let mut code = false;
    for line in answer.lines() {
        let line = line.trim();
        if line.starts_with("```") {
            code = !code;
            continue;
        }
        // Code, quotations, headings and tables promise nothing.
        if code || line.starts_with(['>', '#', '|']) {
            continue;
        }
        for (sentence, asks) in sentences(&joined(line)) {
            let sentence = sentence.replace(JOINED, ".");
            let low = sentence.to_lowercase().replace('\u{2019}', "'");
            if asks
                || sentence.chars().count() > LONGEST
                || low.contains(['"', '\u{201c}', '\u{300c}', '`'])
                || !wanted(&low)
            {
                continue;
            }
            let Some(due) = due(promised(&low), now, offset) else {
                continue;
            };
            let text = sentence.trim().to_owned();
            if found
                .iter()
                .all(|old| old.due != due || !restates(&old.text, &text, true))
            {
                found.push(Spoken { due, text });
            }
        }
    }
    found
}

/// Stands for a dot that ends no sentence while a line is split.
const JOINED: char = '\u{2024}';

/// The line with the dots of "3 p.m. tomorrow" and "Dr. Kim" marked, so that
/// neither loses what follows it.
fn joined(line: &str) -> String {
    const TITLES: [&str; 6] = ["mr.", "mrs.", "ms.", "dr.", "prof.", "vs."];
    const GOES_ON: [&str; 13] = [
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
        "today",
        "tomorrow",
        "eastern",
        "pacific",
        "central",
        "mountain",
    ];
    let words: Vec<&str> = line.split(' ').collect();
    let mut out: Vec<String> = vec![];
    for (at, word) in words.iter().enumerate() {
        let low = word.to_lowercase();
        let half = low.trim_start_matches(|c: char| c.is_ascii_digit() || c == ':');
        let next: Vec<&str> = words[at + 1..].iter().take(3).copied().collect();
        let goes_on = TITLES.contains(&low.as_str())
            || ["a.m.", "p.m."].contains(&half)
                && next.first().is_some_and(|first| {
                    let bare = first.trim_matches(|c: char| !c.is_alphanumeric());
                    // A name of a zone, as in "KST", "Asia/Seoul" or "Seoul time".
                    !first.starts_with(char::is_uppercase)
                        || GOES_ON.contains(&bare.to_lowercase().as_str())
                        || (bare.len() > 1 && !bare.contains(char::is_lowercase))
                        || bare.contains('/')
                        || next[1..].iter().any(|w| w.starts_with("time"))
                });
        match word.strip_suffix('.').filter(|_| goes_on) {
            Some(rest) => out.push(format!("{rest}{JOINED}")),
            None => out.push((*word).to_owned()),
        }
    }
    out.join(" ")
}

/// The sentence up to the end of its promise. In "I'll give you the summary:
/// the backup runs at 3pm" the time belongs to something else.
fn promised(low: &str) -> &str {
    let mut ends = low.match_indices(": ").map(|(at, _)| &low[..at]);
    ends.find(|part| english(part)).unwrap_or(low)
}

/// Whether the person calls off what was promised, and whether they name it.
/// "Cancel that" alone means whatever the agent has just said. Other wordings
/// are for the judge in [`crate::contacts::Room::after_turn`].
pub fn cancels(words: &str) -> Option<bool> {
    const BARE: [&str; 8] = [
        "cancel that",
        "cancel it",
        "never mind",
        "nevermind",
        "취소",
        "취소해",
        "취소해줘",
        "취소해주세요",
    ];
    const NAMED: [&str; 12] = [
        "cancel the reminder",
        "cancel that reminder",
        "never mind the reminder",
        "forget the reminder",
        "you don't need to remind me",
        "no need to remind me",
        "don't remind me",
        "no reminder needed",
        "cancel the promise",
        "cancel your promise",
        "you don't have to remind me",
        "no need to check back",
    ];
    const KOREAN: [&str; 9] = [
        "약속취소",
        "알림취소",
        "예약취소",
        "안알려줘도돼",
        "안알려줘도돼요",
        "알려주지않아도돼",
        "알려주지마",
        "안챙겨줘도돼",
        "다시안알려줘도돼",
    ];
    let own: Vec<_> = words
        .lines()
        .filter(|line| !line.trim_start().starts_with('>'))
        .collect();
    let own = own.join("\n").to_lowercase().replace('\u{2019}', "'");
    let all = sentences(&own);
    if all.len() > 3 {
        return None;
    }
    all.iter().filter(|(_, asks)| !asks).find_map(|(said, _)| {
        let plain = said.trim_start_matches("please ");
        let plain = plain.trim_end_matches(" please").trim();
        let packed: String = said
            .split(|c: char| c.is_whitespace() || c == ',')
            .collect();
        // "그냥" before "그", which it starts with.
        let mut packed = packed.as_str();
        while let Some(rest) = ["아니", "아까", "그냥", "그", "아", "됐어"]
            .iter()
            .find_map(|lead| packed.strip_prefix(lead))
        {
            packed = rest;
        }
        let korean = KOREAN.iter().any(|mark| {
            packed.strip_prefix(mark).is_some_and(|rest| {
                ["", "해", "해줘", "해주세요", "할게", "부탁해"].contains(&rest)
            })
        });
        if NAMED.contains(&plain) || korean {
            Some(true)
        } else {
            (BARE.contains(&plain) || BARE.contains(&packed)).then_some(false)
        }
    })
}

/// "I'll remind you", "I will report back", but not "I'll keep this short" or
/// what somebody else will do.
fn english(low: &str) -> bool {
    const LEADS: [&str; 5] = [
        "i'll ",
        "i will ",
        "i'm going to ",
        "i am going to ",
        "let me ",
    ];
    const ACTS: [&str; 26] = [
        "remind you",
        "report",
        "check back",
        "check in",
        "get back to you",
        "let you know",
        "tell you",
        "ping you",
        "message you",
        "text you",
        "write you",
        "write to you",
        "send you",
        "update you",
        "wake you",
        "follow up",
        "ask you",
        "ask again",
        "give you",
        "come back",
        "share the",
        "send the",
        "post the",
        "notify you",
        "nudge you",
        "say hello",
    ];
    // A condition leaves open whether it ever comes.
    if [" if ", " unless ", " might ", " maybe ", " try to "]
        .iter()
        .any(|w| format!(" {low} ").contains(w))
    {
        return false;
    }
    LEADS.iter().any(|lead| {
        low.match_indices(lead).any(|(at, _)| {
            let starts = at == 0 || low[..at].ends_with([' ', ',', '(']);
            let rest = low[at + lead.len()..].trim_start_matches("then ");
            let rest = rest.trim_start_matches("also ");
            let near: String = rest.chars().take(40).collect();
            let act = ACTS.iter().find_map(|act| {
                let at = near.find(act)?;
                // "I'll check in the changes" is work with a repository.
                let next = near[at + act.len()..].split_whitespace().next();
                let calls = [
                    "with",
                    "again",
                    "in",
                    "at",
                    "on",
                    "about",
                    "then",
                    "and",
                    "before",
                    "after",
                    "once",
                    "tomorrow",
                    "tonight",
                    "later",
                    "monday",
                    "tuesday",
                    "wednesday",
                    "thursday",
                    "friday",
                    "saturday",
                    "sunday",
                ];
                let into = near[at + act.len()..].trim_start().starts_with("in the ");
                let ours = next.is_none_or(|next| calls.contains(&next));
                // "Let me tell you what failed at 3pm" does it at once.
                let now = *lead == "let me "
                    && ["tell you", "give you", "ask you", "share the"].contains(act);
                (!now && (*act != "check in" || (ours && !into))).then_some(at)
            });
            starts && act.is_some_and(|at| !refuses(&near[..at]))
        })
    })
}

/// Whether the words right before an act take it back, as in "no longer" or
/// "be unable to". What an earlier part of the sentence stops is another matter.
fn refuses(before: &str) -> bool {
    const WORDS: [&str; 18] = [
        "rather", "without", "not", "no", "never", "nor", "neither", "cannot", "can't", "won't",
        "don't", "unable", "stop", "cancel", "skip", "avoid", "refrain", "drop",
    ];
    let clause = before.rsplit([',', ';']).next().unwrap_or(before);
    let clause = clause.rsplit(" and ").next().unwrap_or(clause);
    clause.split_whitespace().any(|word| WORDS.contains(&word))
}

/// "알려줄게", "보고드리겠습니다".
fn korean(low: &str) -> bool {
    const ACTS: [&str; 18] = [
        "알려",
        "보고",
        "챙겨",
        "깨워",
        "물어",
        "연락",
        "말해",
        "말씀",
        "보내",
        "확인",
        "공유",
        "정리",
        "메시지",
        "리마인드",
        "알림",
        "인사",
        "전해",
        "전달",
    ];
    const ENDS: [&str; 14] = [
        "줄게",
        "줄게요",
        "드릴게요",
        "드리겠습니다",
        "주겠습니다",
        "할게",
        "할게요",
        "하겠습니다",
        "볼게",
        "볼게요",
        "보겠습니다",
        "올릴게요",
        "보낼게",
        "보낼게요",
    ];
    // "비가 오면" leaves open whether it ever comes.
    if low
        .split_whitespace()
        .any(|w| w.ends_with('면') && !["화면", "장면", "측면"].iter().any(|t| w.ends_with(t)))
    {
        return false;
    }
    // "안 알려줄게요" promises the opposite.
    if low.split_whitespace().any(|w| {
        ["안", "못"].iter().any(|not| {
            w.strip_prefix(not)
                .is_some_and(|rest| rest.is_empty() || ACTS.iter().any(|a| rest.starts_with(a)))
        })
    }) {
        return false;
    }
    let packed: String = low.split_whitespace().collect();
    let packed = packed.trim_end_matches(|c: char| "~.!ㅎㅋ^)".contains(c));
    // "알림을 취소할게요" ends one.
    const STOPS: [&str; 7] = ["취소", "중단", "중지", "해제", "삭제", "생략", "그만"];
    ENDS.iter().any(|end| {
        packed.strip_suffix(end).is_some_and(|rest| {
            let bare = rest.trim_end_matches("해");
            if STOPS.iter().any(|stop| bare.ends_with(stop)) {
                return false;
            }
            let near: Vec<char> = rest.chars().rev().take(8).collect();
            let near: String = near.into_iter().rev().chain(end.chars()).collect();
            ACTS.iter().any(|act| near.contains(act))
        })
    })
}

/// The one time in this sentence. Two different ones are not clear.
fn due(low: &str, now: At, offset: Option<i32>) -> Option<At> {
    let mut all = relative(low);
    let near = all.pop().filter(|_| all.is_empty());
    if let Some(ms) = near {
        let at = now.0.checked_add(ms)?;
        return (clock(low).is_empty() && (MINUTE..=FARTHEST).contains(&ms)).then_some(At(at));
    }
    if !all.is_empty() {
        return None;
    }
    let at = absolute(low, now, offset)?;
    (at.0 > now.0 && at.0 - now.0 <= FARTHEST).then_some(at)
}

fn unit(word: &str) -> Option<u64> {
    match word.trim_end_matches('s') {
        "minute" | "min" => Some(MINUTE),
        "hour" | "hr" => Some(HOUR),
        "day" => Some(DAY),
        "week" => Some(7 * DAY),
        _ => None,
    }
}

/// How long "30 minutes" or "an hour and a half" is, at the start of `words`.
pub(crate) fn length(words: &[&str]) -> Option<u64> {
    span(words, unit)
}

/// "in 20 minutes" and "20분 뒤에".
fn relative(low: &str) -> Vec<u64> {
    let mut found = vec![];
    let words: Vec<&str> = low
        .split(|c: char| c.is_whitespace() || ",()".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    for (at, word) in words.iter().enumerate() {
        if *word != "in" {
            continue;
        }
        let mut rest = &words[at + 1..];
        if let [
            "about" | "around" | "roughly" | "exactly" | "another",
            more @ ..,
        ] = rest
        {
            rest = more;
        }
        let ms = match rest {
            ["half", "an", "hour", ..] => Some(HOUR / 2),
            _ => span(rest, unit),
        };
        found.extend(ms);
    }
    // Spaces are optional in "20 분 뒤".
    let packed: Vec<char> = low.chars().filter(|c| !c.is_whitespace()).collect();
    let text: String = packed.iter().collect();
    for (at, _) in text.match_indices(['뒤', '후']) {
        let before = &text[..at];
        let half = before.ends_with("시간반");
        let before = before.strip_suffix('반').unwrap_or(before);
        // "2시간 30분" is read from its end, one larger unit at a time.
        let (mut left, mut all, mut last) = (before, Some(0_u64), 0);
        while let Some((rest, count, unit)) = counted(left).filter(|(.., unit)| *unit > last) {
            all = unit
                .checked_mul(count)
                .zip(all)
                .and_then(|(a, b)| a.checked_add(b));
            (left, last) = (rest, unit);
        }
        // "몇 시간 30분" has no clear length.
        if last > 0 && !left.ends_with("시간") {
            let half = if half { HOUR / 2 } else { 0 };
            found.extend(all.and_then(|all| all.checked_add(half)));
        }
    }
    found
}

/// The last "20분" or "두시간" in `text`: what stands before it, its count and
/// its unit.
pub(crate) fn counted(text: &str) -> Option<(&str, u64, u64)> {
    const UNITS: [(&str, u64); 5] = [
        ("분", MINUTE),
        ("시간", HOUR),
        ("일", DAY),
        ("주일", 7 * DAY),
        ("주", 7 * DAY),
    ];
    const WORDS: [(&str, u64); 5] = [("한", 1), ("두", 2), ("세", 3), ("네", 4), ("일", 1)];
    UNITS.iter().find_map(|(name, unit)| {
        let rest = text.strip_suffix(name)?;
        let before = rest.trim_end_matches(|c: char| c.is_ascii_digit());
        if let Ok(count) = rest[before.len()..].parse() {
            return Some((before, count, *unit));
        }
        let words = WORDS.iter().filter(|_| !["일", "분"].contains(name));
        let mut words = words.filter_map(|(word, n)| Some((rest.strip_suffix(word)?, *n, *unit)));
        words.next()
    })
}

/// "1 hour", "1 hour and 30 minutes", "an hour and a half". Two alternatives
/// are no clear time.
fn span(words: &[&str], unit: impl Fn(&str) -> Option<u64>) -> Option<u64> {
    let part = |words: &[&str]| {
        let [count, name, ..] = words else {
            return None;
        };
        let unit = unit(name)?;
        Some((count_of(count)?.checked_mul(unit)?, unit))
    };
    let (mut all, mut last) = part(words)?;
    let mut rest = &words[2..];
    loop {
        if let ["and", "a", "half", ..] = rest {
            return all.checked_add(last / 2);
        }
        if let ["or", more @ ..] = rest
            && more.first().is_some_and(|word| count_of(word).is_some())
        {
            return None;
        }
        let more = rest.strip_prefix(&["and"]).unwrap_or(rest);
        let Some((ms, unit)) = part(more).filter(|(_, unit)| *unit < last) else {
            return Some(all);
        };
        (all, last) = (all.checked_add(ms)?, unit);
        rest = &more[2..];
    }
}

fn count_of(word: &str) -> Option<u64> {
    const WORDS: [(&str, u64); 14] = [
        ("a", 1),
        ("an", 1),
        ("one", 1),
        ("two", 2),
        ("three", 3),
        ("four", 4),
        ("five", 5),
        ("six", 6),
        ("ten", 10),
        ("fifteen", 15),
        ("twenty", 20),
        ("thirty", 30),
        ("forty", 40),
        ("sixty", 60),
    ];
    let named = WORDS.iter().find(|(name, _)| *name == word);
    word.parse().ok().or(named.map(|(_, n)| *n))
}

/// "at 3pm", "tomorrow at 09:30", "내일 오전 9시", "15시 30분에".
fn absolute(low: &str, now: At, offset: Option<i32>) -> Option<At> {
    let named = zone(low)?;
    let person = offset.map(i64::from);
    let day = |offset: i64| (now.0 as i64 + offset * MINUTE as i64).div_euclid(DAY as i64);
    let offset = named.or(person)?;
    let today = day(offset);
    let named = days(low, today)?;
    let days = named.map(|(day, _)| day);
    // "Tomorrow" is clear only where both clocks show the same day.
    if days.is_some() && person.map(day) != Some(today) {
        return None;
    }
    let offset = offset * MINUTE as i64;
    let local = now.0 as i64 + offset;
    let midnight = today * DAY as i64;
    let mut clocks = clock(low);
    let first = clocks.pop()?;
    if !clocks.is_empty() {
        return None;
    }
    let (minute, sure) = first;
    let at = |day: i64, minute: i64| midnight + day * DAY as i64 + minute * MINUTE as i64;
    // Which midnight "midnight tomorrow" means is open.
    if minute == 24 * 60 && days.is_some_and(|day| day > 0) {
        return None;
    }
    let weekly = named.is_some_and(|(_, weekly)| weekly);
    let mut due = at(days.unwrap_or(0), minute);
    if !sure && minute <= 12 * 60 {
        // "at 3" can only mean the next one. Another day leaves it open.
        if days.is_some_and(|day| day > 0) {
            return None;
        }
        let afternoon = at(0, minute % (12 * 60) + 12 * 60);
        due = [at(0, minute), afternoon]
            .into_iter()
            .find(|at| *at > local)?;
    }
    if due <= local {
        // "at 9am", said at noon without a day, is tomorrow's. On a Tuesday at
        // noon, "Tuesday at 9am" is next week's.
        due += match days {
            None => DAY as i64,
            Some(_) if weekly => 7 * DAY as i64,
            Some(_) => return None,
        };
    }
    u64::try_from(due - offset).ok().map(At)
}

/// The minutes ahead of UTC that a sentence names beside its time, `Some(None)`
/// if it names no zone, `None` if the zone has no fixed offset here.
fn zone(low: &str) -> Option<Option<i64>> {
    const FIXED: [(&str, i64); 6] = [
        ("utc", 0),
        ("gmt", 0),
        ("kst", 540),
        ("jst", 540),
        ("한국시간", 540),
        ("서울시간", 540),
    ];
    // Summer time or several countries share these.
    const OTHER: [&str; 24] = [
        "est", "edt", "cst", "cdt", "mst", "mdt", "pst", "pdt", "akst", "akdt", "hst", "cet",
        "cest", "bst", "ist", "eet", "eest", "wet", "west", "msk", "aest", "aedt", "sgt", "hkt",
    ];
    const SHORT: [&str; 4] = ["et", "ct", "mt", "pt"];
    const REGIONS: [&str; 7] = [
        "asia/",
        "america/",
        "europe/",
        "africa/",
        "australia/",
        "pacific/",
        "etc/",
    ];
    const PLACES: [&str; 24] = [
        "미국",
        "뉴욕",
        "동부",
        "서부",
        "태평양",
        "캘리포니아",
        "캐나다",
        "하와이",
        "일본",
        "도쿄",
        "중국",
        "베이징",
        "홍콩",
        "대만",
        "싱가포르",
        "베트남",
        "태국",
        "인도",
        "호주",
        "시드니",
        "영국",
        "런던",
        "유럽",
        "독일",
    ];
    let digit = |c: char| c.is_ascii_digit();
    let words: Vec<&str> = low
        .split(|c: char| c.is_whitespace() || ",()!?".contains(c))
        .map(|word| word.trim_end_matches('.'))
        .filter(|word| !word.is_empty())
        .collect();
    let packed: String = low.split_whitespace().collect();
    if PLACES
        .iter()
        .any(|place| packed.contains(&format!("{place}시간")))
        || packed.contains("표준시")
        || packed.contains("현지시")
    {
        return None;
    }
    let mut found: Vec<i64> = vec![];
    for (name, minutes) in &FIXED[4..] {
        found.extend(packed.contains(name).then_some(*minutes));
    }
    // "9am", "15:00", or the "pm" of "3 pm".
    let clock = |word: &str| word.starts_with(digit) || ["am", "pm", "a.m", "p.m"].contains(&word);
    for (at, word) in words.iter().enumerate() {
        let after_clock = at > 0 && clock(words[at - 1]);
        // "15:00Z", "15:00UTC" and "15:00+09:00" have the zone attached.
        let bare = word.trim_start_matches(|c: char| digit(c) || c == ':');
        let attached = bare.len() < word.len() && word.contains(':');
        let bare = if attached { bare } else { word };
        if attached && bare == "z" {
            found.push(0);
            continue;
        }
        if (attached && bare.starts_with(['+', '-']) && bare[1..].starts_with(digit))
            || OTHER.contains(&bare)
            || (after_clock && SHORT.contains(&bare))
            || REGIONS.iter().any(|region| bare.starts_with(region))
        {
            return None;
        }
        // "3pm Seoul time" and "3pm Eastern", but "3pm your time".
        let joins = ["to", "on", "with", "for", "in", "and", "about", "so", "or"].contains(word);
        if after_clock && !joins {
            let near = &words[at..words.len().min(at + 3)];
            let place = near
                .iter()
                .position(|word| *word == "time")
                .filter(|at| *at > 0);
            if ["eastern", "pacific", "central", "mountain"].contains(word)
                || place.is_some_and(|at| !["your", "local", "our"].contains(&near[at - 1]))
            {
                return None;
            }
        }
        for (name, minutes) in &FIXED[..4] {
            let Some(rest) = bare.strip_prefix(name) else {
                continue;
            };
            // "UTC+9", "UTC +09:00", "UTC로".
            let shift = if rest.is_empty() {
                words
                    .get(at + 1)
                    .filter(|next| next.starts_with(['+', '-']))
                    .copied()
                    .unwrap_or("")
            } else {
                rest
            };
            if shift.is_empty() || !shift.is_ascii() {
                found.push(*minutes);
            } else if *minutes == 0 {
                found.push(shifted(shift)?);
            } else {
                return None;
            }
        }
    }
    found.dedup();
    match found.as_slice() {
        [] => Some(None),
        [one] => Some(Some(*one)),
        _ => None,
    }
}

/// "+9", "-3:30" or "+09:00" in minutes.
fn shifted(text: &str) -> Option<i64> {
    let (sign, rest) = match text.split_at_checked(1)? {
        ("+", rest) => (1, rest),
        ("-", rest) => (-1, rest),
        _ => return None,
    };
    let (hours, minutes) = rest.split_once(':').unwrap_or((rest, "0"));
    let (hours, minutes) = (hours.parse::<u8>().ok()?, minutes.parse::<u8>().ok()?);
    (hours <= 14 && minutes < 60).then(|| sign * (i64::from(hours) * 60 + i64::from(minutes)))
}

/// A calendar date, a feast or a repetition. None of them is read here, and
/// without it the time would fall on the wrong day.
fn dated(low: &str) -> bool {
    const MONTHS: [&str; 21] = [
        "january",
        "february",
        "april",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
        "jan",
        "feb",
        "apr",
        "jun",
        "jul",
        "aug",
        "sep",
        "sept",
        "oct",
        "nov",
        "dec",
    ];
    const PHRASES: [&str; 54] = [
        "day after",
        "days after",
        "week after",
        "next week",
        "next month",
        "next year",
        "from now",
        "from today",
        "from tomorrow",
        "from monday",
        "from friday",
        "this week",
        "this month",
        "weekend",
        "every ",
        "on christmas",
        "on new year",
        "다음 주",
        "다음주",
        "다음 달",
        "다음달",
        "다음 날",
        "다음날",
        "글피",
        "주말",
        "매일",
        "매주",
        "매달",
        "크리스마스에",
        "each day",
        "each week",
        "each morning",
        "each evening",
        "daily at",
        "weekly on",
        "weekdays",
        "mondays",
        "tuesdays",
        "wednesdays",
        "thursdays",
        "fridays",
        "saturdays",
        "sundays",
        "few days",
        "few weeks",
        "couple of",
        "days later",
        "day later",
        "week later",
        "weeks later",
        "following day",
        "in a month",
        " months",
        "평일",
    ];
    if PHRASES.iter().any(|phrase| low.contains(phrase)) {
        return true;
    }
    let words = low.split(|c: char| c.is_whitespace() || ",()!?".contains(c));
    let words: Vec<_> = words
        .map(|word| word.trim_end_matches('.'))
        .filter(|word| !word.is_empty())
        .collect();
    let number =
        |word: Option<&&str>| word.is_some_and(|w| w.starts_with(|c: char| c.is_ascii_digit()));
    let named = words.iter().enumerate().any(|(at, word)| {
        let digits = word.trim_start_matches(|c: char| c.is_ascii_digit());
        let counted = digits.len() < word.len();
        MONTHS.contains(word)
            // "May" and "march" are also ordinary words.
            || (["may", "march", "mar"].contains(word)
                && (number(words.get(at + 1)) || at > 0 && number(words.get(at - 1))))
            // "5th", "1/5", "2027-01-05".
            || (counted
                && (["st", "nd", "rd", "th"].contains(&digits)
                    || digits.strip_prefix(['/', '-']).is_some_and(|rest| {
                        rest.starts_with(|c: char| c.is_ascii_digit())
                    })))
    });
    let figure = |word: &str| word.starts_with(|c: char| c.is_ascii_digit());
    let ranged = words
        .windows(2)
        .any(|pair| ["from", "between"].contains(&pair[0]) && figure(pair[1]))
        // "Ten minutes before 3pm" and "a quarter to 4".
        || words.windows(3).any(|near| {
            [
                "minute", "minutes", "min", "hour", "hours", "day", "days", "quarter", "half",
            ]
            .contains(&near[0])
                && (near[1] == "before"
                    || ["to", "till", "past", "after"].contains(&near[1]) && figure(near[2]))
        });
    // "1월 5일", with or without spaces.
    let packed: Vec<char> = low.chars().filter(|c| !c.is_whitespace()).collect();
    let text: String = packed.iter().collect();
    let korean = ["마다", "매시간", "매월", "매년"]
        .iter()
        .any(|word| text.contains(word))
        // "30분 전에" and "이틀 뒤" count from something else.
        || ["분전", "시간전", "일전"].iter().any(|word| {
            text.match_indices(word)
                .any(|(at, _)| text[..at].ends_with(|c: char| c.is_ascii_digit() || "한두세네".contains(c)))
        })
        || ["하루", "이틀", "사흘", "나흘", "열흘", "보름", "며칠", "일주일", "한달"]
            .iter()
            .any(|word| ["뒤", "후", "있다가"].iter().any(|end| text.contains(&format!("{word}{end}"))));
    named
        || ranged
        || korean
        || packed
            .windows(2)
            .any(|pair| pair[0].is_ascii_digit() && ['월', '일'].contains(&pair[1]))
}

/// How many days ahead and whether a weekday says so, `Some(None)` if no day is
/// named, `None` if unclear.
fn days(low: &str, today: i64) -> Option<Option<(i64, bool)>> {
    const NAMES: [(&str, i64); 8] = [
        ("tomorrow", 1),
        ("tonight", 0),
        ("today", 0),
        ("this evening", 0),
        ("this afternoon", 0),
        ("내일", 1),
        ("모레", 2),
        ("오늘", 0),
    ];
    // Day zero, 1970-01-01, was a Thursday.
    const WEEK: [(&str, &[&str], &str); 7] = [
        ("thursday", &["thu", "thur", "thurs"], "목요일"),
        ("friday", &["fri"], "금요일"),
        ("saturday", &["sat"], "토요일"),
        ("sunday", &["sun"], "일요일"),
        ("monday", &["mon"], "월요일"),
        ("tuesday", &["tue", "tues"], "화요일"),
        ("wednesday", &["wed"], "수요일"),
    ];
    if dated(low) {
        return None;
    }
    // "Tomorrow's agenda" says what it is about and not when.
    let words: Vec<&str> = low
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| ",.()!".contains(c)))
        .filter(|word| !word.ends_with("'s"))
        .collect();
    let low = words.join(" ");
    let mut found: Vec<(i64, bool)> = vec![];
    for (name, ahead) in NAMES {
        if low.contains(name) {
            found.push((ahead, false));
        }
    }
    for (index, (english, short, korean)) in WEEK.iter().enumerate() {
        // "Sat" and "sun" are also ordinary words.
        let brief = words.iter().enumerate().any(|(at, word)| {
            let before = at > 0 && ["on", "this", "by", "next"].contains(&words[at - 1]);
            let after = words.get(at + 1).is_some_and(|next| {
                *next == "at" || next.starts_with(|c: char| c.is_ascii_digit())
            });
            short.contains(word) && (before || after)
        });
        if brief || low.contains(english) || low.contains(korean) {
            // "Next Monday" can be either of two days.
            if ["next ", "last ", "다음", "지난"]
                .iter()
                .any(|other| low.contains(other))
            {
                return None;
            }
            found.push(((index as i64 - today).rem_euclid(7), true));
        }
    }
    // "Today, Tuesday" is today and not a week later.
    found.sort_unstable();
    found.dedup_by_key(|(day, _)| *day);
    match found.as_slice() {
        [] => Some(None),
        [day] => Some(Some(*day)),
        _ => None,
    }
}

/// Minutes after midnight, and whether morning or afternoon is certain.
pub(crate) fn clock(low: &str) -> Vec<(i64, bool)> {
    let mut found = vec![];
    let chars: Vec<char> = low.chars().collect();
    let night = ["tonight", "tomorrow night", "at night", "밤"]
        .iter()
        .any(|w| low.contains(w));
    let evening = night
        || [
            "this evening",
            "this afternoon",
            "tomorrow evening",
            "tomorrow afternoon",
            "in the evening",
            "in the afternoon",
            "오후",
            "저녁",
            "낮 ",
        ]
        .iter()
        .any(|w| low.contains(w));
    let morning = [
        "this morning",
        "tomorrow morning",
        "in the morning",
        "오전",
        "아침",
        "새벽",
    ]
    .iter()
    .any(|w| low.contains(w));
    let mut at = 0;
    while at < chars.len() {
        if !chars[at].is_ascii_digit() {
            at += 1;
            continue;
        }
        let start = at;
        while at < chars.len() && chars[at].is_ascii_digit() {
            at += 1;
        }
        // The shift of a zone, as in "+05:30", is no time.
        if start > 0 && ['+', '-'].contains(&chars[start - 1]) {
            while at < chars.len() && (chars[at].is_ascii_digit() || chars[at] == ':') {
                at += 1;
            }
            continue;
        }
        let number = |from: usize, to: usize| -> Option<i64> {
            let text: String = chars[from..to].iter().collect();
            text.parse().ok()
        };
        let Some(hour) = number(start, at).filter(|h| at - start <= 2 && *h <= 24) else {
            continue;
        };
        let mut end = at;
        let mut minute = 0;
        let mut written = false;
        if chars.get(end) == Some(&':') {
            let from = end + 1;
            let to = (from + 2).min(chars.len());
            if let Some(m) = number(from, to).filter(|m| to == from + 2 && *m < 60) {
                (minute, end, written) = (m, to, true);
            }
        }
        // "3.30pm" has minutes. Any other number with a dot is no time.
        if chars.get(end) == Some(&'.') && chars.get(end + 1).is_some_and(char::is_ascii_digit) {
            let to = (end + 3).min(chars.len());
            let half: String = chars[to..].iter().take(4).collect();
            let half = half.trim_start();
            let minutes = number(end + 1, to).filter(|m| *m < 60 && !written);
            at = to;
            while at < chars.len() && (chars[at].is_ascii_digit() || chars[at] == '.') {
                at += 1;
            }
            match minutes.filter(|_| half.starts_with(['a', 'p'])) {
                Some(m) => (minute, end, written) = (m, to, true),
                None => continue,
            }
        }
        let rest: String = chars[end..].iter().collect();
        let rest = rest.trim_start();
        let before: String = chars[..start].iter().collect();
        let half = ["am", "a.m", "pm", "p.m"]
            .iter()
            .find(|mark| {
                rest.strip_prefix(**mark)
                    .is_some_and(|r| !r.starts_with(char::is_alphanumeric))
            })
            .map(|mark| mark.starts_with('p'));
        let korean = rest.strip_prefix('시').filter(|r| !r.starts_with('간'));
        if elsewhere(&before, korean) {
            at = at.max(end);
            continue;
        }
        if let Some(rest) = korean {
            let rest = rest.trim_start();
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if rest[digits.len()..].trim_start().starts_with('분') {
                minute = digits.parse().unwrap_or(0);
            } else if rest.starts_with('반') {
                minute = 30;
            }
        }
        // "at 3" names a time. A bare number does not.
        let said = before.trim_end().ends_with(" at")
            || before.trim() == "at"
            || before.trim_end().ends_with(" by");
        if korean.is_none() && half.is_none() && !written && !said {
            continue;
        }
        if !written
            && korean.is_none()
            && half.is_none()
            && rest.starts_with(|c: char| c.is_alphanumeric() || c == '%')
            && ![
                "today", "tomorrow", "tonight", "sharp", "on ", "with", "and", "to ", "o'clock",
                "for ", "about ", "in the ", "this ",
            ]
            .iter()
            .any(|w| rest.starts_with(w))
        {
            continue;
        }
        at = at.max(end);
        // "Tonight at 12" and "밤 1시" are already the next day.
        if night && half.is_none() && (hour == 12 || hour < 5) {
            continue;
        }
        let half = half.or(match (evening, morning) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            _ => None,
        });
        let hour = match half {
            Some(true) if hour < 12 => hour + 12,
            Some(false) if hour == 12 => 0,
            _ => hour,
        };
        if hour * 60 + minute >= 24 * 60 || minute >= 60 {
            continue;
        }
        let sure = half.is_some() || hour > 12 || (written && chars[start] == '0');
        found.push((hour * 60 + minute, sure));
    }
    for (word, minute) in [(" noon", 12 * 60), ("정오", 12 * 60), ("자정", 24 * 60)] {
        if low.contains(word) {
            found.push((minute, true));
        }
    }
    found
}

/// Whether a clock time belongs to the matter, as in "the 3pm meeting", "it
/// starts at 3pm" or "3시 회의", and not to the promise.
fn elsewhere(before: &str, korean: Option<&str>) -> bool {
    const EVENTS: [&str; 25] = [
        "is",
        "was",
        "it's",
        "starts",
        "started",
        "begins",
        "began",
        "ends",
        "ended",
        "opens",
        "opened",
        "closes",
        "closed",
        "happened",
        "leaves",
        "left",
        "arrives",
        "arrived",
        "runs",
        "ran",
        "failed",
        "crashed",
        "due",
        "scheduled",
        "set",
    ];
    const MEETINGS: [&str; 10] = [
        "회의", "미팅", "약속", "수업", "일정", "예약", "비행", "기차", "통화", "면접",
    ];
    let mut words = before.split_whitespace().rev();
    let last = words.next().unwrap_or_default();
    let event = words.next().unwrap_or_default();
    ["the", "a", "your", "our", "that", "until", "till", "past"].contains(&last)
        || last.ends_with("'s")
        || (["at", "for", "by"].contains(&last) && EVENTS.contains(&event))
        || korean.is_some_and(|rest| {
            let rest = rest.trim_start_matches(|c: char| {
                c.is_whitespace() || c.is_ascii_digit() || "분반".contains(c)
            });
            MEETINGS.iter().any(|name| rest.starts_with(name))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tuesday 2026-12-29, 12:00 UTC.
    const NOON: u64 = 1_798_545_600_000;

    fn one(answer: &str) -> Option<i64> {
        let found = spoken(answer, At(NOON), Some(0));
        assert!(found.len() <= 1, "{answer}: {found:?}");
        found
            .first()
            .map(|s| (s.due.0 as i64 - NOON as i64) / MINUTE as i64)
    }

    #[test]
    fn work_that_the_agent_owes_is_not_taken_for_a_reminder() {
        for (promise, asked) in [
            ("1분 뒤에 빌드 결과를 확인해서 알려드리겠습니다", ""),
            ("1분 뒤에 빌드 결과 확인해 알려드리겠습니다.", ""),
            ("5분 뒤에 다시 볼게요.", ""),
            ("5분 뒤에 확인하겠습니다", ""),
            ("10분 뒤에 로그를 살펴보고 알려드릴게요.", ""),
            ("오후 3시에 보고드리겠습니다.", ""),
            ("10분 뒤에 결과를 알려드릴게요.", ""),
            ("10분 뒤에 테스트 결과 알려드릴게요.", ""),
            ("1분 뒤에 알려드릴게요.", "1분 뒤에 빌드 확인해서 알려줘"),
            ("I'll check the deploy at 3pm.", ""),
            ("I will check the build in 1 minute and let you know.", ""),
            (
                "I'm going to run the tests in 5 minutes and remind you.",
                "",
            ),
            ("I'll report back at 3pm.", ""),
            (
                "I'll let you know after I check the build in 10 minutes.",
                "Check the build",
            ),
            ("I'll let you know in 10 minutes once I've checked it.", ""),
            ("I'll get back to you in 10 minutes after checking it.", ""),
            ("I'll check in 10 minutes and ping you.", ""),
            ("I'll check in an hour and let you know.", ""),
            (
                "I'll let you know in 10 minutes whether the build passed.",
                "",
            ),
            ("I'll send you the summary at 6pm.", ""),
            (
                "I'll let you know in 1 minute.",
                "Check the build in 1 minute.",
            ),
        ] {
            assert_eq!(kind(promise, asked), Kind::Action, "{promise} / {asked}");
        }
        for (promise, asked) in [
            ("I'll remind you at 3pm.", ""),
            ("I'll remind you to check the build in 20 minutes.", ""),
            ("I'll tell you to check the oven in 20 minutes.", ""),
            ("I'll let you know at 3pm.", ""),
            ("I'll check in with you in an hour.", ""),
            ("I'll check in in 10 minutes.", ""),
            ("I'll let you know at 3pm, as I said.", ""),
            ("I'll remind you at 3pm after I check in.", ""),
            ("I'll ask you again in an hour.", ""),
            (
                "I'll remind you in 1 minute.",
                "Remind me to check the build in 1 minute",
            ),
            // That work was for now.
            (
                "I'll let you know at 3pm.",
                "Check the build. Tell me at 3pm to leave.",
            ),
            ("20분 뒤에 알려드릴게요.", ""),
            ("3시에 약 챙겨 드시라고 알려드릴게요.", ""),
            ("10분 뒤에 오븐을 확인하시라고 알려드릴게요.", ""),
            ("1분 뒤에 빌드 결과를 확인하시라고 알려드리겠습니다.", ""),
            ("10분 뒤에 빌드를 확인해야 한다고 알려드릴게요.", ""),
            ("한 시간 뒤에 다시 물어볼게요", ""),
            (
                "10분 뒤에 알려드릴게요.",
                "10분 뒤에 빌드 확인하라고 알려줘",
            ),
        ] {
            assert_eq!(kind(promise, asked), Kind::Reminder, "{promise} / {asked}");
        }
    }

    #[test]
    fn a_clear_promise_has_one_time() {
        for (answer, minutes) in [
            ("Sure. I'll remind you in 20 minutes.", 20),
            ("I will get back to you in half an hour.", 30),
            ("I'll check back in an hour!", 60),
            ("I'll stop the server and remind you in 20 minutes.", 20),
            ("I'll remind you in 1 hour and 30 minutes.", 90),
            ("I'll remind you in 1 hour 30 minutes.", 90),
            ("I'll remind you in an hour and a half.", 90),
            (
                "I'll remind you in 2 days, 3 hours and 5 minutes.",
                51 * 60 + 5,
            ),
            ("I'll remind you in 20 minutes and send the 3 files.", 20),
            ("I'll check in with you in an hour.", 60),
            ("I'll check in in 10 minutes.", 10),
            ("10분 뒤에 안내 사항을 알려드릴게요.", 10),
            ("I'll remind you at 3pm.", 180),
            ("I'll tell you whether it may rain at 3pm.", 180),
            ("I'll send you the weekly report at 3pm.", 180),
            ("다음 회의를 오후 3시에 알려줄게.", 180),
            ("I'll let you know at 15:30.", 210),
            ("I'll remind you at 3.", 180),
            ("I'll remind you tomorrow at 9am.", 21 * 60),
            ("I'll send you the summary on Friday at 10:00 am", 70 * 60),
            ("I'll remind you at 9 am.", 21 * 60),
            ("20분 뒤에 알려줄게.", 20),
            ("5분 뒤에 확인하겠습니다", 5),
            ("5분 뒤에 확인할게요.", 5),
            ("한 시간 뒤에 다시 물어볼게요", 60),
            ("1시간 반 뒤에 알려드릴게요.", 90),
            ("1시간 30분 뒤에 알려드릴게요.", 90),
            ("두 시간 10분 후에 알려줄게.", 130),
            ("내일 오전 9시에 챙겨줄게!", 21 * 60),
            ("오늘 저녁 7시 30분에 알려드리겠습니다.", 450),
            ("오후 3시에 보고할게요", 180),
            ("I'll remind you at 3 p.m. tomorrow.", 27 * 60),
            ("I'll remind you at 3 P.M. Wednesday.", 27 * 60),
            ("I'll remind you at 3p.m. on Friday.", 75 * 60),
            ("I'll remind you at 3 p.m. Let me know if it changes.", 180),
            ("I'll remind you at 3 p.m.", 180),
            ("I'll remind you at 3 p.m. UTC.", 180),
            ("I'll remind you to call Dr. Kim at 3pm.", 180),
            ("I'll remind you at 3.30pm.", 210),
            ("I'll remind you at 3 o'clock.", 180),
            ("I'll remind you at 9 in the morning.", 21 * 60),
            ("I'll remind you tomorrow morning at 9.", 21 * 60),
            ("I'll remind you this Tuesday at 3pm.", 180),
            ("I'll remind you on Tuesday at 3.", 180),
            ("I'll remind you today, Tuesday, at 3pm.", 180),
            ("I'll remind you on Tuesday at 9am.", (7 * 24 - 3) * 60),
            ("I'll remind you tomorrow (Wednesday) at 3pm.", 27 * 60),
            ("I'll remind you Fri at 3pm.", 75 * 60),
            ("화요일 오후 3시에 알려줄게.", 180),
            ("I'll send you tomorrow's agenda at 6pm.", 360),
            ("I'll send you today's summary at 6pm.", 360),
            ("I'll remind you about the 3pm meeting at 2:30pm.", 150),
            ("I'll remind you about the 3pm meeting in 20 minutes.", 20),
            ("The call starts at 3pm, so I'll remind you at 2pm.", 120),
            ("20분 뒤에 3시 회의를 알려줄게.", 20),
            ("I'll remind you in about 20 minutes.", 20),
            ("I'll remind you at 3pm: call Alice at home.", 180),
        ] {
            assert_eq!(one(answer), Some(minutes), "{answer}");
        }
    }

    #[test]
    fn a_named_time_zone_wins_over_the_one_of_the_person() {
        let at = |answer: &str, offset| {
            let found = spoken(answer, At(NOON), offset);
            found
                .first()
                .map(|s| (s.due.0 as i64 - NOON as i64) / MINUTE as i64)
        };
        // 12:00 UTC is 07:00 for the person.
        for (answer, minutes) in [
            ("I'll remind you at 3pm.", 8 * 60),
            ("I'll remind you at 3pm your time.", 8 * 60),
            ("I'll remind you at 3pm UTC.", 180),
            ("I'll remind you at 3 pm (GMT).", 180),
            ("I'll remind you at 15:00Z.", 180),
            ("I'll remind you at 15:30 UTC to call Alice.", 210),
            ("I'll remind you at 3pm UTC-3.", 360),
            ("I'll remind you at 23:30 UTC +05:30.", 360),
            ("I'll remind you at 11pm KST.", 120),
            ("I'll remind you tomorrow at 9am UTC.", 21 * 60),
            ("한국 시간으로 오후 11시에 알려드릴게요.", 120),
            ("오후 3시(UTC)에 알려줄게.", 180),
            ("I'll remind you at 3pm to spend time with Sam.", 8 * 60),
        ] {
            assert_eq!(at(answer, Some(-300)), Some(minutes), "{answer}");
        }
        assert_eq!(at("I'll remind you at 3pm UTC.", None), Some(180));
        for answer in [
            "I'll remind you at 3pm EST.",
            "I'll remind you at 3pm PT.",
            "I'll remind you at 3pm Eastern.",
            "I'll remind you at 3pm New York time.",
            "I'll remind you at 15:00+09:00.",
            "I'll remind you at 15:00 Europe/Berlin.",
            "I'll remind you at 3pm UTC or GMT+2.",
            "I'll remind you at 3pm UTC+99.",
            "미국 시간으로 오후 3시에 알려줄게.",
        ] {
            assert_eq!(at(answer, Some(-300)), None, "{answer}");
        }
        // It is already tomorrow in Seoul at 20:00 UTC, and not for the person.
        let late = At(NOON + 8 * HOUR);
        let answer = "I'll remind you tomorrow at 9am KST.";
        assert!(spoken(answer, late, Some(-300)).is_empty());
        assert!(spoken(answer, At(NOON), None).is_empty());
    }

    #[test]
    fn two_matters_at_one_time_are_two_promises() {
        for (answer, count) in [
            (
                "I'll remind you to call Alice in 20 minutes. I'll remind you to call Bob in 20 minutes.",
                2,
            ),
            (
                "I'll remind you to call Alice in 20 minutes. Yes, I'll remind you to call Alice in 20 minutes!",
                1,
            ),
            ("20분 뒤에 회의를 알려줄게. 20분 뒤에 회의 알려줄게.", 1),
            (
                "I'll remind you about flight AA123 in 20 minutes. I'll remind you about flight BA456 in 20 minutes.",
                2,
            ),
            (
                "I'll remind you about order 123 at 3pm. I'll remind you about order 456 at 3 p.m.",
                2,
            ),
            (
                "I'll remind you about order 123 at 15:00. I'll remind you about order 123 at 3 p.m.",
                1,
            ),
            (
                "I'll remind you about gate 12 in 1 hour. I'll remind you about gate 12 in 60 minutes.",
                1,
            ),
            (
                "I'll remind you to call Dr. Kim at 3pm. I'll remind you to call Dr. Lee at 3pm.",
                2,
            ),
            (
                "20분 뒤에 주문123을 알려줄게. 20분 뒤에 주문1234를 알려줄게.",
                2,
            ),
            (
                "오후 3시에 주문 123 알려줄게. 15시에 주문 123을 알려줄게.",
                1,
            ),
        ] {
            assert_eq!(spoken(answer, At(NOON), Some(0)).len(), count, "{answer}");
        }
        let same = |a: &str, b: &str| restates(a, b, true);
        let plain = |asked: &str| format!("I'll remind you at 3.\n> {asked}");
        let alice = plain("Remind me to call Alice at 3");
        assert!(!same(&alice, &plain("Remind me to call Bob at 3")));
        assert!(!same(&alice, &plain("Remind me to buy milk at 3")));
        assert!(same(&alice, &plain("Thanks, sounds good")));
        assert!(same(&alice, &plain("Remind me at 3")));
        let flight = plain("Remind me about AA123 at 3");
        assert!(!same(&flight, &plain("Remind me about BA456 at 3")));
        let bare = |at: &str| format!("I'll remind you {at}.\n> Remind me to call Alice {at}");
        assert!(!same(
            &bare("on Friday at 3 p.m."),
            "I'll remind you on Friday at 3 p.m.\n> Remind me to buy milk on Friday at 3 p.m."
        ));
    }

    #[test]
    fn anything_less_clear_books_nothing() {
        for answer in [
            "I'll remind you later.",
            "I'll keep this under 20 minutes.",
            "Should I remind you in 20 minutes?",
            "The build will report in 20 minutes.",
            "I'll remind you at 3pm or at 5pm.",
            "I'll let you know if it fails in 10 minutes.",
            "> I'll remind you in 20 minutes.",
            "```\nI'll remind you in 20 minutes.\n```",
            "She said \"I'll remind you in 20 minutes\".",
            "I'll remind you next Monday at 9am.",
            "I'll remind you tomorrow at 9.",
            "I'll remind you on January 5 at 9am.",
            "I'll remind you at 9am on 5 May.",
            "I'll remind you on the 5th at 9am.",
            "I'll remind you on 1/5 at 9am.",
            "I'll remind you on 2027-01-05 at 09:30.",
            "I'll remind you the day after tomorrow at 9am.",
            "I'll remind you every day at 9am.",
            "1월 5일 오전 9시에 알려드릴게요.",
            "5일 오전 9시에 알려줄게.",
            "다음 주에 오전 9시에 알려줄게.",
            "I'll tell you about 3 files.",
            "I'll give you 5 options.",
            "I'll not remind you in 20 minutes.",
            "I'll no longer remind you in 20 minutes.",
            "I'll be unable to remind you in 20 minutes.",
            "I'll never tell you in 20 minutes.",
            "I'll cancel the report in 20 minutes.",
            "20분 뒤 알림을 취소할게요.",
            "20분 뒤 알림은 취소해 드릴게요.",
            "20분 뒤에 더 이상 알려드리지 않을게요.",
            "I'll check in the changes in 10 minutes.",
            "I'll check in this file in 10 minutes.",
            "10분 뒤에 안 알려줄게요.",
            "10분 뒤에는 못 알려드릴게요.",
            "나중에 알려줄게.",
            "몇 시간 30분 뒤에 알려줄게.",
            "I'll remind you in 20 minutes or 1 hour.",
            "20분 뒤에 알려줄까?",
            "3시간짜리 영상을 정리해 줄게",
            "비가 오면 20분 뒤에 알려줄게",
            "20분 뒤에 회의가 있어",
            "I'll remind you today at 9am.",
            "I'll remind you at 3 p.m. Seoul time.",
            "I'll remind you at 3 p.m. EST.",
            "I'll remind you last Friday at 3pm.",
            "I'll remind you on Fridays at 3pm.",
            "I'll remind you each day at 3pm.",
            "I'll remind you in a few days at 9am.",
            "I'll remind you two days later at 9am.",
            "I'll remind you in 2 days at 9am EST.",
            "I'll remind you in an hour or two.",
            "I'll remind you 10 minutes before 3pm.",
            "I'll remind you at a quarter to 4pm.",
            "I'll remind you at half past 3pm.",
            "I'll send you updates from 3 to 5pm.",
            "I'll send you updates until 3pm.",
            "I'll remind you tonight at 12.",
            "I'll tell you that the meeting starts at 3pm.",
            "I'll give you the summary: the backup runs each night at 3pm.",
            "Let me tell you what we saw at 3pm.",
            "이틀 뒤 오전 9시에 알려줄게.",
            "3시 10분 전에 알려줄게.",
            "금요일마다 오후 3시에 알려줄게.",
            "밤 1시에 알려줄게.",
            "내일 자정에 알려줄게.",
        ] {
            assert_eq!(one(answer), None, "{answer}");
        }
        // Nobody knows which three o'clock without the person's time zone.
        assert!(spoken("I'll remind you at 3pm.", At(NOON), None).is_empty());
        assert_eq!(
            spoken("I'll remind you in 5 minutes.", At(NOON), None).len(),
            1
        );
    }

    #[test]
    fn a_plain_cancellation_is_read() {
        for (words, named) in [
            ("Cancel that", false),
            ("No need to remind me.", true),
            ("그 약속 취소해줘", true),
            ("아까 그 약속 취소해줘", true),
            ("그냥 알려주지 마", true),
            ("그냥 취소해줘", false),
            ("안 알려줘도 돼", true),
            ("알림 취소", true),
            ("취소해줘", false),
        ] {
            assert_eq!(cancels(words), Some(named), "{words}");
        }
        for words in [
            "How do I cancel that?",
            "Add a cancel button",
            "주문 취소 기능을 만들어줘",
            "> cancel that",
        ] {
            assert_eq!(cancels(words), None, "{words}");
        }
    }
}
