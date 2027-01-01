// SPDX-License-Identifier: AGPL-3.0-only
//! What the model sees of a finished tool's output. The host may leave parts
//! out or put a list in another order, once and before the result is recorded.
//! Nothing that a request has already carried ever changes, so a provider's
//! cache keeps its prefix, and the journal keeps every byte for `look_back`.
use super::driver::Driver;
use super::*;
use psys_outlets::Focus;
use psys_types::{ActResult, Block, Call, Cancel, Entry, Item, MessageId, Repeat, Stop, output};
use std::{ops::Range, time::Duration};

/// The output of one successful call.
#[derive(Clone, Debug)]
pub struct Printed {
    pub tool: String,
    pub args: String,
    pub text: Arc<str>,
    /// What the session is doing, for a scorer.
    pub focus: Focus,
    /// Something was withdrawn, and this text has not been searched for copies
    /// of it yet. Do not send it to anybody.
    pub local: bool,
    /// What the model still sees of earlier results, the oldest first. A file
    /// that changed since is not among them if this call names it.
    pub earlier: Vec<Earlier>,
}

/// An earlier result in the same conversation.
#[derive(Clone, Debug)]
pub struct Earlier {
    pub seq: u64,
    pub text: Arc<str>,
    /// The parts of it that a request carries.
    pub parts: Vec<Range<usize>>,
}

/// What to show of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    /// The same content in another order, or the page that an ordinary read has
    /// of it. This is what the journal keeps, and the ranges below are of it.
    pub instead: Option<String>,
    /// Byte ranges to leave out of the model's view.
    pub gaps: Vec<Range<usize>>,
    /// More of them, whose bytes stand in an [`Earlier`] result. They come back
    /// by themselves once the conversation no longer carries that.
    pub repeats: Vec<Repeat>,
}

impl Shown {
    /// All of it but these parts.
    #[must_use]
    pub fn without(gaps: Vec<Range<usize>>) -> Self {
        Self {
            gaps,
            ..Self::default()
        }
    }

    /// Another text in its place.
    #[must_use]
    pub fn instead(text: String) -> Self {
        Self {
            instead: Some(text),
            ..Self::default()
        }
    }
}

/// What a finished result leaves out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct LeftOut {
    gaps: Vec<Range<usize>>,
    repeats: Vec<Repeat>,
}

/// Chooses it. This is advice: an error, a panic or no answer in time shows the
/// result as before. It is never asked about a failed or an unfinished call, a
/// quotation from the record, a call of a program, or in a session without the
/// tool that reads the omitted parts again.
pub trait Outline: Send + Sync {
    fn outline(&self, printed: Printed, cancel: Cancel) -> BoxFuture<'_, Shown>;

    /// The parts of a log that say what went wrong or how it ended, the most
    /// important first. They stay when only a part of a long output is kept.
    /// This runs on the session writer, so answer from the text alone.
    fn telling(&self, _log: &str) -> Vec<Range<usize>> {
        Vec::new()
    }

    /// The same parts of a finished call, if its output may go to the scorer of
    /// `Parts::relevance` and is worth keeping beside a summary.
    fn evidence(&self, _call: (&str, &str), _failed: bool, _text: &str) -> Vec<Range<usize>> {
        Vec::new()
    }
}

/// A finished result waits no longer than this. An outline that asks a service
/// should give up earlier.
const WAIT: Duration = Duration::from_secs(6);
/// Shorter output is not worth a look.
const LEAST: usize = 400;

/// The question about one call, asked once it has ended.
pub(super) struct Question {
    outline: Arc<dyn Outline>,
    tool: String,
    args: String,
    focus: Focus,
    withdrawn: Vec<psys_session_journal::WithdrawalFilter>,
    earlier: Vec<Earlier>,
}

impl Question {
    /// Parts of a completed `result` to leave out. It can also reorder it.
    /// Dropping this loses nothing but the advice.
    pub(super) async fn ask(self, result: &mut ActResult) -> LeftOut {
        let ActResult::Completed(text) = result else {
            return LeftOut::default();
        };
        if text.len() < LEAST {
            return LeftOut::default();
        }
        let printed = Printed {
            tool: self.tool,
            args: self.args,
            text: text.as_str().into(),
            focus: self.focus,
            local: self.withdrawn.iter().any(|f| f.requires_buffering()),
            earlier: self.earlier,
        };
        let cancel = Ends(Cancel::default());
        let (outline, token) = (self.outline, cancel.0.clone());
        // In a task of its own, a panic cannot make this result unknown.
        let mut work = tokio::spawn(async move { outline.outline(printed, token).await });
        let shown = tokio::time::timeout(WAIT, &mut work).await;
        if shown.is_err() {
            work.abort();
        }
        let Ok(Ok(Shown {
            instead,
            mut gaps,
            mut repeats,
        })) = shown
        else {
            return LeftOut::default();
        };
        if let Some(other) = instead {
            *text = other;
        }
        gaps.extend(repeats.iter().map(|repeat| repeat.range.clone()));
        psys_types::output::fit_repeats(text, &(0..text.len()), &mut gaps, &mut repeats);
        LeftOut { gaps, repeats }
    }
}

