// SPDX-License-Identifier: MIT
use super::{Chunk, Reason, calendar};
use crate::mind::claim::{Claim, Kind, Moment, Quote, Relation, Span};
use serde_json::Value;

// A folded byte can come from a wider character or an entire run of spaces.
// Map its boundaries back to the source rather than slicing by folded length.
fn fold(text: &str) -> (String, Vec<usize>) {
    let mut folded = String::new();
    let mut offsets = Vec::new();
    for (index, c) in text.char_indices() {
        if c.is_whitespace() {
            if folded.ends_with(' ') {
                continue;
            }
            folded.push(' ');
        } else {
            folded.extend(c.to_lowercase());
        }
        offsets.resize(folded.len(), index);
    }
    offsets.push(text.len());
    (folded, offsets)
}

fn locate(text: &str, quote: &str) -> Option<(u32, u32)> {
    let (source, offsets) = fold(text);
    let needle = fold(quote).0;
    let start = source.match_indices(&needle).map(|(i, _)| i).find(|&i| {
        let end = i + needle.len();
        (i == 0 || offsets[i - 1] != offsets[i]) && offsets[end - 1] != offsets[end]
    })?;
    let end = start + needle.len();
    Some((
        offsets[start].try_into().ok()?,
        offsets[end].try_into().ok()?,
    ))
}

fn words(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn name(v: &Value) -> Option<&str> {
    words(v).filter(|s| s.chars().count() <= 128 && !s.contains(char::is_control))
}

fn relation(value: &Value, text: &str, speaker: &str) -> Option<Relation> {
    let [s, p, o] = value.as_array()?.as_slice() else {
        return None;
    };
    let (subject, predicate, object) = (name(s)?, name(p)?, name(o)?);
    let sentence = text.to_lowercase();
    let mentioned = |s: &str| s == speaker || sentence.contains(&s.to_lowercase());
    (mentioned(subject) && mentioned(object)).then(|| Relation {
        subject: subject.into(),
        predicate: predicate.into(),
        object: object.into(),
    })
}

fn held(raw: &Value) -> Option<Span> {
    let start = &raw["from"];
    let end = &raw["through"];
    if (!start.is_null() && !start.is_string()) || (!end.is_null() && !end.is_string()) {
        return None;
    }
    calendar::span(start.as_str(), end.as_str())
}

pub(super) fn lower(claim: &mut Claim) {
    if matches!(claim.kind, Kind::Fact | Kind::Event) {
        claim.kind = Kind::Opinion;
    }
    claim.always = false;
    claim.held = Span::default();
    claim.relation = None;
}

// A line break ends a sentence only before a list mark, a blank line or the end.
// Wrapped prose continues, so a qualifier on the previous line still counts.
fn ends_sentence(line: &str, at: usize, c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '。' | '！' | '？')
        || c == '\n'
            && !line[at + 1..]
                .trim_start_matches([' ', '\t'])
                .starts_with(char::is_alphabetic)
}

// Anchor the copied words inside the cited passage, then look beyond both
// edges of the quote. A different occurrence elsewhere may stand alone.
// For a paraphrase that could mislead, look beyond the quote itself.
fn clipped(line: &str, start: u32, end: u32, text: &str, assertive: bool) -> bool {
    let base = start as usize;
    let trim = |s: &str| s.trim_end_matches(|c: char| !c.is_alphanumeric()).len();
    let words = &text[..trim(text)];
    if words.is_empty() {
        return false;
    }
    let quote = &line[base..end as usize];
    let (first, last) = match locate(quote, words) {
        Some((first, last)) => (base + first as usize, base + last as usize),
        None if assertive => (base, base + trim(quote)),
        None => return false,
    };
    let inside = |&(i, c): &(usize, char)| !ends_sentence(line, i, c);
    let has_words = |(_, c): (usize, char)| c.is_alphanumeric();
    let after = &line[last..];
    line[..first]
        .char_indices()
        .rev()
        .take_while(inside)
        .any(has_words)
        || after
            .char_indices()
            .map(|(i, c)| (last + i, c))
            .take_while(inside)
            .any(has_words)
        || (after.trim_start().starts_with(['?', '？'])
            && !text[words.len()..].contains(['?', '？']))
}

