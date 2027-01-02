// SPDX-License-Identifier: AGPL-3.0-only
//! The question as the word search should read it. Both views index plain
//! lower-case words, so grammar is handled once here and never in an index.
use std::collections::BTreeSet;

/// Closed-class English words. In a small memory they can be rarer than the
/// subject of the question, so frequency alone cannot discount them.
const GRAMMAR: &[&str] = &[
    "a", "about", "after", "all", "also", "am", "an", "and", "any", "are", "as", "at", "be",
    "been", "before", "between", "both", "but", "by", "can", "could", "did", "do", "does", "each",
    "for", "from", "had", "has", "have", "he", "her", "his", "how", "i", "if", "in", "into", "is",
    "it", "its", "many", "me", "much", "my", "of", "on", "or", "our", "s", "she", "should", "so",
    "than", "that", "the", "their", "them", "then", "there", "these", "they", "this", "those",
    "to", "us", "was", "we", "were", "what", "when", "where", "which", "who", "whom", "whose",
    "why", "will", "with", "would", "you", "your",
];

const VOWELS: [char; 5] = ['a', 'e', 'i', 'o', 'u'];

/// Words that say what kind of answer is wanted or that it is about today.
/// "What is the name of the cat?" is about the cat, and "now" is in "for now".
const ASKING: &[&str] = &["currently", "name", "names", "now", "nowadays", "still"];

pub(in crate::mind) fn grammar(word: &str) -> bool {
    GRAMMAR.contains(&word) || ASKING.contains(&word)
}

/// Regular English endings only. A form that no memory contains costs
/// nothing, and an irregular word still matches itself.
fn inflections(word: &str, out: &mut BTreeSet<String>) {
    if word.len() < 3 || !word.bytes().all(|b| b.is_ascii_lowercase()) {
        return;
    }
    let mut stems = BTreeSet::from([word.to_owned()]);
    if let Some(stem) = word.strip_suffix("ies") {
        stems.insert(format!("{stem}y"));
    }
    if let Some(stem) = word.strip_suffix("ied") {
        stems.insert(format!("{stem}y"));
    }
    for ending in ["ing", "ed", "es", "s"] {
        let Some(stem) = word.strip_suffix(ending) else {
            continue;
        };
        // "bus", "glass" and "red" end like inflected words but are not.
        if stem.len() < 3 || (ending == "s" && stem.ends_with(['s', 'u', 'i'])) {
            continue;
        }
        stems.insert(stem.to_owned());
        if ending != "s" {
            stems.insert(format!("{stem}e"));
            let mut tail = stem.chars().rev();
            if let (Some(a), Some(b)) = (tail.next(), tail.next())
                && a == b
                && !VOWELS.contains(&a)
            {
                stems.insert(stem[..stem.len() - 1].to_owned());
            }
        }
    }
    for stem in stems {
        let short = stem.strip_suffix('e').unwrap_or(&stem);
        out.insert(format!("{stem}s"));
        out.insert(format!("{short}ed"));
        out.insert(format!("{short}ing"));
        if let Some(root) = stem.strip_suffix('y')
            && !root.ends_with(VOWELS)
        {
            out.insert(format!("{root}ies"));
            out.insert(format!("{root}ied"));
        }
        out.insert(stem);
    }
}

/// A word with the regular English forms it may take.
pub(in crate::mind) fn forms(word: &str) -> BTreeSet<String> {
    let mut forms = BTreeSet::from([word.to_owned()]);
    inflections(word, &mut forms);
    forms
}

/// "I'm" and "what's" are grammar, "Nadia's" is Nadia and "don't" is "do".
fn uncontracted(token: &str) -> &str {
    let end = token.trim_end_matches(|c: char| !c.is_alphanumeric());
    let Some((head, tail)) = end.rsplit_once(['\'', '\u{2019}']) else {
        return token;
    };
    match tail.to_ascii_lowercase().as_str() {
        "s" | "m" | "re" | "ve" | "ll" | "d" => head,
        "t" => head.strip_suffix(['n', 'N']).unwrap_or(head),
        _ => token,
    }
}

