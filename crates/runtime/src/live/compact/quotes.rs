// SPDX-License-Identifier: AGPL-3.0-only
//! Earlier turns that stay beside a summary, word for word. While the summary
//! is written, the host's scorer says which of them the work still needs. The
//! summary never fails for lack of scores: it then stands as it always did.
//!
//! Every quotation names the lines it comes from, so a withdrawal takes it out
//! of the conversation with them (decision 0001).
use super::*;
use psys_outlets::{Relevance, RelevanceRequest, relevance::scored};
use psys_types::{Cancel, Note, Seen};
use std::{collections::HashMap, ops::Range, sync::Arc, time::Duration};
use tokio::{task::JoinHandle, time::Instant};

/// Text that is scored at once, the newest first.
const MOST: usize = 256 * 1024;
/// The longest quotation. A longer turn is offered in parts.
const PART: usize = 1_200;
/// Shorter words say little without their neighbours.
const LEAST: usize = 24;
/// From the start of the call. The summary usually takes longer.
const WAIT: Duration = Duration::from_secs(5);
/// All quotations together. In the measured conversations half of this held
/// every turn that still mattered, and each later request carries them again.
const ROOM: usize = 8_000;
/// It names what a summary tends to blur. The service puts each turn behind it.
const PROBE: &str =
    "The turn that states a rule, a decision or unfinished work that still holds is: `";
/// How much the meaning counts, and how much the age.
const MEANING: f32 = 0.82;
const RECENCY: f32 = 0.18;

/// One passage of the conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Turn {
    /// The item, the visible block in it and the bytes in that.
    seq: u64,
    block: usize,
    range: Range<usize>,
    role: Role,
    text: String,
    /// Everything that went into it.
    from: Vec<SourceRef>,
    /// Who wrote it, in a chat of several people.
    speaker: Option<String>,
}

/// Scores on their way.
pub(in crate::live) struct Quotes {
    through: u64,
    until: Instant,
    cancel: Cancel,
    turns: Vec<Turn>,
    task: JoinHandle<Option<Vec<f32>>>,
}

impl Drop for Quotes {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.task.abort();
    }
}

impl Quotes {
    fn start(scorer: Arc<dyn Relevance>, turns: Vec<Turn>, items: &[Item], through: u64) -> Self {
        let cancel = Cancel::default();
        let request = RelevanceRequest {
            focus: crate::live::outline::focus(items),
            source: "earlier conversation".into(),
            items: turns.iter().map(|turn| turn.text.clone()).collect(),
            probe: PROBE.into(),
        };
        let token = cancel.clone();
        let task = tokio::spawn(async move {
            let scores = scorer.score(&request, &token).await?;
            scored(scores, request.items.len())
        });
        Self {
            through,
            until: Instant::now() + WAIT,
            cancel,
            turns,
            task,
        }
    }

    /// The scored passages. `None` without an answer in time.
    pub(super) async fn scores(mut self) -> Option<Scored> {
        let scores = tokio::time::timeout_at(self.until, &mut self.task).await;
        let scores = scores.ok()?.ok()??;
        Some(Scored(
            std::mem::take(&mut self.turns)
                .into_iter()
                .zip(scores)
                .collect(),
        ))
    }
}

#[cfg_attr(test, derive(Clone))]
pub(super) struct Scored(Vec<(Turn, f32)>);

impl Scored {
    /// The best passages up to `cut` that fit in `chars`, in their own order.
    /// `items` are read again, because a withdrawal can have come meanwhile.
    pub(super) fn notes(
        self,
        items: &[Item],
        cut: u64,
        chars: usize,
        source: &dyn Fn(&Item, usize) -> SourceRef,
    ) -> Vec<Note> {
        let still: HashMap<_, _> = turns(items, cut, source)
            .into_iter()
            .map(|turn| ((turn.seq, turn.block, turn.range.start), turn))
            .collect();
        let last = self.0.len().saturating_sub(1).max(1) as f32;
        let mut ranked: Vec<_> = (self.0.into_iter().enumerate())
            .map(|(age, (turn, score))| {
                // A short rule takes less room than a long report of equal worth.
                let length = (turn.text.chars().count() as f32 + 1.0).powf(0.1);
                let worth = MEANING * score + RECENCY * age as f32 / last;
                (worth / length, turn)
            })
            .filter(|(_, turn)| still.get(&(turn.seq, turn.block, turn.range.start)) == Some(turn))
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut left = chars.min(ROOM);
        let mut kept: Vec<_> = ranked
            .into_iter()
            .filter_map(|(_, turn)| {
                let note = quotation(&turn);
                left = left.checked_sub(note.text.chars().count())?;
                Some(((turn.seq, turn.block, turn.range.start), note))
            })
            .collect();
        kept.sort_by_key(|(place, _)| *place);
        kept.into_iter().map(|(_, note)| note).collect()
    }
}

