// SPDX-License-Identifier: AGPL-3.0-only
use super::{Context, is_guess_by, record};
use crate::mind::{
    claim::{Claim, Kind, Moment, Replaces, Span, Why},
    ports::Item,
    thought::Offer,
};
use psyche_outlets::Json;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Deserialize)]
struct Answer {
    readings: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inference {
    about: Vec<String>,
    guess: String,
    because: String,
    sources: Vec<u64>,
    replaces: Option<u64>,
}

fn normalized(text: &str) -> String {
    let text = text
        .trim()
        .trim_start_matches("[Fiction] ")
        .trim_start_matches("Guess: ");
    text.split_once(" — because ")
        .map_or(text, |(guess, _)| guess)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn subjects(c: &Claim) -> impl Iterator<Item = &str> {
    c.about
        .iter()
        .chain(c.relation.iter().map(|r| &r.subject))
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
}

impl Context<'_> {
    fn related(&self, old: &Claim, fresh: &Claim) -> bool {
        old.derived_from.iter().any(|parent| {
            let Some(id) = parent
                .id
                .strip_prefix("record:")
                .and_then(|s| s.parse().ok())
            else {
                return false;
            };
            let Some(row) = self.rows.get(&id) else {
                return false;
            };
            let prior = &row.claim;
            *parent == record(id)
                && prior.kind != Kind::Reading
                && subjects(prior).any(|s| {
                    s != prior.holder && s != fresh.holder && subjects(fresh).any(|t| s == t)
                })
        })
    }

    pub(super) fn interpret(&self, answer: &Json, now: Moment) -> Result<Offer, String> {
        let answer: Answer = serde_json::from_str(&answer.0).map_err(|e| e.to_string())?;
        let mut offer = Offer::default();
        let mut seen: BTreeSet<_> = self
            .rows
            .values()
            .map(|r| normalized(&r.claim.text))
            .collect();
        let mut replaced = BTreeSet::new();
        for (index, value) in answer.readings.into_iter().enumerate() {
            // A malformed item has no record of its own. Attribute the
            // diagnostic to a real trigger, never to a model-supplied id.
            let trigger = value["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
                .find(|id| self.fresh.contains(id))
                .or_else(|| self.fresh.first().copied())
                .ok_or("missing reading trigger")?;
            let result = serde_json::from_value::<Inference>(value)
                .map_err(|_| "malformed reading")
                .and_then(|item| self.claim(item, now))
                .and_then(|claim| {
                    let guess = normalized(&claim.text);
                    if guess.is_empty() || seen.contains(&guess) {
                        return Err("empty or repeated interpretation");
                    }
                    if let Some(link) = &claim.replaces
                        && !replaced.insert(link.claim.clone())
                    {
                        return Err("competing revisions in one answer");
                    }
                    seen.insert(guess);
                    Ok(claim)
                });
            match result {
                Ok(claim) => offer.claims.push(claim),
                Err(reason) => offer
                    .left_out
                    .push((Item::Claim(trigger), format!("reading {index}: {reason}"))),
            }
        }
        Ok(offer)
    }

    fn claim(&self, item: Inference, now: Moment) -> Result<Claim, &'static str> {
        let guess = item.guess.trim();
        let because = item.because.trim();
        if normalized(because).is_empty()
            || normalized(guess) == normalized(because)
            || guess.contains(char::is_control)
            || because.contains(char::is_control)
        {
            return Err("missing distinct inference or explanation");
        }
        let mut sources = BTreeSet::new();
        let mut names = BTreeSet::new();
        for id in item.sources {
            let row = self.rows.get(&id).ok_or("unknown source")?;
            if row.claim.kind == Kind::Reading {
                return Err("readings are not observations");
            }
            names.extend(&row.claim.about);
            sources.insert(id);
        }
        let mut fresh = sources
            .intersection(&self.fresh)
            .map(|id| &self.rows[id].claim)
            .filter(|c| c.about.iter().any(|name| item.about.contains(name)))
            .peekable();
        if fresh.peek().is_none() {
            return Err("no fresh observation about this subject");
        }
        if item.about.is_empty()
            || item
                .about
                .iter()
                .any(|s| s.trim().is_empty() || !names.contains(s))
        {
            return Err("ungrounded subject");
        }
        let replaces = if let Some(id) = item.replaces {
            let old = self.rows.get(&id).ok_or("unknown prior reading")?;
            if !is_guess_by(&old.claim, self.holder)
                || !(old.claim.about.iter().any(|s| item.about.contains(s))
                    || fresh.any(|observation| {
                        old.claim
                            .about
                            .iter()
                            .any(|s| *s != observation.holder && observation.about.contains(s))
                            || self.related(&old.claim, observation)
                    }))
            {
                return Err("not a current reading of this subject");
            }
            // The explanation depends on the old understanding too.
            sources.insert(id);
            Some(Replaces {
                claim: record(id),
                why: Why::Reread,
            })
        } else {
            None
        };
        let label = if self.fiction { "[Fiction] " } else { "" };
        Ok(Claim {
            confidence: None,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            kind: Kind::Reading,
            holder: self.holder.into(),
            origin: None,
            text: format!("{label}Guess: {guess} — because {because}"),
            relation: None,
            about: item.about,
            held: Span::default(),
            said_at: None,
            utc_offset_min: None,
            held_utc_offset_min: None,
            learned_at: now,
            fiction: self.fiction,
            always: false,
            evidence: vec![],
            derived_from: sources.into_iter().map(record).collect(),
            replaces,
        })
    }
}
