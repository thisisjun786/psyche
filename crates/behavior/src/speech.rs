// SPDX-License-Identifier: AGPL-3.0-only
//! What a message says about being contacted, and whether it sets a standing
//! correction. Fixed rules in English and Korean, so that a request for quiet
//! never waits for a model. Doubt is never a stop and never a correction.
//!
//! The rules for corrections, answers and withdrawals take only plain wordings.
//! They hold where no judge answers. Everything else a person can say is for
//! the judge in [`crate::habits`], so a missing wording belongs there and not
//! in another list here.

/// What a message says about being contacted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    /// Do not contact me first.
    Stop,
    /// Do not disturb me.
    Quiet,
    /// It mentions contact or quiet. Never count it as a welcome reply.
    Unclear,
    Reply,
}

/// A longer message is usually pasted. Read only its first and last sentence.
const SHORT: usize = 200;
/// A longer sentence is not a plain request.
const SENTENCE: usize = 80;
const QUOTES: [char; 8] = [
    '"', '\u{201c}', '\u{201d}', '\u{300c}', '\u{300d}', '\u{300e}', '\u{300f}', '\u{ab}',
];

/// Recognize a direct request for quiet. A quotation, a question about the
/// words or a request about someone else is only [`Intent::Unclear`].
pub fn intent(words: &str) -> Intent {
    let text = plain(words);
    let quoted = text.contains(QUOTES);
    let sentences = sentences(&text);
    let last = sentences.len().saturating_sub(1);
    let pasted = text.chars().count() > SHORT;
    let mut found = None;
    for (i, (sentence, asks)) in sentences.iter().enumerate() {
        if quoted || sentence.chars().count() > SENTENCE || (pasted && i != 0 && i != last) {
            continue;
        }
        match korean::request(sentence, *asks).or_else(|| english::request(sentence, *asks)) {
            Some(Intent::Stop) => return Intent::Stop,
            Some(intent) => found = Some(intent),
            None => {}
        }
    }
    found.unwrap_or_else(|| {
        if hints(&text) {
            Intent::Unclear
        } else {
            Intent::Reply
        }
    })
}

/// Whether a message mentions contact or quiet at all. A hint has to be a word
/// of its own: 방안부터 has no 안부 in it, and a stopwatch does not stop.
fn hints(text: &str) -> bool {
    /// Whole words, one after the other.
    const ENGLISH: [&str; 11] = [
        "stop",
        "stops",
        "stopped",
        "stopping",
        "check in",
        "check ins",
        "reach out",
        "leave me",
        "ping me",
        "contact",
        "contacts",
    ];
    /// The start of a word.
    const STARTS: [&str; 6] = [
        "contacted",
        "contacting",
        "disturb",
        "bother",
        "interrupt",
        "messag",
    ];
    /// A space is where the person may leave one.
    const KOREAN: [&str; 10] = [
        "연락",
        "그만",
        "조용",
        "신경 쓰",
        "알림",
        "건드리",
        "내버려",
        "귀찮",
        "혼자 있",
        "메시지",
    ];
    /// Only at the start of a word. They also end and begin others: 예방해, 양말걸이.
    const FIRST: [&str; 5] = ["안부", "방해", "말 걸", "말을 걸", "말 시키"];
    /// What makes another word of the hint before it.
    const OTHER: [(&str, &[&str]); 3] = [
        ("알림", &["장", "판"]),
        ("그만", &["큼", "치", "저"]),
        ("조용", &["필"]),
    ];
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric())
        // "Such a", while 그만한다 is about quitting.
        .filter(|word| !word.is_empty() && *word != "그만한")
        .collect();
    let english = |hint: &str| {
        let hint: Vec<_> = hint.split(' ').collect();
        words.windows(hint.len()).any(|found| found == hint)
    };
    let korean = |hint: &str, first: bool| {
        let other = OTHER.iter().find(|(word, _)| *word == hint);
        let other = other.map_or(&[][..], |(_, rest)| rest);
        let joined = hint.replace(' ', "");
        words.iter().any(|word| {
            word.match_indices(&joined).any(|(at, _)| {
                let rest = &word[at + joined.len()..];
                (at == 0 || !first) && !other.iter().any(|end| rest.starts_with(end))
            })
        }) || hint.split_once(' ').is_some_and(|(before, after)| {
            words.windows(2).any(|pair| {
                let starts = pair[0] == before || !first && pair[0].ends_with(before);
                starts && pair[1].starts_with(after)
            })
        })
    };
    ENGLISH.iter().any(|hint| english(hint))
        || (words.iter()).any(|word| STARTS.iter().any(|hint| word.starts_with(hint)))
        || KOREAN.iter().any(|hint| korean(hint, false))
        || FIRST.iter().any(|hint| korean(hint, true))
}

/// Whether the person asks for a lasting change in how the agent answers, as
/// in "From now on, write prices with commas". The host keeps their words.
/// A one-off request, a question, a quotation or a request for quiet is not.
pub fn correction(words: &str) -> bool {
    let text = plain(words);
    if text.chars().count() > SHORT
        || text.contains('?')
        || text.contains(QUOTES)
        || once(words)
        || matches!(intent(words), Intent::Stop | Intent::Quiet)
    {
        return false;
    }
    sentences(&text).iter().any(|(sentence, _)| lasts(sentence))
}

/// The person's own words of a [`correction`] that last. A task for now that
/// stands in the same message is no part of it.
pub(crate) fn lasting(words: &str) -> String {
    let own = words.lines();
    let own = own.filter(|line| !line.trim_start().starts_with('>'));
    let flat = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let own: Vec<_> = own.collect();
    let all = sentences(&own.join("\n"));
    let kept: Vec<_> = all
        .iter()
        .filter(|(sentence, _)| lasts(&plain(sentence)))
        .map(|(sentence, _)| flat(sentence))
        .collect();
    if kept.is_empty() || kept.len() == all.len() {
        return flat(&own.join(" "));
    }
    kept.join(". ")
}

fn lasts(sentence: &str) -> bool {
    !single(sentence) && (korean::lasting(sentence) || english::lasting(sentence))
}

/// Whether the words say themselves that they hold one time only: "just this
/// once" or "이번만". Such a request never becomes a habit, however often it
/// is made. "Not just this once" and "이번만 말고" say the opposite.
pub fn once(words: &str) -> bool {
    const ENGLISH: [&str; 10] = [
        "just this once",
        "only this once",
        "this once",
        "just this time",
        "only this time",
        "this time only",
        "this one time",
        "just for today",
        "only for today",
        "one time only",
    ];
    const KOREAN: [&str; 7] = [
        "이번만",
        "이번한번",
        "이번에만",
        "이번에한해",
        "이번한번만",
        "오늘만",
        "지금만",
    ];
    let text = plain(words);
    let english = ENGLISH.iter().any(|mark| {
        text.match_indices(mark).any(|(at, _)| {
            let before = text[..at].trim_end();
            let before = before.strip_suffix("just").unwrap_or(before).trim_end();
            let before = before.strip_suffix("only").unwrap_or(before).trim_end();
            !before.ends_with("not") && !before.ends_with("n't")
        })
    });
    let packed: String = text.split_whitespace().collect();
    english
        || KOREAN.iter().any(|mark| {
            packed.match_indices(mark).any(|(at, _)| {
                let rest = &packed[at + mark.len()..];
                !["말고", "이아니", "아니", "은아니", "뿐"]
                    .iter()
                    .any(|no| rest.starts_with(no))
            })
        })
}

