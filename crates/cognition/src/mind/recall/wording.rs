// SPDX-License-Identifier: MIT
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

pub(super) fn grammar(word: &str) -> bool {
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
pub(super) fn asked(question: &str) -> String {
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
    content(&unnamed(question))
        .into_iter()
        .flatten()
        .filter(|word| seen.insert(word.clone()))
        .map(|word| {
            let mut forms = BTreeSet::new();
            inflections(&word, &mut forms);
            forms.insert(word);
            forms
        })
        .collect()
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
    let question = &unnamed(question);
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
