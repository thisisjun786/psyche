// SPDX-License-Identifier: AGPL-3.0-only
use super::{Note, PlugError, Quote, Ref, Seen, SourceRef, record, request};
use crate::mind::{
    claim::{Claim, Kind, Moment, Standing, Verdict, Why},
    ports::Kept,
};
use psys_outlets::commit::Record;
use serde_json::json;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
};

fn reported(row: &Kept) -> Moment {
    row.claim.said_at.unwrap_or(row.claim.learned_at)
}

// Collapse connected retellings, not just adjacent pairs. Never report a
// second copy when the first was already delivered in this session.
fn requests(rows: &[Kept], now: Moment, holder: &str) -> BTreeSet<u64> {
    let live: BTreeMap<_, _> = rows
        .iter()
        .filter(|r| {
            r.claim.always
                && r.claim.visible_to(holder)
                && r.claim.held.to.is_none_or(|end| now < end)
                && r.replaced_by.is_none()
                && !r.claim.fiction
                && !r.claim.text.trim().is_empty()
        })
        .map(|r| (r.seq, r))
        .collect();
    let priority = |row: &Kept| {
        (
            row.claim.held.from.is_none_or(|start| start <= now),
            reported(row),
            row.seq,
        )
    };
    let mut selected = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for &row in live.values() {
        if !seen.insert(row.seq) {
            continue;
        }
        let mut newest = row;
        let mut stack = vec![row];
        while let Some(peer) = stack.pop() {
            if priority(peer) > priority(newest) {
                newest = peer;
            }
            for id in &peer.repeats {
                if let Some(&next) = live.get(id)
                    && seen.insert(*id)
                {
                    stack.push(next);
                }
            }
        }
        if !newest
            .undecided
            .iter()
            .filter_map(|id| live.get(id))
            .any(|other| priority(other) > priority(newest))
        {
            selected.insert(newest.seq);
        }
    }
    selected
}

pub(super) struct Selection {
    pub note: Option<(Note, Vec<Quote>)>,
    pub omitted: usize,
}

/// A claim that an opening may show, in the order of showing.
pub(super) struct Candidate<'a> {
    row: &'a Kept,
    source: &'a Record,
    /// The verdicts by which it replaced something.
    edges: Vec<(&'a Record, Why, Moment)>,
}

pub(super) fn candidates<'a>(
    (agent, person): (&str, &str),
    last: Option<Moment>,
    rows: &'a [Kept],
    ledger: &'a [Record],
    now: Moment,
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
    let standing = requests(rows, now, agent);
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
            || (c.always && !standing.contains(&row.seq))
            || c.fiction
            || c.text.trim().is_empty()
            || !c.visible_to(agent)
            || !(c.always || (reading && c.about.iter().any(|name| name == person)) || changed)
        {
            continue;
        }
        candidates.push(Candidate { row, source, edges });
    }
    candidates.sort_by_key(|Candidate { row, .. }| {
        (
            !row.claim.always,
            row.claim.always && row.claim.held.from.is_some_and(|start| now < start),
            Reverse(row.claim.always.then(|| reported(row))),
            row.claim.kind != Kind::Reading,
            row.seq,
        )
    });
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
    now: Moment,
) -> Result<Selection, PlugError> {
    let mut entries = Vec::new();
    let mut from = Vec::new();
    let mut indices = BTreeMap::new();
    let mut ranges = Vec::new();
    let mut wording = HashSet::new();
    let mut missing = Vec::new();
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
        if c.always
            && !wording.insert((
                &c.holder,
                &c.text,
                c.held.from,
                c.held.to,
                &c.origin,
                c.kind,
            ))
        {
            continue;
        }
        if given.contains(&range) {
            continue;
        }
        let change = c
            .replaces
            .as_ref()
            .map(|r| r.why)
            .or_else(|| edges.first().map(|(_, why, _)| *why));
        let mut value = if c.always {
            let mut value = json!({"who":c.holder,"text":c.text});
            if c.kind != Kind::Fact {
                value["kind"] = json!(c.kind);
            }
            if let Some(origin) = &c.origin {
                value["origin"] = json!(origin);
            }
            if let Some(change) = change {
                value["change"] = json!(change);
            }
            if let Some(start) = c.held.from {
                value["held"]["from"] = json!(start);
                if now < start {
                    value["future"] = json!(true);
                }
            }
            if let Some(end) = c.held.to {
                value["held"]["to"] = json!(end);
            }
            if !row.undecided.is_empty() {
                value["disputed"] = json!(true);
            }
            value
        } else {
            json!({"kind":c.kind,"who":c.holder,"origin":c.origin,"text":c.text,
                "held":c.held,"said":c.said_at,"change":change,"disputed":!row.undecided.is_empty()})
        };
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
        let notice = if !c.always && !missing.is_empty() {
            notice_size(missing.len()).min(left)
        } else {
            0
        };
        let Some(remaining) = left.checked_sub(cost + notice) else {
            if c.always {
                missing.push(record(row.seq));
            }
            continue;
        };
        left = remaining + notice;
        entries.push(value);
        ranges.push(range);
        for source in sources {
            indices.insert(source.clone(), from.len());
            from.push(source);
        }
    }
    let omitted = missing.len();
    let mut body = json!({"memory_data":entries,"moirai_ranges":[]});
    if !missing.is_empty() && notice_size(missing.len()) <= left {
        body["more_requests"] = json!(missing.len());
        if from.is_empty() {
            // A notice has sources, but delivers no words.
            from = missing;
        }
    }
    if from.is_empty() {
        return Ok(Selection {
            note: None,
            omitted,
        });
    }
    let note = Note {
        text: body.to_string(),
        from,
        seen: Seen::ModelOnly,
    };
    Ok(Selection {
        note: Some((request::encode(note, &ranges)?, ranges)),
        omitted,
    })
}

fn notice_size(count: usize) -> usize {
    r#","more_requests":"#.len() + count.to_string().len()
}