/// A task about one thing at hand, such as "summarize this PR" or "이 문서
/// 요약해줘". It is done once, even if the sentence also says "always".
fn single(sentence: &str) -> bool {
    const THINGS: [&str; 17] = [
        "pr",
        "pull",
        "issue",
        "diff",
        "commit",
        "branch",
        "file",
        "document",
        "doc",
        "page",
        "paragraph",
        "article",
        "email",
        "log",
        "report",
        "thread",
        "link",
    ];
    const TASKS: [&str; 12] = [
        "summar",
        "review",
        "translat",
        "explain",
        "check",
        "describ",
        "merge",
        "fix",
        "read",
        "analy",
        "proofread",
        "rewrite",
    ];
    const KOREAN_THINGS: [&str; 17] = [
        "pr",
        "풀리퀘",
        "이슈",
        "문서",
        "파일",
        "글",
        "책",
        "문단",
        "커밋",
        "로그",
        "메일",
        "링크",
        "기사",
        "논문",
        "보고서",
        "페이지",
        "브랜치",
    ];
    const KOREAN_TASKS: [&str; 9] = [
        "요약",
        "정리해",
        "번역",
        "리뷰",
        "검토",
        "설명해",
        "확인해",
        "읽어",
        "분석",
    ];
    let words: Vec<&str> = sentence
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|w| !w.is_empty())
        .collect();
    let task = |w: &&str| TASKS.iter().any(|t| w.starts_with(t));
    let english = words.windows(2).enumerate().any(|(at, pair)| {
        matches!(pair[0], "this" | "that")
            && THINGS.contains(&pair[1])
            && words[at.saturating_sub(2)..at].iter().any(task)
    });
    let korean = words.windows(2).any(|pair| {
        matches!(pair[0], "이" | "이번" | "저" | "그" | "해당")
            && KOREAN_THINGS.iter().any(|t| pair[1].starts_with(t))
    }) && words
        .iter()
        .any(|w| KOREAN_TASKS.iter().any(|t| w.starts_with(t)));
    // "When you review this file" and "이 문서를 읽을 때" set a manner, and a
    // refusal lasts.
    let packed = words.concat();
    let lasts = words.iter().any(|w| {
        matches!(
            *w,
            "never" | "don't" | "not" | "without" | "when" | "whenever" | "if" | "every" | "each"
        )
    }) || ["지마", "지말", "때", "마다"]
        .iter()
        .any(|k| packed.contains(k));
    (english || korean) && !lasts
}

/// Whether a request is about how the agent speaks to the person: its tone,
/// formality, emoji or form of address. Anything else is no tone rule, so doubt
/// keeps a request in its own project.
pub fn tone(words: &str) -> bool {
    const ENGLISH: [&str; 22] = [
        "tone",
        "casual",
        "formal",
        "polite",
        "friendly",
        "friendlier",
        "blunt",
        "emoji",
        "emojis",
        "emoticon",
        "emoticons",
        "slang",
        "joke",
        "jokes",
        "joking",
        "sarcasm",
        "sarcastic",
        "small talk",
        "call me",
        "address me",
        "greet",
        "apologize",
    ];
    const KOREAN: [&str; 17] = [
        "말투",
        "어투",
        "반말",
        "존댓말",
        "존대말",
        "존대",
        "높임말",
        "경어",
        "이모지",
        "이모티콘",
        "농담",
        "호칭",
        "라고불러",
        "라고부르",
        "말놓",
        "말편하게",
        "편하게말",
    ];
    /// The same words about a thing the agent makes: "a formal proof".
    const MADE: [&str; 21] = [
        "commit",
        "readme",
        "document",
        "report",
        "email",
        "letter",
        "code",
        "comment",
        "proof",
        "method",
        "커밋",
        "문서",
        "보고서",
        "메일",
        "편지",
        "코드",
        "주석",
        "함수",
        "번역",
        "제목",
        "버튼",
    ];
    let text = plain(words);
    let tokens: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    let spaced = format!(" {} ", tokens.join(" "));
    let packed = tokens.concat();
    let made = MADE.iter().any(|thing| {
        tokens
            .iter()
            .any(|w| w.starts_with(thing) || (!thing.is_ascii() && w.contains(thing)))
    });
    !made
        && (ENGLISH.iter().any(|mark| {
            spaced.contains(&format!(" {mark} ")) || spaced.contains(&format!(" {mark}ly "))
        }) || KOREAN.iter().any(|mark| packed.contains(mark)))
}

/// The words of a short reply, without the marks around them.
fn reply(words: &str) -> Option<String> {
    const LONGEST: usize = 40;
    let text = plain(words);
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    let text = words.join(" ");
    (!text.is_empty() && text.chars().count() <= LONGEST).then_some(text)
}

/// A plain yes or no to the agent's question. Anything with a condition or
/// another request in it is neither. Spaces do not count, and a yes can come
/// with another word of consent, as in "네, 그렇게 해 주세요".
pub fn yes(words: &str) -> Option<bool> {
    const YES: [&str; 23] = [
        "yes",
        "yep",
        "yeah",
        "yup",
        "sure",
        "ok",
        "okay",
        "ofcourse",
        "absolutely",
        "응",
        "응응",
        "어",
        "네",
        "넵",
        "넹",
        "예",
        "그래",
        "그래요",
        "좋아",
        "좋아요",
        "좋습니다",
        "ㅇㅇ",
        "당연하지",
    ];
    const CONSENT: [&str; 17] = [
        "please",
        "pleasedo",
        "doit",
        "dothat",
        "goahead",
        "soundsgood",
        "makeitarule",
        "that'sfine",
        "그렇게해",
        "그렇게해줘",
        "그렇게해줘요",
        "그렇게해주세요",
        "부탁해",
        "부탁해요",
        "부탁드려요",
        "부탁드립니다",
        "해주세요",
    ];
    const NO: [&str; 19] = [
        "no",
        "nope",
        "nah",
        "nothanks",
        "nothankyou",
        "notneeded",
        "don't",
        "noneed",
        "pleasedon't",
        "nodon't",
        "아니",
        "아니야",
        "아니요",
        "아뇨",
        "아니괜찮아",
        "필요없어",
        "하지마",
        "그럴필요없어",
        "ㄴㄴ",
    ];
    // "네?" asks back.
    if words.trim_end().ends_with(['?', '\u{ff1f}']) {
        return None;
    }
    let text = reply(words)?.replace(' ', "");
    let alone = ["please", "해주세요"];
    let agrees = YES.contains(&&*text)
        || (CONSENT.contains(&&*text) && !alone.contains(&&*text))
        || YES.iter().any(|lead| {
            text.strip_prefix(lead)
                .is_some_and(|rest| CONSENT.contains(&rest) || YES.contains(&rest))
        });
    if agrees {
        return Some(true);
    }
    (NO.contains(&&*text) || ["괜찮아", "괜찮아요"].contains(&&*text)).then_some(false)
}

/// Which of two numbered requests the person picked, if that is all they said.
pub fn first(words: &str) -> Option<bool> {
    const FIRST: [&str; 11] = [
        "1",
        "1번",
        "the first",
        "first",
        "the first one",
        "first one",
        "number 1",
        "첫번째",
        "첫 번째",
        "첫 번째로 해줘",
        "1번으로",
    ];
    const SECOND: [&str; 11] = [
        "2",
        "2번",
        "the second",
        "second",
        "the second one",
        "second one",
        "number 2",
        "두번째",
        "두 번째",
        "두 번째로 해줘",
        "2번으로",
    ];
    let text = reply(words)?;
    if FIRST.contains(&text.as_str()) {
        return Some(true);
    }
    SECOND.contains(&text.as_str()).then_some(false)
}

pub use psys_outlets::canon::Register;

/// How the person asks to be spoken to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Address {
    pub name: Option<String>,
    /// Drop whatever name was used so far.
    pub nameless: bool,
    pub register: Option<Register>,
}

/// Read a direct request about names or formality, so that the very next words
/// of the agent follow it. A question, a quotation or a request about a text
/// changes nothing.
pub fn address(words: &str) -> Option<Address> {
    let text = plain(words);
    if text.chars().count() > SHORT || text.contains(QUOTES) || once(words) {
        return None;
    }
    // Names keep their capitals.
    let own: String = words
        .lines()
        .filter(|line| !line.trim_start().starts_with('>'))
        .collect::<Vec<_>>()
        .join("\n")
        .replace(['\u{2019}', '\u{2018}'], "'");
    let mut found = Address::default();
    for part in own.split(['.', '!', '\n', ',', ';', '…']) {
        let part = part.trim();
        if part.is_empty() || part.contains(['?', '？']) || part.chars().count() > SENTENCE {
            continue;
        }
        let low = part.to_lowercase();
        // Lowercasing can change lengths outside English. Skip the name then.
        let same = low.len() == part.len();
        english::address(&low, same.then_some(part), &mut found);
        korean::address(part, &mut found);
    }
    (found != Address::default()).then_some(found)
}

