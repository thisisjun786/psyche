// SPDX-License-Identifier: MIT
//! Compare standing records without rewriting them. Each verdict rests on both
//! records. Unrelated pairs and unreadable answers go to `Offer::left_out`.
mod protocol;
mod rank;
#[cfg(test)]
mod tests;
mod timeline;

pub use timeline::timeline;

use super::{
    claim::{Claim, Kind, Moment, Ref, Span, Standing, Verdict, Why},
    ports::{Item, Kept},
    thought::{Material, Offer, Question, Thought},
};
use psyche_outlets::Json;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

/// Classifies fresh claims against earlier standing claims.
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

/// Being later does not let one speaker end another's statement. Only the same
/// speaker can, or a person speaking about themself.
fn can_end(old: &Claim, fresh: &Claim) -> bool {
    old.holder == fresh.holder
        || (!fresh.holder.is_empty()
            && fresh
                .relation
                .as_ref()
                .is_some_and(|r| r.subject == fresh.holder))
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
        if !overlaps(a.held, b.held) {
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
            Decision::Changed | Decision::Ended | Decision::Corrected
                if reported || !can_end(old, fresh) =>
            {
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
            Decision::Changed | Decision::Ended => {
                if fresh
                    .held
                    .from
                    .is_none_or(|at| old.held.from.is_none_or(|from| from < at))
                {
                    boundary = fresh.held.from;
                    Standing::Replaces(if matches!(decision, Decision::Ended) {
                        Why::Ended
                    } else {
                        Why::Changed
                    })
                } else {
                    Standing::Undecided
                }
            }
        };
        offer.verdicts.push(Verdict {
            earlier: record(self.old.seq),
            later: record(self.fresh.seq),
            standing,
            boundary,
            learned_at: now,
        });
    }
}

// Redrawing a statement changes its seat number, not when it was said.
fn reported(row: &Kept) -> (Moment, Moment, Option<Moment>, u64) {
    let c = &row.claim;
    (
        c.said_at.or(c.held.from).unwrap_or(c.learned_at),
        c.learned_at,
        c.held.from,
        row.seq,
    )
}

fn pairs(material: &Material) -> impl Iterator<Item = (Pair<'_>, Option<Decision>)> {
    let mut judged = BTreeSet::new();
    let mut closed = BTreeSet::new();
    for (_, v) in &material.verdicts {
        judged.insert((&v.earlier, &v.later));
        if matches!(v.standing, Standing::Replaces(_)) {
            closed.insert(&v.earlier);
        }
        if v.standing == Standing::Replaces(Why::Ended) {
            closed.insert(&v.later);
        }
    }
    let candidates: BTreeMap<_, _> = material
        .near
        .iter()
        .chain(&material.fresh)
        .filter(|k| k.replaced_by.is_none() && !closed.contains(&record(k.seq)))
        .map(|k| (k.seq, k))
        .collect();
    let topics = rank::Topics::new(candidates.values().copied());
    let incoming: BTreeSet<_> = material.fresh.iter().map(|k| k.seq).collect();
    material
        .fresh
        .iter()
        .filter(move |k| {
            k.claim.replaces.is_none()
                && k.replaced_by.is_none()
                && !closed.contains(&record(k.seq))
        })
        .flat_map(move |fresh| {
            // Two incoming observations meet once, at the later report.
            // A newly drawn predecessor can also meet an existing successor.
            let eligible = candidates.values().filter_map(|&other| {
                let (old, fresh) = if reported(other) < reported(fresh) {
                    (other, fresh)
                } else if other.seq < fresh.seq && !incoming.contains(&other.seq) {
                    (fresh, other)
                } else {
                    return None;
                };
                (!judged.contains(&(&record(old.seq), &record(fresh.seq))))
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