fn quotation(turn: &Turn) -> Note {
    let who = match (turn.role, &turn.speaker) {
        (Role::User, Some(name)) => format!("{name} wrote earlier, word for word:"),
        (Role::User, None) => "The person wrote earlier, word for word:".into(),
        (Role::Assistant, _) => "You wrote earlier, word for word:".to_owned(),
    };
    Note {
        text: format!("{who}\n{}", turn.text),
        from: turn.from.clone(),
        seen: Seen::ModelOnly,
    }
}

/// What the person and the model wrote up to `cut`, the oldest first. Withdrawn
/// words are already gone from `items`.
fn turns(items: &[Item], cut: u64, source: &dyn Fn(&Item, usize) -> SourceRef) -> Vec<Turn> {
    let words: HashMap<_, _> = items
        .iter()
        .filter_map(|item| match &item.event {
            Entry::Words(message) => Some((message.id, (item, message))),
            _ => None,
        })
        .collect();
    let gone: BTreeSet<&SourceRef> = items
        .iter()
        .filter_map(|item| match &item.event {
            Entry::Withdrawn { source } => Some(source),
            _ => None,
        })
        .collect();
    let mut turns = Vec::new();
    // An answer can repeat what its turn has shown the model.
    let mut read: BTreeSet<SourceRef> = BTreeSet::new();
    let mut answered = false;
    for item in items.iter().take_while(|item| item.seq <= cut) {
        match &item.event {
            Entry::Placed(id) => {
                let Some((item, message)) = words.get(id) else {
                    continue;
                };
                if std::mem::take(&mut answered) {
                    read.clear();
                }
                let from = source(item, 0);
                read.insert(from.clone());
                if !gone.contains(&from) {
                    let first = turns.len();
                    passages(
                        (item.seq, 0),
                        Role::User,
                        &message.text,
                        &[from],
                        &mut turns,
                    );
                    for turn in &mut turns[first..] {
                        turn.speaker = message.speaker.as_ref().map(|by| by.label());
                    }
                }
            }
            Entry::Note(_, note) => read.extend(note.from.iter().cloned()),
            Entry::ToolResult { from, .. } | Entry::LateTool { from, .. } => {
                read.extend(from.iter().cloned());
            }
            Entry::Answer { answer, .. }
                if matches!(answer.end, Some(Stop::Done | Stop::Calls)) =>
            {
                answered |= answer.end == Some(Stop::Done);
                // Count as a withdrawal does, which never sees hidden thinking.
                let mut answer = answer.clone();
                psys_session_journal::visible(&mut answer);
                for (block, part) in answer.blocks.iter().enumerate() {
                    let Block::Text(text) = part else { continue };
                    let mut from = vec![source(item, block)];
                    from.extend(read.iter().cloned());
                    if !from.iter().any(|source| gone.contains(source)) {
                        passages((item.seq, block), Role::Assistant, text, &from, &mut turns);
                    }
                }
            }
            _ => {}
        }
    }
    turns
}

/// Whole lines of one text, as many as fit together.
fn passages(
    (seq, block): (u64, usize),
    role: Role,
    text: &str,
    from: &[SourceRef],
    turns: &mut Vec<Turn>,
) {
    let mut add = |range: Range<usize>| {
        let part = &text[range.clone()];
        if part.trim().len() >= LEAST {
            turns.push(Turn {
                seq,
                block,
                role,
                text: part.trim_end().to_owned(),
                range,
                from: from.to_vec(),
                speaker: None,
            });
        }
    };
    let mut start = 0;
    let mut end = 0;
    for line in text.split_inclusive('\n') {
        if end > start && end - start + line.len() > PART {
            add(start..end);
            start = end;
        }
        end += line.len();
        while end - start > PART {
            let at = text.floor_char_boundary(start + PART);
            add(start..at);
            start = at;
        }
    }
    add(start..end);
}

impl Driver {
    /// Ask about the turns that this cut is about to replace, beside the call
    /// that summarizes them.
    pub(in crate::live) fn quote(&mut self, through: u64) -> Result<(), Error> {
        let Some(scorer) = self.app.parts.relevance.clone() else {
            return Ok(());
        };
        // An answer can put withdrawn words in its own. The host's scorer must
        // not get those, also not as the focus.
        if self.session.withdrawal_filter().requires_buffering() {
            return Ok(());
        }
        // A child gets no notes, see `shorten_with`. A retry has its scores.
        if self.app.child || self.quotes.as_ref().is_some_and(|q| q.through == through) {
            return Ok(());
        }
        let mut items = self.session.items()?.to_vec();
        history::Withdrawals::project(&self.session, &mut items);
        let mut turns = turns(&items, through, &|item, part| {
            self.session.line_source(item, part)
        });
        let mut size = 0;
        let fit = |turn: &&Turn| {
            size += turn.text.len();
            size <= MOST
        };
        let newest = turns.iter().rev().take_while(fit).count();
        turns.drain(..turns.len() - newest);
        self.quotes = (!turns.is_empty()).then(|| Quotes::start(scorer, turns, &items, through));
        Ok(())
    }
}

#[cfg(test)]
mod tests;
