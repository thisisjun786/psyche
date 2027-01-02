// SPDX-License-Identifier: AGPL-3.0-only
//! Budget complete JSON values, including escaping, separators and framing.
//! Entries are chosen by rank and then shown in the order they were said.
use super::{
    Evidence, Limits, Query, Quote, Ranking, Selection,
    hints::{HAPPENED, occurrence, timestamp},
    limits::{excerpt, original, shortened},
    pages::Excerpt,
    record, sequence,
    window::{adds, told},
    wording,
    zoom::Turn,
};
use crate::mind::{
    claim::{Claim, Kind, Moment, Ref, Standing, Why},
    korean::stem,
    ports::{Item, Kept, Said},
};
use psys_outlets::outlets::{Note, Seen, SourceRef};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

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

    /// Shorten a long original around what it was found for.
    fn excerpt(&self, line: &Said, question: &str, cap: usize) -> Option<Vec<Range<usize>>> {
        let link = self
            .links
            .steps
            .iter()
            .find(|link| matches!(&link.item, Item::Said(id) if *id == line.source));
        excerpt(&line.text, question, link.map(|l| l.text.as_str()), cap)
    }

    /// `kept` lists what is left of a long original.
    fn quoted(&self, line: &Said, kept: Option<&[Range<usize>]>) -> Value {
        let said = timestamp(line.at, line.utc_offset_min);
        let mut value = json!({"original":line.text,"who":line.speaker,"said":said});
        if let Some(kept) = kept {
            value["original"] = json!(shortened(&line.text, kept));
            value["shortened"] = json!(true);
        }
        if self.fiction.contains(&line.source) {
            value["fiction"] = json!(true);
        } else {
            self.outdate(&mut value, "original", &line.speaker, line.at);
        }
        value
    }
}

impl Evidence {
    /// Name the values in an entry that a later statement replaced. The words
    /// stay, since they can be what a question about then asks for.
    fn outdate(&self, value: &mut Value, field: &str, speaker: &str, at: Moment) {
        let Some(text) = value[field].as_str() else {
            return;
        };
        let found: BTreeSet<_> = self
            .links
            .earlier
            .iter()
            .filter(|old| old.speaker == speaker && at <= old.at && text.contains(&old.text))
            .map(|old| old.text.as_str())
            .collect();
        if found.contains(text.trim()) {
            value["status"] = json!(EARLIER);
        } else if !found.is_empty() {
            value["earlier_values"] = json!(found);
        }
    }

    /// Keep only what the facts that get space in the note can prove, and
    /// leave every pair that was compared to its verdict.
    fn confirm(&mut self, linked: &[&Group]) {
        let claims = |item: &Item| -> Vec<Ref> {
            match item {
                Item::Claim(id) => vec![record(*id)],
                Item::Said(line) => self
                    .claims
                    .iter()
                    .filter(|(_, row)| row.claim.evidence.iter().any(|q| &q.line == line))
                    .map(|(&id, _)| record(id))
                    .collect(),
            }
        };
        let open = |a: &Ref, b: &Ref| {
            let (Some(x), Some(y)) = (sequence(a), sequence(b)) else {
                return false;
            };
            self.compared.contains(&(a.clone(), b.clone()))
                || self.compared.contains(&(b.clone(), a.clone()))
                || self
                    .claims
                    .get(&x)
                    .is_some_and(|k| k.undecided.contains(&y))
                || self
                    .claims
                    .get(&y)
                    .is_some_and(|k| k.undecided.contains(&x))
        };
        let mut earlier = self.links.earlier.clone();
        earlier.retain(|old| {
            let (before, after) = (claims(&old.item), claims(&old.by));
            linked.iter().any(|group| group.holds(&old.by))
                && !before.iter().any(|a| after.iter().any(|b| open(a, b)))
        });
        self.links.earlier = earlier;
    }
}

const EARLIER: &str = "earlier value";

fn metadata(value: &mut Value, c: &Claim) {
    if let Some(confidence) = c.confidence {
        value["confidence"] = json!(confidence);
    }
    if let Some(state) = c.revision_state {
        value["revision_state"] = json!(state);
    }
}

fn kind_label(kind: &Value) -> &str {
    kind.as_str().unwrap_or("text")
}

