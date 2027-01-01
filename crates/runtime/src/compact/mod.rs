// SPDX-License-Identifier: AGPL-3.0-only
//! Plan a reduction over indivisible journal groups. Only the host writes the journal.
#![forbid(unsafe_code)]

pub mod fold;
pub(crate) const HANDOFF: &str = "Write only a concise handoff for the next turn. Merge prior handoffs. Preserve the goal, constraints, decisions, exact identifiers, changed files, verified results, unresolved questions, uncertain actions and next steps. Do not execute tools or continue the task.";
mod journal;
pub use journal::{PREPARED, Reduction, plan};
mod retention;
pub(crate) use journal::outstanding;
pub mod compare;
mod excerpts;
pub(crate) use excerpts::keep_excerpts;
pub use excerpts::{Excerpts, ExcerptsIn};
pub use retention::{RetentionCandidate, RetentionScore, Unfinished, retain_unfinished};
pub(crate) use retention::{clip, keep_unfinished};
mod overflow;
pub use overflow::{Accepted, Recovery, recover};
pub(crate) use overflow::{notice, views};
mod replay;
pub use replay::{fork, retained};
mod sources;
pub use sources::{Inputs, refresh};

/// A message or a whole tool exchange, including every parallel result.
/// `id` is the first original item. Costs include any opaque reasoning.
#[derive(Debug, Clone)]
pub struct Group<Id> {
    pub id: Id,
    pub tokens: u64,
    pub protect: Option<Protect>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Protect {
    /// No tool result yet. Finish recording the batch before asking a model.
    OpenCall,
    /// These calls have interim results and still await their true messages.
    Pending(Vec<String>),
    Question,
    UnknownOutcome,
}

#[derive(Debug, Clone, Copy)]
pub struct Budget {
    pub window: u64,
    pub reserve: u64,
    pub recent: u64,
}

impl Budget {
    #[must_use]
    pub const fn new(window: u64) -> Self {
        Self {
            window,
            reserve: 16_384,
            recent: 20_000,
        }
    }
}

/// `used` includes the fixed prefix, prior summary and notes.
#[derive(Debug, Clone, Copy)]
pub enum Trigger<'a> {
    Automatic {
        used: u64,
    },
    Manual {
        focus: &'a str,
    },
    /// The host restores this from the current logical request's journal.
    TooLong {
        already_reduced: bool,
        previous: &'a str,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    InvalidBudget,
    InvalidHistory,
    NoProgress,
    StillTooLong,
    EmptySummary,
    IncompleteBatch,
    RebuildRequired,
}

/// Never send an extra user message between a tool call and its results.
#[derive(Debug, PartialEq, Eq)]
pub enum Summary {
    Append(String),
    Local(String),
}

/// Copy the IDs into the host's shortening record alongside its summary and notes.
#[derive(Debug, PartialEq, Eq)]
pub struct Plan<Id> {
    pub first_kept: Id,
    pub anchors: Vec<Id>,
    pub summary: Summary,
    /// Token target per retained oversized exchange. Only tool output may shrink.
    pub short_views: Vec<(Id, u64)>,
    pending: String,
}

impl<Id> Plan<Id> {
    /// Only a completed, text-only model response can satisfy an append request.
    /// A local recovery never consumes output from another request.
    pub fn finish(self, completed: Option<String>) -> Result<(Id, Vec<Id>, String), Error> {
        let mut text = match (self.summary, completed) {
            (Summary::Local(text), None) | (Summary::Append(_), Some(text))
                if !text.trim().is_empty() =>
            {
                text
            }
            _ => return Err(Error::EmptySummary),
        };
        text.push_str(&self.pending);
        Ok((self.first_kept, self.anchors, text))
    }
}

/// Plan against the current visible groups, excluding the previous summary.
/// Automatic cuts leave headroom between the trigger and retained budgets.
/// The newest group always survives, even when it alone exceeds the target.
pub fn plan_groups<Id: Copy + Ord>(
    groups: &[Group<Id>],
    budget: Budget,
    trigger: Trigger<'_>,
) -> Result<Option<Plan<Id>>, Error> {
    let limit = budget.window.saturating_sub(budget.reserve);
    if limit == 0 || budget.recent == 0 {
        return Err(Error::InvalidBudget);
    }
    let (focus, overflow) = match trigger {
        Trigger::Automatic { used } if used <= limit => return Ok(None),
        Trigger::Automatic { .. } => ("", false),
        Trigger::Manual { focus } => (focus, false),
        Trigger::TooLong {
            already_reduced: true,
            ..
        } => return Err(Error::StillTooLong),
        Trigger::TooLong {
            already_reduced: false,
            ..
        } => ("", true),
    };
    replay::ordered(groups)?;
    let (latest, earlier) = groups.split_last().ok_or(Error::NoProgress)?;
    let mut remaining = budget.recent.min(limit / 2).saturating_sub(latest.tokens);
    let mut first_kept = latest.id;
    let mut anchors = Vec::new();
    let mut dropped = 0usize;
    let mut in_tail = true;
    let pending = pending_calls(groups)?;
    for group in earlier.iter().rev() {
        // Do not let an old anchor pull the entire intervening history back in.
        in_tail &= group.tokens <= remaining;
        if in_tail {
            remaining -= group.tokens;
            first_kept = group.id;
        } else if group.protect.is_some() {
            anchors.push(group.id);
        } else {
            dropped += 1;
        }
    }
    if dropped == 0 && !matches!(trigger, Trigger::Automatic { .. }) {
        // Even a short history can overflow due to its fixed prefix.
        first_kept = latest.id;
        anchors.clear();
        for group in earlier {
            if group.protect.is_some() {
                anchors.push(group.id);
            } else {
                dropped += 1;
            }
        }
    } else {
        anchors.reverse();
    }
    let held: Vec<_> = groups
        .iter()
        .filter(|g| g.protect.is_some() || g.id >= first_kept)
        .collect();
    let total = held.iter().fold(0u64, |n, g| n.saturating_add(g.tokens));
    let mut short_views = Vec::new();
    if total > limit.saturating_mul(2) / 3 {
        let cap = (budget.recent.min(limit / 3) / held.len() as u64).max(1);
        for group in held {
            if group.tokens > cap {
                short_views.push((group.id, cap));
            }
        }
    }
    if dropped == 0 && short_views.is_empty() {
        return Err(if overflow {
            Error::StillTooLong
        } else {
            Error::NoProgress
        });
    }
    let summary = if let Trigger::TooLong { previous, .. } = trigger {
        Summary::Local(format!(
            "{previous}\n{dropped} earlier exchanges are left out here. Do not repeat actions with unknown outcomes."
        ))
    } else {
        Summary::Append(format!("{HANDOFF}\nAdditional focus: {focus}{pending}"))
    };
    Ok(Some(Plan {
        first_kept,
        anchors,
        summary,
        short_views,
        pending,
    }))
}

fn pending_calls<Id>(groups: &[Group<Id>]) -> Result<String, Error> {
    let mut pending = String::new();
    for group in groups {
        match &group.protect {
            Some(Protect::OpenCall) => return Err(Error::IncompleteBatch),
            Some(Protect::Pending(ids)) => {
                if ids.is_empty() || ids.iter().any(|id| id.trim().is_empty()) {
                    return Err(Error::InvalidHistory);
                }
                for id in ids {
                    pending.push_str("\nAwaiting a later result for call ");
                    pending.push_str(&format!("{id:?}"));
                }
            }
            Some(Protect::Question | Protect::UnknownOutcome) | None => {}
        }
    }
    Ok(pending)
}

#[cfg(test)]
mod tests;
