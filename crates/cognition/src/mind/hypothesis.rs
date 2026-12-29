// SPDX-License-Identifier: AGPL-3.0-only
//! A tentative reason can accompany advice. Neither is a claim, and merely
//! reading a suggestion never extends its lifetime.
use super::{claim::Kind, engine::kind, ports::Kept, recall::sequence};
use psyche_outlets::{
    At, Json,
    commit::{Proposal, Record},
    outlets::SourceRef,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hypothesis {
    pub reason: String,
    pub ttl_ms: u64,
}

/// The host commits these append-only events under the future writer.
/// Sources are claim numbers in the same owner's ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Method {
    Suggest {
        text: String,
        sources: Vec<u64>,
        hypothesis: Option<Hypothesis>,
    },
    Used {
        method: u64,
    },
    Refuted {
        method: u64,
    },
}

impl Method {
    fn sources(&self) -> &[u64] {
        match self {
            Self::Suggest { sources, .. } => sources,
            Self::Used { method } | Self::Refuted { method } => std::slice::from_ref(method),
        }
    }

    fn basis(&self) -> Vec<SourceRef> {
        self.sources()
            .iter()
            .map(|seq| SourceRef {
                id: format!("record:{seq}"),
                revision: 1,
            })
            .collect()
    }

    pub fn proposal(&self, at: At) -> Proposal {
        Proposal {
            kind: kind::METHOD.into(),
            body: Json(serde_json::json!(self).to_string()),
            at,
            made_from: self.basis(),
        }
    }

    pub(super) fn decode(row: &Proposal) -> Option<Self> {
        let event: Self = serde_json::from_str(&row.body.0).ok()?;
        if event.sources().is_empty()
            || event.sources().contains(&0)
            || event.basis() != row.made_from
        {
            return None;
        }
        if let Self::Suggest {
            text, hypothesis, ..
        } = &event
            && (text.trim().is_empty()
                || hypothesis.as_ref().is_some_and(|h| {
                    h.reason.trim().is_empty()
                        || h.ttl_ms == 0
                        || row.at.0.checked_add(h.ttl_ms).is_none()
                }))
        {
            return None;
        }
        Some(event)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub seq: u64,
    pub text: String,
    pub sources: Vec<u64>,
    pub hypothesis: Option<Hypothesis>,
    pub proposed: At,
    pub last_used: Option<At>,
}

impl Suggestion {
    fn live(&self, now: At) -> bool {
        let last = self.last_used.unwrap_or(self.proposed);
        now >= last
            && self
                .hypothesis
                .as_ref()
                .is_none_or(|h| now.0 - last.0 < h.ttl_ms)
    }
}

pub(super) fn active(rows: &[Record], now: At) -> Vec<Suggestion> {
    let mut methods = BTreeMap::new();
    for row in rows.iter().filter(|r| r.proposal.kind == kind::METHOD) {
        let at = row.proposal.at;
        match Method::decode(&row.proposal) {
            Some(Method::Suggest {
                text,
                sources,
                hypothesis,
            }) => {
                methods.insert(
                    row.seq,
                    Suggestion {
                        seq: row.seq,
                        text,
                        sources,
                        hypothesis,
                        proposed: at,
                        last_used: None,
                    },
                );
            }
            Some(Method::Used { method }) => {
                if let Some(s) = methods.get_mut(&method)
                    && s.live(at)
                {
                    s.last_used = Some(at);
                }
            }
            Some(Method::Refuted { method }) => {
                methods.remove(&method);
            }
            None => {}
        }
    }
    methods.into_values().filter(|s| s.live(now)).collect()
}

/// Collect just the claim ancestors used by active advice. A parent's
/// sequence always precedes the derived claim, so one reverse pass suffices.
pub(super) fn evidence(rows: &[Record], suggestions: &[Suggestion]) -> Vec<u64> {
    let mut needed: HashSet<_> = suggestions
        .iter()
        .flat_map(|s| s.sources.iter().copied())
        .collect();
    let mut ids = Vec::new();
    for row in rows.iter().rev() {
        if row.proposal.kind == kind::CLAIM && needed.remove(&row.seq) {
            ids.push(row.seq);
            needed.extend(
                row.proposal
                    .made_from
                    .iter()
                    .filter_map(|r| r.id.strip_prefix("record:")?.parse::<u64>().ok()),
            );
        }
    }
    ids.reverse();
    ids
}

/// A reading always carries uncertainty into its descendants. Even an
/// otherwise permanent method needs an explicit lifetime in that case.
pub(super) fn supported(
    suggestions: &mut Vec<Suggestion>,
    ids: &[u64],
    claims: Vec<Kept>,
    agent: &str,
) {
    let claims: HashMap<_, _> = claims.into_iter().map(|c| (c.seq, c)).collect();
    let mut current = HashMap::new();
    'claims: for id in ids {
        let Some(row) = claims.get(id) else { continue };
        if row.replaced_by.is_some()
            || !row.undecided.is_empty()
            || row.claim.fiction
            || !row.claim.visible_to(agent)
        {
            continue;
        }
        let mut tentative = row.claim.kind == Kind::Reading;
        for parent in row.claim.derived_from.iter().filter_map(sequence) {
            // A verdict can be secondary support for a page. Check all
            // parents that are themselves claims in the owner's ledger.
            if ids.binary_search(&parent).is_ok() {
                let Some(inherited) = current.get(&parent) else {
                    continue 'claims;
                };
                tentative |= *inherited;
            }
        }
        current.insert(*id, tentative);
    }
    suggestions.retain(|s| {
        s.sources.iter().all(|id| {
            current
                .get(id)
                .is_some_and(|tentative| !tentative || s.hypothesis.is_some())
        })
    });
}
