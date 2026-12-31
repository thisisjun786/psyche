// SPDX-License-Identifier: AGPL-3.0-only
//! Advisory scoring and host-owned obligations have independent inputs.
use super::{Error, Reduction};
use psys_types::{Note, Seen, Shortened, SourceRef};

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
    /// Whether a finished answer goes on for this work. Leave it false for
    /// work of an earlier message, which only stays beside a summary.
    pub hold: bool,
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

const TASK_CHARS: usize = 600;

fn unfinished(task: Unfinished) -> Note {
    Note {
        text: format!(
            "Unfinished: {}\nEvidence: {}",
            task.obligation, task.evidence
        ),
        seen: Seen::ModelOnly,
        from: task.from,
    }
}

/// Whole characters, with a mark where text is missing.
pub(crate) fn clip(text: &str, chars: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_owned(),
    }
}

/// Attach as much open work as fits in `room` tokens and `chars` characters,
/// in the host's order, and count the rest. Unlike `retain_unfinished` this
/// always succeeds: a long list must not end the conversation it describes.
pub(crate) fn keep_unfinished(
    summary: &mut Shortened,
    work: Vec<Unfinished>,
    mut room: u64,
    mut chars: usize,
) {
    let mut left_out = 0;
    for mut task in work {
        task.obligation = clip(&task.obligation, TASK_CHARS);
        task.evidence = clip(&task.evidence, TASK_CHARS);
        if task.evidence.is_empty() {
            task.evidence = "none recorded".into();
        }
        let note = unfinished(task);
        if summary.notes.contains(&note) {
            continue;
        }
        let tokens = (note.text.len() as u64).div_ceil(4) + 8;
        let size = note.text.chars().count();
        if left_out > 0 || tokens > room || size > chars {
            left_out += 1;
            continue;
        }
        room -= tokens;
        chars -= size;
        summary.notes.push(note);
    }
    if left_out > 0 {
        summary.notes.push(Note {
            text: format!("{left_out} more unfinished items did not fit here."),
            seen: Seen::ModelOnly,
            from: vec![],
        });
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
        let note = unfinished(task);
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
