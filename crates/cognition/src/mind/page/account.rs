// SPDX-License-Identifier: AGPL-3.0-only
use super::{Draft, Kept, Kind, Moment, Ref, Sentence, Standing, Why, quantity, record};
use std::collections::{BTreeMap, BTreeSet};

mod dates;
pub(super) use dates::date;

pub(super) fn dated(k: &Kept) -> String {
    let c = &k.claim;
    let when = dates::when(c);
    let attribution = match c.kind {
        Kind::Hearsay => format!(
            "{} reports from {}",
            c.holder,
            c.origin.as_deref().unwrap_or("unknown")
        ),
        Kind::Opinion => format!("{}'s opinion", c.holder),
        Kind::Fact | Kind::Event | Kind::Page | Kind::Reading => c.holder.clone(),
    };
    format!("{when} ({attribution}) {}", c.text)
}

pub(super) fn sentence(label: &str, rows: &[&Kept]) -> Sentence {
    let mut ordered = rows.to_vec();
    ordered.sort_by_key(|k| {
        (
            k.claim
                .held
                .from
                .or(k.claim.said_at)
                .unwrap_or(k.claim.learned_at),
            k.seq,
        )
    });
    let details = match ordered.as_slice() {
        [first, _, _, _, .., last] => format!("{} … {}", dated(first), dated(last)),
        _ => ordered
            .iter()
            .map(|k| dated(k))
            .collect::<Vec<_>>()
            .join(" · "),
    };
    Sentence {
        text: format!("{label} — {details}"),
        ids: rows.iter().map(|k| k.seq).collect(),
    }
}

pub(super) fn independent(rows: &[&Kept]) -> bool {
    let mut sources = BTreeSet::new();
    rows.iter().all(|k| {
        k.claim.derived_from.is_empty()
            && k.claim
                .evidence
                .iter()
                .map(|q| &q.line)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .all(|r| sources.insert(r))
    })
}

pub(super) fn recurring(rows: &[&Kept], history: bool) -> Option<Sentence> {
    if rows.len() < 2 || !independent(rows) {
        return None;
    }
    let first = rows.first()?.claim.relation.as_ref()?;
    let objects = rows
        .iter()
        .map(|k| k.claim.relation.as_ref().map(|r| r.object.as_str()))
        .collect::<Option<Vec<_>>>()?;
    let n = rows.len();
    let mut label = format!("{n} recorded events ({})", first.predicate);
    let mut seen = BTreeSet::new();
    if rows
        .iter()
        .any(|k| !seen.insert((&k.claim.text, k.claim.held.from)))
    {
        label = format!("{n} event reports ({})", first.predicate);
    } else if let Some(total) = quantity::total(&objects) {
        label.push_str(&format!(", total {total}"));
    } else {
        let mut counts = BTreeMap::new();
        for obj in objects {
            *counts.entry(obj).or_insert(0_usize) += 1
        }
        if let Some((obj, count)) = counts.into_iter().find(|(_, count)| *count > n / 2) {
            label.push_str(&format!(", usual {} ({count}/{n})", obj));
        }
    }
    Some(if history {
        Sentence {
            text: label,
            ids: rows.iter().map(|k| k.seq).collect(),
        }
    } else {
        sentence(&label, rows)
    })
}

impl<'a> Draft<'a> {
    pub(super) fn basis(&self, ids: impl IntoIterator<Item = u64>) -> BTreeSet<Ref> {
        ids.into_iter()
            .chain(self.decisions.iter().copied())
            .map(record)
            .collect()
    }

