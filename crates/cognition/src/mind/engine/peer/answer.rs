// SPDX-License-Identifier: MIT
use super::*;
use serde_json::json;

const MAX_BYTES: usize = 8192;
const PER_CARD: usize = 4;
const FADE_MS: i64 = 30 * 86_400_000;

/// Tentative interpretations for one answer. Re-read and compare before
/// dispatch, and guard the call with all the sources of the selected entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerCards {
    pub input: String,
    pub sources: Vec<SourceRef>,
}

fn mentions(question: &str, topic: &str) -> bool {
    let topic = topic.trim().to_lowercase();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    topic.chars().any(char::is_alphanumeric)
        && question.match_indices(&topic).any(|(start, _)| {
            !question[..start].ends_with(word) && !question[start + topic.len()..].starts_with(word)
        })
}

fn strength(entry: &PeerEntry, as_of: Moment, feelings: bool) -> i64 {
    match entry.kind {
        Facet::Trait => 100,
        _ if !feelings => 0,
        _ => {
            let age = as_of.0.saturating_sub(entry.learned_at.0);
            100 - 100 * age.min(FADE_MS) / FADE_MS
        }
    }
}

impl Engine {
    /// Select whole topics for the answer audience only. Strength is a
    /// percentage, independent of confidence. With explicit opt-in, tastes,
    /// feelings and relationships fade linearly over 30 days from learning.
    pub async fn answer_cards(
        &self,
        owner: &Owner,
        question: &str,
        as_of: Moment,
        feelings: bool,
    ) -> Result<Option<AnswerCards>, WorkerError> {
        let Some(cards) = self.peer_cards(owner, Audience::Answer, as_of).await? else {
            return Ok(None);
        };
        let question = question.to_lowercase();
        let empty = |card: &PeerCard| {
            json!({
                "observer": card.observer, "target": card.target, "entries": []
            })
        };
        let mut input = json!({
            "as_of": cards.as_of,
            "sessions": cards.sessions,
            "observer": empty(&cards.observer),
            "person": empty(&cards.person),
        });
        // Count escaped JSON bytes, including array separators. Never truncate
        // an interpretation or include dependencies for an omitted entry.
        let mut remaining = MAX_BYTES.saturating_sub(input.to_string().len());
        let mut sources = Vec::new();
        for (key, card) in [("observer", cards.observer), ("person", cards.person)] {
            let mut entries = Vec::new();
            for (revision, entry) in card.entries {
                let strength = strength(&entry, as_of, feelings);
                if strength == 0 || !mentions(&question, &entry.topic) {
                    continue;
                }
                let item = json!({
                    "revision": revision, "kind": entry.kind, "topic": entry.topic,
                    "text": entry.text, "confidence": entry.confidence,
                    "learned_at": entry.learned_at, "strength": strength,
                });
                let cost = item.to_string().len() + usize::from(!entries.is_empty());
                if cost > remaining {
                    continue;
                }
                remaining -= cost;
                entries.push(item);
                sources.push(record(revision));
                sources.extend(entry.sources().iter().map(SourceRef::from));
                if entries.len() == PER_CARD {
                    break;
                }
            }
            input[key]["entries"] = entries.into();
        }
        sources.sort();
        sources.dedup();
        Ok((!sources.is_empty()).then(|| AnswerCards {
            input: input.to_string(),
            sources,
        }))
    }
}
