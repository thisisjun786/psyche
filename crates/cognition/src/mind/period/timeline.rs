// SPDX-License-Identifier: AGPL-3.0-only
use super::{Kept, Kind, Link, Moment, Standing, Verdict, Why, comparable, record};
use std::collections::{BTreeMap, BTreeSet};

/// Project one subject and predicate from standing records, including earlier
/// versions. `known_by` filters both endpoints before replay. A missing endpoint
/// makes the verdict ineffective. Follow explicit links across changes in wording.
#[must_use]
pub fn timeline(
    records: &[Kept],
    verdicts: &[Verdict],
    subject: &str,
    predicate: &str,
    known_by: Option<Moment>,
) -> Vec<Kept> {
    project(records, verdicts, known_by, |row| {
        row.claim
            .relation
            .as_ref()
            .is_some_and(|r| r.subject == subject && r.predicate == predicate)
    })
}

/// Replay standing decisions within a reader's scope. Only records connected
/// to a selected topic participate in the result.
pub(in crate::mind) fn project(
    records: &[Kept],
    verdicts: &[Verdict],
    known_by: Option<Moment>,
    selected: impl Fn(&Kept) -> bool,
) -> Vec<Kept> {
    let mut ids = BTreeMap::new();
    let mut rows = BTreeMap::new();
    let mut topics = BTreeSet::new();
    for k in records {
        if known_by.is_some_and(|t| k.claim.learned_at > t) {
            continue;
        }
        if selected(k) {
            topics.insert(k.seq);
        }
        ids.insert(record(k.seq), k.seq);
        rows.insert(
            k.seq,
            Kept {
                seq: k.seq,
                claim: k.claim.clone(),
                replaced_by: None,
                undecided: Vec::new(),
                repeats: Vec::new(),
            },
        );
    }
    let mut edges = Vec::new();
    let mut adjacent = BTreeMap::<u64, Vec<u64>>::new();
    for v in verdicts {
        if known_by.is_some_and(|t| v.learned_at > t) {
            continue;
        }
        let (Some(&old), Some(&new)) = (ids.get(&v.earlier), ids.get(&v.later)) else {
            continue;
        };
        let (a, b) = (&rows[&old].claim, &rows[&new].claim);
        if old == new || !comparable(a, b) {
            continue;
        }
        if matches!(v.standing, Standing::Replaces(_))
            && (a.kind == Kind::Hearsay
                || b.kind == Kind::Hearsay
                || v.standing == Standing::Replaces(Why::Reread))
        {
            continue;
        }
        edges.push(Link::new(&rows[&old], &rows[&new], v.standing, v.boundary));
        adjacent.entry(old).or_default().push(new);
        adjacent.entry(new).or_default().push(old);
    }
    let mut pending: Vec<_> = topics.iter().copied().collect();
    while let Some(seq) = pending.pop() {
        if let Some(neighbors) = adjacent.get(&seq) {
            pending.extend(neighbors.iter().copied().filter(|n| topics.insert(*n)));
        }
    }

    // Correction excludes a value from the answer. Only withdrawal or a
    // knowledge cutoff removes its standing verdict about a predecessor.
    edges.sort_by_key(|v| std::cmp::Reverse(super::reported(&rows[&v.later])));
    let mut invalid = BTreeSet::new();
    let mut stops = BTreeSet::new();
    let mut successors = BTreeMap::<u64, Vec<u64>>::new();
    for v in &edges {
        let (old, new) = (v.earlier, v.later);
        match v.standing {
            Standing::Replaces(Why::Corrected) => {
                invalid.insert(old);
            }
            Standing::Replaces(why @ (Why::Changed | Why::Ended)) => {
                if why == Why::Ended {
                    stops.insert(new);
                }
                let boundary = rows[&new].claim.held.from.or(v.boundary);
                if let Some(prior) = rows.get_mut(&old) {
                    if let Some(at) = boundary {
                        if prior.claim.held.from.is_some_and(|start| at < start)
                            || prior.claim.held.to.is_some_and(|end| at > end)
                        {
                            continue;
                        }
                        prior.claim.held.to = Some(at);
                    }
                    prior.replaced_by = Some(new);
                    successors.entry(old).or_default().push(new);
                }
            }
            Standing::Replaces(Why::Reread)
            | Standing::Repeats
            | Standing::Undecided
            | Standing::Together => {}
        }
    }
    rows.retain(|seq, _| topics.contains(seq) && !invalid.contains(seq) && !stops.contains(seq));
    for v in edges {
        let (old, new) = (v.earlier, v.later);
        if !rows.contains_key(&old) || !rows.contains_key(&new) {
            continue;
        }
        for (seq, peer) in [(old, new), (new, old)] {
            if let Some(k) = rows.get_mut(&seq) {
                match v.standing {
                    Standing::Repeats => k.repeats.push(peer),
                    Standing::Undecided => k.undecided.push(peer),
                    Standing::Together | Standing::Replaces(_) => {}
                }
            }
        }
    }
    // An undated successor follows its predecessor in the display order.
    // The inherited sort key is never written into either validity span.
    let mut order = BTreeMap::new();
    let mut result: Vec<_> = rows.into_values().collect();
    result.sort_by_key(|k| (k.claim.said_at, k.seq));
    for row in &mut result {
        if let Some(at) = row.claim.held.from {
            order.insert(row.seq, at);
        }
        if let Some(&at) = order.get(&row.seq) {
            for &next in successors.get(&row.seq).into_iter().flatten() {
                order
                    .entry(next)
                    .and_modify(|t| *t = at.max(*t))
                    .or_insert(at);
            }
        }
        for peers in [&mut row.undecided, &mut row.repeats] {
            peers.sort_unstable();
            peers.dedup();
        }
    }
    result.sort_by_key(|k| order.get(&k.seq).copied());
    result
}