fn plain(words: &str) -> String {
    words
        .lines()
        .filter(|line| !line.trim_start().starts_with('>'))
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase()
        .replace(['\u{2019}', '\u{2018}'], "'")
}

/// Sentences without their final mark, and whether that was a question mark.
/// A dot or comma inside a number or name ends nothing.
pub(crate) fn sentences(text: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut push = |part: &str, asks| {
        let part = part.trim_matches(|c: char| c.is_whitespace() || "~.…!,;:".contains(c));
        if !part.is_empty() {
            out.push((part.to_owned(), asks));
        }
    };
    for (i, c) in text.char_indices() {
        let end = i + c.len_utf8();
        let open = text[end..]
            .chars()
            .next()
            .is_none_or(|n| !n.is_alphanumeric());
        if matches!(c, '?' | '!' | '\n' | ';' | '…' | '。' | '？' | '！') || (c == '.' && open)
        {
            push(&text[start..i], matches!(c, '?' | '？'));
            start = end;
        }
    }
    push(&text[start..], false);
    out
}

/// The rest after one of the prefixes.
fn after<'a>(text: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    prefixes.iter().find_map(|p| text.strip_prefix(p))
}

mod english {
    use super::{Intent, after};

    const POLITE: [&str; 20] = [
        "please ",
        "ok ",
        "okay ",
        "hey ",
        "and ",
        "so ",
        "but ",
        "just ",
        "now ",
        "then ",
        "look ",
        "can you ",
        "could you ",
        "will you ",
        "would you ",
        "i need you to ",
        "i want you to ",
        "i'd like you to ",
        "for now ",
        "from now on ",
    ];
    /// What can follow a finished request.
    const TAIL: [&str; 27] = [
        "again",
        "anymore",
        "any more",
        "for ",
        "until ",
        "till ",
        "unless ",
        "today",
        "tonight",
        "tomorrow",
        "now",
        "right now",
        "please",
        "while ",
        "this ",
        "at all",
        "ever",
        "on me",
        "with me",
        "so much",
        "so often",
        "first",
        "when ",
        "during ",
        "because ",
        "thanks",
        "i'm ",
    ];

    /// "Call me Sam", "please don't call me boss" and "you can be casual".
    pub fn address(low: &str, own: Option<&str>, found: &mut super::Address) {
        const NAME: usize = 40;
        let clause = direct(low);
        let at = low.len() - clause.len();
        if let Some(rest) = after(
            clause,
            &["don't call me ", "do not call me ", "stop calling me "],
        ) {
            if !rest.starts_with("back") {
                found.nameless = true;
            }
            return;
        }
        if let Some(rest) = clause.strip_prefix("call me ") {
            /// "Call me when it is done" asks for a call.
            const NO_NAME: [&str; 60] = [
                "when",
                "whenever",
                "whatever",
                "anytime",
                "any",
                "every",
                "if",
                "unless",
                "back",
                "at",
                "on",
                "in",
                "by",
                "around",
                "until",
                "till",
                "during",
                "while",
                "for",
                "with",
                "to",
                "and",
                "or",
                "about",
                "because",
                "as",
                "a",
                "an",
                "the",
                "this",
                "next",
                "first",
                "after",
                "before",
                "once",
                "later",
                "soon",
                "sometime",
                "asap",
                "maybe",
                "tomorrow",
                "today",
                "tonight",
                "morning",
                "afternoon",
                "evening",
                "noon",
                "day",
                "week",
                "weekend",
                "month",
                "minutes",
                "hours",
                "monday",
                "tuesday",
                "wednesday",
                "thursday",
                "friday",
                "saturday",
                "sunday",
            ];
            let first = rest.split_whitespace().next().unwrap_or_default();
            let timed = rest.split_whitespace().any(|word| NO_NAME.contains(&word));
            let start = at + "call me ".len();
            if let Some(own) = own
                && !timed
                && !first.is_empty()
            {
                let name = own[start..].trim();
                let name = ["from now on", "please", "instead", "again", "now"]
                    .iter()
                    .fold(name, |name, tail| {
                        let cut = name.len().saturating_sub(tail.len());
                        match name.get(cut..) {
                            Some(end) if end.eq_ignore_ascii_case(tail) => name[..cut].trim_end(),
                            _ => name,
                        }
                    });
                let plain = name.split_whitespace().count() <= 3
                    && name.chars().count() <= NAME
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || " -'".contains(c));
                if plain && !name.is_empty() {
                    found.name = Some(name.into());
                }
            }
            return;
        }
        let clause = clause.strip_prefix("you can ").unwrap_or(clause);
        let ends_here = |phrases: &[&str]| {
            after(clause, phrases).is_some_and(|rest| {
                let rest = rest.trim();
                [
                    "",
                    "with me",
                    "to me",
                    "from now on",
                    "please",
                    "again",
                    "now",
                ]
                .contains(&rest)
            })
        };
        if ends_here(&[
            "be casual",
            "speak casually",
            "talk casually",
            "be less formal",
            "don't be so formal",
            "drop the formalities",
        ]) {
            found.register = Some(super::Register::Casual);
        } else if ends_here(&[
            "be formal",
            "be more formal",
            "speak formally",
            "talk formally",
            "speak politely",
            "be polite",
            "don't be so casual",
            "don't be casual",
        ]) {
            found.register = Some(super::Register::Polite);
        }
    }

    fn direct(clause: &str) -> &str {
        let mut rest = clause.trim_start_matches([' ', ',']);
        while let Some(next) = after(rest, &POLITE) {
            rest = next.trim_start_matches([' ', ',']);
        }
        rest
    }

    /// Says how the contact comes and not what it is about. Nothing but another
    /// ending can follow: "every morning" is one, "every time a build fails" and
    /// "constantly changing totals" are matters.
    fn manner(rest: &str) -> Option<&str> {
        const MANNER: [&str; 16] = [
            "on your own",
            "by yourself",
            "yourself",
            "unprompted",
            "unasked",
            "uninvited",
            "out of the blue",
            "out of nowhere",
            "without being asked",
            "without asking",
            "without me asking",
            "all the time",
            "constantly",
            "at night",
            "at work",
            "on weekends",
        ];
        const SPANS: [&str; 10] = [
            "minute", "minutes", "hour", "hours", "day", "morning", "evening", "night", "week",
            "weekend",
        ];
        if let Some(rest) = after(rest, &MANNER) {
            return Some(rest);
        }
        let (first, rest) = rest.split_once(' ')?;
        let next = |rest: &str| rest.find(' ').unwrap_or(rest.len());
        match first {
            // "every morning", "every ten minutes"
            "every" => {
                let end = next(rest);
                if SPANS.contains(&&rest[..end]) {
                    return Some(&rest[end..]);
                }
                let rest = rest.get(end + 1..)?;
                let end = next(rest);
                SPANS.contains(&&rest[..end]).then(|| &rest[end..])
            }
            // "after 8 pm", "after 20:00"
            "after" => {
                let end = next(rest);
                let hour = rest.starts_with(|c: char| c.is_ascii_digit());
                let rest = hour.then(|| rest[end..].trim_start())?;
                Some(after(rest, &["pm", "am"]).unwrap_or(rest))
            }
            _ => None,
        }
    }

    fn ends(rest: &str) -> bool {
        let rest = rest.trim_matches([' ', ',']);
        rest.is_empty()
            || manner(rest)
                .is_some_and(|more| (more.is_empty() || more.starts_with([' ', ','])) && ends(more))
            || TAIL.iter().any(|t| {
                // A whole word: "ever" is no start of "every".
                let more = rest.strip_prefix(t.trim_end());
                more.is_some_and(|more| !more.starts_with(char::is_alphanumeric))
            })
    }

    pub fn request(sentence: &str, asks: bool) -> Option<Intent> {
        let mut told = false;
        for clause in sentence.split([',']).flat_map(|c| c.split(" but ")) {
            // "She said, stop messaging me."
            if !told
                && (!asks || after(clause.trim_start(), &POLITE).is_some())
                && let Some(intent) = one(direct(clause))
            {
                return Some(intent);
            }
            told = [
                "said", "says", "say", "told me", "wrote", "asked", "if", "when",
            ]
            .iter()
            .any(|w| clause.trim_end().ends_with(w))
                || clause.trim_start().starts_with("if ");
        }
        None
    }

    fn one(clause: &str) -> Option<Intent> {
        const NOT: [&str; 6] = ["don't ", "do not ", "dont ", "never ", "quit ", "stop "];
        let whole = |phrases: &[&str]| after(clause, phrases).is_some_and(ends);
        if whole(&[
            "leave me alone",
            "leave me be",
            "do not disturb",
            "don't disturb",
            "be quiet",
            "stay quiet",
            "keep quiet",
            "i want to be left alone",
            "i want to be alone",
            "i don't want to be disturbed",
            "i don't want to be bothered",
            "let me focus",
        ]) {
            return Some(Intent::Quiet);
        }
        if whole(&["i don't want to be contacted"]) {
            return Some(Intent::Stop);
        }
        const NOUNS: [&str; 9] = [
            "check-ins",
            "check ins",
            "messages",
            "notifications",
            "pings",
            "reminders to talk",
            "texts",
            "contact",
            "contacting",
        ];
        for lead in [
            "no more ",
            "stop sending me ",
            "don't send me ",
            "do not send me ",
            "stop the ",
            "stop with the ",
        ] {
            let rest = clause.strip_prefix(lead);
            let rest = rest.map(|r| r.strip_prefix("any ").unwrap_or(r));
            if rest.and_then(|r| after(r, &NOUNS)).is_some_and(ends) {
                return Some(Intent::Stop);
            }
        }
        let rest = after(clause, &NOT)?;
        if after(
            rest,
            &["checking in", "check in", "reaching out", "reach out"],
        )
        .is_some_and(ends)
        {
            return Some(Intent::Stop);
        }
        let (verb, rest) = rest.split_once(' ')?;
        let rest = if matches!(verb, "talk" | "talking") {
            rest.strip_prefix("to ")?
        } else {
            rest
        };
        if !rest.strip_prefix("me").is_some_and(ends) {
            return None;
        }
        match verb {
            "contact" | "contacting" | "message" | "messaging" | "text" | "texting" | "ping"
            | "pinging" | "notify" | "notifying" | "talk" | "talking" => Some(Intent::Stop),
            "bother" | "bothering" | "disturb" | "disturbing" | "interrupt" | "interrupting"
            | "bug" | "bugging" => Some(Intent::Quiet),
            _ => None,
        }
    }

    /// "Always" and "never" count only at the start, where they command.
    /// "Next time" alone may mean once. It lasts only as an objection to the
    /// answer just given: "No, next time put the total first".
    pub fn lasting(sentence: &str) -> bool {
        const MARKS: [&str; 6] = [
            "from now on",
            "from here on",
            "going forward",
            "in future",
            "in the future",
            "from this point on",
        ];
        const ASKS: [&str; 35] = [
            "use ", "write ", "put ", "keep ", "answer ", "reply ", "call ", "say ", "speak ",
            "talk ", "give ", "show ", "add ", "include ", "format ", "start ", "end ", "avoid ",
            "leave ", "skip ", "stop ", "drop ", "be ", "don't ", "do not ", "always ", "never ",
            "please ", "address ", "list ", "round ", "make ", "only ", "i want ", "treat ",
        ];
        let command = |text: &str| after(text.trim_matches([' ', ',']), &ASKS).is_some();
        let objection = sentence.strip_prefix("no, ");
        if objection
            .and_then(|rest| rest.strip_prefix("next time"))
            .is_some_and(command)
        {
            return true;
        }
        let sentence = objection.unwrap_or(sentence).trim_start_matches("please ");
        if after(sentence, &["always ", "never "])
            .is_some_and(|rest| command(&format!("{rest} ")) && !rest.starts_with("mind"))
        {
            return true;
        }
        MARKS.iter().any(|mark| {
            let Some((before, rest)) = sentence.split_once(mark) else {
                return false;
            };
            if before.trim().is_empty() {
                command(rest)
            } else {
                rest.trim_matches([' ', ',']).is_empty() && command(before)
            }
        })
    }
}

