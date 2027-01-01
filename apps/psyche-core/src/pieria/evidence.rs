// SPDX-License-Identifier: AGPL-3.0-only
//! Which offered notes follow each of the person's messages, and in what order:
//! corrections, then open commitments, then everything the engines selected.
//! Plug names decide the class. No engine is imported and no note is parsed.
use crate::windows::Windows;
use psys_behavior::{Assembler, Evidence, Priority, contacts, habits};
use psys_outlets::outlets::{HeardIn, NeedsCompaction, SelectNotes};
use psys_runtime::estimate_tokens;
use psys_types::{Block, Note, Request, SessionKey, SourceRef};

pub(crate) struct Selection {
    pub key: SessionKey,
    /// Total context tokens. Without them every current note is kept.
    pub windows: Windows,
}

fn class(plug: &str) -> u8 {
    match plug {
        habits::NOTE | habits::TONE => 0,
        contacts::NOTE => 1,
        _ => 2,
    }
}

/// `rank` is the place in the order the collectors offered.
fn priority(plug: &str, note: &Note, rank: usize) -> Priority {
    match plug {
        // The plug offers current corrections only and says them again beside
        // each message. A new one there replaces the same words further up.
        habits::NOTE | habits::TONE => Priority::Correction {
            subject: note.text.clone(),
            version: u64::from(rank < usize::MAX),
        },
        // A changed folder is announced once. Dropping it would lose it.
        contacts::NOTE | "folder" => Priority::Obligation,
        _ => Priority::Optional {
            relevance: u32::MAX - u32::try_from(rank).unwrap_or(u32::MAX),
            source_priority: 0,
        },
    }
}

impl SelectNotes for Selection {
    /// Only this person hears the session, and collectors read their records
    /// alone. The runtime rechecks every source for withdrawal before sending.
    fn allows(&self, input: &HeardIn, _: &SourceRef) -> bool {
        input.owner == self.key.owner && input.session == self.key.name
    }

    fn select(
        &self,
        input: &HeardIn,
        mut request: Request,
        retained: &[(String, Note)],
        candidates: &[(String, Note)],
    ) -> Result<Vec<usize>, NeedsCompaction> {
        let window = self.windows.of(&request.model).unwrap_or(u64::MAX);
        // The runtime lowers the reply limit of a small window the same way.
        let half = u32::try_from(window / 2).unwrap_or(u32::MAX);
        request.max_output = request.max_output.min(half);
        // A turn that does not fit has its earlier messages shortened before it
        // is sent. Only what survives that cut competes with the new notes.
        let mut whole = request.clone();
        if let Some(last) = whole.messages.last_mut() {
            let texts = candidates.iter().map(|(_, note)| note.text.clone());
            last.blocks.extend(texts.map(Block::Text));
        }
        if estimate_tokens(&whole) > window - u64::from(request.max_output) {
            let last = request.messages.len().saturating_sub(1);
            request.messages.drain(..last);
        }
        let classify = |plug: &str, note: &Note| {
            let rank = candidates.iter().position(|(p, n)| p == plug && n == note);
            Evidence {
                priority: priority(plug, note, rank.unwrap_or(usize::MAX)),
                ranges: vec![],
                collected: true,
            }
        };
        let allows = |input: &HeardIn, source: &SourceRef| self.allows(input, source);
        let fitting = Assembler {
            window,
            input_tokens: &estimate_tokens,
            allows: &allows,
            classify: &|_, plug, note| Some(classify(plug, note)),
        };
        let mut chosen = fitting
            .select(input, request.clone(), retained, candidates)
            .or_else(|NeedsCompaction| {
                // Even alone the required notes are too long. They stand anyway,
                // and the length limit of the model decides.
                let required = Assembler {
                    window: u64::MAX,
                    classify: &|_, plug, note| {
                        Some(classify(plug, note))
                            .filter(|e| !matches!(e.priority, Priority::Optional { .. }))
                    },
                    ..fitting
                };
                required.select(input, request, retained, candidates)
            })?;
        // Keep the collectors' order within a class. A later correction has the
        // last word there.
        chosen.sort_by_key(|&i| (class(&candidates[i].0), i));
        Ok(chosen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_types::{Affinity, ConversationItem, Instructions, Lane, Owner, Role, Seen};

    fn key() -> SessionKey {
        SessionKey {
            owner: Owner::new("desk", "sam", "ada").unwrap(),
            name: "talk".into(),
        }
    }

    fn request(history: usize) -> Request {
        let message = |role, text: String| ConversationItem {
            role,
            blocks: vec![Block::Text(text)],
        };
        Request {
            model: "test".into(),
            thinking: None,
            effort: String::new(),
            lane: Lane("chat".into()),
            affinity: Affinity::Session(key()),
            max_output: 1_000,
            instructions: Instructions::default(),
            tools: vec![],
            shape: None,
            messages: vec![
                message(Role::User, "x".repeat(history)),
                message(Role::User, "What next?".into()),
            ],
        }
    }

    fn note(plug: &str, text: &str, from: &str) -> (String, Note) {
        let source = SourceRef {
            id: from.into(),
            revision: 1,
        };
        let note = Note {
            text: text.into(),
            from: vec![source],
            seen: Seen::ModelOnly,
        };
        (plug.into(), note)
    }

    fn offers() -> Vec<(String, Note)> {
        vec![
            note("moirai.heard", &"m".repeat(400), "memory"),
            note("moirai.heard", &"n".repeat(400), "memory"),
            note("folder", "Guide changed", "folder"),
            note("pieria.commitments", "Report at noon", "record:9"),
            note("pieria.corrections", "Use dots", "record:2"),
            note("pieria.tone", "Speak plainly", "record:1"),
            note("cradle.heard", &"c".repeat(400), "world"),
        ]
    }

    fn select(window: Option<u64>, history: usize, retained: &[(String, Note)]) -> Vec<usize> {
        let input = HeardIn {
            owner: key().owner,
            session: key().name,
            words: "What next?".into(),
        };
        let mut windows = Windows::default();
        windows.setting = window;
        Selection {
            key: key(),
            windows,
        }
        .select(&input, request(history), retained, &offers())
        .unwrap()
    }

    #[test]
    fn corrections_come_first_then_commitments_then_the_offered_order() {
        assert_eq!(select(None, 9, &[]), [4, 5, 3, 0, 1, 2, 6]);
    }

    #[test]
    fn a_small_window_drops_the_last_notes_and_never_a_required_one() {
        // Room for two of the three long notes beside the required ones.
        assert_eq!(select(Some(640), 9, &[]), [4, 5, 3, 0, 1, 2]);
        assert_eq!(select(Some(8), 9, &[]), [4, 5, 3, 2]);
    }

    #[test]
    fn a_history_about_to_be_shortened_costs_no_memory() {
        assert_eq!(select(Some(4_000), 100_000, &[]), [4, 5, 3, 0, 1, 2, 6]);
    }

    #[test]
    fn another_memory_from_a_shown_source_is_still_offered() {
        let shown = [note("moirai.heard", "Another fact", "memory")];
        assert_eq!(select(None, 9, &shown), [4, 5, 3, 0, 1, 2, 6]);
    }
}
