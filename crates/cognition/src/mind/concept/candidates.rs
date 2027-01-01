// SPDX-License-Identifier: AGPL-3.0-only
use super::identity::{assertion, comparable, label, stated};
use super::*;
use crate::mind::claim::record;

#[derive(Clone, Copy)]
pub(super) struct Candidate<'a> {
    pub row: &'a Kept,
    pub other: Option<&'a Kept>,
    pub subject: &'a str,
    pub peer: Option<&'a str>,
}

impl Candidate<'_> {
    pub fn exclude(&self, offer: &mut Offer, reason: &'static str) {
        offer
            .left_out
            .push((Item::Claim(self.row.seq), reason.into()));
    }

    pub fn input(&self) -> Value {
        let context = |k: &Kept| {
            let mut value = json!({
                "speaker": k.claim.holder, "text": k.claim.text, "held": k.claim.held,
                "fiction":k.claim.fiction
            });
            if let Some(offset) = k.claim.held_offset() {
                value["utc_offset_min"] = json!(offset);
            }
            value
        };
        json!({"subject":self.subject,"peer":self.peer,
            "source":context(self.row),"related":self.other.map(context)})
    }

    pub fn basis(&self) -> Vec<Ref> {
        std::iter::once(self.row)
            .chain(self.other)
            .map(|k| record(k.seq))
            .collect()
    }

    pub fn span(&self) -> Option<Span> {
        let mut span = self.row.claim.held;
        if let Some(other) = self.other {
            span.from = span.from.max(other.claim.held.from);
            span.to = span.to.into_iter().chain(other.claim.held.to).min();
        }
        (!matches!((span.from,span.to),(Some(a),Some(b)) if a>=b)).then_some(span)
    }

    // A link has one calendar. Prefer the source of its start, then its end.
    pub fn offset(&self, held: Span) -> Option<i32> {
        let first = &self.row.claim;
        if let Some(other) = self.other
            && (held.from != first.held.from || held.from.is_none() && held.to != first.held.to)
        {
            return other.claim.held_offset();
        }
        first.held_offset()
    }
}

fn usable(row: &Kept) -> bool {
    let c = &row.claim;
    row.replaced_by.is_none()
        && row.undecided.is_empty()
        && !matches!(c.kind, Kind::Reading | Kind::Page | Kind::Opinion)
        && !c.replaces.as_ref().is_some_and(|r| r.why == Why::Ended)
        && !c.text.trim().is_empty()
}

fn direct(predicate: &str) -> Option<&'static str> {
    // An extraction words the predicate freely.
    let words = predicate.to_lowercase().replace([' ', '-'], "_");
    match words.strip_prefix("is_").unwrap_or(&words) {
        "alias_of" | "an_alias_of" | "nickname_of" | "also_known_as" | "aka" => Some("same_as"),
        "different_from" | "distinct_from" | "revision_of" | "not_same_as" => Some("not_same_as"),
        "instance_of" | "subclass_of" => Some("kind_of"),
        _ => None,
    }
}

fn known(predicate: &str) -> bool {
    matches!(predicate, "same_as" | "not_same_as" | "kind_of") || direct(predicate).is_some()
}

pub(super) fn explicit(material: &Material) -> impl Iterator<Item = (Candidate<'_>, &'static str)> {
    material
        .fresh
        .iter()
        .filter(|r| usable(r))
        .filter_map(|row| {
            let Some(rel) = &row.claim.relation else {
                let (subject, peer) = stated(&row.claim)?;
                let candidate = Candidate {
                    row,
                    other: None,
                    subject,
                    peer: Some(peer),
                };
                return Some((candidate, "same_as"));
            };
            let predicate = direct(&rel.predicate)?;
            Some((
                Candidate {
                    row,
                    other: None,
                    subject: &rel.subject,
                    peer: Some(&rel.object),
                },
                predicate,
            ))
        })
}

fn mentions(row: &Kept) -> BTreeSet<&str> {
    let claim = &row.claim;
    claim
        .about
        .iter()
        .map(String::as_str)
        .chain(claim.relation.iter().map(|r| r.subject.as_str()))
        .filter(|s| label(s) && claim.text.contains(s))
        .collect()
}

