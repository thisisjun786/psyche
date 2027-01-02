// SPDX-License-Identifier: AGPL-3.0-only
//! Use the provider's input total up to the last accepted request. Only
//! estimate unmetered additions and the distribution across indivisible groups.
use psys_outlets::media;
use psys_types::*;
use std::collections::HashMap;

fn tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(4)
}

fn files(files: &[FileRef]) -> u64 {
    files.iter().map(|file| media::estimate(file) + 4).sum()
}

fn blocks(blocks: &[Block]) -> u64 {
    blocks
        .iter()
        .map(|b| {
            4 + match b {
                Block::Text(text) => tokens(text),
                Block::Result { id, text, .. } => tokens(id) + tokens(text),
                Block::Call { id, tool, args, .. } => tokens(id) + tokens(tool) + tokens(&args.0),
                Block::Media { file, .. } => media::estimate(file),
                Block::Opaque { raw, .. } => tokens(&raw.0),
            }
        })
        .sum()
}

pub(super) fn message(m: &ConversationItem) -> u64 {
    blocks(&m.blocks) + 4
}

/// Estimate a whole prompt from its text, for one no provider has metered.
pub fn estimate(request: &Request) -> u64 {
    tokens(&request.instructions.fixed)
        + tokens(&request.instructions.session)
        + request
            .tools
            .iter()
            .map(|t| tokens(&t.name) + tokens(&t.about) + tokens(&t.schema.0) + 8)
            .sum::<u64>()
        + request.messages.iter().map(message).sum::<u64>()
        + request.shape.as_ref().map_or(0, |s| tokens(&s.schema.0))
}

pub(super) struct Costs<'a> {
    words: HashMap<MessageId, u64>,
    display: output::Display<'a>,
}

impl<'a> Costs<'a> {
    pub(super) fn originals(items: &'a [Item]) -> Self {
        let mut costs = Self::new(items);
        costs.display = output::Display::new(None, None);
        costs
    }

    /// What each line costs once a cut may have taken what it repeats.
    pub(super) fn apart(items: &'a [Item]) -> Self {
        let mut costs = Self::new(items);
        costs.display = costs.display.over(&[]);
        costs
    }

    pub(super) fn new(items: &'a [Item]) -> Self {
        let words = items
            .iter()
            .filter_map(|i| match &i.event {
                Entry::Words(m) => Some((m.id, tokens(&m.shown()) + files(&m.files) + 8)),
                _ => None,
            })
            .collect();
        let opening = match items.first().map(|i| &i.event) {
            Some(Entry::Opened(opening)) => Some(&**opening),
            _ => None,
        };
        let summary = items.iter().rev().find_map(|i| match &i.event {
            Entry::Shortened(s) => Some(s),
            _ => None,
        });
        Self {
            words,
            display: output::Display::new(opening, summary).over(items),
        }
    }

    pub(super) fn item(&self, i: &Item) -> u64 {
        match &i.event {
            Entry::Placed(id) => self.words.get(id).copied().unwrap_or_default(),
            Entry::Note(_, n) => tokens(&n.text) + 8,
            Entry::Answer { answer, .. }
                if matches!(answer.end, Some(Stop::Calls | Stop::Done)) =>
            {
                blocks(&answer.blocks) + 4
            }
            Entry::Pending { .. } => tokens(PENDING_RESULT) + 8,
            Entry::ToolResult {
                text, files: of, ..
            }
            | Entry::LateTool {
                text, files: of, ..
            } => {
                let shown = self.display.result(i);
                shown.map_or(tokens(text), |shown| tokens(&shown)) + files(of) + 8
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
                // One beside the conversation did not measure it.
                Entry::Used(r)
                    if !r.beside()
                        && let Some(input) = psys_outlets::usage::total(r)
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
        estimate(request).max(prior)
    }
}
