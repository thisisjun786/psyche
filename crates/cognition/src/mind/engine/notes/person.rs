// SPDX-License-Identifier: AGPL-3.0-only
//! The peer card of the person, as the first note of a conversation.
use super::*;
use crate::mind::engine::{kind, peer::Audience};
use serde_json::json;

/// The most that the card takes of an opening.
pub(super) const CHARS: usize = 1_500;
/// Says what the lines are. Nobody confirmed them.
const ABOUT: &str = "Likely from what the person said more than once. What they say now wins.";

impl Engine {
    /// Whether there can be a card. Most conversations have none, and then the
    /// other memories get its room.
    pub(super) async fn may_card(&self, owner: &Owner) -> bool {
        if self.dreamer.as_ref().is_none_or(|p| p.owner != *owner) {
            return false;
        }
        let Ok(ledger) = self.ledger(owner).await else {
            return false;
        };
        let found = ledger.rows.iter().any(|r| r.proposal.kind == kind::PEER);
        self.remember(owner, ledger);
        found
    }

    /// Whole entries, latest first, as far as `chars` goes.
    pub(super) async fn card(
        &self,
        owner: &Owner,
        cx: &Cx,
        chars: usize,
    ) -> Result<Option<Note>, PlugError> {
        let cards = self
            .peer_cards(owner, Audience::Answer, moment(cx.now))
            .await
            .map_err(|e| PlugError(e.0))?;
        let mut entries = cards.map_or_else(Vec::new, |cards| cards.person.entries);
        // What happened in an imagined world is no quality of the person.
        entries.retain(|(_, entry)| !entry.evidence.iter().any(|support| support.fiction));
        entries.sort_by_key(|(seq, entry)| std::cmp::Reverse((entry.learned_at, *seq)));
        let mut left = chars.saturating_sub(json!({"person":[],"about":ABOUT}).to_string().len());
        let (mut lines, mut from) = (Vec::new(), Vec::new());
        for (seq, entry) in entries {
            let line = json!({"kind":entry.kind,"text":entry.text,"confidence":entry.confidence});
            let Some(rest) = left.checked_sub(line.to_string().chars().count() + 1) else {
                continue;
            };
            left = rest;
            lines.push(line);
            from.push(record(seq));
            from.extend(entry.sources().iter().map(SourceRef::from));
        }
        from.sort();
        from.dedup();
        Ok((!lines.is_empty()).then(|| Note {
            text: json!({"person":lines,"about":ABOUT}).to_string(),
            from,
            seen: Seen::ModelOnly,
        }))
    }
}