mod korean {
    use super::Intent;

    /// Text without spaces, and where a word began in the original.
    struct Packed {
        text: String,
        starts: Vec<usize>,
    }

    impl Packed {
        fn new(sentence: &str) -> Self {
            let mut packed = Self {
                text: String::new(),
                starts: vec![],
            };
            let gap = |c: char| c.is_whitespace() || ",~()ㅠㅜㅋㅎ".contains(c);
            for word in sentence.split(gap).filter(|w| !w.is_empty()) {
                packed.starts.push(packed.text.len());
                packed.text.push_str(word);
            }
            packed
        }

        /// The words in front of this position.
        fn before(&self, at: usize) -> Vec<&str> {
            let mut starts = self
                .starts
                .iter()
                .copied()
                .take_while(|s| *s < at)
                .peekable();
            let mut words = vec![];
            while let Some(start) = starts.next() {
                words.push(&self.text[start..starts.peek().copied().unwrap_or(at)]);
            }
            words
        }

        /// Whether a request that stops here is finished. "…라고 했어" reports
        /// it, and "…표지판 만들어" makes it the name of something.
        fn finished(&self, at: usize) -> bool {
            const GO_ON: [&str; 27] = [
                "제발",
                "진짜",
                "정말",
                "부탁",
                "알겠",
                "알았",
                "내가",
                "제가",
                "나중에",
                "오늘",
                "지금",
                "당분간",
                "이제",
                "그냥",
                "바빠",
                "바쁘",
                "회의",
                "집중",
                "급한",
                "중요한",
                "필요하면",
                "할말",
                "고마",
                "미안",
                "죄송",
                "일단",
                "혼자",
            ];
            let rest = &self.text[at..];
            rest.is_empty()
                || (self.starts.contains(&at) && GO_ON.iter().any(|w| rest.starts_with(w)))
        }

        /// The longest of the endings here, if it finishes the request.
        fn closes(&self, at: usize, endings: &[&str]) -> bool {
            endings
                .iter()
                .any(|e| self.text[at..].starts_with(e) && self.finished(at + e.len()))
        }
    }