fn statement(row: &Kept, data: &Evidence, single: bool) -> Value {
    let c = &row.claim;
    let kind = json!(c.kind);
    let mut value = json!({"who":c.holder});
    if single && kind.is_string() {
        value[kind_label(&kind)] = json!(c.text);
    } else {
        value["kind"] = kind.clone();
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
    if outgoing.is_empty() && !c.fiction {
        let field = if value["text"].is_string() {
            "text"
        } else {
            kind_label(&kind)
        };
        data.outdate(&mut value, field, &c.holder, said(c));
    }
    if let Some(at) = c.said_at {
        value["said"] = json!(timestamp(at, c.utc_offset_min));
    } else {
        // Every entry needs a date to stand in a timeline.
        value["learned"] = json!(timestamp(c.learned_at, None));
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
    fn holds(&self, item: &Item) -> bool {
        match item {
            Item::Claim(id) => self.claims.contains(id),
            Item::Said(line) => self.claims.is_empty() && self.lines.contains(line),
        }
    }

    /// The space of the shortest useful form.
    fn preview(&self, data: &Evidence, query: &Query<'_>, brief: Option<&str>) -> usize {
        let value = if self.claims.is_empty() {
            let Some(line) = self.lines.first().and_then(|id| data.lines.get(id)) else {
                return 0;
            };
            let cap = preview(&query.limits, brief, line);
            let kept = data.excerpt(line, query.question, cap);
            data.quoted(line, kept.as_deref())
        } else {
            self.value(data)
        };
        value.to_string().chars().count() + 1
    }

    /// A change stands where its latest state was said, a repeated statement
    /// where it was said first.
    fn place(&self, data: &Evidence) -> Place {
        let rows = self.claims.iter().map(|id| &data.claims[id].claim);
        let shown = if self.change || self.disputed {
            rows.max_by_key(|c| said(c))
        } else {
            rows.min_by_key(|c| said(c))
        };
        let Some(c) = shown else {
            return Place::Overview;
        };
        let line = c.evidence.iter().find_map(|q| data.lines.get(&q.line));
        Place::Said(
            said(c),
            line.map(|l| (l.session.clone(), l.place)),
            Part::Statement,
        )
    }

    /// The originals that may be shown instead of a statement that is too
    /// long. Nothing can stand in for a dispute or for both sides of a change.
    /// Once only the current state is left, its own words can, if they say
    /// nothing else.
    fn stand_ins<'a>(&'a self, data: &'a Evidence) -> Vec<&'a Ref> {
        if self.disputed || self.change && self.claims.len() > 1 {
            return vec![];
        }
        self.claims
            .iter()
            .map(|id| &data.claims[id].claim)
            .flat_map(|c| c.evidence.iter().map(move |q| (c, &q.line)))
            .filter(|(c, id)| {
                data.lines.get(id).is_some_and(|line| {
                    !self.change || line.speaker == c.holder && covers(&c.text, line)
                })
            })
            .map(|(_, id)| id)
            .collect()
    }

    /// The answer rests on the decision even when only its result shows.
    fn decisions(&self, data: &Evidence) -> Vec<SourceRef> {
        let member = |id| self.claims.contains(&id) || self.retired.contains(&id);
        data.verdicts
            .iter()
            .filter(|(_, v)| {
                sequence(&v.earlier).is_some_and(member)
                    && sequence(&v.later).is_some_and(member)
                    && v.standing != Standing::Together
            })
            .map(|(&seq, _)| (&record(seq)).into())
            .collect()
    }

    fn branched(&self, data: &Evidence) -> bool {
        self.claims.iter().any(|&id| data.changes.branches(id))
    }

    // A page must not displace the leading direct answer or split a verdict.
    fn reserve(&self, data: &Evidence, query: &Query<'_>, page: &Excerpt) -> Option<usize> {
        let value = if self.claims.is_empty() {
            let id = self.lines.first()?;
            if page.verbatim.iter().any(|q| &q.line == id) {
                return Some(0);
            }
            let line = data.lines.get(id)?;
            let kept = data.excerpt(line, query.question, query.limits.full_chars);
            data.quoted(line, kept.as_deref())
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
const GUIDE: &str = "],\"guide\":\"Entries run from oldest to newest. For current questions, prefer the most recent state. \
    For questions about the past, use the earlier states. State what these entries support plainly. \
    If none mentions what is asked, say so instead of using something similar.\"}";

/// Where an entry stands in the note. A timeline page spans many dates and
/// follows the dated entries.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Said(Moment, Option<(String, u64)>, Part),
    Overview,
    /// Lines of facts, the most recently stated one last.
    Connected(usize),
}

/// A statement follows the words it was drawn from.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Original,
    Statement,
}

struct Entry {
    place: Place,
    text: String,
}

/// A reply that must leave room for what the person said elsewhere.
fn reply(brief: Option<&str>, line: &Said) -> bool {
    !line.person && brief.is_some_and(|agent| line.speaker == agent)
}

/// The first share of an original. [`Pack::extend`] returns to those that
/// were shortened once every match had its turn.
fn preview(limits: &Limits, brief: Option<&str>, line: &Said) -> usize {
    let whole = limits.preview_chars;
    if reply(brief, line) { whole / 2 } else { whole }
}

struct Pack<'a> {
    question: &'a str,
    agent: &'a str,
    /// Whose replies start short, if the answer is spread over conversations.
    brief: Option<&'a str>,
    /// The best matching reply, if the question is about what the agent said.
    asked: Option<Ref>,
    chars: usize,
    limits: Limits,
    /// How many more statements and originals fit, and how many of them may be
    /// there only to explain another.
    items: usize,
    aside: usize,
    /// Whether the current step only adds such context.
    explains: bool,
    /// Long originals shown beyond a preview so far.
    long: usize,
    left: usize,
    /// Part of `left` that the current step must not spend.
    held: usize,
    /// What the next best matches need. Only a preview may use it.
    ahead: usize,
    entries: Vec<Entry>,
    from: BTreeSet<SourceRef>,
    lines: BTreeSet<Ref>,
    /// What a shortened original still shows, by its place in `entries`.
    cut: BTreeMap<Ref, (usize, Vec<Quote>)>,
    /// Shortened originals beside a statement that they do not show. They must
    /// not grow into a repetition of it.
    beside: BTreeSet<Ref>,
    /// The entries that `zoom` added, and what is left of their share.
    around: (Range<usize>, usize),
}

impl Pack<'_> {
    fn push(&mut self, place: Place, value: &Value) -> bool {
        let text = value.to_string();
        let cost = text.chars().count() + usize::from(!self.entries.is_empty());
        if cost > self.left.saturating_sub(self.held) {
            return false;
        }
        self.left -= cost;
        self.entries.push(Entry { place, text });
        true
    }

    fn reply(&self, line: &Said) -> bool {
        reply(self.brief, line)
    }

    fn preview(&self, line: &Said) -> usize {
        preview(&self.limits, self.brief, line)
    }

    /// Show a statement, or a change or dispute as one entry.
    fn statement(&mut self, place: Place, value: &Value) -> bool {
        let shown = self.items > 0 && self.push(place, value);
        self.items -= usize::from(shown);
        shown
    }

    /// Whether an original in the note already says what this statement does. A
    /// shortened one can lack it, and then has to name each of its numbers and
    /// at least half of its words.
    fn says(&self, line: &Ref, claim: &Claim) -> bool {
        let Some((at, _)) = self.cut.get(line) else {
            return self.lines.contains(line);
        };
        let shown = wording::words(&self.entries[*at].text);
        let words = wording::words(&claim.text);
        let found = |word: &&String| {
            let stem = stem(word);
            shown.contains(*word)
                || stem.chars().nth(1).is_some() && shown.iter().any(|w| w.starts_with(stem))
        };
        let number = |word: &&String| word.contains(|c: char| c.is_ascii_digit());
        words.iter().filter(number).all(|word| shown.contains(word))
            && words.iter().filter(found).count() * 2 >= words.len()
    }

    /// The most that an original may take, whatever its turn allows.
    fn allowance(&self, line: &Said, cap: usize) -> usize {
        let limited = reply(Some(self.agent), line) && self.asked.as_ref() != Some(&line.source);
        let most = self.limits.reply_chars.filter(|_| limited);
        most.map_or(cap, |most| cap.min(most))
    }

    /// Show an original that ranked on its own. The first few long ones may
    /// use the full allowance.
    fn hit(&mut self, data: &Evidence, line: &Said) -> bool {
        if self.reply(line) {
            return self.line(data, line, self.preview(line));
        }
        let long = line.text.chars().nth(self.limits.preview_chars).is_some();
        if !long || self.long >= self.limits.full_items || self.lines.contains(&line.source) {
            return self.line(data, line, self.limits.preview_chars);
        }
        let shown = self.line(data, line, self.limits.full_chars);
        self.long += usize::from(shown);
        shown
    }

    /// Show the reply that the question asks about up to the full allowance,
    /// whatever its rank, or leave it to its turn. `held` is what the better
    /// matches need. Returns whether it now takes a place among the long ones.
    fn answer(&mut self, data: &Evidence, held: usize) -> Option<bool> {
        let line = data.lines.get(self.asked.as_ref()?)?;
        if self.lines.contains(&line.source) {
            return None;
        }
        self.held = held;
        let shown = self.fit(data, line, self.limits.full_chars);
        self.held = 0;
        shown.then(|| line.text.chars().nth(self.limits.preview_chars).is_some())
    }

    fn line(&mut self, data: &Evidence, line: &Said, cap: usize) -> bool {
        if self.lines.contains(&line.source) {
            return true;
        }
        let cap = if line.person {
            cap.max(self.limits.person_chars)
        } else {
            cap
        };
        // Without room for the full allowance, a preview may still fit.
        let held = self.held;
        if line.text.chars().nth(self.limits.preview_chars).is_some() {
            self.held += self.ahead;
        }
        let whole = self.fit(data, line, cap);
        self.held = held;
        whole || self.limits.preview_chars < cap && self.fit(data, line, self.limits.preview_chars)
    }

    fn fit(&mut self, data: &Evidence, line: &Said, cap: usize) -> bool {
        if self.items == 0 || self.explains && self.aside == 0 {
            return false;
        }
        let kept = data.excerpt(line, self.question, self.allowance(line, cap));
        if kept.as_ref().is_some_and(Vec::is_empty) {
            return false;
        }
        let place = Place::Said(
            line.at,
            Some((line.session.clone(), line.place)),
            Part::Original,
        );
        if !self.push(place, &data.quoted(line, kept.as_deref())) {
            return false;
        }
        self.items -= 1;
        self.aside -= usize::from(self.explains);
        if let Some(kept) = kept {
            let spans = original(&data.ranges[&line.source], &kept);
            self.cut
                .insert(line.source.clone(), (self.entries.len() - 1, spans));
        }
        self.lines.insert(line.source.clone());
        self.from.insert((&line.source).into());
        true
    }

    /// Give unused space back to shortened originals, the reply in question and
    /// then the best match first, once everything else had its turn. Context still keeps to its own share.
    fn extend(&mut self, data: &Evidence) {
        let mut cut: Vec<_> = self
            .cut
            .iter()
            .filter(|(id, _)| !self.beside.contains(*id))
            .map(|(id, (at, _))| (self.asked.as_ref() != Some(id), *at, id.clone()))
            .collect();
        cut.sort_unstable();
        for (_, at, id) in cut {
            let line = &data.lines[&id];
            let most = self.allowance(line, self.limits.full_chars);
            let kept = data.excerpt(line, self.question, most);
            let text = data.quoted(line, kept.as_deref()).to_string();
            let old = self.entries[at].text.chars().count();
            let Some(more) = text.chars().count().checked_sub(old) else {
                continue;
            };
            let around = self.around.0.contains(&at);
            if more == 0 || more > self.left || around && more > self.around.1 {
                continue;
            }
            self.left -= more;
            if around {
                self.around.1 -= more;
            }
            self.entries[at].text = text;
            match kept {
                Some(kept) => {
                    let spans = original(&data.ranges[&id], &kept);
                    self.cut.insert(id, (at, spans));
                }
                None => {
                    self.cut.remove(&id);
                }
            }
        }
    }

    /// Repeat each line of facts in one piece. Its entries stand apart in the
    /// timeline, among the values they replaced. Every sentence must already
    /// be in the note, so this adds neither a source nor new words.
    fn connect(&mut self, data: &Evidence, shown: &BTreeSet<u64>, room: impl Fn(usize) -> usize) {
        for (at, line) in data.links.lines.iter().enumerate() {
            let place = Place::Connected(data.links.lines.len() - at);
            if self.entries.iter().any(|entry| entry.place == place) {
                continue;
            }
            let present = line.iter().all(|step| {
                let source = match &step.item {
                    Item::Claim(id) => shown.contains(id),
                    Item::Said(id) => self.lines.contains(id),
                };
                // Visible or shortened words may be missing from the entry.
                let quoted = json!(step.text).to_string();
                let words = &quoted[1..quoted.len() - 1];
                source && self.entries.iter().any(|entry| entry.text.contains(words))
            });
            let facts: Vec<_> = line
                .iter()
                .map(|step| json!({"fact":step.text,"said":timestamp(step.at, None)}))
                .collect();
            let value = json!({"connected_facts":facts});
            // It must not take the place of what the matches themselves say.
            if present && value.to_string().chars().count() < room(self.left) {
                self.push(place, &value);
            }
        }
    }

    /// The turns around the best matches, within their own share of the note.
    fn zoom(
        &mut self,
        data: &Evidence,
        turns: &[Turn],
        groups: &[Group],
        shown: &BTreeSet<u64>,
        protected: &BTreeSet<&Ref>,
        stated: &BTreeSet<&Ref>,
    ) {
        self.explains = true;
        let share = self.limits.zoom_share(self.chars);
        // Context must not use up what the next matches need, nor they its own.
        let ahead = self.ahead.min(self.left / 2);
        self.held = self.left.saturating_sub(share).max(ahead);
        let ahead = std::mem::take(&mut self.ahead);
        let first = self.entries.len();
        // A change or a dispute is shown whole or not at all. The original of
        // one side must not get past it, whether or not it fits later.
        let sides: BTreeSet<_> = groups
            .iter()
            .filter(|group| group.change || group.disputed)
            .flat_map(|group| &group.lines)
            .collect();
        for turn in turns {
            // What a statement is still to say does not go first as context.
            if protected.contains(&turn.line)
                || sides.contains(&turn.line)
                || stated.contains(&turn.line)
            {
                continue;
            }
            // Turns beside a match that did not fit would only be noise.
            let explains = turn.center
                || self.lines.contains(&turn.of)
                || shown.iter().any(|&id| cites(&data.claims[&id], &turn.of))
                || data
                    .lines
                    .get(&turn.of)
                    .is_none_or(|line| !sides.contains(&turn.of) && data.restated(line));
            let line = &data.lines[&turn.line];
            if explains && !data.restated(line) {
                let preview = self.preview(line);
                if turn.center {
                    let cap = if self.reply(line) {
                        preview
                    } else {
                        self.limits.person_chars.max(preview)
                    };
                    self.line(data, line, cap);
                } else if !self.lines.contains(&line.source) {
                    // Whoever said it, a few long turns must not keep the
                    // turns beside the other matches out.
                    self.fit(data, line, preview);
                }
            }
        }
        self.around = (first..self.entries.len(), self.left - self.held);
        self.held = 0;
        self.ahead = ahead;
        self.explains = false;
    }
}

fn cites(row: &Kept, line: &Ref) -> bool {
    row.claim.evidence.iter().any(|q| &q.line == line)
}

impl Evidence {
    /// Whether an original has to stand for a statement drawn from it. Either
    /// only it mentions a part of the question, or it is about as short and
    /// leaves no part out. What the statement alone can say, such as a date that
    /// was worked out, its state or its source, outweighs both.
    fn outweighs(&self, line: &Said, claim: &Claim, question: &str) -> bool {
        const DAY: i64 = 86_400_000;
        let said = said(claim).0;
        let dated = claim.held.to.is_some()
            || (claim.held.from).is_some_and(|from| from.0.abs_diff(said) > DAY.unsigned_abs());
        let most = SHORT.max(claim.text.chars().count() * 2);
        let short = line.text.chars().nth(most).is_none();
        let marked =
            claim.confidence.is_some() || claim.revision_state.is_some() || claim.origin.is_some();
        !(dated || marked || line.speaker == claim.holder && covers(&claim.text, line))
            && (adds(question, &claim.text, &line.text)
                || short && !adds(question, &line.text, &claim.text))
    }

    /// Whether the note shows how this statement leads on to another source.
    /// That line quotes its words.
    fn connects(&self, id: u64, claim: &Claim) -> bool {
        let own = |item: &Item| match item {
            Item::Claim(other) => *other == id,
            Item::Said(line) => claim.evidence.iter().any(|q| &q.line == line),
        };
        let lines = self.links.lines.iter();
        lines
            .map(|line| line.iter().map(|step| &step.item))
            .any(|mut items| items.clone().any(|item| *item == Item::Claim(id)) && !items.all(own))
    }

    /// A statement that repeats the whole turn takes its place.
    fn restated(&self, line: &Said) -> bool {
        self.claims.values().any(|row| {
            cites(row, &line.source)
                && line.speaker == row.claim.holder
                && covers(&row.claim.text, line)
        })
    }
}

impl Group {
    /// The one statement of this group, if it was drawn from what somebody said
    /// and decides nothing between several.
    fn plain<'a>(&self, data: &'a Evidence) -> Option<&'a Claim> {
        let [id] = self.claims.as_slice() else {
            return None;
        };
        let claim = &data.claims[id].claim;
        (!self.change && !self.disputed && extracted(claim) && !data.covered.contains(id))
            .then_some(claim)
    }
}

