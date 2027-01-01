// SPDX-License-Identifier: AGPL-3.0-only
use super::{Note, PlugError, Quote, Ref, Seen, SourceRef, record, request};
use crate::mind::{
    claim::{Claim, Kind, Moment, Standing, Verdict, Why},
    ports::Kept,
};
use psys_outlets::commit::Record;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// A claim that an opening may show, in the order of showing.
pub(super) struct Candidate<'a> {
    row: &'a Kept,
    source: &'a Record,
    /// The verdicts by which it replaced something.
    edges: Vec<(&'a Record, Why, Moment)>,
}

pub(super) fn candidates<'a>(
    (agent, person): (&str, [&str; 2]),
    last: Option<Moment>,
    rows: &'a [Kept],
    ledger: &'a [Record],
) -> Result<Vec<Candidate<'a>>, PlugError> {
    let mut changes = BTreeMap::<Ref, Vec<_>>::new();
    let mut claims = BTreeMap::new();
    for row in ledger {
        match row.proposal.kind.as_str() {
            super::super::kind::CLAIM => {
                claims.insert(row.seq, row);
            }
            super::super::kind::VERDICT => {
                let verdict: Verdict = serde_json::from_str(&row.proposal.body.0)
                    .map_err(|_| PlugError("invalid verdict".into()))?;
                if let Standing::Replaces(why) = verdict.standing {
                    // The proposal clock cannot represent a date before 1970.
                    changes
                        .entry(verdict.later)
                        .or_default()
                        .push((row, why, verdict.learned_at));
                }
            }
            _ => {}
        }
    }
    let mut candidates = Vec::new();
    for row in rows {
        let c = &row.claim;
        let Some(source) = claims.get(&row.seq) else {
            continue;
        };
        let id = Ref::from(&record(row.seq));
        let edges = changes.remove(&id).unwrap_or_default();
        let reading = c.kind == Kind::Reading;
        let changed = last.is_some_and(|cut| {
            (c.replaces.is_some() && c.learned_at > cut)
                || edges.iter().any(|(_, _, learned_at)| *learned_at > cut)
        });
        if row.replaced_by.is_some()
            || c.fiction
            || c.text.trim().is_empty()
            || !c.visible_to(agent)
            || !((reading && c.about.iter().any(|name| person.contains(&&**name))) || changed)
        {
            continue;
        }
        candidates.push(Candidate { row, source, edges });
    }
    candidates.sort_by_key(|c| (c.row.claim.kind != Kind::Reading, c.row.seq));
    Ok(candidates)
}

/// The quotes as long as the claim. No other can be the claim word for word.
fn whole(claim: &Claim) -> impl Iterator<Item = &Quote> {
    let quotes = claim.evidence.iter();
    quotes.filter(|q| q.end.checked_sub(q.start).map(|n| n as usize) == Some(claim.text.len()))
}

/// The lines whose words `select` compares.
pub(super) fn cited<'a>(candidates: &[Candidate<'a>]) -> HashSet<&'a Ref> {
    let quotes = candidates.iter().flat_map(|c| whole(&c.row.claim));
    quotes.map(|q| &q.line).collect()
}

pub(super) fn select(
    candidates: Vec<Candidate<'_>>,
    lines: &HashMap<Ref, String>,
    given: &[Quote],
    chars: usize,
) -> Result<Option<(Note, Vec<Quote>)>, PlugError> {
    let mut entries = Vec::new();
    let mut from = Vec::new();
    let mut indices = BTreeMap::new();
    let mut ranges = Vec::new();
    let mut left = chars.saturating_sub(r#"{"memory_data":[],"moirai_ranges":[]}"#.len());
    for Candidate { row, source, edges } in candidates {
        let c = &row.claim;
        // Only a cited, byte-identical slice can establish verbatim delivery.
        let Ok(end) = u32::try_from(c.text.len()) else {
            continue;
        };
        let range = whole(c)
            .find(|q| {
                lines
                    .get(&q.line)
                    .and_then(|text| text.get(q.start as usize..q.end as usize))
                    == Some(c.text.as_str())
            })
            .cloned()
            .unwrap_or(Quote {
                line: Ref::from(&record(row.seq)),
                start: 0,
                end,
            });
        if given.contains(&range) {
            continue;
        }
        let change = c
            .replaces
            .as_ref()
            .map(|r| r.why)
            .or_else(|| edges.first().map(|(_, why, _)| *why));
        let mut value = json!({"kind":c.kind,"who":c.holder,"origin":c.origin,"text":c.text,
            "held":c.held,"said":c.said_at,"change":change,"disputed":!row.undecided.is_empty()});
        if let Some(offset) = c.utc_offset_min
            && (c.held != Default::default() || !value["said"].is_null())
        {
            value["utc_offset_min"] = json!(offset);
        }
        if let Some(offset) = c.held_utc_offset_min {
            value["held_utc_offset_min"] = json!(offset);
        }
        // Append sources in entry order so later entries cannot change
        // the encoded width of an earlier range index.
        let mut sources = BTreeSet::from([record(row.seq)]);
        sources.extend(c.rests_on());
        sources.extend(source.proposal.made_from.iter().cloned());
        for (edge, ..) in &edges {
            sources.insert(record(edge.seq));
            sources.extend(edge.proposal.made_from.iter().cloned());
        }
        sources.retain(|s| !indices.contains_key(s));
        let line = SourceRef::from(&range.line);
        let index = indices
            .get(&line)
            .copied()
            .unwrap_or_else(|| from.len() + sources.range(..line).count());
        let cost = value.to_string().chars().count()
            + json!([index, range.start, range.end]).to_string().len()
            + 2 * usize::from(!entries.is_empty());
        let Some(remaining) = left.checked_sub(cost) else {
            continue;
        };
        left = remaining;
        entries.push(value);
        ranges.push(range);
        for source in sources {
            indices.insert(source.clone(), from.len());
            from.push(source);
        }
    }
    if from.is_empty() {
        return Ok(None);
    }
    let note = Note {
        text: json!({"memory_data":entries,"moirai_ranges":[]}).to_string(),
        from,
        seen: Seen::ModelOnly,
    };
    Ok(Some((request::encode(note, &ranges)?, ranges)))
}
