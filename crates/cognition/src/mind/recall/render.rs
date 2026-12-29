// SPDX-License-Identifier: MIT
//! Budget complete JSON values, including escaping, separators and framing.
use super::{
    Evidence, Quote, Ranking, Selection,
    hints::{HAPPENED, occurrence, timestamp},
    pages::Excerpt,
    record, sequence,
};
use crate::mind::{
    claim::{Claim, Kind, Moment, Ref, Standing, Why},
    ports::{Item, Kept, Said},
};
use psyche_outlets::outlets::{Note, Seen, SourceRef};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

struct Group {
    claims: Vec<u64>,
    /// Settled predecessors the question did not ask for. They keep the
    /// group's rank and provenance, never its text.
    retired: Vec<u64>,
    lines: Vec<Ref>,
    change: bool,
    disputed: bool,
}

impl Evidence {
    fn groups(&self, ranking: &Ranking) -> Vec<Group> {
        let mut edges = BTreeMap::<u64, Vec<u64>>::new();
        for (&id, row) in &self.claims {
            for other in self
                .changes
                .outgoing(id)
                .iter()
                .map(|e| e.new)
                .chain(row.repeats.iter().copied())
                .chain(row.undecided.iter().copied())
            {
                if self
                    .claims
                    .get(&other)
                    .is_some_and(|k| k.claim.fiction == row.claim.fiction)
                {
                    edges.entry(id).or_default().push(other);
                    edges.entry(other).or_default().push(id);
                }
            }
        }
        let mut groups = Vec::new();
        let mut seen = BTreeSet::new();
        let mut originals = BTreeMap::new();
        for (rank, hit) in ranking.hits.iter().enumerate() {
            let mut group = Group {
                claims: vec![],
                retired: vec![],
                lines: vec![],
                change: false,
                disputed: false,
            };
            match &hit.item {
                Item::Said(line) => {
                    originals.insert(line, rank);
                    group.lines.push(line.clone());
                }
                Item::Claim(seq) => {
                    if seen.contains(seq) {
                        continue;
                    }
                    let mut todo = vec![*seq];
                    while let Some(id) = todo.pop() {
                        if !seen.insert(id) {
                            continue;
                        }
                        let row = &self.claims[&id];
                        group.claims.push(id);
                        if let Some(related) = edges.get(&id) {
                            group.change |= !self.changes.outgoing(id).is_empty();
                            group.disputed |= row.undecided.iter().any(|k| related.contains(k));
                            todo.extend(related);
                        }
                    }
                    if group.change || group.disputed {
                        group.claims.sort();
                    } else {
                        // A later retelling can refer back to the first report.
                        group.claims.sort_by_key(|id| {
                            let c = &self.claims[id].claim;
                            (c.said_at.unwrap_or(c.learned_at), *id)
                        });
                    }
                    for &id in &group.claims {
                        group.lines.extend(
                            self.claims[&id]
                                .claim
                                .evidence
                                .iter()
                                .map(|q| q.line.clone()),
                        );
                        group
                            .lines
                            .extend(self.roots.get(&id).into_iter().flatten().cloned());
                    }
                }
            }
            groups.push((rank, group));
        }
        // A matching original can anchor a verdict, but must never
        // introduce one side on its own if the pair does not fit.
        for (rank, group) in &mut groups {
            for line in &group.lines {
                let identical = group.claims.first().is_some_and(|id| {
                    let c = &self.claims[id].claim;
                    self.lines.get(line).is_some_and(|l| {
                        l.text == c.text && l.speaker == c.holder && Some(l.at) == c.said_at
                    })
                });
                if (group.claims.len() > 1 || identical)
                    && let Some(&position) = originals.get(line)
                {
                    *rank = (*rank).min(position);
                }
            }
        }
        for (_, group) in &mut groups {
            let standing: Vec<_> = self.standing(&group.claims).collect();
            if standing.len() < group.claims.len() {
                group.retired = std::mem::replace(&mut group.claims, standing);
                group.retired.retain(|id| self.stale.contains(id));
            }
        }
        groups.sort_by_key(|(rank, g)| (*rank, g.claims.is_empty()));
        groups.into_iter().map(|(_, g)| g).collect()
    }

    fn raw(&self, line: &Said) -> Value {
        let said = timestamp(line.at, line.utc_offset_min);
        let mut value = json!({"original":line.text,"who":line.speaker,"said":said});
        if self.fiction.contains(&line.source) {
            value["fiction"] = json!(true);
        }
        value
    }
}

fn metadata(value: &mut Value, c: &Claim) {
    if let Some(confidence) = c.confidence {
        value["confidence"] = json!(confidence);
    }
    if let Some(state) = c.revision_state {
        value["revision_state"] = json!(state);
    }
}