/// Whether a claim restates its originals, rather than interpreting them.
fn extracted(claim: &Claim) -> bool {
    !matches!(claim.kind, Kind::Reading | Kind::Page)
        && claim.derived_from.is_empty()
        && !claim.evidence.is_empty()
}

/// An original that costs no more than a statement about it, in characters.
const SHORT: usize = 200;

/// The originals that a plain statement says in fewer words. The person's own
/// words may go first by rank if they fit whole, and the statement then adds
/// nothing. Any other original leaves its turn to the statement, unless it outweighs it.
fn stated<'a>(
    data: &'a Evidence,
    query: &Query<'_>,
    order: &mut Vec<&'a Group>,
    linked: usize,
) -> BTreeSet<&'a Ref> {
    let mut at = linked;
    while at < order.len() {
        let group = order[at];
        if group.claims.is_empty()
            && let Some(line) = group.lines.first().and_then(|id| data.lines.get(id))
            && (!line.person || line.text.chars().nth(query.limits.person_chars).is_some())
            && let Some(later) = (at + 1..order.len()).find(|&next| {
                order[next].plain(data).is_some_and(|claim| {
                    claim.evidence.iter().any(|q| q.line == line.source)
                        && !data.outweighs(line, claim, query.question)
                })
            })
        {
            let statement = order.remove(later);
            order.insert(at, statement);
            at += 1;
        }
        at += 1;
    }
    order
        .iter()
        .filter_map(|group| group.plain(data))
        .flat_map(|claim| claim.evidence.iter().map(|q| &q.line))
        .collect()
}

