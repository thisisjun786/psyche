// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
use serde_json::Value;

pub(super) const REASON: &str =
    "The previous answer copied private memory. Use fresh wording without quoting it.";

// Five words leave ordinary phrases like “wet stone steps” alone. A complete
// sentence is stronger evidence, but one or two words can be a name or reply.
const WORDS: usize = 5;
const SENTENCE: usize = 3;
// Roughly two characters per word in unsegmented text. Ten also leaves
// room for a shared place and particle, e.g. 葵は東京駅の前で (eight).
const RUN: usize = 10;
// A sentence boundary lets us match one word less than an arbitrary run.
const SENTENCE_RUN: usize = RUN - 2;

// Keep boundaries around words even in mixed prose. Hangul, kana and Han
// can run together across spaces, so only those runs omit separators.
fn folded(text: &str) -> String {
    let mut out = String::new();
    let mut in_word = false;
    for c in text.chars().flat_map(char::to_lowercase) {
        let word = c.is_alphanumeric() && !east_asian(c);
        if word != in_word && !out.ends_with(' ') {
            out.push(' ');
        }
        if c.is_alphanumeric() {
            out.push(c);
        }
        in_word = word;
    }
    if in_word {
        out.push(' ');
    }
    out
}

fn east_asian(c: char) -> bool {
    matches!(c,'가'..='힣' | 'ぁ'..='ヿ' | '㐀'..='鿿' | 'ｦ'..='ﾟ' | '\u{20000}'..='\u{323af}')
}

fn words(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect()
}

fn windows(note: &str, patterns: &mut Vec<String>) {
    for window in words(note).windows(WORDS) {
        patterns.push(folded(&window.join(" ")));
    }
    for run in folded(note).split(|c| !east_asian(c)) {
        for part in run.chars().collect::<Vec<_>>().windows(RUN) {
            patterns.push(part.iter().collect());
        }
    }
}

fn visit(value: &Value, patterns: &[String]) -> bool {
    match value {
        Value::String(text) => {
            let normalized = folded(text);
            patterns
                .iter()
                .any(|part| normalized.contains(part) || text.contains(part))
        }
        Value::Array(items) => items.iter().any(|v| visit(v, patterns)),
        Value::Object(fields) => fields.values().any(|v| visit(v, patterns)),
        _ => false,
    }
}

pub(super) fn copied(body: &Value, memories: &[Value]) -> bool {
    let notes: Vec<_> = memories
        .iter()
        .filter_map(|m| m["detail"].as_str())
        .map(str::to_owned)
        .collect();
    let mut patterns = Vec::new();
    for note in &notes {
        let full = folded(note);
        if full.is_empty() {
            // A symbol-only memory still counts in full.
            patterns.push(note.trim().to_owned());
            continue;
        }
        // A name alone can appear in every diary entry and exhaust all retries.
        if words(note).len() >= 2 || note.chars().filter(|&c| east_asian(c)).count() >= SENTENCE_RUN
        {
            patterns.push(full);
        }
        for sentence in note.split(['.', '!', '?', '。', '！', '？']) {
            if words(sentence).len() >= SENTENCE
                || sentence.chars().filter(|&c| east_asian(c)).count() >= SENTENCE_RUN
            {
                patterns.push(folded(sentence));
            }
        }
    }
    if let [note] = notes.as_slice() {
        windows(note, &mut patterns);
    } else if let [a, b] = notes.as_slice() {
        for (left, right) in [(a, b), (b, a)] {
            windows(&format!("{left} {right}"), &mut patterns);
            // At a splice, two words from each independent note suffice.
            let l = words(left);
            let r = words(right);
            if l.len() >= 2 && r.len() >= 2 {
                patterns.push(folded(&[&l[l.len() - 2..], &r[..2]].concat().join(" ")));
            }
        }
    }
    patterns.sort_unstable();
    patterns.dedup();
    !patterns.is_empty() && visit(body, &patterns)
}
