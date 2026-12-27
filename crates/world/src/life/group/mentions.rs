// SPDX-License-Identifier: MIT
use crate::life::ledger::Character;
use std::collections::BTreeMap;

/// Include inactive seats when disambiguating names.
pub(super) fn resolve<'a>(text: &str, people: &[&'a Character]) -> Vec<&'a str> {
    let mut names = BTreeMap::new();
    for person in people {
        let name = normalize(&person.name);
        if !name.is_empty() {
            names
                .entry(name)
                .and_modify(|id| *id = None)
                .or_insert(Some(person.id.as_str()));
        }
    }
    let text = normalize(text);
    let mut rest = text.as_str();
    let mut called = Vec::new();
    while let Some(start) = rest.find(char::is_alphanumeric) {
        rest = &rest[start..];
        // Resolve the longest name before interpreting its ending. In
        // "Mina Lee가", the particle disqualifies the whole name, not just Lee.
        let longest = names
            .iter()
            .filter_map(|(name, id)| rest.strip_prefix(name).map(|tail| (name, *id, tail)))
            .max_by_key(|(name, _, _)| name.len());
        if let Some((name, id, tail)) = longest {
            if let Some(id) = id
                && is_address(name, tail)
                && !called.contains(&id)
            {
                called.push(id);
            }
            rest = tail;
        }
        rest = rest.trim_start_matches(char::is_alphanumeric);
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
