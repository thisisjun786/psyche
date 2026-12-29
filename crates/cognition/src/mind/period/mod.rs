// SPDX-License-Identifier: AGPL-3.0-only
//! Compare standing records without rewriting them. Each verdict rests on both
//! records. Unrelated pairs and unreadable answers go to `Offer::left_out`.
mod likeness;
mod protocol;
mod rank;
#[cfg(test)]
mod tests;
mod timeline;

pub(super) use likeness::contested;
pub use likeness::{Duplicate, SAME};
pub(super) use timeline::project;
pub use timeline::timeline;

use super::{
    claim::{Claim, Kind, Moment, Ref, Span, Standing, Verdict, Why},
    ports::{Item, Kept},
    thought::{Material, Offer, Question, Thought},
};
use psyche_outlets::Json;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

/// Classifies fresh claims against earlier standing claims while they are
/// being stored. Attach it to have every new statement compared at once. By
/// default a host leaves this to recall, which has at most one pair compared.
pub struct Period;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Unrelated,
    Repeat,
    Changed,
    Ended,
    Corrected,
    Undecided,
}

fn record(seq: u64) -> Ref {
    Ref {
        id: format!("record:{seq}"),
        revision: 1,
    }
}

fn overlaps(a: Span, b: Span) -> bool {
    [a, b].iter().all(|s| {
        s.from.is_none_or(|start| {
            a.to.is_none_or(|end| start < end) && b.to.is_none_or(|end| start < end)
        })
    })
}

/// The later report came while the earlier occurrence's own day was still ahead.
/// Its new date need not overlap the old one to take its place. States are
/// different: from March floor 3 and from April floor 8 can both come to hold.
pub(super) fn replans(old: &Claim, fresh: &Claim) -> bool {
    // "The trip is from Monday to Friday" may be read as a fact.
    let occurs = |c: &Claim| c.kind == Kind::Event || c.held.from.and(c.held.to).is_some();
    occurs(old)
        && occurs(fresh)
        && !overlaps(old.held, fresh.held)
        && old
            .held
            .from
            .zip(old.said_at)
            .zip(fresh.said_at)
            .is_some_and(|((day, planned), moved)| planned < day && planned <= moved && moved < day)
}

fn comparable(a: &Claim, b: &Claim) -> bool {
    a.fiction == b.fiction
        && match a.kind {
            Kind::Fact | Kind::Event | Kind::Hearsay => {
                matches!(b.kind, Kind::Fact | Kind::Event | Kind::Hearsay)
            }
            Kind::Opinion => b.kind == Kind::Opinion && a.holder == b.holder,
            Kind::Reading | Kind::Page => false,
        }
}

/// Keep a change in validity order even when replaying a verdict originally
/// recorded in report order. A correction or an end has its own direction.
pub(super) struct Link {
    pub earlier: u64,
    pub later: u64,
    pub standing: Standing,
    pub boundary: Option<Moment>,
}

impl Link {
    pub fn new(a: &Kept, b: &Kept, standing: Standing, boundary: Option<Moment>) -> Self {
        Self::between((a.seq, &a.claim), (b.seq, &b.claim), standing, boundary)
    }

    pub fn between(
        (earlier, a): (u64, &Claim),
        (later, b): (u64, &Claim),
        standing: Standing,
        boundary: Option<Moment>,
    ) -> Self {
        let mut link = Self {
            earlier,
            later,
            standing,
            boundary,
        };
        // An explicit revision chain orders editions, even when a later
        // revision has retroactive effect or neither has a validity date.
        if standing == Standing::Replaces(Why::Changed)
            && !(a.revision_state.is_some() && b.revision_state.is_some())
        {
            match (a.held.from, b.held.from) {
                (Some(first), Some(second)) if first > second => {
                    link.earlier = later;
                    link.later = earlier;
                    link.boundary = Some(first);
                }
                // A reported event can explicitly change a state without a date.
                // Two undated states alone cannot establish which came last.
                (None, None) if boundary.is_none() && a.kind == b.kind => {
                    link.standing = Standing::Undecided;
                }
                _ => {}
            }
        }
        link
    }
}

/// Whether the rules alone say how two claims stand, without asking a model.
pub(super) fn settled(old: &Kept, fresh: &Kept) -> bool {
    Pair { old, fresh }.settle().is_some()
}

#[derive(Clone, Copy)]
struct Pair<'a> {
    old: &'a Kept,
    fresh: &'a Kept,
}