    pub(super) fn account(&self, now: Moment) -> (Vec<Sentence>, Vec<&'a Kept>) {
        let mut lines = Vec::new();
        let mut past = BTreeSet::new();
        let mut linked = BTreeSet::new();
        let index: BTreeMap<_, _> = self.rows.iter().map(|&k| (record(k.seq), k)).collect();
        for old in self.rows.iter().rev() {
            let mut changes = BTreeMap::new();
            if let Some(next) = old.replaced_by {
                changes.insert(record(next), None);
            }
            for (_, v) in &self.verdicts {
                if let Standing::Replaces(why) = v.standing
                    && v.earlier == record(old.seq)
                {
                    changes.insert(v.later.clone(), Some((why, v.boundary)));
                }
            }
            for (next, change) in changes {
                let Some(new) = index.get(&next) else {
                    continue;
                };
                let at = change.and_then(|(_, boundary)| boundary);
                let end = at
                    .map(|t| date(t.local(new.claim.held_offset())))
                    .unwrap_or_else(|| "unknown date".into());
                let why = change.map(|(why, _)| why);
                let label = match why {
                    Some(Why::Changed) => format!("Changed at {end}"),
                    Some(Why::Ended) => format!("Ended at {end}, no successor"),
                    Some(Why::Corrected) => "Correction of a mistaken account".into(),
                    Some(Why::Reread) => "Reinterpreted".into(),
                    None => "Replacement (reason unknown)".into(),
                };
                let future =
                    at.is_some_and(|t| t > now) && matches!(why, Some(Why::Changed | Why::Ended));
                let status = if future { "Scheduled" } else { "Recorded" };
                let ids = BTreeSet::from([old.seq, new.seq]);
                linked.extend(ids.iter().copied());
                if !future {
                    past.insert(old.seq);
                }
                if why == Some(Why::Ended) {
                    past.insert(new.seq);
                }
                let role = if future
                    || new.replaced_by.is_some()
                    || why == Some(Why::Ended)
                    || new.claim.held.to.is_some_and(|t| t <= now)
                {
                    "report"
                } else {
                    "current report"
                };
                lines.push(Sentence {
                    text: format!(
                        "{status} {label} — {role} {} ← prior report {}",
                        dated(new),
                        dated(old)
                    ),
                    ids,
                });
            }
        }
        let mut disputed = BTreeSet::new();
        let active: Vec<_> = self
            .rows
            .iter()
            .copied()
            .filter(|k| !past.contains(&k.seq))
            .collect();
        for (i, a) in active.iter().enumerate() {
            for b in &active[i + 1..] {
                if a.undecided.contains(&b.seq)
                    || b.undecided.contains(&a.seq)
                    || self.verdicts.iter().any(|(_, v)| {
                        v.standing == Standing::Undecided
                            && v.earlier == record(a.seq)
                            && v.later == record(b.seq)
                    })
                {
                    disputed.extend([a.seq, b.seq]);
                    lines.push(sentence("Undecided", &[a, b]));
                }
            }
        }
        let mut events = BTreeMap::new();
        let mut open = Vec::new();
        for k in active {
            if disputed.contains(&k.seq) || linked.contains(&k.seq) {
                continue;
            }
            if !k.undecided.is_empty() || k.replaced_by.is_some() {
                lines.push(sentence("Unresolved report", &[k]));
            } else if k.claim.held.from.is_some_and(|t| t > now) {
                lines.push(sentence("Future", &[k]));
            } else if k.claim.kind != Kind::Event && k.claim.held.to.is_some_and(|t| t <= now) {
                lines.push(sentence("Past", &[k]));
            } else if let Some(r) = &k.claim.relation {
                if k.claim.kind == Kind::Event {
                    events
                        .entry((&r.subject, &r.predicate, &k.claim.holder))
                        .or_insert_with(Vec::new)
                        .push(k);
                } else {
                    lines.push(sentence("Current report", &[k]));
                }
            } else {
                open.push(k)
            }
        }
        for group in events.into_values() {
            if let Some(line) = recurring(&group, false) {
                lines.push(line)
            } else {
                open.extend(group)
            }
        }
        if open.len() == 1 {
            lines.push(sentence("Report", &open));
            open.clear();
        }
        (lines, open)
    }
}
