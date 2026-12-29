// SPDX-License-Identifier: AGPL-3.0-only
//! Advisory scoring and host-owned obligations have independent inputs.
use super::{Error, Reduction};
use psyche_types::{Note, Seen, Shortened, SourceRef};

/// A whole visible exchange leaving the replay tail. Resolve only the listed
/// sequences in the same snapshot, never intervening private journal events.
#[derive(Debug, PartialEq, Eq)]
pub struct RetentionCandidate {
    pub first: u64,
    pub lines: Vec<u64>,
    pub tokens: u64,
}

/// A relative value for evaluation, never a grant or a change to the plan.
#[derive(Debug, PartialEq, Eq)]
pub struct RetentionScore {
    pub first: u64,
    pub value: u8,
}

/// Host-verified, already masked text and all source revisions it depends on.
pub struct Unfinished {
    pub obligation: String,
    pub evidence: String,
    pub from: Vec<SourceRef>,
}

impl Reduction {
    pub fn candidates(&self) -> &[RetentionCandidate] {
        &self.candidates
    }

    /// Map a host's bounded batch results back to this cut in journal order.
    /// Missing and out-of-range scores abstain.
    pub fn score_retention(
        &self,
        mut score: impl FnMut(&RetentionCandidate) -> Option<u8>,
    ) -> Vec<RetentionScore> {
        self.candidates
            .iter()
            .filter_map(|candidate| {
                let value = score(candidate).filter(|v| *v <= 100)?;
                Some(RetentionScore {
                    first: candidate.first,
                    value,
                })
            })
            .collect()
    }
}

/// Attach the host's set atomically after any kind of cut, before recording.
/// Supply the token room left after the tail, summary, other notes,
/// fixed costs and reserve.
/// Charge each note including framing. On failure discard the attempt.
pub fn retain_unfinished(
    summary: &mut Shortened,
    work: impl IntoIterator<Item = Unfinished>,
    mut room: u64,
    mut measure: impl FnMut(&Note) -> u64,
) -> Result<(), Error> {
    let mut notes = Vec::new();
    for task in work {
        if task.obligation.trim().is_empty()
            || task.evidence.trim().is_empty()
            || task.from.iter().any(|s| !summary.from.contains(s))
        {
            return Err(Error::InvalidHistory);
        }
        let note = Note {
            text: format!(
                "Unfinished: {}\nEvidence: {}",
                task.obligation, task.evidence
            ),
            seen: Seen::ModelOnly,
            from: task.from,
        };
        let cost = measure(&note);
        if cost == 0 {
            return Err(Error::InvalidBudget);
        }
        room = room.checked_sub(cost).ok_or(Error::InvalidBudget)?;
        notes.push(note);
    }
    summary.notes.extend(notes);
    Ok(())
}