impl Pair<'_> {
    fn settle(self) -> Option<Decision> {
        let (a, b) = (&self.old.claim, &self.fresh.claim);
        if !comparable(a, b) {
            return Some(Decision::Unrelated);
        }
        let identical = a.text.trim() == b.text.trim();
        if identical && (a.kind == Kind::Event || b.kind == Kind::Event) {
            if let (Some(old), Some(fresh)) = (a.held.from, b.held.from) {
                return (old == fresh).then_some(Decision::Repeat);
            }
            let same_line = a
                .evidence
                .iter()
                .any(|x| b.evidence.iter().any(|y| x.line == y.line));
            return same_line.then_some(Decision::Repeat);
        }
        if !overlaps(a.held, b.held) && !replans(a, b) {
            Some(Decision::Unrelated)
        } else if identical {
            Some(Decision::Repeat)
        } else {
            None
        }
    }

    fn skip(self, offer: &mut Offer, reason: &str) {
        offer.left_out.push((
            Item::Claim(self.fresh.seq),
            format!("{reason} against record:{}", self.old.seq),
        ));
    }

    fn apply(self, decision: Decision, correction: &str, now: Moment, offer: &mut Offer) {
        let (old, fresh) = (&self.old.claim, &self.fresh.claim);
        let reported = old.kind == Kind::Hearsay || fresh.kind == Kind::Hearsay;
        let mut boundary = None;
        let standing = match decision {
            Decision::Unrelated => return self.skip(offer, "unrelated"),
            Decision::Repeat => Standing::Repeats,
            Decision::Undecided => Standing::Undecided,
            Decision::Changed | Decision::Ended | Decision::Corrected if reported => {
                Standing::Undecided
            }
            Decision::Corrected => {
                if old.holder == fresh.holder
                    || (!correction.trim().is_empty() && fresh.text.contains(correction))
                {
                    Standing::Replaces(Why::Corrected)
                } else {
                    Standing::Undecided
                }
            }
            // The old day never came to hold, whichever date is first.
            Decision::Changed | Decision::Ended if replans(old, fresh) => {
                Standing::Replaces(Why::Corrected)
            }
            Decision::Changed | Decision::Ended => {
                let ending = matches!(decision, Decision::Ended);
                if old
                    .held
                    .from
                    .zip(fresh.held.from)
                    .is_some_and(|(a, b)| a == b || (ending && a > b))
                {
                    Standing::Undecided
                } else {
                    boundary = fresh.held.from;
                    Standing::Replaces(if ending { Why::Ended } else { Why::Changed })
                }
            }
        };
        let link = Link::new(self.old, self.fresh, standing, boundary);
        offer.verdicts.push(Verdict {
            earlier: record(link.earlier),
            later: record(link.later),
            standing: link.standing,
            boundary: link.boundary,
            learned_at: now,
        });
    }
}

/// Nothing has replaced or ended this statement.
fn open(row: &Kept, verdicts: &[(u64, Verdict)]) -> bool {
    let this = record(row.seq);
    row.replaced_by.is_none()
        && row.claim.replaces.is_none()
        && !verdicts.iter().any(|(_, v)| match v.standing {
            Standing::Replaces(why) => v.earlier == this || (why == Why::Ended && v.later == this),
            _ => false,
        })
}

// Redrawing a statement changes its seat number, not when it was said.
fn reported(row: &Kept) -> (Moment, Moment, u64) {
    let c = &row.claim;
    (c.said_at.unwrap_or(c.learned_at), c.learned_at, row.seq)
}

fn pairs(material: &Material) -> impl Iterator<Item = (Pair<'_>, Option<Decision>)> {
    let index: BTreeMap<_, _> = material
        .near
        .iter()
        .chain(&material.fresh)
        .map(|k| (record(k.seq), k))
        .collect();
    let mut judged = BTreeSet::new();
    let mut closed = BTreeSet::new();
    let mut changes = BTreeSet::new();
    for (_, v) in &material.verdicts {
        judged.insert((&v.earlier, &v.later));
        if v.standing == Standing::Replaces(Why::Changed)
            && let (Some(&a), Some(&b)) = (index.get(&v.earlier), index.get(&v.later))
        {
            changes.insert((a.seq, b.seq));
            let link = Link::new(a, b, v.standing, v.boundary);
            if matches!(link.standing, Standing::Replaces(_)) {
                closed.insert(record(link.earlier));
            }
        } else if matches!(v.standing, Standing::Replaces(_)) {
            closed.insert(v.earlier.clone());
        }
        if v.standing == Standing::Replaces(Why::Ended) {
            closed.insert(v.later.clone());
        }
    }
    // A projected replacement can still point in the original report order.
    let open = move |k: &Kept| {
        k.replaced_by
            .is_none_or(|next| changes.contains(&(k.seq, next)))
            && !closed.contains(&record(k.seq))
    };
    let candidates: BTreeMap<_, _> = index
        .into_values()
        .filter(|k| open(k))
        .map(|k| (k.seq, k))
        .collect();
    let topics = rank::Topics::new(candidates.values().copied());
    let incoming: BTreeSet<_> = material.fresh.iter().map(|k| k.seq).collect();
    material
        .fresh
        .iter()
        .filter(move |k| k.claim.replaces.is_none() && open(k))
        .flat_map(move |fresh| {
            // Two incoming observations meet once, at the later report.
            // A newly drawn predecessor can also meet an existing successor.
            let eligible = candidates.values().filter_map(|&other| {
                let (old, fresh) = if reported(other) < reported(fresh) {
                    (other, fresh)
                } else if !incoming.contains(&other.seq)
                    && (other.seq < fresh.seq
                        || other
                            .claim
                            .held
                            .from
                            .zip(fresh.claim.held.from)
                            .is_some_and(|(a, b)| a < b))
                {
                    (fresh, other)
                } else {
                    return None;
                };
                let (a, b) = (record(old.seq), record(fresh.seq));
                (!judged.contains(&(&a, &b)) && !judged.contains(&(&b, &a)))
                    .then_some(Pair { old, fresh })
            });
            topics.select(eligible)
        })
}

impl Thought for Period {
    fn name(&self) -> &str {
        "period"
    }

    fn settled(&self, material: &Material, now: Moment) -> Offer {
        let mut offer = Offer::default();
        for (pair, decision) in pairs(material) {
            if let Some(decision) = decision {
                pair.apply(decision, "", now, &mut offer);
            }
        }
        offer
    }

    fn ask(&self, material: &Material, _: Moment) -> Vec<Question> {
        protocol::batches(material)
            .map(|batch| protocol::question(&batch))
            .collect()
    }

    fn read(
        &self,
        material: &Material,
        question: &Question,
        answer: &Json,
        now: Moment,
    ) -> Result<Offer, String> {
        let batch = protocol::batches(material)
            .find(|batch| protocol::question(batch) == *question)
            .ok_or("period: stale or foreign question")?;
        protocol::read(&batch, answer, now)
    }
}
