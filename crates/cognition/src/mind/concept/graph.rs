// SPDX-License-Identifier: AGPL-3.0-only
//! The caller supplies standing rows known at the chosen knowledge time.
//! `at` selects when a relation held, independently of when it was learned.
use super::super::{
    claim::{Kind, Moment, Relation, Standing, Verdict, Why},
    ports::Kept,
};
use std::collections::{BTreeMap, BTreeSet};

type Links<'a> = BTreeMap<&'a str, Vec<&'a str>>;

/// Project standing verdicts onto a disposable search snapshot. `replaced_by`
/// alone cannot distinguish a correction from the end of a valid interval.
#[must_use]
pub fn with_verdicts(rows: &[Kept], verdicts: &[Verdict]) -> Vec<Kept> {
    let mut projected = rows.to_vec();
    let positions: BTreeMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(i, k)| (format!("record:{}", k.seq), i))
        .collect();
    let mut hidden = BTreeSet::new();
    for v in verdicts {
        if v.earlier.revision != 1 || v.later.revision != 1 {
            continue;
        }
        let (Some(&a), Some(&b)) = (positions.get(&v.earlier.id), positions.get(&v.later.id))
        else {
            continue;
        };
        if rows[a].claim.fiction != rows[b].claim.fiction {
            continue;
        }
        match v.standing {
            Standing::Replaces(Why::Changed | Why::Ended) => {
                if v.standing == Standing::Replaces(Why::Ended) {
                    hidden.insert(b);
                }
                if let Some(end) = v.boundary {
                    let old = &mut projected[a];
                    old.claim.held.to = Some(old.claim.held.to.map_or(end, |t| t.min(end)));
                    if old.replaced_by == Some(rows[b].seq) {
                        old.replaced_by = None;
                    }
                } else {
                    hidden.insert(a);
                }
            }
            Standing::Replaces(Why::Corrected | Why::Reread) => {
                hidden.insert(a);
            }
            Standing::Undecided => {
                hidden.extend([a, b]);
            }
            Standing::Repeats | Standing::Together => {}
        }
    }
    projected
        .into_iter()
        .enumerate()
        .filter_map(|(i, k)| (!hidden.contains(&i)).then_some(k))
        .collect()
}

fn reachable<'a>(links: &Links<'a>, seed: &'a str) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::new();
    let mut pending = vec![seed];
    while let Some(name) = pending.pop() {
        if seen.insert(name)
            && let Some(next) = links.get(name)
        {
            pending.extend(next.iter().copied());
        }
    }
    seen
}

/// Resolve a path in full, or by its filename when that name is unambiguous.
/// Only the caller's visible, standing edges participate in either lookup.
#[derive(Default)]
struct Aliases<'a> {
    links: Links<'a>,
    distinct: Vec<(&'a str, &'a str)>,
    paths: BTreeMap<&'a str, BTreeSet<&'a str>>,
}

impl<'a> Aliases<'a> {
    fn connect(&mut self, a: &'a str, b: &'a str) {
        self.links.entry(a).or_default().push(b);
        self.links.entry(b).or_default().push(a);
    }

    fn add(&mut self, a: &'a str, predicate: &str, b: &'a str) {
        if a.is_empty() || b.is_empty() {
            return;
        }
        match predicate {
            "same_as" => self.connect(a, b),
            "document_link" => {
                self.connect(a, b);
                if let Some((_, file)) = b.rsplit_once('/')
                    && !file.is_empty()
                {
                    self.paths.entry(file).or_default().insert(b);
                }
            }
            "not_same_as" => self.distinct.push((a, b)),
            _ => {}
        }
    }

    fn resolve(mut self, check: bool) -> Links<'a> {
        for (file, paths) in std::mem::take(&mut self.paths) {
            if paths.len() == 1
                && let Some(path) = paths.first()
            {
                self.connect(file, path);
            }
        }
        // Across all times a denial can be disjoint from a possible cycle.
        if check {
            for (a, b) in self.distinct {
                let component = reachable(&self.links, a);
                if component.contains(b) {
                    for name in component {
                        self.links.remove(name);
                    }
                }
            }
        }
        self.links
    }
}

pub(crate) fn expand_names(
    direct: &mut std::collections::HashSet<String>,
    edges: &[(String, &str, String)],
) {
    let mut aliases = Aliases::default();
    for (a, p, b) in edges {
        aliases.add(a, p, b);
    }
    let links = aliases.resolve(true);
    let more = direct
        .iter()
        .flat_map(|s| reachable(&links, s))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    direct.extend(more);
}