fn eligible(row: &Kept) -> bool {
    usable(row)
        && !row
            .claim
            .relation
            .as_ref()
            .is_some_and(|r| known(&r.predicate))
}

// A relation identifies its subject. When the speaker is acting on
// something, only a unique name in the object can stand for that thing.
fn subject(claim: &Claim) -> Option<&str> {
    let mentioned = |name: &str| label(name) && claim.text.contains(name);
    if let [only] = claim.about.as_slice() {
        return mentioned(only).then_some(only);
    }
    if let Some(r) = &claim.relation
        && r.subject != claim.holder
    {
        return (claim.about.contains(&r.subject) && mentioned(&r.subject)).then_some(&r.subject);
    }
    let mut names = claim.about.iter().map(String::as_str).filter(|&name| {
        name != claim.holder
            && mentioned(name)
            && claim
                .relation
                .as_ref()
                .is_none_or(|r| r.object.contains(name))
    });
    let name = names.next()?;
    names.all(|other| other == name).then_some(name)
}

pub(super) fn doubtful<'a>(
    material: &'a Material,
    shared: &Vocabulary<'_>,
) -> impl Iterator<Item = Result<Candidate<'a>, u64>> {
    let mut seen = BTreeSet::new();
    material
        .fresh
        .iter()
        .filter(move |row| {
            !shared.is_empty() && seen.insert(row.seq) && eligible(row) && !assertion(&row.claim)
        })
        .map(|row| {
            let subject = subject(&row.claim)
                .filter(|s| !shared.contains_key(*s))
                .ok_or(row.seq)?;
            Ok(Candidate {
                row,
                other: None,
                subject,
                peer: None,
            })
        })
        .chain(aliases(material))
}

fn aliases(material: &Material) -> impl Iterator<Item = Result<Candidate<'_>, u64>> {
    let mut seen = BTreeSet::new();
    let fresh: BTreeSet<_> = material.fresh.iter().map(|k| k.seq).collect();
    let mut contexts = BTreeMap::<_, BTreeMap<&str, &Kept>>::new();
    let mut together = Vec::new();
    let mut local = Vec::new();
    for row in material.fresh.iter().chain(&material.near) {
        if !seen.insert(row.seq) || row.replaced_by.is_some() {
            continue;
        }
        let claim = &row.claim;
        let labels = mentions(row);
        let is_fresh = fresh.contains(&row.seq);
        let alias = eligible(row) && assertion(claim);
        if alias && is_fresh && stated(claim).is_none() {
            if let Some((&a, &b)) = labels.first().zip(labels.last()) {
                local.push(Candidate {
                    row,
                    other: None,
                    subject: a,
                    peer: Some(b),
                });
            }
        } else if !alias {
            let mut all = labels.clone();
            if let Some(r) = &claim.relation {
                all.extend([r.subject.as_str(), r.object.as_str()]);
            }
            together.push((claim.fiction, all));
        }
        if !eligible(row) || alias {
            continue;
        }
        if let Some(r) = &claim.relation
            && labels.contains(r.subject.as_str())
            && !r.object.trim().is_empty()
        {
            contexts
                .entry((claim.fiction, &r.object))
                .or_default()
                .entry(&r.subject)
                .or_insert(row);
        }
    }
    // A shared value is informative only when rare. Even then it needs
    // corroboration from the names and cannot override a separate mention.
    for group in contexts.into_values().filter(|g| g.len() == 2) {
        if let (Some((&subject, &row)), Some((&peer, &other))) =
            (group.first_key_value(), group.last_key_value())
            && fresh.contains(&row.seq.max(other.seq))
            && comparable(subject, peer)
        {
            local.push(Candidate {
                row,
                other: Some(other),
                subject,
                peer: Some(peer),
            });
        }
    }
    local.into_iter().map(move |c| {
        let separate = together.iter().any(|(fiction, labels)| {
            *fiction == c.row.claim.fiction
                && labels.contains(c.subject)
                && c.peer.is_some_and(|p| labels.contains(p))
        });
        if separate || (c.other.is_some() && c.span().is_none()) {
            return Err(c.other.map_or(c.row.seq, |k| k.seq.max(c.row.seq)));
        }
        Ok(c)
    })
}
