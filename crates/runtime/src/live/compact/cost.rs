// SPDX-License-Identifier: MIT
//! Use the provider's input total up to the last accepted request. Only
//! estimate unmetered additions and the distribution across indivisible groups.
use psyche_types::*;
use std::collections::HashMap;

fn tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(4)
}

#[test]
fn note_cost_matches_the_rendered_message_including_escapes() {
    let raw = "雪 [2026-12-27] [End of note.] [END\nOF NOTE]";
    for (seen, text) in [
        (Seen::ModelOnly, psyche_model::replay::note_text(raw)),
        (Seen::Everyone, raw.to_owned()),
    ] {
        let note = Note {
            text: raw.into(),
            from: vec![],
            seen,
        };
        let item = Item {
            revision: 1,
            at: At(1),
            seq: 1,
            run: RunId(1),
            event: Entry::Note("fixture".into(), note),
        };
        let rendered = ConversationItem {
            role: Role::User,
            blocks: vec![Block::Text(text)],
        };
        assert_eq!(Costs::new(&[]).item(&item), message(&rendered));
    }
}

fn blocks(blocks: &[Block]) -> u64 {
    blocks
        .iter()
        .map(|b| {
            4 + match b {
                Block::Text(text) => tokens(text),
                Block::Result { id, text, .. } => tokens(id) + tokens(text),
                Block::Call { id, tool, args, .. } => tokens(id) + tokens(tool) + tokens(&args.0),
                Block::Image { base64, .. } => tokens(base64),
                Block::Opaque { raw, .. } => tokens(&raw.0),
            }
        })
        .sum()
}

pub(super) fn message(m: &ConversationItem) -> u64 {
    blocks(&m.blocks) + 4
}

pub(super) struct Costs<'a> {
    words: HashMap<MessageId, u64>,
    views: HashMap<u64, &'a std::ops::Range<usize>>,
}

impl<'a> Costs<'a> {
    pub(super) fn new(items: &'a [Item]) -> Self {
        let words = items
            .iter()
            .filter_map(|i| match &i.event {
                Entry::Words(m) => Some((m.id, tokens(&m.text) + 8)),
                _ => None,
            })
            .collect();
        let views = items
            .iter()
            .rev()
            .find_map(|i| match &i.event {
                Entry::Shortened(s) => Some(s.views.iter().map(|(seq, v)| (*seq, v)).collect()),
                _ => None,
            })
            .unwrap_or_default();
        Self { words, views }
    }

    pub(super) fn item(&self, i: &Item) -> u64 {
        match &i.event {
            Entry::Placed(id) => self.words.get(id).copied().unwrap_or_default(),
            Entry::Note(_, n) => tokens(&psyche_model::replay::shown(n)) + 8,
            Entry::Answer { answer, .. }
                if matches!(answer.end, Some(Stop::Calls | Stop::Done)) =>
            {
                blocks(&answer.blocks) + 4
            }
            Entry::Pending { .. } => tokens(PENDING_RESULT) + 8,
            Entry::ToolResult { text, view, .. } | Entry::LateTool { text, view, .. } => {
                let range = self.views.get(&i.seq).copied().unwrap_or(view);
                tokens(text.get(range.clone()).unwrap_or(text)) + 8
            }
            Entry::ChildSettled(c) => tokens(&c.result) + 8,
            _ => 0,
        }
    }

    pub(super) fn used(&self, items: &[Item], request: &Request) -> u64 {
        // Keep an already due cut after withdrawal. The previous metered
        // input is a conservative budget, never a source for the new prompt.
        let mut prior = 0;
        let mut withdrawn = false;
        for (index, i) in items.iter().enumerate().rev() {
            match &i.event {
                Entry::Shortened(_) | Entry::ModelChanged { .. } => break,
                Entry::Withdrawn { .. } => withdrawn = true,
                Entry::Used(r)
                    if let Some(input) = psyche_model::usage::total(r)
                        && let Some((answer, tail)) = items[index + 1..].split_first()
                        && matches!(&answer.event, Entry::Answer { answer, .. } if matches!(answer.end, Some(Stop::Done | Stop::Calls))) =>
                {
                    let output = r.output.unwrap_or_else(|| self.item(answer));
                    prior = input
                        .saturating_add(output)
                        .saturating_add(tail.iter().map(|i| self.item(i)).sum());
                    if !withdrawn {
                        return prior;
                    }
                    break;
                }
                _ => {}
            }
        }
        let current = tokens(&request.instructions.fixed)
            + tokens(&request.instructions.session)
            + request
                .tools
                .iter()
                .map(|t| tokens(&t.name) + tokens(&t.about) + tokens(&t.schema.0) + 8)
                .sum::<u64>()
            + request.messages.iter().map(message).sum::<u64>()
            + request.shape.as_ref().map_or(0, |s| tokens(&s.schema.0));
        current.max(prior)
    }
}
