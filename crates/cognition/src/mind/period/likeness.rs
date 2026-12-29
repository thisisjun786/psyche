// SPDX-License-Identifier: AGPL-3.0-only
//! Decide from the statements themselves, never with a model, whether two of
//! them say one thing or might conflict. Similar wording is weak evidence:
//! "Seoul" and "Busan" can fill the same sentence.
use super::{Claim, Decision, Kept, Kind, Pair, comparable, open, rank::Topics, record, reported};
use crate::mind::{
    claim::{Moment, Ref, Standing, Verdict},
    thought::{Material, Offer, Question, Thought},
};
use psyche_outlets::Json;
use std::collections::{BTreeMap, BTreeSet};

/// The cosine similarity from which two statements count as one wording.
pub const SAME: f32 = 0.95;

/// Links a statement to an earlier one that says the same. Neither is edited,
/// and the link rests on both, so withdrawing one leaves the other standing.
/// It never asks a model.
pub struct Duplicate;

fn holds_together(a: &Claim, b: &Claim) -> bool {
    comparable(a, b)
        && a.holder == b.holder
        && a.origin == b.origin
        && a.visibility == b.visibility
        && a.revision_state.is_none()
        && b.revision_state.is_none()
        && (a.kind == b.kind || a.kind != Kind::Hearsay && b.kind != Kind::Hearsay)
}

// Two occurrences can share every word. Only a date or an original line
// identifies one of them.
fn same_time(a: &Claim, b: &Claim) -> bool {
    if a.held.to != b.held.to {
        return false;
    }
    if a.kind == Kind::Event || b.kind == Kind::Event {
        return match (a.held.from, b.held.from) {
            (Some(x), Some(y)) => x == y,
            _ => a
                .evidence
                .iter()
                .any(|x| b.evidence.iter().any(|y| x.line == y.line)),
        };
    }
    a.held.from.zip(b.held.from).is_none_or(|(x, y)| x == y)
}

fn repeats(pair: Pair<'_>, alike: bool) -> bool {
    let (a, b) = (&pair.old.claim, &pair.fresh.claim);
    holds_together(a, b)
        && match pair.settle() {
            Some(decision) => matches!(decision, Decision::Repeat),
            None => {
                alike
                    && a.text.trim() != b.text.trim()
                    && same_time(a, b)
                    && !Topics::new([pair.old, pair.fresh].into_iter()).differ(pair)
            }
        }
}

fn ordered<'a>(a: &'a Kept, b: &'a Kept) -> Pair<'a> {
    let (old, fresh) = if reported(a) < reported(b) {
        (a, b)
    } else {
        (b, a)
    };
    Pair { old, fresh }
}

impl Thought for Duplicate {
    fn name(&self) -> &str {
        "duplicate"
    }

    fn settled(&self, material: &Material, now: Moment) -> Offer {
        let rows: BTreeMap<_, _> = material
            .near
            .iter()
            .chain(&material.fresh)
            .filter(|k| open(k, &material.verdicts))
            .map(|k| (k.seq, k))
            .collect();
        let incoming: BTreeSet<_> = material.fresh.iter().map(|k| k.seq).collect();
        let alike: BTreeSet<_> = material
            .alike
            .iter()
            .flat_map(|&(a, b)| [(a, b), (b, a)])
            .collect();
        let mut judged = BTreeMap::new();
        for (_, v) in &material.verdicts {
            judged.insert((&v.earlier, &v.later), v.standing);
            judged.insert((&v.later, &v.earlier), v.standing);
        }
        let mut offer = Offer::default();
        for &seq in &incoming {
            let Some(&fresh) = rows.get(&seq) else {
                continue;
            };
            let this = record(seq);
            let matches: Vec<_> = rows
                .values()
                .filter(|other| other.seq != seq)
                .map(|other| ordered(other, fresh))
                .filter(|&pair| repeats(pair, alike.contains(&(pair.old.seq, pair.fresh.seq))))
                .collect();
            // One link joins a statement to those already linked together.
            let known = |pair: &Pair<'_>| {
                let other = if pair.old.seq == seq {
                    pair.fresh
                } else {
                    pair.old
                };
                judged.get(&(&this, &record(other.seq))).copied()
            };
            if matches
                .iter()
                .any(|p| p.fresh.seq == seq && known(p) == Some(Standing::Repeats))
            {
                continue;
            }
            // The first report stands for the others. A later one that comes in
            // with this batch makes its own link.
            let first = matches
                .iter()
                .filter(|p| known(p).is_none())
                .filter(|p| p.fresh.seq == seq || !incoming.contains(&p.fresh.seq))
                .min_by_key(|p| {
                    let other = if p.old.seq == seq { p.fresh } else { p.old };
                    reported(other)
                });
            if let Some(pair) = first {
                offer.verdicts.push(Verdict {
                    earlier: record(pair.old.seq),
                    later: record(pair.fresh.seq),
                    standing: Standing::Repeats,
                    boundary: None,
                    learned_at: now,
                });
            }
        }
        offer
    }

    fn ask(&self, _: &Material, _: Moment) -> Vec<Question> {
        vec![]
    }

    fn read(&self, _: &Material, _: &Question, _: &Json, _: Moment) -> Result<Offer, String> {
        Err("duplicate: no question was asked".into())
    }
}

/// The one pair of statements most likely to be two states of the same thing,
/// earlier report first. `rows` stand in order of relevance. `compared` holds
/// every pair that already has a verdict, in either direction.
///
/// Most similar statements are compatible, so this asks for one speaker, two
/// moments, and one slot or sentence with a different value in it.
pub(in crate::mind) fn contested(
    rows: &[&Kept],
    compared: &BTreeSet<(Ref, Ref)>,
) -> Option<(u64, u64)> {
    let topics = Topics::new(rows.iter().copied());
    let mut best = None;
    for (i, a) in rows.iter().enumerate() {
        for b in &rows[i + 1..] {
            let pair = ordered(a, b);
            let (old, fresh) = (&pair.old.claim, &pair.fresh.claim);
            let (x, y) = (record(pair.old.seq), record(pair.fresh.seq));
            if old.holder != fresh.holder
                || reported(pair.old).0 == reported(pair.fresh).0
                || (old.kind == Kind::Event
                    && fresh.kind == Kind::Event
                    && old.held.from.and(fresh.held.from).is_none())
                || pair.old.undecided.contains(&pair.fresh.seq)
                || pair.old.repeats.contains(&pair.fresh.seq)
                || pair.settle().is_some()
                || compared.contains(&(x.clone(), y.clone()))
                || compared.contains(&(y, x))
            {
                continue;
            }
            if let Some(score) = topics.clash(pair)
                && best.is_none_or(|(most, _)| score > most)
            {
                best = Some((score, (pair.old.seq, pair.fresh.seq)));
            }
        }
    }
    best.map(|(_, pair)| pair)
}

#[cfg(test)]
#[path = "tests/likeness.rs"]
mod tests;
