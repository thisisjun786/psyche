// SPDX-License-Identifier: AGPL-3.0-only
use serde_json::Value;

pub(crate) const REASON: &str =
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

// Unicode 17.0.0, DerivedCoreProperties.txt, Default_Ignorable_Code_Point.
// Some of these characters shape visible glyphs. Only comparisons and the
// blank-field check ignore them. Keep the original prose in the proposal.
fn ignorable(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
        | '\u{ffa0}' | '\u{fff0}'..='\u{fff8}' | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

pub(super) fn blank(text: &str) -> bool {
    text.chars().all(|c| c.is_whitespace() || ignorable(c))
}

fn comparison(text: &str) -> String {
    text.chars().filter(|&c| !ignorable(c)).collect()
}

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
            let text = comparison(text);
            let normalized = folded(&text);
            patterns
                .iter()
                .any(|part| normalized.contains(part) || text.contains(part))
        }
        Value::Array(items) => items.iter().any(|v| visit(v, patterns)),
        Value::Object(fields) => fields.values().any(|v| visit(v, patterns)),
        _ => false,
    }
}

/// Whether `text` holds any of these notes in full, however short, or a copied part of one.
/// Unlike an answer, a text left out for a single word costs no retry.
pub(crate) fn holds(text: &str, notes: &[&str]) -> bool {
    let whole = folded(&comparison(text));
    let short = |note: &&str| {
        let note = folded(&comparison(note));
        !note.trim().is_empty() && whole.contains(&note)
    };
    notes.iter().any(short) || copied(&text.into(), notes, &[])
}

pub(crate) fn copied(body: &Value, notes: &[&str], shared: &[&str]) -> bool {
    let mut patterns = Vec::new();
    let notes: Vec<_> = notes
        .iter()
        .map(|s| comparison(s))
        .filter(|s| !s.trim().is_empty())
        .collect();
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
    let tokens: Vec<_> = notes.iter().map(|text| words(text)).collect();
    for (i, left) in notes.iter().enumerate() {
        windows(left, &mut patterns);
        for (j, r) in tokens.iter().enumerate() {
            if i == j {
                continue;
            }
            // Only windows spanning the join can add new matches.
            let l = &tokens[i];
            // A Hangul, kana or Han run can span more tokens than WORDS.
            let tail = &l[l.len().saturating_sub(RUN - 1)..];
            let head = &r[..r.len().min(RUN - 1)];
            windows(&[tail, head].concat().join(" "), &mut patterns);
            // At a splice, two words from each independent note suffice.
            if l.len() >= 2 && r.len() >= 2 {
                patterns.push(folded(&[&l[l.len() - 2..], &r[..2]].concat().join(" ")));
            }
        }
    }
    patterns.sort_unstable();
    patterns.dedup();
    for text in shared {
        let text = comparison(text);
        let normalized = folded(&text);
        patterns.retain(|part| !normalized.contains(part) && !text.contains(part));
    }
    !patterns.is_empty() && visit(body, &patterns)
}

#[cfg(test)]
mod tests;
