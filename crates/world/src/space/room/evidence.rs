// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    life::ledger::{AgentId, date},
    schedule::valid_id,
};
use psys_outlets::{At, FileRef, original::OriginalRef, outlets::SourceRef, run::WorkerError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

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
    /// What another space handed over, if that is why it is asked.
    pub cause: Option<Passed>,
}

/// One cause on its way from space to space. Code carries it, so that nothing goes round in a
/// circle and a step about it is taken once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Passed {
    /// The same wherever it arrives.
    pub id: String,
    /// The spaces it came through, the first one first.
    pub through: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    /// What points cite. Unique in its matter.
    pub id: String,
    pub source: SourceRef,
    pub text: String,
    /// The members who see it before the evidence is compared. Empty means all of them.
    pub to: Vec<AgentId>,
    /// Pictures and other files that the same people are shown with it. What is recorded names
    /// them and never holds a copy.
    pub files: Vec<FileRef>,
}

/// The original behind a source, whatever its version and whichever space pinned it.
fn root(source: &SourceRef) -> String {
    if let Some(rest) = source.id.strip_prefix("external/") {
        let id = rest.split('/').next().unwrap_or(rest);
        return format!("external/{id}");
    }
    OriginalRef::of(source).map_or_else(|| source.id.clone(), |original| original.root().id)
}

fn same_original(a: &Evidence, b: &Evidence) -> bool {
    let words = |e: &Evidence| e.text.split_whitespace().collect::<Vec<_>>().join(" ");
    let (one, other) = (words(a), words(b));
    root(&a.source) == root(&b.source)
        || (!one.is_empty() && one == other && a.files == b.files)
        || a.files
            .iter()
            .any(|file| b.files.iter().any(|f| f.sha256 == file.sha256))
}

impl Matter {
    /// The evidence by its ID, each with the first item that comes from the same original. A
    /// copy, a later version and a second space that read it make no second original.
    pub(super) fn originals(&self) -> BTreeMap<&str, &str> {
        let mut first: Vec<usize> = (0..self.evidence.len()).collect();
        for (n, item) in self.evidence.iter().enumerate() {
            for (m, before) in self.evidence[..n].iter().enumerate() {
                if same_original(before, item) {
                    let (from, to) = (first[n].max(first[m]), first[n].min(first[m]));
                    first
                        .iter_mut()
                        .filter(|f| **f == from)
                        .for_each(|f| *f = to);
                }
            }
        }
        let id = |n: usize| self.evidence[n].id.as_str();
        (first.iter().enumerate())
            .map(|(n, f)| (id(n), id(*f)))
            .collect()
    }

    /// The files that one member is shown, or the comparison with `None`.
    pub(crate) fn files(&self, id: Option<&str>) -> Vec<FileRef> {
        let seen = self.evidence.iter();
        let seen =
            seen.filter(|e| id.is_none_or(|id| e.to.is_empty() || e.to.iter().any(|to| to == id)));
        let mut files = Vec::<FileRef>::new();
        for file in seen.flat_map(|e| &e.files) {
            if !files.iter().any(|known| known.sha256 == file.sha256) {
                files.push(file.clone());
            }
        }
        files
    }
    pub(super) fn seen_by<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Evidence> {
        self.evidence
            .iter()
            .filter(move |e| e.to.is_empty() || e.to.iter().any(|to| to == id))
    }

    /// Everything that can be withdrawn of it.
    #[must_use]
    pub fn sources(&self) -> Vec<SourceRef> {
        let evidence = self.evidence.iter().map(|e| e.source.clone());
        self.source.iter().cloned().chain(evidence).collect()
    }

    /// The matter as one member sees it, or as the comparison does with `None`.
    pub(crate) fn shown(&self, id: Option<&str>) -> Value {
        let originals = self.originals();
        let item = |e: &Evidence| {
            let mut item = json!({"id":e.id,"text":e.text});
            if !e.files.is_empty() {
                item["files"] = e.files.iter().map(|file| file.name.as_str()).collect();
            }
            // Only the comparison is told, which sees all of it.
            if id.is_none()
                && originals
                    .get(e.id.as_str())
                    .is_some_and(|first| *first != e.id)
            {
                item["same_original_as"] = json!(originals[e.id.as_str()]);
            }
            item
        };
        let evidence: Vec<_> = match id {
            Some(id) => self.seen_by(id).map(item).collect(),
            None => self.evidence.iter().map(item).collect(),
        };
        // What stays the same through the whole matter comes first.
        let mut shown = json!({"question":self.question});
        if let Some(by) = self.by {
            let minutes = by.0 / 60_000;
            let day = date(i128::from(minutes / 1440));
            let (hour, minute) = (minutes / 60 % 24, minutes % 60);
            shown["needed_by"] = json!(format!("{day} {hour:02}:{minute:02} UTC"));
        }
        shown["evidence"] = json!(evidence);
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