/// Verbs that open an instruction about the reply.
const REPLY: &[&str] = &[
    "answer", "format", "give", "keep", "just", "only", "please", "reply", "respond", "return",
    "state", "use", "write",
];

/// What such an instruction may speak of: the shape of an answer. Any other
/// word, as in "Give her address too", is something to look up.
const SHAPE: &[&str] = &[
    "a", "an", "and", "answer", "as", "brief", "briefly", "date", "day", "digit", "digits",
    "exact", "figure", "first", "format", "full", "in", "it", "just", "last", "me", "month",
    "name", "number", "numeral", "numerals", "of", "one", "only", "phrase", "please", "plural",
    "sentence", "short", "single", "singular", "title", "the", "time", "two", "unit", "units",
    "weekday", "with", "word", "words", "year", "your",
];

/// Korean says the same at the end of a sentence.
const REPLY_KO: &[&str] = &[
    "답해",
    "답해줘",
    "답해주세요",
    "답변해줘",
    "대답해줘",
    "써줘",
    "적어줘",
];
const SHAPE_KO: &[&str] = &[
    "간단히",
    "날짜로",
    "날짜만",
    "단어로",
    "숫자로",
    "숫자만",
    "이름만",
    "짧게",
    "한",
];

/// The question without instructions about the shape of its answer. In "When
/// is the audition? Give the month and day, like March 5." neither March nor
/// a month is what is being asked about.
#[must_use]
pub fn asked(question: &str) -> String {
    let mut kept = String::with_capacity(question.len());
    let mut asked = false;
    for sentence in question.split_inclusive(['?', '.', '!', '\n', '\u{ff1f}', '\u{3002}']) {
        let question = sentence.trim_end().ends_with(['?', '\u{ff1f}']);
        if question || !asked || !shapes(sentence) {
            kept.push_str(sentence);
        }
        asked |= question;
    }
    kept
}

fn shapes(sentence: &str) -> bool {
    let words: Vec<_> = sentence
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    // "Like March 5" after the shape it is an example of. A date is a condition.
    let example = words.iter().position(|w| w == "like" || w == "example");
    let words = &words[..example.unwrap_or(words.len())];
    if example.is_some() && words.iter().all(|w| REPLY.contains(&w.as_str()))
        || words.windows(2).any(|w| w[0] == "last" && w[1] != "name")
    {
        return false;
    }
    let of = |list: &[&str], word: &String| list.contains(&word.as_str());
    match words {
        [first, rest @ ..] if of(REPLY, first) => rest.iter().all(|w| of(SHAPE, w) || of(REPLY, w)),
        [rest @ .., last] if of(REPLY_KO, last) => rest.iter().all(|w| of(SHAPE_KO, w)),
        _ => false,
    }
}

/// The question without the verb of "What is my cat called?". There it only
/// asks for a name. In "What time was she called?" or "the man I called" it
/// is what happened.
fn unnamed(question: &str) -> String {
    const CALLERS: &[&str] = &["he", "i", "she", "that", "they", "we", "who", "you"];
    let mut kept = String::with_capacity(question.len());
    for sentence in question.split_inclusive(['?', '.', '!', '\n', '\u{ff1f}']) {
        let words: Vec<_> = sentence
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect();
        let words: Vec<_> = words.iter().map(String::as_str).collect();
        let naming = matches!(
            words.as_slice(),
            ["what", "is" | "s" | "was" | "are" | "were", .., by, "called" | "named"]
                if !CALLERS.contains(by)
        );
        let end = sentence.trim_end_matches(|c: char| !c.is_alphanumeric());
        if let (true, Some((head, _))) = (naming, end.rsplit_once(char::is_whitespace)) {
            kept.push_str(head);
            kept.push_str(&sentence[end.len()..]);
        } else {
            kept.push_str(sentence);
        }
    }
    kept
}

/// Verbs that make "the order" a purchase, as in "the order I placed".
const TRADED: &[&str] = &[
    "arrive",
    "arrived",
    "bought",
    "cancel",
    "cancelled",
    "canceled",
    "cost",
    "delivered",
    "paid",
    "place",
    "placed",
    "receive",
    "received",
    "refunded",
    "return",
    "returned",
    "ship",
    "shipped",
];