// A rendered calendar bound can add digits even in a faithful paraphrase.
// Other new numbers and low overlap merit review, never automatic rejection.
fn doubtful(claim: &Claim, quote: &str, raw: &Value) -> bool {
    let mut text = claim.text.to_lowercase();
    let source = quote.to_lowercase();
    if source == text {
        return false;
    }
    // Deleting a qualifier from the middle can invert an otherwise verbatim statement.
    let parts = |c: char| !c.is_alphanumeric();
    let mut tokens = source.split(parts).filter(|s| !s.is_empty());
    if !source.contains(text.trim_end_matches(parts))
        && text
            .split(parts)
            .filter(|s| !s.is_empty())
            .all(|word| tokens.any(|s| s == word))
    {
        return true;
    }
    if claim.held != Span::default() {
        for field in ["from", "through"] {
            if let Some(date) = raw[field].as_str().filter(|d| d.len() == 10) {
                text = text.replace(date, " ");
            }
        }
    }
    let numbers = |c: char| !c.is_numeric();
    if text
        .split(numbers)
        .filter(|n| !n.is_empty())
        .any(|n| !source.split(numbers).any(|s| s == n))
    {
        return true;
    }
    let speaker = claim.holder.to_lowercase();
    let mut total = 0;
    let mut missing = 0;
    for token in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty() && *s != speaker)
    {
        total += 1;
        missing += usize::from(!source.contains(token));
    }
    total == 0 || missing * 2 > total
}

impl Chunk<'_> {
    pub(super) fn extract(
        &self,
        index: usize,
        raw: &Value,
        learned_at: Moment,
        owner: &psyche_types::Owner,
    ) -> Result<(Claim, bool), Reason> {
        let line = &self.lines[index];
        let quote = words(&raw["quote"]).ok_or(Reason::MissingQuote)?;
        let text = words(&raw["text"]).ok_or(Reason::MissingText)?;
        let quote = if quote.chars().count() <= 1024 {
            quote
        } else if text.chars().count() <= 512 && quote.contains(text) && line.text.contains(quote) {
            text
        } else {
            return Err(Reason::NoBoundedEvidence);
        };
        let (start, end) = locate(&line.text, quote).ok_or(Reason::QuoteNotFound)?;
        let kind = match raw["kind"].as_str() {
            Some("fact") => Some(Kind::Fact),
            Some("event") => Some(Kind::Event),
            Some("opinion") => Some(Kind::Opinion),
            Some("hearsay") => Some(Kind::Hearsay),
            _ => None,
        };
        let origin =
            name(&raw["origin"]).filter(|n| quote.contains(n) && kind == Some(Kind::Hearsay));
        let mut span = held(raw).and_then(|span| span.into_utc(line.utc_offset_min));
        // "Never so far" is known up to the day it was said. That is no end:
        // a state that ceased is recorded by the date the change began.
        if let Some(span) = &mut span
            && span.from.is_none()
            && matches!(kind, Some(Kind::Fact | Kind::Opinion))
            && raw["through"].as_str()
                == calendar::date(line.at.local(line.utc_offset_min)).as_deref()
        {
            span.to = None;
        }
        let oversized = text.chars().count() > 512 || text.contains('\0');
        // Never truncate a sentence into a stronger assertion. Retain the
        // original quoted words when the proposed paraphrase cannot fit.
        if oversized && (quote.chars().count() > 512 || quote.contains('\0')) {
            return Err(Reason::NoBoundedEvidence);
        }
        let text = if oversized { quote } else { text };
        let mut claim = Claim {
            confidence: None,
            visibility: Default::default(),
            revision_state: None,
            kind: kind.unwrap_or(Kind::Opinion),
            holder: line.speaker.clone(),
            origin: origin.map(String::from),
            text: text.into(),
            relation: relation(&raw["relation"], text, &line.speaker),
            about: raw["about"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(name)
                .filter(|n| line.text.contains(n) || line.speaker == *n)
                .take(16)
                .map(String::from)
                .collect(),
            held: span.unwrap_or_default(),
            said_at: Some(line.at),
            utc_offset_min: line.utc_offset_min,
            held_utc_offset_min: None,
            learned_at,
            fiction: self.fiction,
            always: raw["always"] == true
                && !self.fiction
                && line.person
                && matches!(kind, Some(Kind::Opinion | Kind::Fact)),
            evidence: vec![Quote {
                line: line.source.clone(),
                start,
                end,
            }],
            derived_from: vec![],
            replaces: None,
        };
        let wrong_holder = raw["holder"].as_str() != Some(&line.speaker);
        if wrong_holder || kind.is_none() || span.is_none() || oversized {
            lower(&mut claim);
        }
        // Suggestions by the assistant and relayed accounts assert nothing by themselves.
        let assertive = match claim.kind {
            Kind::Fact | Kind::Event => true,
            Kind::Opinion => line.speaker != owner.agent(),
            _ => false,
        };
        let review = wrong_holder
            || claim.always
            || (line.speaker.is_empty() && text != quote)
            || doubtful(&claim, quote, raw)
            || clipped(&line.text, start, end, text, assertive);
        Ok((claim, review))
    }
}