struct Ends(Cancel);
impl Drop for Ends {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

const LEFT: &str = " bytes of output left out …]";
/// The longest line that stands for them.
const LEFT_LINE: usize = 48;

/// At most `limit` bytes of a log: its errors, as far as they take half of the
/// room, and its end.
pub(super) fn condense(text: &str, limit: usize, outline: Option<&dyn Outline>) -> String {
    let tail = |room: usize| text.ceil_char_boundary(text.len().saturating_sub(room));
    if text.len() <= limit {
        return text.to_owned();
    }
    let last = tail(limit / 2);
    let mut left = limit - limit / 2;
    let mut kept: Vec<Range<usize>> = Vec::new();
    for part in outline.map_or_else(Vec::new, |outline| outline.telling(text)) {
        let part = part.start..part.end.min(last);
        if part.start >= part.end || text.get(part.clone()).is_none() {
            continue;
        }
        // A line stands before each part, and one more after the last.
        let Some(room) = left.checked_sub(2 * LEFT_LINE) else {
            break;
        };
        // The start of a long message says more than nothing of it.
        let end = text.floor_char_boundary(part.end.min(part.start + room));
        if end < part.end && !kept.is_empty() {
            continue;
        }
        left -= end - part.start + LEFT_LINE;
        kept.push(part.start..end);
    }
    if kept.is_empty() {
        return text[tail(limit)..].to_owned();
    }
    // What the errors did not need goes to the end.
    kept.push(tail(limit / 2 + left.saturating_sub(LEFT_LINE))..text.len());
    output::fit_gaps(text, &(0..text.len()), &mut kept);
    let mut out = String::new();
    let mut from = 0;
    for part in kept {
        if part.start > from {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&format!("[… {}{LEFT}\n", part.start - from));
        }
        out.push_str(&text[part.clone()]);
        from = part.end;
    }
    out
}

/// Whether [`condense`] left something out before the end.
pub(super) fn condensed(text: &str) -> bool {
    text.lines()
        .any(|line| line.starts_with("[… ") && line.ends_with(LEFT))
}

/// Put the parts to leave out into the entry of the same result.
pub(super) fn leave_out(entry: &mut Entry, parts: Option<&LeftOut>) {
    if let Entry::ToolResult {
        text,
        view,
        gaps,
        repeats,
        how: psys_types::How::Done,
        from,
        ..
    } = entry
        && let Some(parts) = parts.filter(|parts| !parts.gaps.is_empty())
        && from.is_empty()
        && output::valid_gaps(text, &(0..text.len()), &parts.gaps)
    {
        gaps.extend_from_slice(&parts.gaps);
        repeats.extend_from_slice(&parts.repeats);
        // Both ends fit now, also if the repeated lines come back. Otherwise
        // the writer chooses one as usual.
        let lasting = output::lasting(gaps, repeats);
        if output::kept(&(0..text.len()), &lasting) <= output::VIEW {
            *view = 0..text.len();
        }
    }
}

impl Driver {
    pub(super) fn question(&self, act: Act) -> Result<Option<Question>, Error> {
        let Some(outline) = self.app.parts.outline.clone() else {
            return Ok(None);
        };
        let items = self.session.items()?;
        if self.app.script.is_some()
            || !psys_types::output::looks_back(delegation::settings(items)?)
        {
            return Ok(None);
        }
        let Call { tool, args, .. } = self.call(act)?.1;
        let mut focus = focus(items);
        // What the call itself asks for says more than any words around it.
        // The tool of a connected server can mean something else by it.
        let ours = !tool.contains("__")
            || matches!(items.first().map(|item| &item.event), Some(Entry::Opened(opening))
            if opening.tools.iter().any(|one| {
                one.name == tool && psys_outlets::catalog::wants(&one.schema.0)
            }));
        if let Some(about) = psys_outlets::catalog::purpose(&args).filter(|_| ours) {
            focus.intent = about;
        }
        Ok(Some(Question {
            outline,
            focus,
            earlier: earlier(items, &args),
            tool,
            args,
            withdrawn: std::iter::once(self.session.withdrawal_filter())
                .chain(self.parent_filter.clone())
                .collect(),
        }))
    }
}

