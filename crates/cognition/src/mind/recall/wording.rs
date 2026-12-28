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

/// Lower-case words in order. Grammar and punctuation leave a gap.
fn content(text: &str) -> Vec<Option<String>> {
    text.split_whitespace()
        .flat_map(|token| {
            let open = token.ends_with(|c: char| !c.is_alphanumeric());
            let mut words: Vec<_> = token
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(|w| Some(w.to_lowercase()).filter(|w| !GRAMMAR.contains(&w.as_str())))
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
    content(question)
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
    let mut kept = Vec::new();
    let mut plain = BTreeSet::new();
    for (i, token) in question.split_whitespace().enumerate() {
        let word = token.trim_matches(|c: char| !c.is_alphanumeric());
        let lower = word.to_lowercase();
        // "Will" or "US" inside a sentence is a name.
        let name = i > 0 && word.starts_with(char::is_uppercase) && lower != "i";
        if word.is_empty() || (!name && GRAMMAR.contains(&lower.as_str())) {
            continue;
        }
        // Split off a possessive. Its bare "s" would match every "it's".
        let end = token.trim_end_matches(|c: char| !c.is_alphanumeric());
        let owner = end.strip_suffix("'s").or(end.strip_suffix("\u{2019}s"));
        kept.push(owner.unwrap_or(token).to_owned());
        plain.insert(match owner {
            Some(_) => lower[..lower.len() - 1]
                .trim_end_matches(['\'', '\u{2019}'])
                .to_owned(),
            None => lower,
        });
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
