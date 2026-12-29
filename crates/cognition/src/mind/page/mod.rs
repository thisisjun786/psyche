// SPDX-License-Identifier: AGPL-3.0-only
//! A page is a holder's dated account of one subject. The host supplies standing
//! records, including superseded versions. After withdrawal requeue surviving
//! claims as fresh: Material has no separate invalidation signal.
mod account;
mod excerpt;
mod history;
mod model;
mod quantity;
mod repeats;
mod trace;

pub use excerpt::excerpt;
pub use history::find;
pub use trace::{Trace, trace};

use super::{
    claim::{Claim, Kind, Moment, Ref, Replaces, Span, Standing, Verdict, Why},
    ports::{Item, Kept},
    thought::{Material, Offer, Question, Thought},
};
use psyche_outlets::Json;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct Page;

fn record(seq: u64) -> Ref {
    Ref {
        id: format!("record:{seq}"),
        revision: 1,
    }
}

struct Draft<'a> {
    subject: &'a str,
    fiction: bool,
    holder: &'a str,
    previous: Option<&'a Kept>,
    rows: Vec<&'a Kept>,
    fresh: BTreeSet<u64>,
    repeats: repeats::Groups,
    verdicts: Vec<(u64, &'a Verdict)>,
    /// Every decision about the reports read, including merged ones. The page
    /// is drawn again when any of them is withdrawn.
    decisions: Vec<u64>,
    history: bool,
}

fn subjects(c: &Claim) -> impl Iterator<Item = &str> {
    c.about
        .iter()
        .map(String::as_str)
        .chain(c.relation.iter().map(|r| r.subject.as_str()))
        .filter(|s| !s.trim().is_empty())
}

fn eligible(k: &Kept) -> bool {
    !matches!(k.claim.kind, Kind::Page | Kind::Reading)
        && !k.claim.text.trim().is_empty()
        && (!k.claim.evidence.is_empty() || !k.claim.derived_from.is_empty())
}

fn drafts(m: &Material, now: Moment) -> Vec<Draft<'_>> {
    let known = m.verdicts.iter().filter(|(_, v)| v.learned_at <= now);
    let mut touched = BTreeMap::new();
    for k in m.fresh.iter().filter(|k| eligible(k)) {
        for name in subjects(&k.claim) {
            touched
                .entry((name, k.claim.fiction))
                .or_insert_with(BTreeSet::new)
                .insert(k.seq);
        }
    }
    let all: BTreeMap<_, _> = m.near.iter().chain(&m.fresh).map(|k| (k.seq, k)).collect();
    let mut result = Vec::new();
    for ((subject, fiction), mut fresh) in touched {
        let related = all
            .values()
            .copied()
            .filter(|k| k.claim.fiction == fiction && subjects(&k.claim).any(|s| s == subject));
        let previous = related.clone().rfind(|k| {
            k.claim.kind == Kind::Page && k.claim.holder == m.holder && k.replaced_by.is_none()
        });
        let mut rows: Vec<_> = related.filter(|k| eligible(k)).collect();
        let read: BTreeSet<_> = rows.iter().map(|k| record(k.seq)).collect();
        let decisions = known
            .clone()
            .filter(|(_, v)| {
                v.standing != Standing::Together
                    && (read.contains(&v.earlier) || read.contains(&v.later))
            })
            .map(|(id, _)| *id)
            .collect();
        let repeats = repeats::fold(&mut rows, known.clone().map(|(_, v)| v));
        fresh.retain(|id| !repeats.folded.contains(&record(*id)));
        let refs: BTreeSet<_> = rows.iter().map(|k| record(k.seq)).collect();
        let mut verdicts: Vec<_> = known
            .clone()
            .filter(|(_, v)| refs.contains(&v.earlier) && refs.contains(&v.later))
            .map(|(id, v)| (*id, v))
            .collect();
        verdicts.sort_by_key(|(id, _)| *id);
        if let Some(old) = previous {
            fresh.retain(|seq| !old.claim.derived_from.contains(&record(*seq)));
        }
        if rows.len() >= 2
            && !fresh.is_empty()
            && let Some(history) = history::qualifies(&rows, m)
        {
            result.push(Draft {
                subject,
                fiction,
                holder: &m.holder,
                previous,
                history: history
                    || !repeats.retellings.is_empty()
                    || (previous.is_some()
                        && rows.len() > 3
                        && rows.iter().any(|k| k.claim.relation.is_none())),
                repeats,
                rows,
                fresh,
                verdicts,
                decisions,
            });
        }
    }
    result
}