/// The results that the next request still carries. An edit of a file that the
/// new call names takes away what was seen of it before, so a look at the file
/// after a change shows it as it is.
fn earlier(items: &[Item], args: &str) -> Vec<Earlier> {
    let summary = items.iter().rev().find_map(|item| match &item.event {
        Entry::Shortened(summary) => Some(summary),
        _ => None,
    });
    let display = output::Display::new(None, summary);
    let mut earlier = Vec::new();
    for item in items {
        match &item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                let changes = |block: &Block| match block {
                    Block::Call { tool, args: by, .. } if matches!(&**tool, "edit" | "write") => {
                        names(&by.0, args)
                    }
                    _ => false,
                };
                if answer.blocks.iter().any(changes) {
                    earlier.clear();
                }
            }
            Entry::ToolResult { text, .. } | Entry::LateTool { text, .. }
                if text.len() >= LEAST =>
            {
                let parts = display.standing(item);
                if !parts.is_empty() {
                    earlier.push(Earlier {
                        seq: item.seq,
                        text: text.as_str().into(),
                        parts,
                    });
                }
            }
            _ => {}
        }
    }
    earlier
}

/// Whether the file that `edit` changes stands in the arguments of a call. An
/// edit that names none may have changed any.
fn names(edit: &str, args: &str) -> bool {
    let path = |args: &str| {
        let args = serde_json::from_str::<serde_json::Value>(args).ok()?;
        Some(args["path"].as_str()?.to_owned())
    };
    let Some(changed) = path(edit) else {
        return true;
    };
    let name = changed.rsplit('/').next().unwrap_or(&changed);
    args.contains(name)
}

/// Enough to tell what the work is about.
const WORDS: usize = 2_000;
const COMMAND: usize = 300;
const COMMANDS: usize = 5;

/// Between the goal a session started with and a later request.
const LATEST: &str = "\n\nThe latest request: ";

/// What the session is doing, from its own journal. Its goal is the first
/// request, because the latest one is often no more than "yes, do it". The end
/// of the model's last words says what it does next.
pub(super) fn focus(items: &[Item]) -> Focus {
    let mut focus = Focus::default();
    let mut latest = None;
    for item in items.iter().rev() {
        match &item.event {
            Entry::Answer { answer, .. }
                if matches!(answer.end, Some(Stop::Done | Stop::Calls)) =>
            {
                for block in answer.blocks.iter().rev() {
                    match block {
                        Block::Call { tool, args, .. }
                            if latest.is_none() && focus.commands.len() < COMMANDS =>
                        {
                            let call = format!("{tool} {}", args.0);
                            focus.commands.push(start(&call, COMMAND).to_owned());
                        }
                        Block::Text(text) if focus.said.is_empty() && !text.trim().is_empty() => {
                            focus.said = end(text.trim_end(), WORDS).to_owned();
                        }
                        _ => {}
                    }
                }
            }
            Entry::Placed(id) if latest.is_none() => latest = Some(*id),
            _ => {}
        }
        if latest.is_some() && !focus.said.is_empty() {
            break;
        }
    }
    focus.commands.reverse();
    focus.task = task(items, latest);
    focus.intent.clone_from(&focus.said);
    focus
}

/// The first request of the session, and the latest one if that is another.
fn task(items: &[Item], latest: Option<MessageId>) -> String {
    let text = |id: MessageId| {
        items.iter().find_map(|item| match &item.event {
            Entry::Words(message) if message.id == id => Some(message.text.trim()),
            _ => None,
        })
    };
    // Nothing is left of a request that was withdrawn.
    let real = |words: &&str| !words.is_empty() && *words != psys_session_journal::WITHDRAWN;
    let first = items.iter().find_map(|item| match &item.event {
        Entry::Placed(id) => text(*id).filter(real),
        _ => None,
    });
    let latest = latest.and_then(text).filter(real);
    match (first, latest) {
        (Some(first), Some(latest)) if first != latest => {
            format!("{}{LATEST}{}", start(first, WORDS), start(latest, WORDS))
        }
        (first, latest) => start(first.or(latest).unwrap_or_default(), WORDS).to_owned(),
    }
}

fn start(text: &str, most: usize) -> &str {
    &text[..text.floor_char_boundary(most)]
}

/// The last `most` bytes, where a plan usually stands.
fn end(text: &str, most: usize) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(most))..]
}

#[cfg(test)]
mod tests;
