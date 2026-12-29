// SPDX-License-Identifier: AGPL-3.0-only
//! Publication receipts share the session sequence with the saved answer.
//! An unmarked end from an older writer remains immediately visible.
use psyche_types::{Entry, Item, Json, RunId, Stop};
use std::collections::HashMap;

pub const PENDING: &str = "answer pending";
pub const RELEASED: &str = "answer released";
pub const DISCARDED: &str = "answer discarded";

#[derive(Clone, Copy)]
pub enum Publication {
    Pending,
    Released(u64),
    Discarded(u64),
}

impl Publication {
    pub fn read(index: usize, line: &Json) -> Option<(RunId, Self)> {
        if !line.0.contains("answer ") {
            return None;
        }
        let metadata: serde_json::Value = serde_json::from_str(&line.0).ok()?;
        let seq = index as u64 + 1;
        let decision = match metadata["note"].as_str()? {
            PENDING => Self::Pending,
            RELEASED => Self::Released(seq),
            DISCARDED => Self::Discarded(seq),
            _ => return None,
        };
        Some((RunId(metadata["run"].as_u64()?), decision))
    }

    pub fn pending(lines: &[Json], run: RunId) -> bool {
        matches!(
            lines.iter().enumerate().rev().find_map(|(i, line)| {
                let (id, decision) = Self::read(i, line)?;
                (id == run).then_some(decision)
            }),
            Some(Self::Pending)
        )
    }
}

pub(super) fn decisions(lines: &[Json]) -> HashMap<RunId, Publication> {
    lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| Publication::read(i, line))
        .collect()
}

impl Publication {
    // Keep the private writer's original response for recovery. Directory
    // readers and forks may see only a released answer or a confirmed stop.
    pub(super) fn project(self, item: &mut Item) -> bool {
        if matches!(self, Self::Released(_)) {
            return false;
        }
        match &mut item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Done) => {
                answer.blocks.clear();
                answer.native_stop = None;
            }
            Entry::Ended {
                why,
                answer: answer @ Some(_),
            } => {
                *why = "Stopped".into();
                *answer = None;
            }
            _ => return false,
        }
        true
    }
}
