// SPDX-License-Identifier: AGPL-3.0-only
use super::{Draft, Kept, Kind, Material, Moment, Sentence, Standing, Why, account, record};
use crate::mind::period::Link;
use std::collections::{BTreeMap, BTreeSet};

pub(super) const PRESENT: &str = "Now";
pub(super) const LATEST: &str = "Latest";
pub(super) const LATEST_FACT: &str = "Latest fact";

/// Return standing page candidates, exact matches before similar long words.
/// The caller supplies a single owner's visible candidates.
pub fn find<'a>(question: &str, candidates: &'a [Kept]) -> Vec<&'a Kept> {
    let words = |s: &str| {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase)
            .collect::<Vec<_>>()
    };
    let query = words(question);
    let mut found = Vec::new();
    for k in candidates {
        if k.claim.kind != Kind::Page || k.replaced_by.is_some() {
            continue;
        }
        let Some(subject) = k.claim.about.first() else {
            continue;
        };
        let terms = words(subject);
        if terms.is_empty() {
            continue;
        }
        let matches = query.windows(terms.len()).filter(|w| {
            w.iter().zip(&terms).all(|(a, b)| {
                if a == b {
                    return true;
                }
                let prefix = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
                prefix >= 5 && prefix * 3 >= 2 * a.chars().count().max(b.chars().count())
            })
        });
        if let Some(exact) = matches.map(|w| w == terms).max() {
            found.push((terms.len(), exact, k));
        }
    }
    found.sort_by_key(|(len, exact, k)| {
        std::cmp::Reverse((*len, *exact, k.claim.derived_from.len()))
    });
    found.into_iter().map(|(_, _, k)| k).collect()
}

// Different lines in different sessions justify a timeline. Separate completed
// stretches can also share a session; keep the short synthesis for those only.
pub(super) fn qualifies(rows: &[&Kept], m: &Material) -> Option<bool> {
    let sources: BTreeMap<_, _> = m.said.iter().map(|s| (&s.source, &s.session)).collect();
    let mut sessions = BTreeSet::new();
    let mut ends = BTreeSet::new();
    for k in rows {
        for q in &k.claim.evidence {
            if let Some(session) = sources.get(&q.line) {
                sessions.insert(*session);
                if k.claim.said_at == Some(k.claim.learned_at) {
                    ends.insert(k.claim.learned_at);
                }
            }
        }
    }
    if sessions.len() > 1 {
        let separate: BTreeSet<_> = rows
            .iter()
            .flat_map(|k| k.claim.evidence.iter().map(|q| &q.line))
            .collect();
        let decision = rows
            .iter()
            .any(|k| k.replaced_by.is_some() || !k.undecided.is_empty());
        let undated_facts = rows
            .iter()
            .all(|k| k.claim.kind == Kind::Fact && k.claim.held.from.is_none());
        (separate.len() >= 3
            || decision
            || (separate.len() >= 2
                && (undated_facts || rows.iter().all(|k| k.claim.kind == Kind::Event))))
        .then_some(true)
    } else if ends.len() > 1 {
        Some(false)
    } else {
        None
    }
}

fn when(k: &Kept) -> Moment {
    k.claim
        .held
        .from
        .or(k.claim.said_at)
        .unwrap_or(k.claim.learned_at)
}

// A bounded occurrence can overlap a more precise one. Order disjoint
// intervals first, then use report order among equally possible next steps.
fn chronology(mut by_start: Vec<&Kept>) -> Vec<&Kept> {
    by_start.sort_by_key(|k| when(k));
    let mut ends = BTreeSet::new();
    let mut ready = BTreeMap::new();
    let last = |k: &Kept| {
        k.claim
            .held
            .to
            .filter(|_| k.claim.held.from.is_some())
            .map(|t| Moment(t.0.saturating_sub(1)))
            .unwrap_or_else(|| when(k))
            .max(when(k))
    };
    for k in &by_start {
        ends.insert((last(k), k.seq));
    }
    let mut it = by_start.into_iter().peekable();
    let mut ordered = Vec::new();
    while let Some(&(end, _)) = ends.first() {
        while let Some(k) = it.next_if(|k| when(k) <= end) {
            ready.insert((k.claim.said_at.unwrap_or(k.claim.learned_at), k.seq), k);
        }
        let Some((_, k)) = ready.pop_first() else {
            break;
        };
        ends.remove(&(last(k), k.seq));
        ordered.push(k);
    }
    ordered
}