struct Sentence {
    text: String,
    ids: BTreeSet<u64>,
}

impl Draft<'_> {
    fn offer(&self, mut lines: Vec<Sentence>, now: Moment) -> Offer {
        let mut offer = Offer::default();
        let mut used = BTreeSet::new();
        let mut body = Vec::new();
        let mut supported = self.basis(lines.iter().flat_map(|l| l.ids.iter().copied()));
        if self.history {
            // Newly established repeats can retire a former step without losing its event.
            supported.extend(self.repeats.folded.iter().cloned());
        }
        if !self.history {
            lines.sort_by_key(|line| std::cmp::Reverse(line.ids.last().copied()));
            lines.truncate(6);
        }
        let derived_from: Vec<_> = self
            .basis(lines.iter().flat_map(|l| l.ids.iter().copied()))
            .into_iter()
            .collect();
        let positions: BTreeMap<_, _> = derived_from.iter().zip(1..).collect();
        for line in lines {
            let ids = line
                .ids
                .iter()
                .map(|id| positions[&record(*id)].to_string())
                .collect::<Vec<_>>()
                .join(",");
            let world = if self.fiction { "[fiction] " } else { "" };
            let name = if body.is_empty() || !self.history {
                format!("{} — ", self.subject)
            } else {
                String::new()
            };
            let text = if self.history
                && let Some((role, step)) = line.text.split_once(" — ")
            {
                format!("{world}{role} — {name}{step} [@{ids}]")
            } else {
                format!("{world}{name}{} [@{ids}]", line.text)
            };
            if !body.contains(&text) {
                body.push(text.replace(['\n', '\r'], " "));
                used.extend(line.ids);
            }
        }
        for row in &self.rows {
            if !used.contains(&row.seq) {
                offer.left_out.push((
                    Item::Claim(row.seq),
                    "outside selected page sentences".into(),
                ));
            }
        }
        if used.len() < 2 || used.is_disjoint(&self.fresh) {
            return offer;
        }
        let text = body.join("\n");
        if let Some(old) = self.previous {
            // Don't replace a full account with a fragment from a partial
            // neighbourhood or a model that dropped an established line.
            if old.claim.text == text
                || !old.claim.derived_from.iter().all(|r| supported.contains(r))
            {
                offer.left_out.push((
                    Item::Claim(old.seq),
                    "unchanged or incomplete revision".into(),
                ));
                return offer;
            }
        }
        offer.claims.push(Claim {
            confidence: None,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            kind: Kind::Page,
            holder: self.holder.into(),
            origin: None,
            text,
            relation: None,
            about: vec![self.subject.into()],
            held: Span::default(),
            said_at: None,
            utc_offset_min: None,
            held_utc_offset_min: None,
            learned_at: now,
            fiction: self.fiction,
            always: false,
            evidence: vec![],
            derived_from,
            replaces: self.previous.map(|p| Replaces {
                claim: record(p.seq),
                why: Why::Reread,
            }),
        });
        offer
    }
}

impl Thought for Page {
    fn name(&self) -> &str {
        "page"
    }

    fn ask(&self, m: &Material, now: Moment) -> Vec<Question> {
        drafts(m, now)
            .into_iter()
            .filter_map(|d| d.question(now))
            .collect()
    }

    fn settled(&self, m: &Material, now: Moment) -> Offer {
        let mut result = Offer::default();
        for d in drafts(m, now) {
            let (lines, open) = if d.history {
                (d.timeline(now), Vec::new())
            } else {
                d.account(now)
            };
            if open.len() < 2 {
                let offer = d.offer(lines, now);
                result.claims.extend(offer.claims);
                result.left_out.extend(offer.left_out);
            }
        }
        result
    }

    fn read(
        &self,
        m: &Material,
        q: &Question,
        answer: &Json,
        now: Moment,
    ) -> Result<Offer, String> {
        for d in drafts(m, now) {
            if d.question(now).as_ref() == Some(q) {
                return d.answer(answer, now);
            }
        }
        Err("page evidence changed".into())
    }
}

#[cfg(test)]
mod tests;
