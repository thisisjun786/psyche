// SPDX-License-Identifier: AGPL-3.0-only
use super::Called;
use std::collections::BTreeMap;

/// Include inactive seats when disambiguating names.
pub(super) fn resolve<'a>(text: &str, people: &[Called<'a>]) -> Vec<&'a str> {
    let mut names = BTreeMap::new();
    for &(person, name) in people {
        let name = normalize(name);
        if !name.is_empty() {
            names
                .entry(name)
                .and_modify(|id| {
                    // One person under the same name twice is no doubt.
                    if *id != Some(person) {
                        *id = None;
                    }
                })
                .or_insert(Some(person));
        }
    }
    let text = normalize(text);
    let mut rest = text.as_str();
    let mut called = Vec::new();
    let mut covered_until = 0;
    while let Some(first) = rest.chars().next() {
        // Match the full spelling, including leading symbols, before judging
        // the ending. "Mina Jo Lee가" addresses neither Mina nor Jo.
        let longest = names
            .iter()
            .filter_map(|(name, id)| rest.strip_prefix(name).map(|tail| (name, *id, tail)))
            .max_by_key(|(name, _, _)| name.len());
        if let Some((name, id, tail)) = longest
            && text.len() - tail.len() > covered_until
        {
            covered_until = text.len() - tail.len();
            if is_address(name, tail) {
                if let Some(id) = id
                    && !called.contains(&id)
                {
                    called.push(id);
                }
                rest = tail.trim_start_matches(char::is_alphanumeric);
                continue;
            }
        }
        // A partial match can overlap a later full name. In "Will John
        // Smith", matching "Will Jo" must leave "John Smith" available.
        rest = if first.is_alphanumeric() {
            rest.trim_start_matches(char::is_alphanumeric)
        } else {
            &rest[first.len_utf8()..]
        };
    }
    called
}

// Keep punctuation so "Mina, Lee" cannot become "Mina Lee".
fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn is_address(name: &str, mut tail: &str) -> bool {
    if let Some(last @ '가'..='힣') = name.chars().next_back() {
        // Each block of 28 Hangul syllables starts with the form without a final consonant.
        let open = (last as u32 - '가' as u32).is_multiple_of(28);
        let suffix = if open { '야' } else { '아' };
        tail = tail.strip_prefix(suffix).unwrap_or(tail);
    }
    !tail.starts_with(char::is_alphanumeric)
}