impl Draft<'_> {
    pub(super) fn timeline(&self, now: Moment) -> Vec<Sentence> {
        let unknown: BTreeSet<_> = self
            .rows
            .iter()
            .filter(|k| k.claim.learned_at > now)
            .map(|k| k.seq)
            .collect();
        let rows = chronology(
            self.rows
                .iter()
                .copied()
                .filter(|k| !unknown.contains(&k.seq))
                .collect(),
        );
        let index: BTreeMap<_, _> = rows.iter().map(|k| (record(k.seq), *k)).collect();
        let mut prior = BTreeMap::<u64, BTreeMap<u64, String>>::new();
        let mut replacements = BTreeSet::new();
        let mut endings = BTreeSet::new();
        let mut disputed: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
        let mut dispute = |a, b| {
            disputed.entry(a).or_default().insert(b);
            disputed.entry(b).or_default().insert(a);
        };
        for k in &rows {
            for &peer in &k.undecided {
                if index.contains_key(&record(peer)) {
                    dispute(peer, k.seq);
                }
            }
        }
        for (_, v) in &self.verdicts {
            let (Some(&old), Some(&new)) = (index.get(&v.earlier), index.get(&v.later)) else {
                continue;
            };
            if matches!(v.standing, Standing::Replaces(_)) {
                replacements.insert((old.seq, new.seq));
            }
            let link = Link::new(old, new, v.standing, v.boundary);
            let (a, b) = (link.earlier, link.later);
            match link.standing {
                Standing::Undecided => dispute(a, b),
                Standing::Replaces(why) => {
                    let label = match why {
                        Why::Changed | Why::Ended => {
                            if why == Why::Ended {
                                endings.insert(b);
                            }
                            match link.boundary {
                                Some(at) => {
                                    let later = index[&record(b)];
                                    let local = at.local(later.claim.held_offset());
                                    format!("Until {}", account::date(local))
                                }
                                None => "Earlier".into(),
                            }
                        }
                        Why::Corrected => "Corrected".into(),
                        Why::Reread => "Earlier".into(),
                    };
                    prior.entry(a).or_default().insert(b, label);
                }
                Standing::Together | Standing::Repeats => {}
            }
        }
        // A view may already reflect a judgment beyond this cutoff. Without
        // its verdict, a hint cannot reverse known dates or rank undated facts.
        let mut outside = BTreeSet::new();
        let unresolved = |k: &Kept| k.undecided.iter().any(|peer| !unknown.contains(peer));
        for k in &rows {
            let Some(next) = k.replaced_by else { continue };
            if unknown.contains(&next) || replacements.contains(&(k.seq, next)) {
                continue;
            }
            let Some(peer) = index.get(&record(next)) else {
                outside.insert(k.seq);
                continue;
            };
            match (k.claim.held.from, peer.claim.held.from) {
                (Some(a), Some(b)) if a > b => continue,
                (None, None) if k.claim.kind == peer.claim.kind => continue,
                _ => {}
            }
            prior
                .entry(k.seq)
                .or_default()
                .insert(next, "Earlier".to_owned());
        }
        let mut lines = Vec::new();
        let visible = rows.iter().copied().filter(|k| {
            !prior.contains_key(&k.seq)
                && !endings.contains(&k.seq)
                && !disputed.contains_key(&k.seq)
                && !unresolved(k)
                && !outside.contains(&k.seq)
                && when(k) <= now
        });
        // Report order keeps the citations readable, but cannot rank undated alternatives.
        let unknown_order = visible
            .clone()
            .filter(|k| k.claim.held.from.is_none())
            .nth(1)
            .is_some();
        let current = visible
            .clone()
            .rfind(|k| k.claim.kind == Kind::Fact && k.claim.held.to.is_none_or(|end| end > now));
        let highlight = current
            .or_else(|| visible.clone().next_back())
            .map(|k| k.seq);
        let mut events = BTreeMap::new();
        for k in visible {
            if k.claim.kind == Kind::Event
                && !self.repeats.retellings.contains_key(&k.seq)
                && let Some(r) = &k.claim.relation
            {
                events
                    .entry((&r.subject, &r.predicate, &k.claim.holder))
                    .or_insert_with(Vec::new)
                    .push(k);
            }
        }
        for group in events.into_values() {
            if let Some(summary) = account::recurring(&group, true) {
                lines.push(summary)
            }
        }
        let mut gaps = self.repeats.gaps(&rows);
        let omitted: BTreeSet<_> = gaps.values().flat_map(|g| g.ids.iter().copied()).collect();
        for &k in &rows {
            if let Some(gap) = gaps.remove(&k.seq) {
                lines.push(gap);
            }
            if omitted.contains(&k.seq) {
                continue;
            }
            let mut ids = BTreeSet::from([k.seq]);
            let reasons;
            let label = if let Some(changes) = prior.get(&k.seq) {
                ids.extend(changes.keys());
                reasons = changes
                    .values()
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join(" · ");
                &reasons
            } else if endings.contains(&k.seq) {
                "Ended"
            } else if let Some(peers) = disputed.get(&k.seq) {
                ids.extend(peers);
                "Undecided"
            } else if unresolved(k) {
                "Undecided"
            } else if outside.contains(&k.seq) {
                "Earlier"
            } else if when(k) > now {
                "Future"
            } else if unknown_order && k.claim.held.from.is_none() {
                "Unknown order"
            } else if highlight == Some(k.seq) {
                // A report time alone cannot establish that a fact holds now.
                match (current, k.claim.held.from) {
                    (Some(_), Some(_)) => PRESENT,
                    (Some(_), None) => LATEST_FACT,
                    (None, _) => LATEST,
                }
            } else {
                "Earlier"
            };
            lines.push(Sentence {
                text: format!("{label} — {}", account::dated(k)),
                ids,
            });
        }
        lines
    }
}