/// The two ends of "from earliest to latest".
const ENDS: &[&str] = &[
    "earliest", "first", "last", "latest", "newest", "oldest", "recent",
];

/// Which words of one sentence only ask for a sequence. "In what order did I
/// visit them?" is about the visits, but "What did I order?" is about an order.
fn sequencing(words: &[&str]) -> Vec<bool> {
    const ORDER: &[&str] = &["order", "sequence"];
    // "I got the right order" is about a purchase, "in the right order" is not.
    const KINDS: &[&str] = &[
        "ascending",
        "chronologic",
        "chronological",
        "correct",
        "date",
        "descending",
        "reverse",
        "right",
        "same",
        "temporal",
        "time",
    ];
    const ARRANGE: &[&str] = &[
        "arrange", "give", "list", "name", "order", "put", "rank", "show", "sort", "tell",
    ];
    const EXTREMES: &[&str] = &["earliest", "latest", "newest", "oldest", "recent"];
    const MEASURES: &[&str] = &["date", "month", "time", "when", "year"];
    /// What can follow a range. A noun would make "the last train" of its end.
    const AFTER: &[&str] = &[
        "and",
        "before",
        "by",
        "in",
        "including",
        "on",
        "since",
        "with",
    ];
    let is = |at: usize, list: &[&str]| words.get(at).is_some_and(|w| list.contains(w));
    let mut glue = vec![false; words.len()];
    // "from the earliest to the most recent", "oldest first"
    for at in 0..words.len() {
        if !is(at, ENDS) {
            continue;
        }
        let most = at > 0 && is(at - 1, &["most"]);
        let start = at - usize::from(most);
        let mut to = at + 1;
        if is(to, &["to", "through", "until"]) {
            to += 1;
            let bare = to;
            while is(to, &["the", "most"]) {
                to += 1;
            }
            // In "the first to last a year", "last" is a verb.
            let from = |n: usize| start >= n && is(start - n, &["from"]);
            let framed = from(1) || from(2) && is(start - 1, &["the"]);
            let range = framed
                || to > bare && is(to + 1, AFTER)
                || to + 1 == words.len()
                || is(at, EXTREMES) && is(to, EXTREMES);
            if is(to, ENDS) && words[to] != words[at] && range {
                glue[start..=to].fill(true);
            }
        } else if is(at, EXTREMES) && is(to, &["first", "last"]) && to + 1 == words.len() {
            glue[start..=to].fill(true);
        }
    }
    let range = glue.contains(&true);
    let traded = words.iter().any(|w| TRADED.contains(w));
    // The request that opens the sentence, past "please" and "can you".
    let opening = words
        .iter()
        .position(|w| !["can", "could", "please", "would", "you"].contains(w))
        .unwrap_or(0);
    let arranges = is(opening, ARRANGE);
    for at in 0..words.len() {
        if !is(at, ORDER) {
            continue;
        }
        let kind = at > 0 && is(at - 1, KINDS);
        let from = at - usize::from(kind);
        let before = |n: usize, list: &[&str]| from >= n && is(from - n, list);
        let the = before(1, &["the"]);
        let within = before(1, &["in"]) || the && before(2, &["in"]);
        let asked = before(1, &["what", "which"]) && before(2, &["in"]);
        // "What came in order 4471?" names one order, and "order form" a thing.
        let numbered = words.get(at + 1).is_some_and(|w| {
            w.starts_with(|c: char| c.is_ascii_digit())
                || ["confirmation", "form", "id", "no", "number"].contains(w)
        });
        let bare = !kind && before(1, &["in"]) && !numbered;
        // "What is the order of the trips?", but not "of flowers I placed".
        let listed = the
            && is(at + 1, &["of"])
            && (range || !traded)
            && (range || arranges || before(3, &["what"]) && before(2, &["is", "s", "was"]));
        // "List them in the order I saw them", but not "Show me what was in the order".
        let told = the
            && before(2, &["in"])
            && !before(3, &["came", "else", "included", "is", "was", "were"])
            && arranges
            && !traded;
        let relative = the && is(at + 1, &["in"]) && is(at + 2, &["which"]);
        if kind && within || asked || bare || listed || told || relative {
            glue[from..=at].fill(true);
        }
    }
    for (at, word) in words.iter().enumerate() {
        glue[at] |= *word == "chronologically";
    }
    // "What did I learn about sorting in ascending order?" is about sequences.
    // "What do I know about my trips, in chronological order?" is about trips.
    if !arranges && let Some(about) = words.iter().position(|w| *w == "about") {
        const SORTING: &[&str] = &[
            "arranging",
            "counting",
            "listing",
            "ordering",
            "putting",
            "ranking",
            "sorting",
        ];
        let rest = about + 1..words.len();
        let first = rest.clone().find(|&at| glue[at]).unwrap_or(words.len());
        let mut between = rest.start..first;
        let direct = between
            .clone()
            .all(|at| is(at, &["a", "from", "in", "the"]));
        if direct || between.any(|at| is(at, SORTING)) {
            glue[rest].fill(false);
        }
    }
    // "Order these by date" and "List them, oldest first" name no subject.
    // "Order the shoes again" does.
    let measured = (opening + 1..words.len()).any(|at| is(at, &["by"]) && is(at + 1, MEASURES));
    if arranges && (glue.contains(&true) || words[opening] == "order" && measured) {
        glue[opening] = true;
    }
    glue
}

