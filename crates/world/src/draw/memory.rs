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

fn compact(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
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
        patterns.push(window.concat());
    }
    for run in compact(note).split(|c| !east_asian(c)) {
        for part in run.chars().collect::<Vec<_>>().windows(RUN) {
            patterns.push(part.iter().collect());
        }
    }
}

fn visit(value: &Value, patterns: &[String]) -> bool {
    match value {
        Value::String(text) => {
            let folded = compact(text);
            patterns
                .iter()
                .any(|part| folded.contains(part) || text.contains(part))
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
        .map(str::to_lowercase)
        .collect();
    let mut patterns = Vec::new();
    for note in &notes {
        let full = compact(note);
        if full.is_empty() {
            // A symbol-only memory still counts in full.
            patterns.push(note.trim().to_owned());
            continue;
        }
        patterns.push(full);
        for sentence in note.split(['.', '!', '?', '。', '！', '？']) {
            if words(sentence).len() >= SENTENCE
                || sentence.chars().filter(|&c| east_asian(c)).count() >= SENTENCE_RUN
            {
                patterns.push(compact(sentence));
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
                patterns.push(l[l.len() - 2..].concat() + &r[..2].concat());
            }
        }
    }
    patterns.sort_unstable();
    patterns.dedup();
    !patterns.is_empty() && visit(body, &patterns)
}