fn holds(row: &Kept, successors: &[&Kept], at: Option<Moment>) -> bool {
    let claim = &row.claim;
    if !row.undecided.is_empty() || claim.replaces.as_ref().is_some_and(|r| r.why == Why::Ended) {
        return false;
    }
    let mut span = claim.held;
    let mut accounted = row.replaced_by.is_none();
    for next in successors {
        if next.claim.fiction != claim.fiction
            || next.claim.kind != claim.kind
            || next.claim.holder != claim.holder
        {
            continue;
        }
        accounted |= row.replaced_by == Some(next.seq);
        match next.claim.replaces.as_ref().map(|r| r.why) {
            Some(Why::Changed | Why::Ended) => {
                let Some(end) = next.claim.held.from else {
                    return false;
                };
                span.to = Some(span.to.map_or(end, |to| to.min(end)));
            }
            Some(Why::Corrected | Why::Reread) | None => return false,
        }
    }
    if let (Some(from), Some(to)) = (span.from, span.to)
        && from >= to
    {
        return false;
    }
    accounted
        && at.is_none_or(|t| {
            span.from.is_none_or(|from| from <= t) && span.to.is_none_or(|to| t < to)
        })
}

struct Graph<'a> {
    aliases: Links<'a>,
    kinds: Vec<(&'a str, &'a str)>,
}

enum Direction {
    Above,
    Below,
}

impl<'a> Graph<'a> {
    fn new(rows: &'a [Kept], holder: &str, at: Option<Moment>, fiction: bool) -> Self {
        let visible = |row: &&Kept| {
            (row.claim.fiction == fiction
                || (row.claim.holder.is_empty()
                    && !row.claim.fiction
                    && row.claim.kind == Kind::Fact
                    && row
                        .claim
                        .relation
                        .as_ref()
                        .is_some_and(|r| r.predicate == "kind_of")))
                && row.claim.visible_to(holder)
        };
        let mut successors = BTreeMap::<&str, Vec<&Kept>>::new();
        for row in rows.iter().filter(visible) {
            if let Some(link) = &row.claim.replaces
                && link.claim.revision == 1
            {
                successors.entry(&link.claim.id).or_default().push(row);
            }
        }
        let mut aliases = Aliases::default();
        let mut kinds = Vec::new();
        for row in rows.iter().filter(visible) {
            let claim = &row.claim;
            let Some(edge) = &claim.relation else {
                continue;
            };
            let next = successors
                .get(format!("record:{}", row.seq).as_str())
                .map_or(&[][..], Vec::as_slice);
            if !holds(row, next, at) {
                continue;
            }
            let (a, b) = (edge.subject.as_str(), edge.object.as_str());
            if edge.predicate == "kind_of" && (claim.holder.is_empty() || claim.holder == holder) {
                kinds.push((a, b));
            } else {
                aliases.add(a, &edge.predicate, b);
            }
        }
        Self {
            aliases: aliases.resolve(at.is_some()),
            kinds,
        }
    }

    fn hierarchy(mut self, direction: Direction) -> Links<'a> {
        for (child, parent) in self.kinds {
            let (from, to) = match direction {
                Direction::Above => (child, parent),
                Direction::Below => (parent, child),
            };
            self.aliases.entry(from).or_default().push(to);
        }
        self.aliases
    }

    fn relatives(self, name: &'a str, direction: Direction) -> BTreeSet<String> {
        let seeds = reachable(&self.aliases, name);
        reachable(&self.hierarchy(direction), name)
            .difference(&seeds)
            .map(|s| (*s).to_owned())
            .collect()
    }
}

/// All uncontradicted names for the seed, including the seed itself.
#[must_use]
pub fn names(rows: &[Kept], name: &str, holder: &str, at: Moment) -> BTreeSet<String> {
    reachable(&Graph::new(rows, holder, Some(at), false).aliases, name)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Strict ancestors and their aliases, excluding all names of the seed.
#[must_use]
pub fn above(rows: &[Kept], name: &str, holder: &str, at: Moment) -> BTreeSet<String> {
    Graph::new(rows, holder, Some(at), false).relatives(name, Direction::Above)
}

/// Strict descendants and their aliases, excluding all names of the seed.
#[must_use]
pub fn below(rows: &[Kept], name: &str, holder: &str, at: Moment) -> BTreeSet<String> {
    Graph::new(rows, holder, Some(at), false).relatives(name, Direction::Below)
}

/// Reject a possible hierarchy cycle even when its links held at different times.
pub(super) fn would_cycle_in(rows: &[Kept], edge: &Relation, holder: &str, fiction: bool) -> bool {
    let (a, b) = (edge.subject.as_str(), edge.object.as_str());
    let graph = Graph::new(rows, holder, None, fiction);
    match edge.predicate.as_str() {
        "kind_of" => reachable(&graph.hierarchy(Direction::Above), b).contains(a),
        "same_as" => {
            // Merging an ancestor with its descendant collapses a strict path.
            if reachable(&graph.aliases, a).contains(b) {
                return false;
            }
            let up = graph.hierarchy(Direction::Above);
            reachable(&up, a).contains(b) || reachable(&up, b).contains(a)
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "graph_tests.rs"]
mod tests;