fn statement(row: &Kept, data: &Evidence, single: bool) -> Value {
    let c = &row.claim;
    let kind = json!(c.kind);
    let mut value = json!({"who":c.holder});
    if single && let Some(label) = kind.as_str() {
        value[label] = json!(c.text);
    } else {
        value["kind"] = kind;
        if data.covered.contains(&row.seq) {
            value["already_visible"] = json!(true);
        } else {
            value["text"] = json!(c.text);
        }
    }
    if c.fiction {
        value["fiction"] = json!(true);
    }
    metadata(&mut value, c);
    if let Some(origin) = &c.origin {
        value["origin"] = json!(origin);
    }
    let outgoing = data.changes.outgoing(row.seq);
    if let Some(edge) = outgoing.first()
        && outgoing.iter().all(|e| e.why == edge.why)
    {
        match edge.why {
            Why::Changed | Why::Ended => {}
            Why::Corrected => value["status"] = json!("mistaken belief"),
            Why::Reread => value["status"] = json!("earlier interpretation"),
        }
    }
    if let Some(at) = c.said_at {
        value["said"] = json!(timestamp(at, c.utc_offset_min));
    }
    if c.kind == Kind::Event {
        if let Some(when) = occurrence(c.held, c.held_offset()) {
            value[HAPPENED] = json!(when);
        }
        return value;
    }
    if let Some(at) = c.held.from {
        value["since"] = json!(timestamp(at, c.held_offset()));
    }
    if let Some((at, source)) = data.changes.end(row) {
        value["until"] = json!(timestamp(at, data.claims[&source].claim.held_offset()));
    }
    value
}

impl Group {
    fn branched(&self, data: &Evidence) -> bool {
        self.claims.iter().any(|&id| data.changes.branches(id))
    }

    // A page must not displace the leading direct answer or split a verdict.
    fn reserve(&self, data: &Evidence, page: &Excerpt) -> Option<usize> {
        let value = if self.claims.is_empty() {
            let id = self.lines.first()?;
            if page.verbatim.iter().any(|q| &q.line == id) {
                return Some(0);
            }
            data.raw(data.lines.get(id)?)
        } else if self.claims.iter().all(|id| page.shown.contains(id)) {
            return Some(0);
        } else {
            self.value(data)
        };
        Some(value.to_string().chars().count() + 1)
    }

    fn value(&self, data: &Evidence) -> Value {
        let branched = self.branched(data);
        let mut entries = Vec::new();
        let mut shown = BTreeSet::new();
        for id in &self.claims {
            if !shown.insert(*id) {
                continue;
            }
            let row = &data.claims[id];
            let mut value = statement(row, data, self.claims.len() == 1);
            let incoming = data.changes.incoming(*id);
            if let Some(edge) = incoming.first() {
                value["change"] = if branched && incoming.iter().any(|e| e.why != edge.why) {
                    json!(incoming.iter().map(|e| e.why).collect::<Vec<_>>())
                } else {
                    json!(edge.why)
                };
            }
            if self.claims.len() == 1 {
                return value;
            }
            let mut peers = BTreeSet::new();
            // In a branch, folding two successors would erase their individual changes.
            let mut pending = if branched {
                vec![]
            } else {
                row.repeats.clone()
            };
            while let Some(peer) = pending.pop() {
                if self.claims.contains(&peer) && shown.insert(peer) {
                    pending.extend(&data.claims[&peer].repeats);
                    peers.insert(peer);
                }
            }
            if !peers.is_empty() {
                // A repeat verdict says the event is shared, not that all
                // speakers supplied the same details. Pay once per wording.
                let mut words = BTreeSet::new();
                if !data.covered.contains(id) {
                    words.insert(row.claim.text.split_whitespace().collect::<Vec<_>>());
                }
                let mut repeats = Vec::new();
                for seq in self.claims.iter().filter(|seq| peers.contains(seq)) {
                    let other = &data.claims[seq];
                    let c = &other.claim;
                    let mut peer = json!({"who":c.holder,"kind":c.kind});
                    metadata(&mut peer, c);
                    if let Some(origin) = &c.origin {
                        peer["origin"] = json!(origin);
                    }
                    if let Some(at) = c.said_at {
                        peer["said"] = json!(timestamp(at, c.utc_offset_min));
                    }
                    if !data.covered.contains(seq)
                        && words.insert(c.text.split_whitespace().collect::<Vec<_>>())
                    {
                        peer = statement(other, data, false);
                    }
                    repeats.push(peer);
                }
                value["also_said"] = Value::Array(repeats);
            }
            let label = if !data.changes.outgoing(*id).is_empty() {
                "before"
            } else if self.disputed {
                "alternative"
            } else if incoming.first().is_some_and(|e| e.why == Why::Ended)
                && (!branched || incoming.iter().all(|e| e.why == Why::Ended))
            {
                "ended"
            } else if self.change {
                "now"
            } else {
                "claim"
            };
            entries.push(json!({(label):value}));
        }
        if self.disputed {
            json!({"undecided":entries})
        } else {
            Value::Array(entries)
        }
    }
}

