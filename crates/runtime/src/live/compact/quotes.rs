// SPDX-License-Identifier: AGPL-3.0-only
//! Earlier turns that stay beside a summary, word for word. While the summary
//! is written, the host's scorer says which of them the work still needs. The
//! summary never fails for lack of scores: it then stands as it always did.
//!
//! Every quotation names the lines it comes from, so a withdrawal takes it out
//! of the conversation with them (decision 0001).
use super::*;
use crate::live::outline::Outline;
use psys_outlets::{Relevance, RelevanceRequest, relevance::scored};
use psys_types::{Cancel, ChildHow, How, Note, RunId, Seen};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
    time::Duration,
};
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
const PROBE: &str = "The turn or result that states a rule, a decision, a failure or unfinished work that still holds is: `";
/// How much the meaning counts, and how much the age.
const MEANING: f32 = 0.82;
const RECENCY: f32 = 0.18;

/// The part of both limits that results of tools and children may take. What
/// the person and the model said is worth more, and logs are long.
const RESULTS: usize = 4;
/// Passages of one result.
const EACH: usize = 3;

/// Whose words a passage repeats.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Speaker {
    Person,
    /// One of several people in a chat, by name and ID.
    Named(String),
    Model,
    /// By its name.
    Tool(String),
    Child,
}

impl Speaker {
    fn reports(&self) -> bool {
        matches!(self, Self::Tool(_) | Self::Child)
    }
}

/// One passage of the conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Turn {
    /// The item, the visible block in it and the bytes in that.
    seq: u64,
    block: usize,
    range: Range<usize>,
    speaker: Speaker,
    text: String,
    /// Everything that went into it.
    from: Vec<SourceRef>,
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
        outline: Option<&dyn Outline>,
    ) -> Vec<Note> {
        let still: HashMap<_, _> = turns(items, cut, source, outline)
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
        let mut results = left / RESULTS;
        let mut kept: Vec<_> = ranked
            .into_iter()
            .filter_map(|(_, turn)| {
                let note = quotation(&turn);
                let size = note.text.chars().count();
                if turn.speaker.reports() {
                    results = results.checked_sub(size)?;
                }
                left = left.checked_sub(size)?;
                Some(((turn.seq, turn.block, turn.range.start), note))
            })
            .collect();
        kept.sort_by_key(|(place, _)| *place);
        kept.into_iter().map(|(_, note)| note).collect()
    }
}

fn quotation(turn: &Turn) -> Note {
    let who = match &turn.speaker {
        Speaker::Person => "The person wrote",
        Speaker::Named(name) => &format!("{name} wrote"),
        Speaker::Model => "You wrote",
        Speaker::Tool(name) => &format!("The {name} tool printed"),
        Speaker::Child => "A child session reported",
    };
    Note {
        text: format!("{who} earlier, word for word:\n{}", turn.text),
        from: turn.from.clone(),
        seen: Seen::ModelOnly,
    }
}

