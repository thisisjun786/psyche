// SPDX-License-Identifier: MIT
//! Evaluate one candidate against a fresh core snapshot, including on resume.
//! The core authenticates identities, classifies records and commits decisions.
//! Never use a saved evaluation or model text as a decision or an original.

use psyche_outlets::{Owner, outlets::SourceRef};
use std::collections::BTreeMap;

/// The core assigns the same class only to similar tasks. A recipient can
/// identify an entire audience, in which case all members must be authorized.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Scope<'a> {
    pub owner: &'a Owner,
    pub recipient: &'a str,
    pub task_class: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Case<'a> {
    pub scope: Scope<'a>,
    pub id: &'a str,
}

impl Case<'_> {
    fn valid(self) -> bool {
        [self.id, self.scope.recipient, self.scope.task_class]
            .iter()
            .all(|s| !s.trim().is_empty())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Method,
    Greeting,
    Personal,
    Promise,
    Ambiguous,
}

/// Approval covers this exact change, kind, owner, audience and task class.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rule<'a> {
    pub scope: Scope<'a>,
    pub kind: Kind,
    pub change: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Origin {
    Direct,
    Copy,
    Quote,
    Relay,
    Summary,
}

#[derive(Clone)]
pub struct Correction<'a> {
    pub rule: Rule<'a>,
    pub source: SourceRef,
    pub origin: Origin,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Approved,
    Conflict,
    Withdrawn,
}

pub struct Core<'a> {
    pub corrections: &'a [Correction<'a>],
    /// Current decisions only. Include unresolved conflicts for every affected rule.
    pub decisions: &'a [(Rule<'a>, Status)],
    /// Configurable by the host. Values below two cannot promote a one-off.
    pub repetitions: usize,
    /// Resolve a direct original to its case only if this exact revision still
    /// supports the change and remains visible to the entire scope.
    pub original_case: &'a dyn Fn(Rule<'_>, &SourceRef) -> Option<&'a str>,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct Evaluation<'a> {
    /// One current original per independent case, in case ID order.
    pub basis: Vec<&'a SourceRef>,
    /// The host may submit the rule for review. This grants no authority.
    pub propose: bool,
    /// Use the change for this case only. Check again before the next use.
    pub apply: bool,
}

impl<'a> Core<'a> {
    pub fn evaluate(&self, case: Case<'_>, rule: Rule<'_>) -> Evaluation<'a> {
        let target = Rule {
            scope: case.scope,
            ..rule
        };
        let local = target == rule;
        if !case.valid()
            || case.scope.owner != rule.scope.owner
            || case.scope.task_class != rule.scope.task_class
            || rule.scope.recipient.trim().is_empty()
            || rule.change.trim().is_empty()
            || (!local && rule.kind != Kind::Method)
        {
            return Evaluation::default();
        }
        let mut approved = false;
        let mut target_approved = false;
        for &(candidate, status) in self.decisions {
            if candidate == rule || candidate == target {
                match status {
                    Status::Approved => {
                        approved |= candidate == rule;
                        target_approved |= candidate == target;
                    }
                    Status::Conflict | Status::Withdrawn => return Evaluation::default(),
                }
            }
        }

        // Crossing audiences requires independent approval for both scopes.
        // Revalidate the originals for the destination even after approval.
        if !local && !(approved && target_approved) {
            return Evaluation::default();
        }

        // A newer revision supersedes the old one even when it no longer
        // supports this rule or is no longer visible to this audience.
        let mut latest = BTreeMap::new();
        for record in self.corrections {
            if record.rule.scope.owner == rule.scope.owner {
                let source = &record.source;
                let revision = latest.entry(&source.id).or_insert(source.revision);
                *revision = (*revision).max(source.revision);
            }
        }

        let mut cases = BTreeMap::new();
        for record in self.corrections {
            let source = &record.source;
            if record.rule == rule
                && record.origin == Origin::Direct
                && !source.id.trim().is_empty()
                && latest.get(&source.id) == Some(&source.revision)
                && let Some(id) = (self.original_case)(target, source)
                && !id.trim().is_empty()
            {
                latest.remove(&source.id);
                let basis = cases.entry(id).or_insert(source);
                *basis = (*basis).min(source);
            }
        }
        let repeated = cases.len() >= self.repetitions.max(2);
        Evaluation {
            apply: (local && cases.contains_key(case.id)) || (repeated && approved),
            propose: repeated && !approved,
            basis: cases.into_values().collect(),
        }
    }
}

/// A transient delivery cue. Neither evaluation nor delegation takes a mood.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mood {
    Neutral,
    Cheerful,
    Subdued,
}

/// Render only when phrasing the owner's response after work is decided.
pub struct Phrasing<'a> {
    pub owner: &'a Owner,
    pub voice: &'a str,
    pub mood: Mood,
}

impl Phrasing<'_> {
    pub fn render(&self, owner: &Owner) -> Option<String> {
        if self.owner != owner {
            return None;
        }
        let tone = match self.mood {
            Mood::Neutral => "neutral",
            Mood::Cheerful => "cheerful",
            Mood::Subdued => "subdued",
        };
        Some(format!(
            "{}\nUse a {tone} tone in the wording only.",
            self.voice
        ))
    }
}

pub enum Content<'a> {
    RequiredTask(&'a str),
    OptionalTask(&'a str),
    Private(&'a str),
}

/// Classified by the core before projection, never by the worker.
pub struct Material<'a> {
    pub case: Case<'a>,
    pub source: SourceRef,
    pub content: Content<'a>,
}

/// Project only task text. The core checks the worker's current grant for
/// the exact case and revision. No owner instructions or identity are copied.
pub fn worker_input<'a>(
    case: Case<'_>,
    worker: &str,
    materials: &[Material<'a>],
    allows: impl Fn(Case<'_>, &str, &SourceRef) -> bool,
) -> Vec<&'a str> {
    if !case.valid() || worker.trim().is_empty() {
        return Vec::new();
    }
    materials
        .iter()
        .filter_map(|item| {
            let Content::RequiredTask(text) = item.content else {
                return None;
            };
            (item.case == case
                && !item.source.id.trim().is_empty()
                && allows(case, worker, &item.source))
            .then_some(text)
        })
        .collect()
}