const OPEN: &str = "{\"memory_data\":[";
const CLOSE: &str = "]}";
/// Said once per note, and only when its entries come from different times.
const GUIDE: &str = "],\"guide\":\"For current questions, prefer the most recent state. \
    For questions about the past, use the earlier states.\"}";

struct Pack {
    left: usize,
    entries: Vec<String>,
    from: BTreeSet<SourceRef>,
    lines: BTreeSet<Ref>,
}

impl Pack {
    fn push(&mut self, value: Value) -> bool {
        let text = value.to_string();
        let cost = text.chars().count() + usize::from(!self.entries.is_empty());
        if cost > self.left {
            return false;
        }
        self.left -= cost;
        self.entries.push(text);
        true
    }

    fn line(&mut self, data: &Evidence, line: &Said) -> bool {
        if self.lines.contains(&line.source) {
            return true;
        }
        if !self.push(data.raw(line)) {
            return false;
        }
        self.lines.insert(line.source.clone());
        self.from.insert((&line.source).into());
        true
    }
}

pub(super) fn select(
    ranking: &mut Ranking,
    data: &mut Evidence,
    chars: usize,
    page: Option<Excerpt>,
) -> Option<(Note, Vec<Quote>)> {
    // A small note keeps its space for memories. Every entry is dated anyway.
    let guided = chars >= GUIDE.len() * 8 && {
        let claims = data.claims.values().map(|k| said(&k.claim));
        varied(claims.chain(data.lines.values().map(|l| l.at)))
    };
    let close = if guided { GUIDE } else { CLOSE };
    let mut pack = Pack {
        left: chars.checked_sub(OPEN.len() + close.len())?,
        entries: vec![],
        from: BTreeSet::new(),
        lines: BTreeSet::new(),
    };
    let mut shown = BTreeSet::<u64>::new();
    let mut direct_first = false;
    let mut protected = BTreeSet::new();
    // An excerpt can omit a branch. Render the complete group instead
    // if the page cites any of its claims.
    if let Some((page, groups)) = page.map(|p| (p, data.groups(ranking)))
        && !groups.iter().any(|g| {
            g.branched(data)
                && g.claims
                    .iter()
                    .any(|&id| page.from.contains(&SourceRef::from(&record(id))))
        })
        && let Some(first) = groups.first()
        && let Some(cost) = first.reserve(data, &page)
        && cost.saturating_add(page.value.to_string().chars().count()) <= pack.left
        && pack.push(page.value)
    {
        direct_first = cost > 0;
        pack.from.extend(page.from);
        for quote in page.verbatim {
            pack.lines.insert(quote.line.clone());
            data.ranges.insert(quote.line.clone(), vec![quote]);
        }
        for row in data.claims.values_mut() {
            row.repeats.retain(|seq| !page.shown.contains(seq));
            if page.shown.contains(&row.seq) {
                row.repeats.clear();
                for quote in &row.claim.evidence {
                    if let Some(line) = data.lines.get(&quote.line)
                        && line.speaker == row.claim.holder
                        && covers(&row.claim.text, line)
                    {
                        protected.insert(&line.source);
                    }
                }
            }
        }
        shown.extend(&page.shown);
        data.covered.extend(page.shown);
    }
    let groups = data.groups(ranking);
    let mut centers = Vec::new();
    let mut context = Vec::new();
    for group in &groups {
        if group.claims.is_empty() {
            if !protected.contains(&group.lines[0])
                && let Some(line) = data.lines.get(&group.lines[0])
                && pack.line(data, line)
            {
                centers.push(line);
            }
        } else {
            if group.claims.iter().all(|id| data.covered.contains(id)) {
                continue;
            }
            if !pack.push(group.value(data)) {
                if group.change || group.disputed {
                    protected.extend(&group.lines);
                } else if group.claims.len() > 1 {
                    // When the full group cannot fit, give each distinct
                    // original a turn before another copy spends its space.
                    let mut words = BTreeSet::new();
                    for line in group.lines.iter().filter_map(|r| data.lines.get(r)) {
                        if !protected.contains(&line.source)
                            && words.insert(line.text.split_whitespace().collect::<Vec<_>>())
                            && pack.line(data, line)
                        {
                            centers.push(line);
                        }
                    }
                } else {
                    context.extend(&group.lines);
                }
                continue;
            }
            shown.extend(&group.claims);
            for id in &group.claims {
                let c = &data.claims[id].claim;
                pack.from.insert((&record(*id)).into());
                pack.from.extend(c.rests_on());
                for q in &c.evidence {
                    if let Some(line) = data.lines.get(&q.line) {
                        if line.text == c.text
                            && line.speaker == c.holder
                            && Some(line.at) == c.said_at
                        {
                            pack.lines.insert(q.line.clone());
                        } else if line.speaker == c.holder && covers(&c.text, line) {
                            protected.insert(&q.line);
                        }
                    }
                }
            }
            // The answer rests on the decision even when only its result shows.
            let member = |id| group.claims.contains(&id) || group.retired.contains(&id);
            for (&seq, v) in &data.verdicts {
                if sequence(&v.earlier).is_some_and(member)
                    && sequence(&v.later).is_some_and(member)
                    && v.standing != Standing::Together
                {
                    pack.from.insert((&record(seq)).into());
                }
            }
            for line in group.lines.iter().filter_map(|r| data.lines.get(r)) {
                centers.push(line);
                context.push(&line.source);
            }
        }
    }
    for source in context {
        if !protected.contains(source)
            && let Some(line) = data.lines.get(source)
        {
            pack.line(data, line);
        }
    }
    let mut ordered: Vec<_> = data.lines.values().collect();
    ordered.sort_by_key(|line| (&line.session, line.place));
    let selected: BTreeSet<_> = centers.iter().map(|l| &l.source).collect();
    for (i, line) in ordered.iter().enumerate() {
        if !protected.contains(&line.source)
            && ordered[i.saturating_sub(1)..(i + 2).min(ordered.len())]
                .iter()
                .any(|c| c.session == line.session && selected.contains(&c.source))
        {
            pack.line(data, line);
        }
    }
    // Note.from also includes dependencies whose text never reached the
    // model. Decide from the actual packed statements and verbatim lines.
    for hit in &mut ranking.hits {
        if let Some(audit) = &mut hit.audit {
            audit.selection = match &hit.item {
                Item::Claim(id) if shown.contains(id) => Selection::Selected,
                Item::Said(id) if pack.lines.contains(id) => Selection::Selected,
                Item::Said(id) if protected.contains(id) => Selection::Suppressed,
                item if data.superseded(item) => Selection::Suppressed,
                _ => Selection::ExcludedByBudget,
            };
        }
    }
    if pack.entries.is_empty() {
        return None;
    }
    let close = if guided && {
        let claims = shown
            .iter()
            .filter_map(|id| data.claims.get(id))
            .map(|k| said(&k.claim));
        varied(
            claims.chain(
                pack.lines
                    .iter()
                    .filter_map(|id| Some(data.lines.get(id)?.at)),
            ),
        )
    } {
        GUIDE
    } else {
        CLOSE
    };
    if direct_first && pack.entries.len() > 1 {
        pack.entries.swap(0, 1);
    }
    let delivered = pack
        .lines
        .iter()
        .filter_map(|id| data.ranges.get(id))
        .flatten()
        .cloned()
        .collect();
    Some((
        Note {
            text: format!("{OPEN}{}{close}", pack.entries.join(",")),
            from: pack.from.into_iter().collect(),
            seen: Seen::ModelOnly,
        },
        delivered,
    ))
}

fn said(c: &Claim) -> Moment {
    c.said_at.unwrap_or(c.learned_at)
}

fn varied(mut times: impl Iterator<Item = Moment>) -> bool {
    times
        .next()
        .is_some_and(|first| times.any(|at| at != first))
}

// Only compare a claim with its own source. Punctuation, case and digits
// can be part of the requested wording, even in a single token.
fn covers(claim: &str, line: &Said) -> bool {
    let source: Vec<_> = line.text.split_whitespace().collect();
    let stated: Vec<_> = claim.split_whitespace().collect();
    if source.is_empty() {
        return false;
    }
    // A speaker substitution at the start ("I ..."/"Ada ...") is common
    // in extracted statements. Require the entire rest in the same order.
    stated.windows(source.len()).any(|w| w == source)
        || (source.len() >= 4
            && source[0].chars().all(char::is_alphabetic)
            && !line.speaker.is_empty()
            && claim.strip_prefix(&line.speaker).is_some_and(|rest| {
                rest.starts_with(char::is_whitespace)
                    && rest.split_whitespace().eq(source[1..].iter().copied())
            }))
}