    /// "나를 준이라고 불러줘", "반말로 해" and "존댓말 써줘".
    pub fn address(sentence: &str, found: &mut super::Address) {
        use super::Register;
        const NAME: usize = 20;
        let words: Vec<&str> = sentence
            .split(|c: char| c.is_whitespace() || "~()ㅠㅜㅋㅎ".contains(c))
            .filter(|w| !w.is_empty())
            .collect();
        // Somebody else or a text to write is no request about this talk.
        if words.iter().any(|w| {
            someone(
                w.trim_end_matches(['한', '테', '에', '게', '는', '은', '이', '가', '를', '을']),
            ) || ["번역", "문서", "편지", "메일", "문장", "대사", "글을"]
                .iter()
                .any(|thing| w.contains(thing))
        }) {
            return;
        }
        let packed = words.concat();
        const DONT: [&str; 8] = [
            "지마",
            "지마요",
            "지마세요",
            "지말아줘",
            "지말아주세요",
            "지말아",
            "지말자",
            "지말고",
        ];
        const CALL: [&str; 12] = [
            "불러",
            "불러줘",
            "불러줘요",
            "불러주세요",
            "불러라",
            "불러주라",
            "부르세요",
            "불러봐",
            "부르면돼",
            "부르면돼요",
            "불러도돼",
            "불러도돼요",
        ];
        if let Some(at) = words
            .iter()
            .rposition(|w| w.starts_with("부르") || w.starts_with("불러"))
        {
            // "이 함수를 헬퍼라고 불러줘" names something else.
            const OURS: [&str; 26] = [
                "나를",
                "날",
                "저를",
                "절",
                "나는",
                "난",
                "저는",
                "전",
                "너는",
                "넌",
                "우리는",
                "이제는",
                "앞으로는",
                "지금은",
                "오늘은",
                "이름을",
                "이름은",
                "이제부터는",
                "지금부터는",
                "오늘부터는",
                "다음부터는",
                "둘이서는",
                "여기서는",
                "평소에는",
                "대화할땐",
                "우리끼리는",
            ];
            const THINGS: [&str; 14] = [
                "이", "그", "이건", "그건", "저건", "이거", "그거", "저거", "이걸", "그걸", "저걸",
                "얘", "걔", "쟤",
            ];
            let other = words[..at.saturating_sub(1)].iter().any(|w| {
                THINGS.contains(w) || (!OURS.contains(w) && w.ends_with(['를', '을', '은', '는']))
            });
            if other {
                return;
            }
            let verb = words[at..].concat();
            let named = at.checked_sub(1).map(|i| words[i]);
            let name = named.and_then(|w| {
                w.strip_suffix("이라고")
                    .or_else(|| w.strip_suffix("라고"))
                    .or_else(|| w.strip_suffix("으로"))
                    .or_else(|| w.strip_suffix('로'))
            });
            let verb = verb.strip_suffix("앞으로").unwrap_or(&verb);
            if let Some(name) = name.filter(|n| !n.is_empty() && n.chars().count() <= NAME) {
                if CALL.contains(&verb) {
                    found.name = Some(name.into());
                } else if verb
                    .strip_prefix("부르")
                    .is_some_and(|rest| DONT.contains(&rest))
                {
                    found.nameless = true;
                }
            }
            return;
        }
        const SPEAK: [&str; 26] = [
            "해",
            "해줘",
            "해줘요",
            "해주세요",
            "하자",
            "해요",
            "하세요",
            "해라",
            "해도돼",
            "해도돼요",
            "해도괜찮아",
            "써",
            "써줘",
            "써줘요",
            "써주세요",
            "쓰자",
            "쓰세요",
            "써도돼",
            "써도돼요",
            "써도괜찮아",
            "말해",
            "말해줘",
            "말해주세요",
            "말하자",
            "얘기해줘",
            "부탁해",
        ];
        for (nouns, register, other) in [
            (&["반말", "편한말"][..], Register::Casual, Register::Polite),
            (
                &["존댓말", "존대말", "존대", "높임말", "경어"][..],
                Register::Polite,
                Register::Casual,
            ),
        ] {
            for noun in nouns {
                let Some((_, rest)) = packed.split_once(noun) else {
                    continue;
                };
                let rest = ["으로", "로", "을", "를", "은", "는"]
                    .iter()
                    .find_map(|p| rest.strip_prefix(p))
                    .unwrap_or(rest);
                if SPEAK.contains(&rest) {
                    found.register = Some(register);
                } else if ["하", "쓰"]
                    .iter()
                    .any(|v| rest.strip_prefix(v).is_some_and(|r| DONT.contains(&r)))
                {
                    found.register = Some(other);
                }
                return;
            }
        }
        const EASE: [&str; 13] = [
            "말놓자",
            "말놔",
            "말놔도돼",
            "말놔줘",
            "말놓아줘",
            "말놓아도돼",
            "말편하게해",
            "말편하게해줘",
            "말편하게해도돼",
            "편하게말해",
            "편하게말해줘",
            "편하게말해도돼",
            "말편하게하자",
        ];
        let ease = ["우리", "이제", "이제부터", "앞으로", "그냥", "나한테"]
            .iter()
            .fold(packed.as_str(), |text, lead| {
                text.strip_prefix(lead).unwrap_or(text)
            });
        if EASE.contains(&ease) {
            found.register = Some(Register::Casual);
        }
    }

    /// Whether one of the stems here ends in a wish: "-으면 좋겠어".
    fn wishes(s: &Packed, at: usize, stems: &[&str]) -> bool {
        follows(s, at, stems, "으면", &WISH)
    }

    /// Whether a stem, the link and one of the endings finish the request.
    fn follows(s: &Packed, at: usize, stems: &[&str], link: &str, endings: &[&str]) -> bool {
        stems.iter().any(|stem| {
            s.text[at..]
                .strip_prefix(stem)
                .and_then(|rest| rest.strip_prefix(link))
                .is_some_and(|rest| s.closes(s.text.len() - rest.len(), endings))
        })
    }

    /// "안 했으면 좋겠어" and "안 해도 돼".
    fn spares(s: &Packed, at: usize) -> bool {
        s.text[at..].strip_prefix("안").is_some_and(|rest| {
            let at = s.text.len() - rest.len();
            wishes(s, at, &WISH_NONE) || follows(s, at, &MAY_SKIP, "", &FINE)
        })
    }

    /// This place and those after any words that only fill the gap.
    fn onward(s: &Packed, mut at: usize) -> Vec<usize> {
        let mut places = vec![at];
        while s.starts.contains(&at)
            && let Some(word) = FILLERS
                .iter()
                .filter(|w| **w != "그만")
                .find(|w| s.text[at..].starts_with(**w))
        {
            at += word.len();
            places.push(at);
        }
        places
    }

    /// Endings after "-지", as in "연락하지 말아 주세요".
    const DO_NOT: [&str; 33] = [
        "마",
        "마요",
        "마라",
        "마세요",
        "마셔요",
        "마셈",
        "마시오",
        "마십시오",
        "마시길",
        "말아",
        "말아요",
        "말아줘",
        "말아줘요",
        "말아주라",
        "말아주세요",
        "말아주십시오",
        "말아주시길",
        "말아주길",
        "말아주시면좋겠어요",
        "말아주시면감사하겠습니다",
        "말아주면좋겠어",
        "말아주면좋겠어요",
        "말아다오",
        "말도록",
        "말것",
        "않아도돼",
        "않아도돼요",
        "않아도됩니다",
        "않아도괜찮아",
        "않아도괜찮아요",
        "않으셔도돼요",
        "않으셔도됩니다",
        "않으셔도괜찮아요",
    ];
    /// These ask politely, with or without a question mark.
    const WOULD_YOU: [&str; 9] = [
        "말아줄래",
        "말아줄래요",
        "말아주실래요",
        "말아주시겠어요",
        "말아주시겠습니까",
        "말아줄수있어",
        "말아줄수있어요",
        "말아주실수있어요",
        "말아주실수있나요",
    ];
    /// What a soft request ends with: "…지 않았으면 좋겠어", "…지 말아줬으면 해".
    const WISH: [&str; 18] = [
        "좋겠어",
        "좋겠어요",
        "좋겠습니다",
        "좋겠다",
        "좋겠네",
        "좋겠네요",
        "좋겠는데",
        "좋겠는데요",
        "해",
        "해요",
        "합니다",
        "싶어",
        "싶어요",
        "싶습니다",
        "고맙겠어",
        "고맙겠어요",
        "고맙겠습니다",
        "감사하겠습니다",
    ];
    /// After "-지", in front of "-으면".
    const WISH_NOT: [&str; 6] = ["않았", "않으셨", "말았", "마셨", "말아줬", "말아주셨"];
    /// After "안", in front of "-으면".
    const WISH_NONE: [&str; 17] = [
        "했",
        "하셨",
        "해줬",
        "해주셨",
        "줬",
        "주셨",
        "보냈",
        "보내셨",
        "보내줬",
        "보내주셨",
        "왔",
        "물었",
        "물어보셨",
        "물어봤",
        "울렸",
        "울리셨",
        "띄웠",
    ];
    /// After "안", in front of "돼": "안 물어봐도 돼".
    const MAY_SKIP: [&str; 16] = [
        "해도",
        "하셔도",
        "해줘도",
        "해주셔도",
        "줘도",
        "주셔도",
        "보내도",
        "보내셔도",
        "보내줘도",
        "보내주셔도",
        "와도",
        "물어도",
        "물으셔도",
        "물어봐도",
        "물어보셔도",
        "울려도",
    ];
    const FINE: [&str; 6] = ["돼", "돼요", "됩니다", "괜찮아", "괜찮아요", "괜찮습니다"];
    /// "알림 꺼줘".
    const OFF: [&str; 13] = [
        "꺼",
        "꺼요",
        "꺼줘",
        "꺼줘요",
        "꺼주세요",
        "꺼주십시오",
        "꺼주라",
        "꺼라",
        "꺼놔",
        "꺼놔줘",
        "꺼둬",
        "끄세요",
        "끄자",
    ];
    const WOULD_YOU_OFF: [&str; 7] = [
        "꺼줄래",
        "꺼줄래요",
        "꺼주실래요",
        "꺼주시겠어요",
        "꺼줄수있어",
        "꺼줄수있어요",
        "꺼주실수있나요",
    ];
    /// Words that can stand between the object and its verb, as in "연락은
    /// 이제 그만", or between a recipient and the object. Longer ones first.
    const FILLERS: [&str; 38] = [
        "이제는",
        "이제",
        "이젠",
        "더이상은",
        "더이상",
        "더는",
        "이상",
        "더",
        "다시는",
        "다시",
        "당분간은",
        "당분간",
        "한동안",
        "앞으로는",
        "앞으로",
        "오늘은",
        "오늘",
        "지금은",
        "지금",
        "절대로",
        "절대",
        "먼저",
        "자꾸",
        "굳이",
        "일일이",
        "많이",
        "자주",
        "그만",
        "그냥",
        "일단",
        "제발",
        "직접",
        "따로",
        "함부로",
        "전부",
        "모두",
        "좀",
        "다",
    ];
    const NO_NEED: [&str; 10] = [
        "필요없어",
        "필요없어요",
        "필요없습니다",
        "필요없다",
        "안받고싶어",
        "안받고싶어요",
        "받고싶지않아",
        "받고싶지않아요",
        "사절",
        "금지",
    ];
    const IMPERATIVE: [&str; 28] = [
        "해",
        "해요",
        "해줘",
        "해줘요",
        "해주세요",
        "하세요",
        "하자",
        "보내",
        "보내요",
        "보내줘",
        "보내주세요",
        "보내세요",
        "걸어",
        "걸어요",
        "걸어줘",
        "걸어주세요",
        "거세요",
        "줘",
        "주세요",
        "시켜",
        "시키세요",
        "주십시오",
        "해주십시오",
        "보내주십시오",
        "하셔도돼요",
        "주셔도돼요",
        "받고싶어",
        "받고싶어요",
    ];
    const CUT: [&str; 6] = ["끊어", "끊어요", "끊어줘", "끊어주세요", "끊자", "끊어라"];
    const PARTICLES: [&str; 13] = [
        "은좀",
        "는좀",
        "을좀",
        "를좀",
        "도좀",
        "은",
        "는",
        "을",
        "를",
        "도",
        "좀",
        "같은거",
        "",
    ];

