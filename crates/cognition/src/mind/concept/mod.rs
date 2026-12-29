// SPDX-License-Identifier: AGPL-3.0-only
//! Reversible links over one owner's standing records. Shared vocabulary
//! comes from the host or holderless `kind_of` facts. Inferred links are
//! always private readings. Supply the relevant hierarchy in `near` so
//! cycle checks see every path back to a proposed child.
use super::{
    claim::{Claim, Kind, Moment, Ref, Relation, Span, Why},
    ports::{Item, Kept},
    thought::{Material, Offer, Question, Thought},
};
use candidates::Candidate;
use psyche_outlets::Json;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

mod candidates;
mod graph;
mod identity;
pub(crate) use graph::expand_names;
pub use graph::{above, below, names, with_verdicts};

/// A link between names, not a statement about what they name.
pub(super) fn is_link(claim: &Claim) -> bool {
    claim
        .relation
        .as_ref()
        .is_some_and(|r| matches!(r.predicate.as_str(), "kind_of" | "same_as" | "not_same_as"))
}

#[derive(Default)]
pub struct Concept {
    roots: BTreeSet<String>,
}

// Host roots need no evidence. Other labels cite the lowest overlapping sequence.
type Vocabulary<'a> = BTreeMap<String, BTreeMap<u64, &'a Kept>>;

impl Concept {
    /// Trusted, unowned category names. Never learned from model output.
    pub fn new(shared: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            roots: shared
                .into_iter()
                .map(Into::into)
                .filter(|s| !s.trim().is_empty())
                .collect(),
        }
    }

    fn vocabulary<'a>(&self, material: &'a Material) -> Vocabulary<'a> {
        let mut labels = Vocabulary::new();
        for k in material.fresh.iter().chain(&material.near) {
            if k.claim.shared()
                && k.claim.holder.is_empty()
                && k.claim.kind == Kind::Fact
                && !k.claim.fiction
                && k.replaced_by.is_none()
                && k.undecided.is_empty()
                && !k
                    .claim
                    .replaces
                    .as_ref()
                    .is_some_and(|r| r.why == Why::Ended)
                && let Some(r) = &k.claim.relation
                && r.predicate == "kind_of"
                && r.subject != r.object
            {
                for name in [&r.subject, &r.object] {
                    if !name.trim().is_empty() {
                        labels.entry(name.clone()).or_default().insert(k.seq, k);
                    }
                }
            }
        }
        for name in &self.roots {
            labels.insert(name.clone(), BTreeMap::new());
        }
        labels
    }
}

struct Proposals<'a> {
    holder: &'a str,
    now: Moment,
    vocabulary: Vocabulary<'a>,
    rows: Vec<Kept>,
    offer: Offer,
}

impl<'a> Proposals<'a> {
    fn new(concept: &Concept, m: &'a Material, now: Moment) -> Self {
        let mut result = Self {
            holder: &m.holder,
            now,
            vocabulary: concept.vocabulary(m),
            rows: m.near.iter().chain(&m.fresh).cloned().collect(),
            offer: Offer::default(),
        };
        for (c, predicate) in candidates::explicit(m) {
            if let Err(reason) = result.add(c, predicate, c.peer.unwrap_or_default()) {
                result
                    .offer
                    .left_out
                    .push((Item::Claim(c.row.seq), reason.into()));
            }
        }
        result
    }

