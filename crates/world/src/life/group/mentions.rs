// SPDX-License-Identifier: MIT
use crate::life::ledger::Character;

/// Include inactive seats when disambiguating names.
pub(super) fn resolve<'a>(text: &str, people: &[&'a Character]) -> Vec<&'a str> {
    let names: Vec<_> = people
        .iter()
        .map(|person| (normalize(&person.name), person.id.as_str()))
        .filter(|(name, _)| !name.is_empty())
        .collect();
    let text = normalize(text);
    let mut rest = text.as_str();
    let mut called = Vec::new();
    while let Some(start) = rest.find(char::is_alphanumeric) {
        rest = &rest[start..];
        let mut next = rest.trim_start_matches(char::is_alphanumeric);
        let mut longest = 0;
        let mut chosen = None;
        for (name, id) in &names {
            if name.len() < longest {
                continue;
            }
            if let Some(tail) = after_name(rest, name) {
                // Consume even a tie so neither a shorter name nor a surname wins.
                chosen = (name.len() > longest).then_some(*id);
                longest = name.len();
                next = tail;
            }
        }
        if let Some(id) = chosen
            && !called.contains(&id)
        {
            called.push(id);
        }
        rest = next;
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

fn after_name<'t>(text: &'t str, name: &str) -> Option<&'t str> {
    let mut tail = text.strip_prefix(name)?;
    if let Some(last @ '가'..='힣') = name.chars().next_back() {
        // Each block of 28 Hangul syllables starts with the form without a final consonant.
        let open = (last as u32 - '가' as u32).is_multiple_of(28);
        let suffix = if open { '야' } else { '아' };
        tail = tail.strip_prefix(suffix).unwrap_or(tail);
    }
    (!tail.starts_with(char::is_alphanumeric)).then_some(tail)
}