    /// What contact consists of, and the verbs that do it.
    const CONTACT: [(&str, &[&str]); 10] = [
        ("연락", &["하", "주", "드리", "보내", "오"]),
        ("메시지", &["하", "주", "보내"]),
        ("메세지", &["하", "주", "보내"]),
        ("문자", &["하", "주", "보내"]),
        ("카톡", &["하", "주", "보내"]),
        ("톡", &["하", "주", "보내"]),
        ("안부", &["묻", "보내", "전하", "인사하"]),
        ("알림", &["하", "주", "보내", "울리", "띄우"]),
        ("체크인", &["하", "보내"]),
        ("말", &["걸", "붙이", "시키"]),
    ];

    /// Every way to read "object, particle, rest" at each place.
    fn objects<'a>(s: &'a Packed, object: &'a str) -> impl Iterator<Item = (usize, usize)> + 'a {
        s.text.match_indices(object).flat_map(move |(at, _)| {
            let end = at + object.len();
            PARTICLES
                .iter()
                .filter(move |p| s.text[end..].starts_with(**p))
                .map(move |p| (at, end + p.len()))
        })
    }

    /// The end of "-지", with an optional particle, if the verb is there.
    fn negated(s: &Packed, at: usize, verb: &str) -> Vec<usize> {
        let Some(rest) = s.text[at..]
            .strip_prefix(verb)
            .and_then(|r| r.strip_prefix('지'))
        else {
            return vec![];
        };
        let end = s.text.len() - rest.len();
        ["", "는", "도", "좀", "를"]
            .iter()
            .filter(|p| rest.starts_with(**p))
            .map(|p| end + p.len())
            .collect()
    }

    fn denies(s: &Packed, at: usize, asks: bool) -> bool {
        s.closes(at, &WOULD_YOU) || (!asks && (s.closes(at, &DO_NOT) || wishes(s, at, &WISH_NOT)))
    }

    fn me(word: &str) -> bool {
        matches!(word, "나" | "저" | "내" | "제" | "우리")
    }

    /// Whether the contact is with the person. "고객한테", "엄마랑" and
    /// "사용자에게" name someone else, so the request is about other work.
    fn mine(words: &[&str]) -> bool {
        !words.iter().enumerate().any(|(i, word)| {
            let to = [
                "한테는",
                "한테도",
                "에게는",
                "에게도",
                "한테",
                "에게",
                "께",
                "한텐",
                "에겐",
            ]
            .iter()
            .find_map(|p| word.strip_suffix(p));
            // "with" can also join two clauses, so read only the nearest word.
            let with = ["이랑은", "랑은", "이랑", "랑", "하고", "과", "와"]
                .iter()
                .find_map(|p| word.strip_suffix(p))
                .filter(|_| i + 1 == words.len());
            to.or(with)
                .is_some_and(|who| !me(who) && who != "내" && !who.is_empty())
        })
    }

    /// Whether the word clearly names another person or an organization. The
    /// list is closed: an unknown word never weakens a request for quiet.
    fn someone(word: &str) -> bool {
        const ENDS: [&str; 57] = [
            "거래처",
            "협력사",
            "회사",
            "본사",
            "지사",
            "업체",
            "은행",
            "병원",
            "학교",
            "학원",
            "법원",
            "약국",
            "가게",
            "매장",
            "지점",
            "대리점",
            "기관",
            "구청",
            "시청",
            "경찰서",
            "부서",
            "사무실",
            "센터",
            "팀",
            "측",
            "그쪽",
            "단톡방",
            "상대",
            "상대방",
            "고객",
            "손님",
            "담당자",
            "직원",
            "사람",
            "친구",
            "엄마",
            "아빠",
            "어머니",
            "아버지",
            "부모님",
            "언니",
            "오빠",
            "누나",
            "동생",
            "남편",
            "아내",
            "와이프",
            "남친",
            "여친",
            "애인",
            "선생님",
            "교수님",
            "팀장",
            "부장",
            "사장",
            "팀장님",
            "걔",
        ];
        ENDS.iter().any(|end| word.ends_with(end))
    }

    /// Words about time, which can stand between a recipient and the object.
    fn moment(word: &str) -> bool {
        const TIMES: [&str; 30] = [
            "오늘", "내일", "모레", "어제", "때", "중", "날", "동안", "시간", "전", "후", "뒤",
            "주", "달", "밤", "낮", "오전", "오후", "아침", "점심", "저녁", "새벽", "요일", "휴일",
            "평일", "주말", "연휴", "이번", "다음", "회의",
        ];
        let word = ["에는", "에", "은", "는"]
            .iter()
            .find_map(|p| word.strip_suffix(p))
            .unwrap_or(word);
        TIMES.iter().any(|time| word.ends_with(time))
            || word.starts_with(|c: char| c.is_ascii_digit())
    }

    /// Whether the contact goes to or comes from somebody else: "거래처에 연락하지
    /// 마" or "친구가 연락 안 했으면 좋겠어". Another verb in between starts another
    /// clause, as in "회사에 있으니까 연락하지 마".
    fn elsewhere(words: &[&str]) -> bool {
        const TO_ME: [&str; 6] = ["나한테", "저한테", "나에게", "저에게", "내게", "제게"];
        let Some(at) = words
            .iter()
            .rposition(|w| !FILLERS.contains(w) && !TO_ME.contains(w) && !moment(w))
        else {
            return false;
        };
        // "내 회사에" can be where the person is reached.
        if at > 0 && matches!(words[at - 1], "내" | "제") {
            return false;
        }
        let word = words[at];
        matches!(word, "내가" | "제가")
            || ["에다가", "에다", "에는", "에도", "에", "이", "가"]
                .iter()
                .find_map(|p| word.strip_suffix(p))
                .is_some_and(someone)
    }