/// What the person and the model wrote up to `cut`, what tools said about a
/// failure or a test, and what children reported, the oldest first. Withdrawn
/// words are already gone from `items`.
fn turns(
    items: &[Item],
    cut: u64,
    source: &dyn Fn(&Item, usize) -> SourceRef,
    outline: Option<&dyn Outline>,
) -> Vec<Turn> {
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
    let mut calls: HashMap<(RunId, &str), (&str, &str)> = HashMap::new();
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
                    let named = message.speaker.as_ref();
                    let who = named.map_or(Speaker::Person, |by| Speaker::Named(by.label()));
                    passages((item.seq, 0), &who, &message.text, &[from], &mut turns);
                }
            }
            Entry::Note(_, note) => read.extend(note.from.iter().cloned()),
            Entry::ToolResult {
                id,
                text,
                how,
                from,
                ..
            }
            | Entry::LateTool {
                id,
                text,
                how,
                from,
                ..
            } => {
                read.extend(from.iter().cloned());
                let failed = *how == How::Failed;
                // A quotation of the record is no news.
                if let Some(&(tool, args)) = calls.get(&(item.run, &**id))
                    && let Some(outline) = outline
                    && from.is_empty()
                    && (failed || *how == How::Done)
                {
                    let mut parts = outline.evidence((tool, args), failed, text);
                    parts.truncate(EACH);
                    parts.sort_by_key(|part| part.start);
                    let from = sources(source(item, 0), &read);
                    if !from.iter().any(|source| gone.contains(source)) {
                        for part in parts {
                            report(
                                (item.seq, part),
                                Speaker::Tool(tool.into()),
                                text,
                                &from,
                                &mut turns,
                            );
                        }
                    }
                }
            }
            Entry::ChildSettled(end) if end.how == ChildHow::Done => {
                let from = sources(source(item, 0), &read);
                if !from.iter().any(|source| gone.contains(source)) {
                    let mut parts = Vec::new();
                    passages(
                        (item.seq, 0),
                        &Speaker::Child,
                        &end.result,
                        &from,
                        &mut parts,
                    );
                    // A report starts with its conclusion and ends with what is open.
                    if parts.len() > EACH {
                        parts.drain(EACH - 1..parts.len() - 1);
                    }
                    turns.extend(parts);
                }
            }
            Entry::Answer { answer, .. }
                if matches!(answer.end, Some(Stop::Done | Stop::Calls)) =>
            {
                answered |= answer.end == Some(Stop::Done);
                calls.extend(answer.blocks.iter().filter_map(|block| match block {
                    Block::Call { id, tool, args, .. } => {
                        Some(((item.run, &**id), (&**tool, &*args.0)))
                    }
                    _ => None,
                }));
                // Count as a withdrawal does, which never sees hidden thinking.
                let mut answer = answer.clone();
                psys_session_journal::visible(&mut answer);
                for (block, part) in answer.blocks.iter().enumerate() {
                    let Block::Text(text) = part else { continue };
                    let from = sources(source(item, block), &read);
                    if !from.iter().any(|source| gone.contains(source)) {
                        passages((item.seq, block), &Speaker::Model, text, &from, &mut turns);
                    }
                }
            }
            _ => {}
        }
    }
    // A failure that came again counts once, where it was last.
    let mut known = HashSet::new();
    let mut at = turns.len();
    while at > 0 {
        at -= 1;
        let turn: &Turn = &turns[at];
        if turn.speaker.reports() && !known.insert(turn.text.clone()) {
            turns.remove(at);
        }
    }
    turns
}

/// A line and everything that its turn had read before.
fn sources(own: SourceRef, read: &BTreeSet<SourceRef>) -> Vec<SourceRef> {
    std::iter::once(own).chain(read.iter().cloned()).collect()
}

/// The start of one part of a result, in whole lines if they fit.
fn report(
    (seq, part): (u64, Range<usize>),
    speaker: Speaker,
    text: &str,
    from: &[SourceRef],
    turns: &mut Vec<Turn>,
) {
    let Some(words) = text.get(part.clone()) else {
        return;
    };
    let mut first = Vec::new();
    passages((seq, 0), &speaker, words, from, &mut first);
    if let Some(mut turn) = first.into_iter().next() {
        turn.range = part.start + turn.range.start..part.start + turn.range.end;
        turns.push(turn);
    }
}

/// Whole lines of one text, as many as fit together.
fn passages(
    (seq, block): (u64, usize),
    speaker: &Speaker,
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
                speaker: speaker.clone(),
                text: part.trim_end().to_owned(),
                range,
                from: from.to_vec(),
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

/// Keep the newest turns that one request can carry. Results get their share of
/// it and never push out what was said.
fn newest(turns: &mut Vec<Turn>) {
    let (mut said, mut reported) = (MOST - MOST / RESULTS, MOST / RESULTS);
    let mut fits: Vec<bool> = (turns.iter().rev())
        .map(|turn| {
            let left = if turn.speaker.reports() {
                &mut reported
            } else {
                &mut said
            };
            let fits = turn.text.len() <= *left;
            // Everything older than one that does not fit goes as well.
            *left = if fits { *left - turn.text.len() } else { 0 };
            fits
        })
        .collect();
    turns.retain(|_| fits.pop().unwrap_or_default());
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
        let mut turns = turns(
            &items,
            through,
            &|item, part| self.session.line_source(item, part),
            self.app.parts.outline.as_deref(),
        );
        newest(&mut turns);
        self.quotes = (!turns.is_empty()).then(|| Quotes::start(scorer, turns, &items, through));
        Ok(())
    }
}

#[cfg(test)]
mod tests;
