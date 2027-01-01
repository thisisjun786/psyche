// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    life::ledger::{AgentId, date},
    schedule::valid_id,
};
use psys_outlets::{At, outlets::SourceRef, run::WorkerError};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// One thing the core asks a room about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Matter {
    /// Stable across restarts and used once in a room.
    pub id: String,
    /// When it is taken up, as the core has set it.
    pub at: At,
    /// When the core needs the advice. The members are told. The room enforces nothing.
    pub by: Option<At>,
    pub question: String,
    /// Where the question comes from. If that is withdrawn, so is the matter.
    pub source: Option<SourceRef>,
    pub evidence: Vec<Evidence>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    /// What points cite. Unique in its matter.
    pub id: String,
    pub source: SourceRef,
    pub text: String,
    /// The members who see it before the evidence is compared. Empty means all of them.
    pub to: Vec<AgentId>,
}

impl Matter {
    pub(super) fn seen_by<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Evidence> {
        self.evidence
            .iter()
            .filter(move |e| e.to.is_empty() || e.to.iter().any(|to| to == id))
    }

    /// Whether no member has seen anything that another has not.
    pub(super) fn alike(&self, members: &[AgentId]) -> bool {
        let of =
            |id: &'_ AgentId| -> BTreeSet<_> { self.seen_by(id).map(|e| e.id.clone()).collect() };
        let sets: BTreeSet<_> = members.iter().map(of).collect();
        sets.len() < 2
    }

    /// Everything that can be withdrawn of it.
    #[must_use]
    pub fn sources(&self) -> Vec<SourceRef> {
        let evidence = self.evidence.iter().map(|e| e.source.clone());
        self.source.iter().cloned().chain(evidence).collect()
    }

    /// The matter as one member sees it, or as the comparison does with `None`.
    pub(crate) fn shown(&self, id: Option<&str>) -> Value {
        let item = |e: &Evidence| json!({"id":e.id,"text":e.text});
        let evidence: Vec<_> = match id {
            Some(id) => self.seen_by(id).map(item).collect(),
            None => self.evidence.iter().map(item).collect(),
        };
        let mut shown = json!({"question":self.question,"evidence":evidence});
        if let Some(by) = self.by {
            let minutes = by.0 / 60_000;
            let day = date(i128::from(minutes / 1440));
            let (hour, minute) = (minutes / 60 % 24, minutes % 60);
            shown["needed_by"] = json!(format!("{day} {hour:02}:{minute:02} UTC"));
        }
        shown
    }
}

/// Refuses what a room could not keep apart. The core brings such a matter by mistake.
///
/// # Errors
/// Says which matter is wrong and why.
pub fn check(matters: &[Matter], members: &[AgentId]) -> Result<(), WorkerError> {
    let mut ids = BTreeSet::new();
    for matter in matters {
        let refuse = |why: &str| Err(WorkerError(format!("matter {}: {why}", matter.id)));
        if !valid_id(&matter.id) || matter.id == "made" || !ids.insert(&matter.id) {
            return refuse("invalid or repeated id");
        }
        if matter.question.trim().is_empty() {
            return refuse("no question");
        }
        let mut evidence = BTreeSet::new();
        for item in &matter.evidence {
            if item.id.trim().is_empty() || !evidence.insert(&item.id) {
                return refuse("invalid or repeated evidence id");
            }
            if !item.to.iter().all(|to| members.contains(to)) {
                return refuse("evidence for someone who is not here");
            }
        }
    }
    Ok(())
}