    /// Only words that can stand in front of "신경 쓰지 마" without giving it
    /// another object, such as "그건" or "이 버튼".
    fn bare(words: &[&str]) -> bool {
        const ANY: [&str; 34] = [
            "나",
            "날",
            "나를",
            "나는",
            "난",
            "나좀",
            "날좀",
            "저",
            "저를",
            "저는",
            "전",
            "내",
            "제",
            "좀",
            "이제",
            "지금",
            "지금은",
            "당분간",
            "당분간은",
            "오늘",
            "오늘은",
            "그냥",
            "잠시",
            "잠깐",
            "제발",
            "더이상",
            "한동안",
            "앞으로",
            "앞으로는",
            "일단",
            "나한테",
            "저한테",
            "내일까지",
            "진짜",
        ];
        words.iter().all(|w| ANY.contains(w))
            || words.last().is_some_and(|w| {
                ["니까", "라서", "어서", "아서", "는데", "은데", "고"]
                    .iter()
                    .any(|e| w.ends_with(e))
            })
    }

    pub fn request(sentence: &str, asks: bool) -> Option<Intent> {
        let s = Packed::new(sentence);
        if contact(&s, asks) {
            return Some(Intent::Stop);
        }
        quiet(&s, asks).then_some(Intent::Quiet)
    }

    fn contact(s: &Packed, asks: bool) -> bool {
        for (object, verbs) in CONTACT {
            for (at, end) in objects(s, object) {
                // "거짓말" and "양말" are other words, and "정말" is none.
                if object == "말"
                    && !s.starts.contains(&at)
                    && !s
                        .before(at)
                        .last()
                        .is_some_and(|w| w.ends_with("먼저") || w.ends_with("그만"))
                {
                    continue;
                }
                let words = s.before(at);
                if !mine(&words) || elsewhere(&words) {
                    continue;
                }
                if onward(s, end)
                    .into_iter()
                    .any(|end| ends_contact(s, object, verbs, end, asks))
                {
                    return true;
                }
                if asks {
                    continue;
                }
                let prefix = words.concat();
                if (prefix.ends_with("그만") || prefix.ends_with("그만좀"))
                    && (s.closes(end, &IMPERATIVE) || wishes(s, end, &WISH_NONE))
                {
                    return true;
                }
            }
        }
        // "알림 좀 꺼줘". "카톡 알림 꺼줘" is about another program.
        objects(s, "알림").any(|(at, end)| {
            bare(&s.before(at))
                && onward(s, end).into_iter().any(|end| {
                    s.closes(end, &WOULD_YOU_OFF)
                        || (!asks
                            && (s.closes(end, &OFF) || wishes(s, end, &["껐", "꺼줬", "꺼주셨"])))
                })
        })
    }

    /// Whether what follows the object here asks for it to end.
    fn ends_contact(s: &Packed, object: &str, verbs: &[&str], end: usize, asks: bool) -> bool {
        if verbs
            .iter()
            .flat_map(|verb| negated(s, end, verb))
            .any(|stem| denies(s, stem, asks))
        {
            return true;
        }
        if asks {
            return false;
        }
        if object == "말" {
            if s.text[end..].strip_prefix("안").is_some_and(|rest| {
                wishes(
                    s,
                    s.text.len() - rest.len(),
                    &["걸었", "거셨", "걸어줬", "걸어주셨", "시켰", "시키셨"],
                )
            }) {
                return true;
            }
        } else if s.closes(end, &NO_NEED)
            || spares(s, end)
            || (object == "연락" && s.closes(end, &CUT))
        {
            return true;
        }
        // "연락 그만해" and "연락은 이제 그만 주세요".
        s.text[end..].strip_prefix("그만").is_some_and(|rest| {
            let rest = rest.strip_prefix('좀').unwrap_or(rest);
            let stop = s.text.len() - rest.len();
            s.finished(stop) || s.closes(stop, &IMPERATIVE) || wishes(s, stop, &WISH_NONE)
        })
    }

    fn quiet(s: &Packed, asks: bool) -> bool {
        let verb = |object: &str, verbs: &[&str], alone: bool| {
            objects(s, object).any(|(at, end)| {
                let words = s.before(at);
                (!alone || bare(&words))
                    && mine(&words)
                    && verbs
                        .iter()
                        .flat_map(|verb| negated(s, end, verb))
                        .any(|stem| {
                            denies(s, stem, asks)
                                // "방해하지 말고 조용히 있어"
                                || (!asks && s.text[stem..].starts_with("말고"))
                        })
            })
        };
        if verb("방해", &["하", "되게하"], false)
            || verb("귀찮게", &["하", "굴"], true)
            || verb("신경", &["쓰", "써주"], true)
            || verb("건드리", &[""], true)
        {
            return true;
        }
        if asks {
            return false;
        }
        const HUSH: [&str; 17] = [
            "해",
            "해요",
            "해줘",
            "해줘요",
            "해주세요",
            "해주십시오",
            "해주라",
            "하세요",
            "해라",
            "하자",
            "있어",
            "있어요",
            "있어줘",
            "있어줘요",
            "있어주세요",
            "있으세요",
            "부탁해",
        ];
        const ALONE: [&str; 10] = [
            "있고싶어",
            "있고싶어요",
            "있고싶습니다",
            "있게해줘",
            "있게해주세요",
            "있을게",
            "있을래",
            "둬",
            "두세요",
            "내버려둬",
        ];
        const LET_BE: [&str; 9] = [
            "둬",
            "둬요",
            "둬줘",
            "두세요",
            "두라",
            "둬라",
            "둬주세요",
            "두십시오",
            "두면좋겠어",
        ];
        let any = |stem: &str, endings: &[&str], alone: bool| {
            objects(s, stem)
                .any(|(at, end)| (!alone || bare(&s.before(at))) && s.closes(end, endings))
        };
        any("조용히", &HUSH, false)
            || any("혼자", &ALONE, false)
            || any("내버려", &LET_BE, true)
            || any("가만히", &LET_BE, true)
            || any(
                "방해금지",
                &["", "야", "예요", "입니다", "부탁", "부탁해", "부탁해요"],
                false,
            )
            || any("방해", &["그만해", "그만해줘"], false)
            || objects(s, "방해").any(|(_, end)| spares(s, end))
    }

    /// "앞으로 남편이 도와줬으면 해". Another verb in between closes a clause that
    /// only describes: "회사에서 쓰는 용어로 답해줬으면 해".
    fn hopes_of(words: &[&str], who: fn(&str) -> bool) -> bool {
        // Verb endings only. "편지는", "보고서" and "라면" are things.
        const CLAUSE: [&str; 40] = [
            "이해하게",
            "알게",
            "있게",
            "보게",
            "쉽게",
            "도록",
            "어보는",
            "주는",
            "쓰는",
            "읽는",
            "하는",
            "있는",
            "없는",
            "보내는",
            "받는",
            "부르는",
            "듣는",
            "만드는",
            "모르는",
            "던",
            "니까",
            "지만",
            "듯이",
            "어서",
            "아서",
            "해서",
            "데서",
            "면서",
            "라서",
            "워서",
            "려서",
            "는데",
            "은데",
            "인데",
            "한데",
            "으면",
            "하면",
            "되면",
            "오면",
            "보면",
        ];
        const SHORT_VERBS: [&str; 13] = [
            "보는", "아는", "사는", "오는", "가는", "준", "쓴", "한", "본", "말한", "보낸", "만든",
            "고른",
        ];
        // The wish itself, as in "해줬으면 좋겠어", is the last word in "면".
        let wish = words.iter().rposition(|w| w.contains('면'));
        let words = &words[..wish.unwrap_or(words.len())];
        words.iter().rposition(|w| who(w)).is_some_and(|at| {
            !words[at + 1..]
                .iter()
                .any(|w| SHORT_VERBS.contains(w) || CLAUSE.iter().any(|end| w.ends_with(end)))
        })
    }

    /// "남편이", "고객께서" or "회사에서", as the one who acts.
    fn others(word: &str) -> bool {
        word.ends_with("께서")
            || ["이", "가", "에서"]
                .iter()
                .find_map(|p| word.strip_suffix(p))
                .is_some_and(someone)
    }