/// The question without the words that only ask for a sequence.
fn unordered(question: &str) -> String {
    let mut kept = String::with_capacity(question.len());
    for sentence in question.split_inclusive(['?', '.', '!', '\n', '\u{ff1f}']) {
        let lower = sentence.to_ascii_lowercase();
        let mut places = Vec::new();
        let mut start = None;
        for (at, c) in lower.char_indices().chain([(lower.len(), ' ')]) {
            match (c.is_alphanumeric(), start) {
                (true, None) => start = Some(at),
                (false, Some(from)) => {
                    places.push(from..at);
                    start = None;
                }
                _ => {}
            }
        }
        let words: Vec<_> = places.iter().map(|at| &lower[at.clone()]).collect();
        let mut from = 0;
        for (place, _) in places
            .iter()
            .zip(sequencing(&words))
            .filter(|(_, glue)| *glue)
        {
            kept.push_str(&sentence[from..place.start]);
            from = place.end;
        }
        kept.push_str(&sentence[from..]);
    }
    kept
}

/// Lower-case words in order. Grammar and punctuation leave a gap.
fn content(text: &str) -> Vec<Option<String>> {
    text.split_whitespace()
        .flat_map(|token| {
            let open = token.ends_with(|c: char| !c.is_alphanumeric());
            let mut words: Vec<_> = uncontracted(token)
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(|w| Some(w.to_lowercase()).filter(|w| !grammar(w)))
                .collect();
            if open {
                words.push(None);
            }
            words
        })
        .collect()
}

/// Each subject of the question with the regular forms it may take.
pub(super) fn subjects(question: &str) -> Vec<BTreeSet<String>> {
    let mut seen = BTreeSet::new();
    content(&unnamed(&unordered(question)))
        .into_iter()
        .flatten()
        .filter(|word| seen.insert(word.clone()))
        .map(|word| forms(&word))
        .collect()
}

/// What "last" can count back to, as in "last year".
const PERIODS: &[&str] = &[
    "april",
    "august",
    "autumn",
    "day",
    "days",
    "december",
    "evening",
    "fall",
    "february",
    "few",
    "friday",
    "january",
    "july",
    "june",
    "march",
    "may",
    "monday",
    "month",
    "months",
    "night",
    "november",
    "october",
    "saturday",
    "september",
    "spring",
    "summer",
    "sunday",
    "thursday",
    "time",
    "tuesday",
    "wednesday",
    "week",
    "weekend",
    "weeks",
    "winter",
    "year",
    "years",
];