/// The best matching reply of the agent and its place in the order. One side
/// of a change or a dispute must not be shown alone, and a statement that
/// repeats a reply already shows it, so the next best reply counts then.
///
/// A request often shares more words with the question than its reply does.
/// The long reply right after a matching request by the person therefore ranks
/// with that request. A short one needs no more than its preview.
fn asked(
    data: &Evidence,
    order: &[&Group],
    protected: &BTreeSet<&Ref>,
    agent: &str,
    preview_chars: usize,
) -> Option<(usize, Ref)> {
    let sides: BTreeSet<_> = order
        .iter()
        .filter(|group| group.change || group.disputed)
        .flat_map(|group| &group.lines)
        .collect();
    let open = |line: &&Said| {
        reply(Some(agent), line)
            && !sides.contains(&line.source)
            && !protected.contains(&line.source)
            && !data.superseded(&Item::Said(line.source.clone()))
            && !data.restated(line)
    };
    // A statement lists what it cites in no order of relevance. The originals
    // that also matched on their own have one.
    let rank = |line: &&Said| {
        let own = Item::Said(line.source.clone());
        let at = order.iter().position(|group| group.holds(&own));
        at.unwrap_or(order.len())
    };
    let next = |line: &Said| {
        let request = line.person
            && !sides.contains(&line.source)
            && !data.superseded(&Item::Said(line.source.clone()));
        let place = line.place.checked_add(1).filter(|_| request)?;
        data.lines.values().find(|next| {
            next.session == line.session
                && next.place == place
                && next.text.chars().nth(preview_chars).is_some()
                && !data.unfit.contains(&Item::Said(next.source.clone()))
                && open(next)
        })
    };
    order.iter().enumerate().find_map(|(at, group)| {
        let lines = || group.lines.iter().filter_map(|id| data.lines.get(id));
        // A request that a statement cites counts where it matched itself.
        let matched = lines().filter(|_| group.claims.is_empty());
        let line = lines()
            .filter(open)
            .min_by_key(rank)
            .or_else(|| matched.filter_map(next).next())?;
        Some((at, line.source.clone()))
    })
}

