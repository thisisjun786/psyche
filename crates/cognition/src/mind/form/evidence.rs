// SPDX-License-Identifier: AGPL-3.0-only
use super::{Chunk, Reason, calendar};
use crate::mind::claim::{Claim, Kind, Layer, Moment, Quote, Relation};
use psyche_outlets::past::Of;
use serde::Deserialize;
use serde_json::Value;

// Decode each item independently. A malformed sibling grants no authority
// over the other lines. The index has already been checked against this batch.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item<'a> {
    #[serde(rename = "line")]
    _line: usize,
    holder: &'a str,
    text: &'a str,
    kind: &'a str,
    origin: Option<&'a str>,
    #[serde(default)]
    about: Vec<&'a str>,
    relation: Option<[&'a str; 3]>,
    from: Option<&'a str>,
    through: Option<&'a str>,
    #[serde(default)]
    always: bool,
    #[serde(default)]
    personal: bool,
}

fn name(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count() <= 128 && !s.contains(char::is_control)
}

// Check both edges against the original message. A fragment boundary or
// a wrapped line can cut off a negation or condition.
fn sentence_boundary(before: &str, after: &str) -> bool {
    let left = before.trim_end();
    let right = after.trim_start();
    left.is_empty()
        || right.is_empty()
        || left.ends_with(['。', '！', '？'])
        || (left.ends_with(['.', '!', '?'])
            && (left.len() < before.len() || right.len() < after.len()))
        || before.ends_with("\n\n")
        || after.starts_with("\n\n")
}

impl Chunk<'_> {
    pub(super) fn extract(
        &self,
        i: usize,
        raw: &Value,
        learned_at: Moment,
        layers: bool,
    ) -> Result<Claim, Reason> {
        let line = &self.lines[i];
        let range = self.span(i);
        let words = &line.text[range.clone()];
        if line.source.id.trim().is_empty() || words.trim().is_empty() {
            return Err(Reason::MissingSource);
        }
        let item = Item::deserialize(raw).map_err(|_| Reason::InvalidClaim)?;
        if item.holder != line.speaker {
            return Err(Reason::WrongSpeaker);
        }
        let text = item.text.trim();
        if text.is_empty()
            || text.contains('\0')
            || text.chars().count() > 512
            || item.about.len() > 16
        {
            return Err(Reason::InvalidClaim);
        }
        let kind = match item.kind {
            "fact" => Kind::Fact,
            "event" => Kind::Event,
            "opinion" => Kind::Opinion,
            "hearsay" => Kind::Hearsay,
            _ => return Err(Reason::InvalidClaim),
        };
        let mut held = calendar::span(item.from, item.through)
            .and_then(|span| span.into_utc(line.utc_offset_min))
            .ok_or(Reason::InvalidClaim)?;
        // A state known up to the day of speech has no known end.
        if held.from.is_none()
            && matches!(kind, Kind::Fact | Kind::Opinion)
            && item.through == calendar::date(line.at.local(line.utc_offset_min)).as_deref()
        {
            held.to = None;
        }
        let relation = item.relation.and_then(|[s, p, o]| {
            let sentence = text.to_lowercase();
            let mentioned = |n: &str| n == line.speaker || sentence.contains(&n.to_lowercase());
            (name(s) && name(p) && name(o) && mentioned(s) && mentioned(o)).then(|| Relation {
                subject: s.into(),
                predicate: p.into(),
                object: o.into(),
            })
        });
        // Preserve byte-precise support for literal statements and corrections.
        // Keep paraphrases line-wide, even for a fragment. A fragment range
        // would look like a literal excerpt when masking a restricted line.
        let span = if let Some(offset) = words.find(text) {
            let start = range.start + offset;
            start..start + text.len()
        } else {
            0..line.text.len()
        };
        Ok(Claim {
            confidence: None,
            visibility: Default::default(),
            // Only the person can describe themselves. Relayed and simulated
            // statements never leave their workspace.
            layer: if layers
                && item.personal
                && line.person
                && !matches!(line.of, Some(Of::Relay(_)))
                && !self.fiction
                && kind != Kind::Hearsay
            {
                Layer::Personal
            } else {
                Layer::Workspace
            },
            revision_state: None,
            kind,
            holder: line.speaker.clone(),
            origin: item
                .origin
                .filter(|n| kind == Kind::Hearsay && name(n) && words.contains(n))
                .map(String::from),
            text: text.into(),
            relation,
            about: item
                .about
                .into_iter()
                .filter(|n| name(n) && (words.contains(n) || *n == line.speaker))
                .map(String::from)
                .collect(),
            held,
            said_at: Some(line.at),
            utc_offset_min: line.utc_offset_min,
            held_utc_offset_min: None,
            learned_at,
            fiction: self.fiction,
            always: item.always
                && !self.fiction
                && line.person
                && matches!(kind, Kind::Opinion | Kind::Fact)
                && line.text[span.clone()] == *text
                && sentence_boundary(&line.text[..span.start], text)
                && sentence_boundary(text, &line.text[span.end..]),
            evidence: vec![Quote {
                line: line.source.clone(),
                start: span.start.try_into().map_err(|_| Reason::InvalidClaim)?,
                end: span.end.try_into().map_err(|_| Reason::InvalidClaim)?,
            }],
            derived_from: vec![],
            replaces: None,
        })
    }
}