/// Whether the answer is spread over several conversations: a sequence, a
/// count or a list of what the person did. A question about the assistant's own
/// words is not, however many of them it asks for.
pub(super) fn gathers(question: &str, agent: &str) -> bool {
    const KOREAN: &[&str] = &["순서", "시간순", "몇 ", "모두", "전부", "총 "];
    let lower = question.to_lowercase();
    let words = split(&lower);
    let has = |list: &[&str]| words.iter().any(|w| list.contains(w));
    let plural = |at: usize| {
        const SINGULAR: &[&str] = &[
            "canvas",
            "economics",
            "lens",
            "mathematics",
            "news",
            "physics",
            "politics",
            "series",
        ];
        words.get(at).is_some_and(|word| {
            word.len() > 3
                && word.ends_with('s')
                && !["ss", "us", "is"].iter().any(|end| word.ends_with(end))
                && !SINGULAR.contains(word)
                && !grammar(word)
        })
    };
    // "What" also opens "What happens next?", so a noun needs a verb after it.
    let helped = |at: usize| {
        const HELPERS: &[&str] = &[
            "are", "can", "could", "did", "do", "had", "have", "i", "may", "might", "must",
            "should", "they", "we", "were", "will", "would",
        ];
        words.get(at).is_some_and(|w| HELPERS.contains(w))
    };
    // "Which came last?", but not "Which hotel did I book last year?"
    let ordinal = |at: usize| match words[at] {
        "earlier" | "later" => true,
        "first" | "last" => words
            .get(at + 1)
            .is_none_or(|w| *w != "name" && !PERIODS.contains(w) && w.parse::<u32>().is_err()),
        _ => false,
    };
    let wide = unordered(question) != question && !lower.contains("in order to")
        || has(&["all", "altogether", "both", "each", "every", "total"])
        || (0..words.len()).any(|at| match words[at] {
            "how" => words
                .get(at + 1)
                .is_some_and(|w| ["many", "often"].contains(w)),
            "which" => plural(at + 1),
            "what" => plural(at + 1) && helped(at + 2),
            _ => false,
        })
        || has(&["which", "who"]) && (0..words.len()).any(ordinal)
        || KOREAN.iter().any(|word| lower.contains(word));
    wide && !replied(question, agent)
}