/// Matches that get at least a preview before any other gets more than that.
const HEAD: usize = 12;

/// The groups in the order they are offered space, and how many of them stand
/// first because they lead to the answer together. Rank counts words shared
/// with the question, and the fact at the end of such a line shares few. The
/// line gets at most a third of the note and otherwise keeps its rank.
fn arrange<'a>(
    data: &Evidence,
    query: &Query<'_>,
    groups: &'a [Group],
    left: usize,
    brief: Option<&str>,
) -> (Vec<&'a Group>, usize) {
    let mut first = Vec::new();
    let mut space = left / 3;
    for link in &data.links.steps {
        let Some(at) = groups.iter().position(|group| group.holds(&link.item)) else {
            continue;
        };
        if data.superseded(&link.item) || first.contains(&at) {
            continue;
        }
        let cost = groups[at].preview(data, query, brief);
        if cost <= space {
            space -= cost;
            first.push(at);
        }
    }
    let rest = (0..groups.len()).filter(|at| !first.contains(at));
    let order = first.iter().copied().chain(rest);
    (order.map(|at| &groups[at]).collect(), first.len())
}

pub(super) fn select(
    ranking: &mut Ranking,
    data: &mut Evidence,
    query: &Query<'_>,
    page: Option<Excerpt>,
    turns: &[Turn],
) -> Option<(Note, Vec<Quote>)> {
    let chars = query.chars;
    // A small note keeps its space for memories. Every entry is dated anyway.
    let guided = chars >= GUIDE.len() * 8 && {
        let claims = data.claims.values().map(|k| said(&k.claim));
        varied(claims.chain(data.lines.values().map(|l| l.at)))
    };
    let close = if guided { GUIDE } else { CLOSE };
    let agent = query.owner.agent();
    let brief = wording::gathers(query.question, agent).then_some(agent);
    let mut pack = Pack {
        question: query.question,
        agent,
        items: query.limits.items.unwrap_or(usize::MAX),
        aside: query.limits.items.map_or(usize::MAX, |items| items / 3),
        explains: false,
        brief,
        asked: None,
        chars,
        limits: query.limits,
        long: 0,
        held: 0,
        ahead: 0,
        cut: BTreeMap::new(),
        beside: BTreeSet::new(),
        around: (0..0, 0),
        left: chars.checked_sub(OPEN.len() + close.len())?,
        entries: vec![],
        from: BTreeSet::new(),
        lines: BTreeSet::new(),
    };
    let mut shown = BTreeSet::<u64>::new();
    let mut paged = Vec::new();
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
        && let Some(cost) = first.reserve(data, query, &page)
        && cost.saturating_add(page.value.to_string().chars().count()) <= pack.left
        && pack.push(Place::Overview, &page.value)
    {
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
                        paged.push(line.source.clone());
                    }
                }
            }
        }
        shown.extend(&page.shown);
        data.covered.extend(page.shown);
    }
    let groups = data.groups(ranking);
    let mut centers = Vec::new();
    let mut repeated = BTreeSet::<u64>::new();
    let mut context = Vec::new();
    // The best answers go first, then the conversation around them. Everything
    // else shares what they leave.
    let (mut order, linked) = arrange(data, query, &groups, pack.left, brief);
    data.confirm(&order[..linked]);
    let data = &*data;
    let stated = stated(data, query, &mut order, linked);
    let mut protected: BTreeSet<_> = paged.iter().collect();
    let lead = linked + query.limits.full_items.clamp(1, groups.len().max(1));
    // A few long originals must not push the matches right behind them out.
    let needs: Vec<_> = order
        .iter()
        .take(linked + HEAD)
        .map(|group| group.preview(data, query, brief))
        .collect();
    // The matches that a reply shown ahead of them must still leave a preview.
    let mut passed = 0;
    // Where that reply ranks. It counts as a long original from there on,
    // whether its own words or a statement drawn from it have their turn.
    let mut due = None;
    if query.limits.full_items > 0
        && wording::replied(query.question, agent)
        && let Some((at, line)) = asked(data, &order, &protected, agent, query.limits.preview_chars)
    {
        // A statement drawn from the reply, or the request before it, goes
        // with it. That request also comes first among the long originals.
        let request = order[at].claims.is_empty() && !order[at].holds(&Item::Said(line.clone()));
        let better = at + usize::from(request || !order[at].claims.is_empty());
        pack.asked = Some(line);
        let better = better.max(linked);
        if let Some(long) = pack.answer(data, needs.iter().take(better).sum()) {
            passed = better;
            due = long.then_some(at + usize::from(request));
        }
    }
    for (index, &group) in order.iter().enumerate() {
        pack.long += usize::from(due == Some(index));
        if index == linked {
            pack.connect(data, &shown, |left| left / 8);
        }
        if index == lead {
            pack.ahead = needs.iter().skip(lead).sum();
            pack.zoom(data, turns, &groups, &shown, &protected, &stated);
        }
        if index >= lead {
            pack.ahead = needs.iter().skip(index + 1).sum();
        } else {
            // Nor may the first of them use up what the others need.
            pack.ahead = needs.iter().take(passed).skip(index + 1).sum();
        }
        if group.claims.is_empty() {
            if !protected.contains(&group.lines[0])
                && let Some(line) = data.lines.get(&group.lines[0])
                && if index < linked {
                    // A page may already show it.
                    pack.lines.contains(&line.source) || pack.fit(data, line, pack.preview(line))
                } else {
                    pack.hit(data, line)
                }
            {
                centers.push(line);
            }
        } else {
            if group.claims.iter().all(|id| data.covered.contains(id)) {
                continue;
            }
            // One copy of what was said is enough. If its original is there
            // already, or has to be, the statement would only repeat it.
            if let Some(claim) = group.plain(data) {
                let single = claim.evidence.len() == 1 && !data.connects(group.claims[0], claim);
                let whole = claim.evidence.iter().all(|q| {
                    if !pack.lines.contains(&q.line) {
                        let _ = single
                            && !protected.contains(&q.line)
                            && data.lines.get(&q.line).is_some_and(|line| {
                                data.outweighs(line, claim, query.question) && pack.hit(data, line)
                            });
                    }
                    pack.says(&q.line, claim)
                });
                if whole {
                    pack.from.insert((&record(group.claims[0])).into());
                    repeated.extend(&group.claims);
                    let lines = claim
                        .evidence
                        .iter()
                        .filter_map(|q| data.lines.get(&q.line));
                    centers.extend(lines);
                    continue;
                }
            }
            let partly = group.lines.iter().filter(|id| pack.cut.contains_key(id));
            let partly: Vec<_> = partly.cloned().collect();
            // Extraction keeps statements short. An imported one can still be
            // long, and its shortened original then stands in for it.
            let value = group.value(data);
            let over = |text: &str| text.chars().nth(query.limits.full_chars).is_some();
            let stand_ins = group.stand_ins(data);
            let long = !stand_ins.is_empty()
                && group
                    .claims
                    .iter()
                    .any(|id| over(&data.claims[id].claim.text))
                && over(&value.to_string());
            if long && group.change {
                protected.extend(group.lines.iter().filter(|&l| !stand_ins.contains(&l)));
                for line in stand_ins.iter().map(|&id| &data.lines[id]) {
                    if !protected.contains(&line.source) && pack.hit(data, line) {
                        pack.from.extend(group.decisions(data));
                        centers.push(line);
                    }
                }
                continue;
            }
            if long || !pack.statement(group.place(data), &value) {
                if group.change || group.disputed {
                    protected.extend(&group.lines);
                } else if group.claims.len() > 1 {
                    // When the full group cannot fit, give each distinct
                    // original a turn before another copy spends its space.
                    let mut words = BTreeSet::new();
                    for line in group.lines.iter().filter_map(|r| data.lines.get(r)) {
                        if !protected.contains(&line.source)
                            && words.insert(line.text.split_whitespace().collect::<Vec<_>>())
                            && pack.hit(data, line)
                        {
                            centers.push(line);
                        }
                    }
                } else {
                    context.extend(&group.lines);
                }
                continue;
            }
            pack.beside.extend(partly);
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
                        } else if extracted(c) && !pack.lines.contains(&q.line)
                            || line.speaker == c.holder && covers(&c.text, line)
                        {
                            protected.insert(&q.line);
                        }
                    }
                }
            }
            pack.from.extend(group.decisions(data));
            for line in group.lines.iter().filter_map(|r| data.lines.get(r)) {
                centers.push(line);
                context.push(&line.source);
            }
        }
    }
    pack.ahead = 0;
    if groups.len() <= lead {
        pack.zoom(data, turns, &groups, &shown, &protected, &stated);
    }
    pack.explains = true;
    for source in context {
        if !protected.contains(source)
            && let Some(line) = data.lines.get(source)
        {
            pack.line(data, line, pack.preview(line));
        }
    }
    let mut ordered: Vec<_> = data.lines.values().collect();
    ordered.sort_by_key(|line| (&line.session, line.place));
    let selected: BTreeSet<_> = centers.iter().map(|l| &l.source).collect();
    for (i, line) in ordered.iter().enumerate() {
        if !protected.contains(&line.source)
            && !data.unfit.contains(&Item::Said(line.source.clone()))
            && ordered[i.saturating_sub(1)..(i + 2).min(ordered.len())]
                .iter()
                .any(|c| c.session == line.session && selected.contains(&c.source))
        {
            pack.line(data, line, pack.preview(line));
        }
    }
    // A fact can also get its space late. Nothing else waits for what is left.
    pack.connect(data, &shown, |left| left);
    pack.extend(data);
    // Note.from also includes dependencies whose text never reached the
    // model. Decide from the actual packed statements and verbatim lines.
    for hit in &mut ranking.hits {
        if let Some(audit) = &mut hit.audit {
            audit.selection = match &hit.item {
                Item::Claim(id) if shown.contains(id) => Selection::Selected,
                Item::Said(id) if pack.lines.contains(id) => Selection::Selected,
                Item::Claim(id) if repeated.contains(id) => Selection::Suppressed,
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
    // Rank chose the entries. Time orders them, so later states read as later.
    pack.entries.sort_by(|a, b| a.place.cmp(&b.place));
    let mut delivered: Vec<_> = pack
        .lines
        .iter()
        .filter_map(|id| match pack.cut.get(id) {
            Some((_, spans)) => Some(spans),
            None => data.ranges.get(id),
        })
        .flatten()
        .cloned()
        .collect();
    if query.once {
        // A statement stays in the conversation with its note, also when its
        // original does not.
        let fresh = shown.iter().filter(|id| !data.covered.contains(id));
        // One that gave way to its original is no news later either.
        let told_by_original = repeated.iter().filter(|id| !data.covered.contains(id));
        let all = fresh.chain(told_by_original);
        delivered.extend(all.map(|id| told(*id, &data.claims[id].claim.text)));
    }
    let entries: Vec<_> = pack.entries.into_iter().map(|e| e.text).collect();
    Some((
        Note {
            text: format!("{OPEN}{}{close}", entries.join(",")),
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
