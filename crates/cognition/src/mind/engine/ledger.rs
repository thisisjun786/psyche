// SPDX-License-Identifier: MIT
use super::{NAME, error, record};
use crate::mind::{
    claim::{Claim, Kind, Moment, Ref},
    ports::Item,
    thought::{Material, Offer},
};
use psyche_outlets::{
    At, Json, Owner,
    commit::{Commit, Proposal, Record, StepKey},
    outlets::SourceRef,
    run::WorkerError,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct Ledger {
    pub pages: super::pages::Index,
    pub rows: Vec<Record>,
    pub done: Vec<StepKey>,
    pub lost: Vec<(u64, String)>,
    through: Vec<u64>,
    pub withdrawal: u64,
    finished: HashMap<String, HashSet<String>>,
    pub exhausted: HashSet<SourceRef>,
    pub forms: HashMap<String, Vec<usize>>,
    pub doubts: Vec<usize>,
    pub checked: HashSet<u64>,
    pub has_joint_link: bool,
}

pub(super) fn parts(key: &StepKey) -> Option<(&str, &str)> {
    let (kind, versioned) = key.0.split_once('/')?;
    let (_, subject) = versioned.split_once('/')?;
    Some((kind, subject))
}

impl Ledger {
    pub async fn load(seat: &dyn Commit, owner: &Owner) -> Result<Self, WorkerError> {
        let mut ledger = Self::default();
        ledger.refresh(seat, owner, true).await?;
        Ok(ledger)
    }

    fn index(&mut self, start: usize) -> Result<(), WorkerError> {
        for (i, row) in self.rows.iter().enumerate().skip(start) {
            match row.proposal.kind.as_str() {
                super::kind::LINK => self.has_joint_link |= super::link::joint_link(row)?,
                super::kind::DOUBT => self.doubts.push(i),
                super::kind::LEFT_OUT => {
                    if let Some(("form", key)) = parts(&row.key)
                        && let Some((talk, _)) = key.split_once('/')
                    {
                        self.forms.entry(talk.to_owned()).or_default().push(i);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub async fn refresh(
        &mut self,
        seat: &dyn Commit,
        owner: &Owner,
        reflection: bool,
    ) -> Result<(), WorkerError> {
        // Bound the read by receipts so a concurrent commit cannot leave half
        // a step in the cache. Empty and fully withdrawn steps still advance it.
        let mut after = self.through.last().copied().unwrap_or_default();
        let mut end = after;
        loop {
            let page = seat
                .done(NAME, owner, end, 256)
                .await
                .map_err(|_| error("receipt stream unavailable"))?;
            if page.is_empty() {
                break;
            }
            for (seq, key) in page {
                if seq <= end {
                    return Err(error("invalid receipt stream"));
                }
                end = seq;
                if let Some((kind, subject)) = parts(&key) {
                    self.finished
                        .entry(kind.to_owned())
                        .or_default()
                        .insert(subject.to_owned());
                    if kind == "check" {
                        self.checked
                            .extend(subject.split(',').filter_map(|s| s.parse::<u64>().ok()));
                    }
                }
                self.through.push(seq);
                self.done.push(key);
            }
        }
        let mut start = self.rows.len();
        'records: while after < end {
            let page = seat
                .read(NAME, owner, after, 256)
                .await
                .map_err(|_| error("record stream unavailable"))?;
            if page.is_empty() {
                break;
            }
            for row in page {
                if row.seq <= after || row.engine != NAME || row.owner != *owner {
                    return Err(error("invalid record stream"));
                }
                if row.seq > end {
                    break 'records;
                }
                after = row.seq;
                if reflection
                    || (row.proposal.kind == super::kind::CLAIM
                        && (row.key.0.starts_with("form/") || row.key.0.starts_with("check/")))
                    || matches!(
                        row.proposal.kind.as_str(),
                        super::kind::DOUBT
                            | super::kind::LEFT_OUT
                            | super::kind::LINK
                            | super::kind::VERDICT
                    )
                {
                    self.rows.push(row);
                }
            }
        }
        let mut fallen = HashSet::new();
        loop {
            let page = seat
                .fallen_since(self.withdrawal, 256)
                .await
                .map_err(|_| error("withdrawals unavailable"))?;
            if page.is_empty() {
                break;
            }
            for (n, source) in page {
                if n <= self.withdrawal {
                    return Err(error("invalid withdrawal order"));
                }
                self.withdrawal = n;
                if let Some(seq) = source
                    .id
                    .strip_prefix("record:")
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    fallen.insert(seq);
                    if let Some(key) = self
                        .done
                        .get(self.through.partition_point(|end| *end < seq))
                        && let Some(("think", subject)) = parts(key)
                        && let Some((name, _)) = subject.split_once('/')
                    {
                        self.lost.push((n, name.to_owned()));
                    }
                }
            }
        }
        if !fallen.is_empty() {
            self.rows.retain(|row| !fallen.contains(&row.seq));
            self.forms.clear();
            self.doubts.clear();
            self.exhausted.clear();
            self.pages = Default::default();
            start = 0;
        }
        self.index(start)
    }

    pub fn finished(&self, kind: &str, subject: &str) -> bool {
        self.finished
            .get(kind)
            .is_some_and(|set| set.contains(subject))
    }
}

pub(super) fn omitted(sources: &[SourceRef], reason: &str) -> Proposal {
    let ids: Vec<_> = sources.iter().map(Ref::from).collect();
    Proposal {
        kind: super::kind::LEFT_OUT.into(),
        at: At(0),
        made_from: vec![],
        body: Json(json!({"ids":ids,"reason":reason}).to_string()),
    }
}

fn at(learned: Moment) -> At {
    At(u64::try_from(learned.0).unwrap_or_default())
}

pub(super) fn claim_record(claim: &Claim) -> Proposal {
    Proposal {
        kind: super::kind::CLAIM.into(),
        body: Json(json!(claim).to_string()),
        at: at(claim.learned_at),
        made_from: claim.rests_on(),
    }
}

/// What a turn read, each once. The records a claim or verdict rests on are not
/// repeated here: when one is withdrawn, the seat withdraws that claim or
/// verdict too, and this turn with it. Quoted lines stay, because a claim can
/// outlive one of several lines.
pub(super) fn basis(material: &Material) -> Vec<SourceRef> {
    let mut refs: Vec<SourceRef> = Vec::new();
    for row in material.fresh.iter().chain(&material.near) {
        refs.push(record(row.seq));
        refs.extend(row.claim.evidence.iter().map(|q| (&q.line).into()));
    }
    refs.extend(material.said.iter().map(|s| (&s.source).into()));
    refs.extend(material.verdicts.iter().map(|(seq, _)| record(*seq)));
    refs.sort();
    refs.dedup();
    refs
}

// Only return literals. Current thoughts decorate diagnostics with names,
// record numbers or answer indices, none of which are safe as reason text.
fn omission_code(reason: &str) -> &'static str {
    let reason = match reason.split_once(": ") {
        Some((code @ ("distinct names" | "insufficient evidence"), _)) => code,
        Some((prefix, reason))
            if prefix.starts_with("reading ") || prefix.starts_with("group ") =>
        {
            reason
        }
        _ => reason
            .split_once(" against record:")
            .map_or(reason, |(code, _)| code),
    };
    match reason {
        "distinct names" | "distinct_names" => "distinct_names",
        "insufficient evidence" | "insufficient_evidence" => "insufficient_evidence",
        "missing holder or invalid endpoints" => "invalid_endpoints",
        "no common time" => "no_common_time",
        "invalid name" => "invalid_name",
        "unknown shared category" => "unknown_shared_category",
        "category outside the source period" => "category_outside_period",
        "unsupported predicate" => "unsupported_predicate",
        "already derived" => "already_derived",
        "cyclic category" => "cyclic_category",
        "invalid decision or index" => "invalid_decision",
        "duplicate decision" => "duplicate_decision",
        "no decision" => "no_decision",
        "unsupported source quotation" => "unsupported_source_quote",
        "unsupported peer quotation" => "unsupported_peer_quote",
        "decision outside candidate set" => "outside_candidate_set",
        "unrelated" => "unrelated",
        "duplicate" => "duplicate",
        "missing" => "missing",
        "malformed" => "malformed",
        "malformed reading" => "malformed_reading",
        "empty or repeated interpretation" => "empty_or_repeated",
        "competing revisions in one answer" => "competing_revisions",
        "missing distinct inference or explanation" => "missing_inference_or_explanation",
        "unknown source" => "unknown_source",
        "readings are not observations" => "reading_as_observation",
        "no fresh observation about this subject" => "no_fresh_observation",
        "ungrounded subject" => "ungrounded_subject",
        "unknown prior reading" => "unknown_prior_reading",
        "not a current reading of this subject" => "stale_reading",
        "malformed group" => "malformed_group",
        "missing, repeated or unknown evidence" => "invalid_group_evidence",
        "no independent observations by one holder" => "no_independent_observations",
        "outside selected page sentences" => "outside_page",
        "unchanged or incomplete revision" => "unchanged_or_incomplete",
        "page_continued" => "page_continued",
        _ => "not_offered",
    }
}

pub(super) fn proposals(
    material: &Material,
    offer: Offer,
    now: Moment,
    positions: &super::link::Positions,
) -> Vec<Proposal> {
    let rows = || material.fresh.iter().chain(&material.near);
    let known: HashSet<_> = rows().map(|k| record(k.seq)).collect();
    let mut output = Vec::new();
    let mut skipped = Vec::new();
    for mut claim in offer.claims {
        let parents: Vec<_> = claim.derived_from.iter().map(SourceRef::from).collect();
        let supported = parents.iter().any(|p| known.contains(p))
            && parents.iter().all(|p| {
                known.contains(p) || material.verdicts.iter().any(|(seq, _)| record(*seq) == *p)
            })
            && claim.evidence.iter().all(|q| {
                material.said.iter().any(|s| {
                    s.source == q.line
                        && q.start < q.end
                        && s.text.get(q.start as usize..q.end as usize).is_some()
                })
            })
            && !claim.text.trim().is_empty()
            && (claim.kind != Kind::Reading || claim.holder == material.holder)
            && claim
                .replaces
                .as_ref()
                .is_none_or(|r| known.contains(&SourceRef::from(&r.claim)));
        if !supported {
            skipped.push(json!({"reason":"invalid_support"}));
            continue;
        }
        claim.fiction |= rows().any(|k| k.claim.fiction && parents.contains(&record(k.seq)));
        if claim.fiction {
            claim.always = false;
        }
        output.push(claim_record(&claim));
    }
    for verdict in offer.verdicts {
        let made_from = verdict.rests_on();
        if verdict.earlier == verdict.later || !made_from.iter().all(|p| known.contains(p)) {
            skipped.push(json!({"reason":"invalid_pair"}));
            continue;
        }
        output.push(Proposal {
            kind: super::kind::VERDICT.into(),
            body: Json(json!(verdict).to_string()),
            made_from,
            at: at(verdict.learned_at),
        });
        output.extend(positions.link(&verdict));
    }
    for (item, reason) in offer.left_out {
        let id = match item {
            Item::Claim(seq) if known.contains(&record(seq)) => Ref::from(&record(seq)),
            Item::Said(r) if material.said.iter().any(|s| s.source == r) => r,
            _ => {
                skipped.push(json!({"reason":"invalid_support"}));
                continue;
            }
        };
        skipped.push(json!({"id":id,"reason":omission_code(&reason)}));
    }
    if !skipped.is_empty() {
        output.push(Proposal {
            kind: super::kind::LEFT_OUT.into(),
            at: at(now),
            body: Json(json!({"items":skipped}).to_string()),
            made_from: vec![],
        });
    }
    output
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_turn_names_what_it_read_once_and_not_what_that_rests_on() {
        use crate::mind::{
            claim::{Claim, Kind, Moment, Quote, Ref, Standing, Verdict},
            ports::Kept,
            thought::Material,
        };
        let refer = |id: &str| Ref {
            id: id.into(),
            revision: 1,
        };
        let row = |seq: u64, evidence: &[&str], parents: &[&str]| Kept {
            seq,
            claim: Claim {
                kind: Kind::Fact,
                holder: "Nia".into(),
                origin: None,
                text: "text".into(),
                relation: None,
                about: vec![],
                held: Default::default(),
                said_at: None,
                utc_offset_min: None,
                held_utc_offset_min: None,
                learned_at: Moment(1),
                fiction: false,
                always: false,
                evidence: evidence
                    .iter()
                    .map(|id| Quote {
                        line: refer(id),
                        start: 0,
                        end: 1,
                    })
                    .collect(),
                derived_from: parents.iter().map(|id| refer(id)).collect(),
                replaces: None,
            },
            replaced_by: None,
            undecided: vec![],
            repeats: vec![],
        };
        let material = Material {
            fresh: vec![row(5, &["b"], &[])],
            near: vec![
                row(2, &["a", "b"], &[]),
                row(9, &[], &["record:1", "record:2"]),
            ],
            verdicts: vec![(
                7,
                Verdict {
                    earlier: refer("record:2"),
                    later: refer("record:4"),
                    standing: Standing::Repeats,
                    boundary: None,
                    learned_at: Moment(1),
                },
            )],
            ..Material::default()
        };
        let named: Vec<_> = super::basis(&material).into_iter().map(|r| r.id).collect();
        assert_eq!(
            named,
            ["a", "b", "record:2", "record:5", "record:7", "record:9"]
        );
    }
}