/// The words of a text in their order.
fn split(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Whether the question is about what the assistant said.
pub(super) fn replied(question: &str, agent: &str) -> bool {
    const REQUESTS: &[&str] = &["can", "could", "please", "will", "would"];
    const SAYING: &[&str] = &[
        "advise",
        "advised",
        "answered",
        "describe",
        "described",
        "explain",
        "explained",
        "gave",
        "give",
        "given",
        "list",
        "listed",
        "mention",
        "mentioned",
        "offer",
        "offered",
        "propose",
        "proposed",
        "provide",
        "provided",
        "recommend",
        "recommended",
        "said",
        "say",
        "share",
        "shared",
        "suggest",
        "suggested",
        "tell",
        "told",
        "write",
        "wrote",
    ];
    const SAID: &[&str] = &[
        "advice",
        "answer",
        "answers",
        "explanation",
        "list",
        "recommendation",
        "recommendations",
        "reply",
        "replies",
        "response",
        "responses",
        "suggestion",
        "suggestions",
        "tips",
    ];
    const KOREAN: &[&str] = &[
        "네가",
        "니가",
        "너가",
        "당신이",
        "추천해 준",
        "추천해준",
        "알려준",
        "알려 준",
        "말해준",
        "말해 준",
    ];
    const GIVEN: &[&str] = &[
        "advised",
        "described",
        "explained",
        "given",
        "listed",
        "mentioned",
        "offered",
        "proposed",
        "provided",
        "recommended",
        "said",
        "shared",
        "suggested",
        "told",
        "written",
    ];
    let lower = question.to_lowercase();
    let words = split(&lower);
    let says = |next: &[&str]| next.iter().any(|w| SAYING.contains(w));
    let holds = |next: &[&str]| next.iter().any(|w| SAID.contains(w));
    // The name alone is not enough: "How many trips did Vera and I take?"
    let agent = agent.to_lowercase();
    let name = split(&agent);
    let named = !name.is_empty()
        && words.windows(name.len()).enumerate().any(|(at, found)| {
            let end = at + name.len();
            let next = &words[end..words.len().min(end + 3)];
            // "the books recommended to me by Vera"
            let by = at > 0 && words[at - 1] == "by" && {
                let told = words[..at - 1]
                    .iter()
                    .rfind(|w| !["for", "me", "to", "us"].contains(w));
                told.is_some_and(|w| GIVEN.contains(w))
            };
            found == name && (by || says(next) || next.first() == Some(&"s") && holds(next))
        });
    named
        || words.iter().enumerate().any(|(at, word)| {
            let next = &words[at + 1..words.len().min(at + 4)];
            match *word {
                "you" => {
                    !at.checked_sub(1)
                        .is_some_and(|p| REQUESTS.contains(&words[p]))
                        && says(next)
                }
                "your" => holds(next),
                "our" => next
                    .iter()
                    .any(|w| ["chat", "conversation", "discussion"].contains(w)),
                "assistant" => true,
                _ => false,
            }
        })
        || KOREAN.iter().any(|word| lower.contains(word))
}

/// Every word, in lower case.
pub(super) fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether the text may state more than one thing. Korean joins clauses with
/// a verb ending, so look at how the words before the last one end.
pub(super) fn compound(text: &str) -> bool {
    const JOINTS: &[&str] = &[
        "also", "and", "as", "because", "but", "for", "plus", "since", "so", "that", "which",
        "while", "who", "whose", "with",
    ];
    const ENDINGS: &[&str] = &["고", "며", "면서", "는데", "은데", "지만", "와", "과", "랑"];
    let text = text.trim().trim_end_matches(['.', '!', '?', '。']);
    text.contains([';', '!', '?', '。', '、', '(', '—'])
        || text.contains(", ")
        || text.contains(". ")
        || words(text).iter().any(|w| JOINTS.contains(&w.as_str()))
        || text.rsplit_once(' ').is_some_and(|(head, _)| {
            head.split(' ')
                .any(|w| ENDINGS.iter().any(|e| w.ends_with(e)))
        })
}

/// Pairs of neighbouring words such as "biscuit tin", which single out a
/// thing where either word alone would not.
pub(super) fn pairs(text: &str) -> BTreeSet<[String; 2]> {
    content(text)
        .windows(2)
        .filter_map(|pair| Some([pair[0].clone()?, pair[1].clone()?]))
        .collect()
}

/// Keep the wording of the question, drop its grammar and add the regular
/// forms of what is left. A question made only of grammar stays as it is.
pub(super) fn terms(question: &str) -> String {
    let question = &unnamed(&unordered(question));
    let mut kept = Vec::new();
    let mut plain = BTreeSet::new();
    for (i, token) in question.split_whitespace().enumerate() {
        // The bare "s" of a possessive would match every "it's".
        let token = uncontracted(token);
        let word = token.trim_matches(|c: char| !c.is_alphanumeric());
        let lower = word.to_lowercase();
        // "Will" or "US" inside a sentence is a name.
        let name = i > 0 && word.starts_with(char::is_uppercase) && lower != "i";
        if word.is_empty() || (!name && grammar(&lower)) {
            continue;
        }
        kept.push(token.to_owned());
        plain.insert(lower);
    }
    if kept.is_empty() {
        return question.to_owned();
    }
    let mut forms = BTreeSet::new();
    for word in &plain {
        inflections(word, &mut forms);
    }
    kept.extend(forms.into_iter().filter(|form| !plain.contains(form)));
    kept.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has(question: &str, word: &str) -> bool {
        terms(question).split(' ').any(|w| w == word)
    }

    /// Like [`has`], past the question mark a term can keep.
    fn seeks(question: &str, word: &str) -> bool {
        words(&terms(question)).contains(word)
    }

    #[test]
    fn an_instruction_about_the_answers_shape_is_not_searched() {
        for shape in [
            "Give the month and day, like March 5.",
            "Use digits.",
            "Use the plural.",
            "Answer with one word.",
            "Just the first name, please.",
            "짧게 답해줘.",
        ] {
            assert_eq!(
                asked(&format!("When is Mina's audition? {shape}")).trim(),
                "When is Mina's audition?",
                "{shape}"
            );
        }
        for asks in [
            "When is Mina's audition? Give her address too.",
            "Which did I buy? Answer with kayak or canoe.",
            "미나 오디션이 언제야? 주소도 적어줘.",
            "Did I pay rent? Just last month.",
            "What should I cook? Just like the stew Mina made.",
            "Use digits.",
            "Give the month of Mina's audition.",
            "I moved in March. When is the audition?",
        ] {
            assert_eq!(asked(asks), asks);
        }
    }

    #[test]
    fn asking_for_a_name_is_not_a_search_for_names() {
        assert_eq!(
            terms("What is my cat's name now?").split(' ').next(),
            Some("cat")
        );
        assert!(!has("What is my cat's name now?", "name"));
        assert!(!has("What is my cat's name now?", "now"));
        assert!(!has("What is my cat called?", "call"));
        assert!(!has("In May I got a cat. What's my cat called?", "call"));
        for question in [
            "Who called me yesterday?",
            "Who called?",
            "Which plumber have I called?",
            "What plumber have I called?",
            "What was the name of the man I called?",
            "What time was the plumber called?",
            "What a day! Who called?",
        ] {
            assert!(has(question, "call"), "{question}");
        }
    }

    #[test]
    fn asking_for_a_sequence_is_not_a_search_for_an_order() {
        const GLUE: [&str; 10] = [
            "most",
            "order",
            "ordered",
            "earliest",
            "latest",
            "first",
            "oldest",
            "newest",
            "chronological",
            "list",
        ];
        for (question, subject) in [
            ("In what order did I visit these cities?", "cities"),
            ("In which order did I place the trophies?", "trophies"),
            (
                "What is the order of the six museums I visited from earliest to latest?",
                "museums",
            ),
            (
                "What is the order of airlines I flew with from earliest to latest before today?",
                "airlines",
            ),
            ("What was the order in which I read the novels?", "novels"),
            ("What's the chronological order of my trips?", "trips"),
            (
                "Order these trips from the oldest to the most recent.",
                "trips",
            ),
            ("List the museums in the order I visited them.", "museums"),
            ("List my jobs, oldest first.", "jobs"),
            ("List my jobs, most recent first.", "jobs"),
            ("Order my trips by date.", "trips"),
            ("Tell me about my trips in chronological order.", "trips"),
            (
                "What do you know about my trips, in chronological order?",
                "trips",
            ),
            (
                "What did I say about my jobs, from earliest to latest?",
                "jobs",
            ),
            ("List my trips, the first to the last, with dates.", "trips"),
            ("Can you list my jobs chronologically?", "jobs"),
            ("Put the concerts in the right order.", "concerts"),
            (
                "I kept a diary. In what order did I visit these cities?",
                "diary",
            ),
        ] {
            assert!(seeks(question, subject), "{question}: {}", terms(question));
            for word in GLUE {
                assert!(!seeks(question, word), "{question}: {}", terms(question));
                assert!(!subjects(question).iter().any(|forms| forms.contains(word)));
            }
        }
        // Nothing is left to search for, so nothing about the ends is.
        for question in ["List them from earliest to latest", "In what order?"] {
            for word in GLUE {
                assert!(!seeks(question, word), "{question}: {}", terms(question));
            }
        }
    }

    #[test]
    fn an_order_that_was_placed_stays_a_subject() {
        for question in [
            "What did I order?",
            "Where did I order my desk?",
            "What was in my order?",
            "What was in the order I placed last week?",
            "Show me what was in the order.",
            "What came in order 4471?",
            "Did I get the right order?",
            "What was the order of flowers I placed for Mom?",
            "What did I order, from earliest to latest?",
            "Which pizza did I order first?",
            "Order the shoes again",
            "Order those running shoes I liked",
        ] {
            assert!(seeks(question, "order"), "{question}: {}", terms(question));
        }
        assert!(seeks("What is the latest phone I bought?", "latest"));
        for question in [
            "What did I learn about ascending order?",
            "What did we discuss about chronological order?",
            "What did I read about sorting in descending order?",
            "Which book explains reverse order?",
        ] {
            assert!(seeks(question, "order"), "{question}: {}", terms(question));
        }
        assert!(seeks("Which train is the earliest?", "earliest"));
        assert!(seeks("Who was first to last a year?", "last"));
        assert!(seeks("Who was the first to last a year?", "last"));
        assert!(seeks("Who was first to the last train?", "last"));
    }

    #[test]
    fn a_question_gathers_unless_it_is_about_a_reply() {
        for question in [
            "In what order did I visit these cities?",
            "How many bikes did I service?",
            "Which museums did I visit?",
            "Can you list all the trips I took?",
            "Which trip came first, Oslo or Rome?",
            "Which job did I leave last?",
            "Which books belong to me?",
            "What museums should I count as visited?",
            "How many trips did Vera and I take?",
            "How many times did I say that by Vera?",
            "내가 간 도시를 순서대로 알려줘",
        ] {
            assert!(gathers(question, "vera"), "{question}");
        }
        for question in [
            "What did you recommend for my kitchen?",
            "How many books did you recommend?",
            "Which hotels were in your last suggestion?",
            "What were all the steps in our previous conversation?",
            "How many books did Vera recommend?",
            "How many of the books recommended by Vera did I read?",
            "What were all of Vera's suggestions?",
            "What happens in the novel?",
            "What always calms me down?",
            "Which campus did I visit?",
            "Which news site did I read?",
            "What lens should I use?",
            "Who came to dinner last time?",
            "How many books recommended to me by Vera did I read?",
            "Which hotel did I book last year?",
            "Who visited me last March?",
            "네가 추천해 준 책은 모두 뭐였지?",
            "Where did I meet Sophia?",
            "What did I do in order to pass the exam?",
        ] {
            assert!(!gathers(question, "vera"), "{question}");
        }
    }

    #[test]
    fn an_agent_can_have_a_name_of_several_words() {
        let question = "How many books did Vera-Lynn Reed recommend?";
        assert!(!gathers(question, "Vera-Lynn Reed"));
        assert!(gathers(question, "Nora"));
        assert!(gathers(question, "!"));
    }

    #[test]
    fn a_contraction_leaves_no_letter_to_search() {
        let terms = terms("What's Nadia\u{2019}s plan if I'm late and they've left?");
        let words: Vec<_> = terms.split_whitespace().collect();
        assert!(words.contains(&"Nadia"), "{terms}");
        assert!(!terms.contains(['\'', '\u{2019}']), "{terms}");
    }

    #[test]
    fn grammar_goes_and_the_subject_stays() {
        assert!(terms("Where did I leave the cello?").starts_with("leave cello?"));
        assert_eq!(terms("What is it?"), "What is it?");
        assert!(has("Did Will call?", "Will"));
        assert!(has("Which visa did the US ask for?", "US"));
        assert_eq!(terms("Biscuit's owner?").split(' ').next(), Some("Biscuit"));
        assert!(!has("Is it Nadia\u{2019}s?", "s") && has("Nadia's boat", "Nadia"));
        assert!(terms("notes/a.txt and more").starts_with("notes/a.txt more"));
    }

    #[test]
    fn regular_forms_meet_in_either_direction() {
        for (asked, stored) in [
            ("plant", "planted"),
            ("figs", "fig"),
            ("cherry", "cherries"),
            ("moved", "move"),
            ("moving", "moved"),
            ("planned", "planning"),
            ("boxes", "box"),
            ("tried", "try"),
        ] {
            assert!(has(asked, stored), "{asked} {stored}: {}", terms(asked));
        }
    }

    #[test]
    fn pairs_name_one_thing_and_stop_at_grammar_and_punctuation() {
        let pair = |a: &str, b: &str| [a.to_owned(), b.to_owned()];
        assert_eq!(
            pairs("I hid it in the blue tea chest, locked."),
            BTreeSet::from([pair("blue", "tea"), pair("tea", "chest")])
        );
    }

    #[test]
    fn lookalikes_and_other_scripts_are_left_alone() {
        assert!(!has("glass", "glas") && !has("bus", "bu") && !has("red", "r"));
        assert_eq!(terms("자전거 산 사람"), "자전거 산 사람");
        assert_eq!(terms("ISBN-13 42"), "ISBN-13 42");
    }
}