    fn add(&mut self, c: Candidate, predicate: &str, object: &str) -> Result<(), &'static str> {
        if self.holder.trim().is_empty()
            || c.subject.trim().is_empty()
            || object.trim().is_empty()
            || c.subject == object
        {
            return Err("missing holder or invalid endpoints");
        }
        let mut source = c;
        let mut held = c.span().ok_or("no common time")?;
        let edge = Relation {
            subject: c.subject.into(),
            predicate: predicate.into(),
            object: object.into(),
        };
        let verb = match predicate {
            "same_as" if !identity::names(c.subject, object) => {
                return Err("invalid name");
            }
            "same_as" => "is another name for",
            "not_same_as" => {
                c.exclude(&mut self.offer, "distinct_names");
                return Ok(());
            }
            "kind_of" => {
                let parents = self
                    .vocabulary
                    .get(object)
                    .ok_or("unknown shared category")?;
                if !parents.is_empty() {
                    let (grounded, overlap) = parents
                        .values()
                        .find_map(|parent| {
                            let candidate = Candidate {
                                other: Some(parent),
                                ..c
                            };
                            candidate.span().map(|span| (candidate, span))
                        })
                        .ok_or("category outside the source period")?;
                    source = grounded;
                    held = overlap;
                }
                "belongs under"
            }
            _ => return Err("unsupported predicate"),
        };
        let basis = source.basis();
        if self.rows.iter().any(|k| {
            k.claim.holder == self.holder
                && k.claim.relation.as_ref() == Some(&edge)
                && k.claim.derived_from == basis
        }) {
            return Err("already derived");
        }
        let fiction = c.row.claim.fiction || c.other.is_some_and(|k| k.claim.fiction);
        if graph::would_cycle_in(&self.rows, &edge, self.holder, fiction) {
            return Err("cyclic category");
        }
        let prefix = if fiction { "[Fiction] " } else { "" };
        let claim = Claim {
            confidence: None,
            visibility: super::claim::Visibility::Private,
            layer: Default::default(),
            revision_state: None,
            kind: Kind::Reading,
            holder: self.holder.into(),
            origin: None,
            fiction,
            text: format!("{prefix}{} {verb} {object}.", c.subject),
            about: vec![c.subject.into(), object.into()],
            relation: Some(edge),
            held,
            learned_at: self.now,
            said_at: None,
            utc_offset_min: source.offset(held),
            held_utc_offset_min: None,
            always: false,
            evidence: vec![],
            derived_from: basis,
            replaces: None,
        };
        self.rows.push(Kept {
            seq: 0,
            claim: claim.clone(),
            replaced_by: None,
            undecided: vec![],
            repeats: vec![],
        });
        self.offer.claims.push(claim);
        Ok(())
    }
}

impl Thought for Concept {
    fn name(&self) -> &str {
        "concept"
    }

    fn settled(&self, m: &Material, now: Moment) -> Offer {
        let mut result = Proposals::new(self, m, now);
        for case in candidates::doubtful(m, &result.vocabulary) {
            if let Err(seq) = case {
                result
                    .offer
                    .left_out
                    .push((Item::Claim(seq), "insufficient_evidence".into()));
            }
        }
        result.offer
    }

    fn ask(&self, m: &Material, _now: Moment) -> Vec<Question> {
        batches(self, m).map(|(q, _)| q).collect()
    }

    fn read(
        &self,
        m: &Material,
        q: &Question,
        answer: &Json,
        now: Moment,
    ) -> Result<Offer, String> {
        let (_, cases) = batches(self, m)
            .find(|(expected, _)| expected == q)
            .ok_or("stale question")?;
        let mut result = Proposals::new(self, m, now);
        result.offer = Offer::default();
        let answer: Value = serde_json::from_str(&answer.0).map_err(|e| e.to_string())?;
        let items = answer["items"].as_array().ok_or("missing items")?;
        let mut answered = BTreeSet::new();
        for item in items {
            let parsed = serde_json::from_value::<Decision>(item.clone());
            let case = parsed.as_ref().ok().and_then(|d| cases.get(d.index));
            let (Ok(d), Some(&c)) = (parsed, case) else {
                result.offer.left_out.push((
                    Item::Claim(cases[0].row.seq),
                    "invalid decision or index".into(),
                ));
                continue;
            };
            let outcome = if answered.contains(&d.index) {
                Err("duplicate decision")
            } else {
                d.apply(c, &mut result)
            };
            match outcome {
                Ok(()) => {
                    answered.insert(d.index);
                }
                Err(reason) => result
                    .offer
                    .left_out
                    .push((Item::Claim(c.row.seq), reason.into())),
            }
        }
        if answered.is_empty() && !items.is_empty() {
            return Err("no valid decisions".into());
        }
        for (i, c) in cases.iter().enumerate() {
            if !answered.contains(&i) {
                result
                    .offer
                    .left_out
                    .push((Item::Claim(c.row.seq), "no decision".into()));
            }
        }
        Ok(result.offer)
    }
}

mod protocol;
use protocol::{Decision, batches};

#[cfg(test)]
mod tests;