    fn myself(word: &str) -> bool {
        matches!(
            word,
            "내가" | "제가" | "나도" | "저도" | "우리가" | "저희가"
        )
    }

    /// What stands in front of "-면 좋겠어".
    fn wished(packed: &str) -> Option<&str> {
        WISH.iter()
            .find_map(|wish| packed.strip_suffix(wish)?.strip_suffix('면'))
    }

    /// A wish about the agent's answers, as the plain request it stands for:
    /// "이모지 안 썼으면 좋겠어" or "이모지는 빼줬으면 해". "앞으로 안 아팠으면 좋겠어"
    /// is a hope about life and "남편이 도와줬으면 좋겠어" about somebody else.
    fn softened(words: &[&str], rest: &str) -> Option<String> {
        const WRITING: [&str; 26] = [
            "썼",
            "쓰셨",
            "적었",
            "적으셨",
            "불렀",
            "부르셨",
            "넣었",
            "넣으셨",
            "뺐",
            "빼셨",
            "붙였",
            "붙이셨",
            "달았",
            "섞었",
            "섞으셨",
            "줄였",
            "줄이셨",
            "바꿨",
            "바꾸셨",
            "말했",
            "말하셨",
            "말씀하셨",
            "답했",
            "답하셨",
            "답변했",
            "답변하셨",
        ];
        /// In front of "-지 않았으면" and "-지 말았으면".
        const STEMS: [&str; 10] = [
            "쓰", "적", "부르", "넣", "빼", "붙이", "달", "섞", "줄이", "바꾸",
        ];
        /// With "하다", what the agent does when it answers.
        const TALK: [&str; 22] = [
            "말로",
            "말",
            "답",
            "답변",
            "대답",
            "사용",
            "설명",
            "요약",
            "정리",
            "반복",
            "표시",
            "번역",
            "생략",
            "추가",
            "포함",
            "인사",
            "사과",
            "질문",
            "추천",
            "농담",
            "칭찬",
            "이야기",
        ];
        /// "돈 안 썼으면" and "신경 안 썼으면" are not about writing.
        const SPENT: [&str; 4] = ["돈", "신경", "힘", "마음"];
        // "빼줬으면 해", "말아주시면 좋겠어요": asked of the listener.
        let asked = ["줬으", "주셨으", "주시", "주"]
            .iter()
            .find_map(|end| rest.strip_suffix(end));
        if let Some(stem) = asked {
            return Some(format!("{stem}줘"));
        }
        // "앞으로 내가 편지를 자주 썼으면": the person means to do it. Asked as a
        // favor, as in "내가 준 양식으로 써줬으면", it is still the listener's.
        if hopes_of(words, myself) {
            return None;
        }
        let done = rest.strip_suffix('으')?;
        // "짧게 했으면", but not "앞으로 했으면".
        let manner = words
            .iter()
            .position(|w| w.starts_with("했으면"))
            .and_then(|at| words.get(at.checked_sub(1)?))
            .is_some_and(|w| w.ends_with('게') || (w.ends_with('로') && !w.starts_with("앞으로")));
        let talk = |text: &str| {
            let text = text.strip_suffix('안').unwrap_or(text);
            let text = ["은", "는", "을", "를", "도", "좀"]
                .iter()
                .find_map(|p| text.strip_suffix(p))
                .unwrap_or(text);
            TALK.iter().any(|noun| text.ends_with(noun))
        };
        let denied = ["않았", "않으셨", "말았", "마셨"]
            .iter()
            .find_map(|end| done.strip_suffix(end)?.strip_suffix('지'));
        let fits = match denied {
            Some(verb) => {
                STEMS.iter().any(|stem| verb.ends_with(stem))
                    || verb.strip_suffix('하').is_some_and(talk)
            }
            None => {
                WRITING.iter().any(|verb| done.ends_with(verb))
                    || ["했", "하셨"]
                        .iter()
                        .find_map(|end| done.strip_suffix(end))
                        .is_some_and(talk)
            }
        };
        let spent = words.iter().any(|w| {
            SPENT.iter().any(|noun| {
                w.strip_prefix(noun)
                    .is_some_and(|p| ["", "은", "는", "을", "를", "도"].contains(&p))
            })
        });
        ((fits || manner) && !spent).then(|| {
            // Back to "추천해줘", so that a one-off request is still seen as one.
            let done = ["하셨", "했"]
                .iter()
                .find_map(|end| done.strip_suffix(end))
                .map_or_else(|| done.to_owned(), |stem| format!("{stem}해"));
            format!("{done}줘")
        })
    }

    /// A word that makes a request last, and a verb that asks for it.
    pub fn lasting(sentence: &str) -> bool {
        const MARKS: [&str; 13] = [
            "앞으로",
            "앞으로는",
            "앞으론",
            "다음부터",
            "다음부터는",
            "다음부턴",
            "이제부터",
            "이제부터는",
            "이제부턴",
            "지금부터",
            "항상",
            "언제나",
            "매번",
        ];
        const ASKS: [&str; 24] = [
            "줘",
            "줘요",
            "주세요",
            "주십시오",
            "주라",
            "주시고요",
            "세요",
            "십시오",
            "지마",
            "지마요",
            "지마라",
            "지말고",
            "지말고요",
            "지말아줘",
            "지말아주세요",
            "지말아",
            "해",
            "해라",
            "써",
            "써라",
            "불러",
            "말해",
            "빼",
            "바꿔",
        ];
        /// "앞으로" is also "ahead", and "앞으로의 계획" is a topic.
        const AHEAD: [&str; 22] = [
            "나올",
            "있을",
            "할",
            "될",
            "올",
            "다가올",
            "남은",
            "생길",
            "계획",
            "일정",
            "전망",
            "예정",
            "뭐",
            "뭘",
            "무엇",
            "무슨",
            "어떻게",
            "어떤",
            "어디",
            "몇",
            "며칠",
            "일주일",
        ];
        /// These usually ask for one answer, unless a manner comes with them.
        const ONCE: [&str; 13] = [
            "알려",
            "추천해",
            "찾아",
            "정리해",
            "설명해",
            "보여",
            "예측해",
            "계산해",
            "번역해",
            "요약해",
            "검색해",
            "확인해",
            "골라",
        ];
        const MANNER: [&str; 9] = [
            "로", "로만", "게", "게만", "처럼", "만", "씩", "대로", "없이",
        ];
        let words: Vec<&str> = sentence
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|w| !w.is_empty())
            .collect();
        let Some(at) = words.iter().position(|w| MARKS.contains(w)) else {
            return false;
        };
        let rest = &words[at + 1..];
        if words[at].starts_with('앞')
            && rest.first().is_some_and(|w| {
                w.starts_with(|c: char| c.is_ascii_digit())
                    || AHEAD.iter().any(|a| w.starts_with(a))
            })
        {
            return false;
        }
        // "항상" can also tell how often something happens: "항상 나는데".
        const TELLS: [&str; 7] = ["는데", "은데", "는", "은", "서", "니까", "길래"];
        if ["항상", "언제나", "매번"].contains(&words[at])
            && rest[..rest.len().saturating_sub(1)]
                .iter()
                .any(|w| TELLS.iter().any(|end| w.ends_with(end)))
        {
            return false;
        }
        let mut packed: String = words.concat();
        if packed.ends_with("잘부탁해") {
            return false;
        }
        if let Some(wish) = wished(&packed) {
            if hopes_of(&words, others) {
                return false;
            }
            if let Some(plain) = softened(&words, wish) {
                packed = plain;
            }
        }
        let asks = ASKS.iter().any(|e| packed.ends_with(e));
        let one_off = ONCE.iter().any(|verb| {
            packed
                .rsplit_once(verb)
                .is_some_and(|(_, end)| end.chars().count() <= 4)
        });
        let manner = words
            .iter()
            .any(|w| !MARKS.contains(w) && MANNER.iter().any(|m| w.ends_with(m)));
        // "지금부터 빌드 시작해" starts a task.
        asks && (manner || !(one_off || words[at] == "지금부터"))
    }
}
