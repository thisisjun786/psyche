// SPDX-License-Identifier: MIT
//! What a message says about being contacted, and whether it sets a standing
//! correction. Fixed rules in English and Korean, so that a request for quiet
//! never waits for a model. Doubt is never a stop and never a correction.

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
    const HINTS: [&str; 26] = [
        "stop",
        "contact",
        "check in",
        "check-in",
        "reach out",
        "leave me",
        "disturb",
        "bother",
        "interrupt",
        "messag",
        "ping me",
        "연락",
        "안부",
        "그만",
        "말걸",
        "말을걸",
        "말시키",
        "방해",
        "조용",
        "신경쓰",
        "알림",
        "건드리",
        "내버려",
        "귀찮",
        "혼자있",
        "메시지",
    ];
    let packed: String = text.split_whitespace().collect();
    found.unwrap_or_else(|| {
        if HINTS
            .iter()
            .any(|hint| text.contains(hint) || (!hint.is_ascii() && packed.contains(hint)))
        {
            Intent::Unclear
        } else {
            Intent::Reply
        }
    })
}

/// Whether the person asks for a lasting change in how the agent answers, as
/// in "From now on, write prices with commas". The host keeps their words.
/// A one-off request, a question, a quotation or a request for quiet is not.
pub fn correction(words: &str) -> bool {
    let text = plain(words);
    if text.chars().count() > SHORT
        || text.contains('?')
        || text.contains(QUOTES)
        || matches!(intent(words), Intent::Stop | Intent::Quiet)
    {
        return false;
    }
    sentences(&text)
        .iter()
        .any(|(sentence, _)| korean::lasting(sentence) || english::lasting(sentence))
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
fn sentences(text: &str) -> Vec<(String, bool)> {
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

    fn direct(clause: &str) -> &str {
        let mut rest = clause.trim_start_matches([' ', ',']);
        while let Some(next) = after(rest, &POLITE) {
            rest = next.trim_start_matches([' ', ',']);
        }
        rest
    }

    fn ends(rest: &str) -> bool {
        let rest = rest.trim_matches([' ', ',']);
        rest.is_empty()
            || TAIL
                .iter()
                .any(|t| rest.starts_with(t) || rest == t.trim_end())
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
        const ASKS: [&str; 34] = [
            "use ", "write ", "put ", "keep ", "answer ", "reply ", "call ", "say ", "speak ",
            "talk ", "give ", "show ", "add ", "include ", "format ", "start ", "end ", "avoid ",
            "leave ", "skip ", "stop ", "drop ", "be ", "don't ", "do not ", "always ", "never ",
            "please ", "address ", "list ", "round ", "make ", "only ", "i want ",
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

    /// Endings after "-지", as in "연락하지 말아 주세요".
    const DO_NOT: [&str; 41] = [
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
        "않았으면좋겠어",
        "않았으면좋겠어요",
        "않았으면좋겠습니다",
        "않았으면해",
        "않았으면해요",
        "않았으면합니다",
        "말았으면좋겠어",
        "말았으면좋겠어요",
        "말았으면해",
        "말았으면해요",
        "않아도돼",
        "않아도돼요",
        "않아도됩니다",
        "않아도괜찮아",
        "않아도괜찮아요",
        "않으셔도돼요",
    ];
    /// These ask politely, with or without a question mark.
    const WOULD_YOU: [&str; 5] = [
        "말아줄래",
        "말아줄래요",
        "말아주실래요",
        "말아주시겠어요",
        "말아주시겠습니까",
    ];
    const NO_NEED: [&str; 17] = [
        "필요없어",
        "필요없어요",
        "필요없습니다",
        "필요없다",
        "안해도돼",
        "안해도돼요",
        "안해도됩니다",
        "안해줘도돼",
        "안보내도돼",
        "안보내도돼요",
        "안했으면좋겠어",
        "안했으면좋겠어요",
        "안했으면해",
        "안왔으면좋겠어",
        "안왔으면좋겠어요",
        "사절",
        "금지",
    ];
    const IMPERATIVE: [&str; 21] = [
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
        s.closes(at, &WOULD_YOU) || (!asks && s.closes(at, &DO_NOT))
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
                if !mine(&words) {
                    continue;
                }
                if verbs
                    .iter()
                    .flat_map(|verb| negated(s, end, verb))
                    .any(|stem| denies(s, stem, asks))
                {
                    return true;
                }
                if asks {
                    continue;
                }
                if object != "말"
                    && (s.closes(end, &NO_NEED) || (object == "연락" && s.closes(end, &CUT)))
                {
                    return true;
                }
                // "연락 그만해" and "그만 좀 연락해".
                if let Some(rest) = s.text[end..].strip_prefix("그만") {
                    let stop = s.text.len() - rest.len();
                    let stop = stop
                        + if rest.starts_with('좀') {
                            "좀".len()
                        } else {
                            0
                        };
                    if s.finished(stop) || s.closes(stop, &IMPERATIVE) {
                        return true;
                    }
                }
                let prefix = words.concat();
                if (prefix.ends_with("그만") || prefix.ends_with("그만좀"))
                    && s.closes(end, &IMPERATIVE)
                {
                    return true;
                }
            }
        }
        false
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
            || any(
                "방해",
                &[
                    "안했으면좋겠어",
                    "안했으면좋겠어요",
                    "안했으면해",
                    "그만해",
                    "그만해줘",
                ],
                false,
            )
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
        let packed: String = words.concat();
        let asks = ASKS.iter().any(|e| packed.ends_with(e));
        let one_off = ONCE.iter().any(|verb| {
            packed
                .rsplit_once(verb)
                .is_some_and(|(_, end)| end.chars().count() <= 4)
        });
        let manner = words
            .iter()
            .any(|w| !MARKS.contains(w) && MANNER.iter().any(|m| w.ends_with(m)));
        asks && (!one_off || manner)
    }
}
