// SPDX-License-Identifier: AGPL-3.0-only
//! What the model sees of a finished tool's output. The host may leave parts
//! out or put a list in another order, once and before the result is recorded.
//! Nothing that a request has already carried ever changes, so a provider's
//! cache keeps its prefix, and the journal keeps every byte for `look_back`.
use super::driver::Driver;
use super::*;
use psys_outlets::Focus;
use psys_types::{ActResult, Block, Call, Cancel, Entry, Item, Stop};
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
}

/// What to show of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Shown {
    #[default]
    Whole,
    /// Leave these byte ranges out of the model's view.
    Without(Vec<Range<usize>>),
    /// The same content in another order, or the page that an ordinary read has
    /// of it. This is what the journal keeps.
    Instead(String),
}

/// Chooses it. This is advice: an error, a panic or no answer in time shows the
/// result as before. It is never asked about a failed or an unfinished call, a
/// quotation from the record, a call of a program, or in a session without the
/// tool that reads the omitted parts again.
pub trait Outline: Send + Sync {
    fn outline(&self, printed: Printed, cancel: Cancel) -> BoxFuture<'_, Shown>;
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
}

impl Question {
    /// Parts of a completed `result` to leave out. It can also reorder it.
    /// Dropping this loses nothing but the advice.
    pub(super) async fn ask(self, result: &mut ActResult) -> Vec<Range<usize>> {
        let ActResult::Completed(text) = result else {
            return Vec::new();
        };
        if text.len() < LEAST {
            return Vec::new();
        }
        let printed = Printed {
            tool: self.tool,
            args: self.args,
            text: text.as_str().into(),
            focus: self.focus,
            local: self.withdrawn.iter().any(|f| f.requires_buffering()),
        };
        let cancel = Ends(Cancel::default());
        let (outline, token) = (self.outline, cancel.0.clone());
        // In a task of its own, a panic cannot make this result unknown.
        let mut work = tokio::spawn(async move { outline.outline(printed, token).await });
        let shown = tokio::time::timeout(WAIT, &mut work).await;
        if shown.is_err() {
            work.abort();
        }
        match shown {
            Ok(Ok(Shown::Without(mut gaps))) => {
                psys_types::output::fit_gaps(text, &(0..text.len()), &mut gaps);
                gaps
            }
            Ok(Ok(Shown::Instead(other))) => {
                *text = other;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }
}

struct Ends(Cancel);
impl Drop for Ends {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Put the parts to leave out into the entry of the same result.
pub(super) fn leave_out(entry: &mut Entry, parts: &[Range<usize>]) {
    if let Entry::ToolResult {
        text,
        view,
        gaps,
        how: psys_types::How::Done,
        from,
        ..
    } = entry
        && !parts.is_empty()
        && from.is_empty()
        && psys_types::output::valid_gaps(text, &(0..text.len()), parts)
    {
        gaps.extend_from_slice(parts);
        // Both ends fit now. Otherwise the writer chooses one as usual.
        if psys_types::output::kept(&(0..text.len()), gaps) <= psys_types::output::VIEW {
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
        Ok(Some(Question {
            outline,
            focus: focus(items),
            tool,
            args,
            withdrawn: std::iter::once(self.session.withdrawal_filter())
                .chain(self.parent_filter.clone())
                .collect(),
        }))
    }
}

/// Enough to tell what the work is about.
const WORDS: usize = 2_000;
const COMMAND: usize = 300;
const COMMANDS: usize = 5;

/// What the session is doing, from its own journal.
pub(super) fn focus(items: &[Item]) -> Focus {
    let mut focus = Focus::default();
    let mut answered = false;
    for item in items.iter().rev() {
        match &item.event {
            Entry::Answer { answer, .. }
                if matches!(answer.end, Some(Stop::Done | Stop::Calls)) =>
            {
                for block in answer.blocks.iter().rev() {
                    match block {
                        Block::Call { tool, args, .. } if focus.commands.len() < COMMANDS => {
                            let call = format!("{tool} {}", args.0);
                            focus.commands.push(start(&call, COMMAND).to_owned());
                        }
                        Block::Text(text) if !answered && !text.trim().is_empty() => {
                            focus.said = start(text, WORDS).to_owned();
                            answered = true;
                        }
                        _ => {}
                    }
                }
            }
            Entry::Placed(id) => {
                let words = items.iter().rev().find_map(|item| match &item.event {
                    Entry::Words(message) if message.id == *id => Some(&message.text),
                    _ => None,
                });
                focus.task = start(words.map_or("", String::as_str), WORDS).to_owned();
                break;
            }
            _ => {}
        }
    }
    focus.commands.reverse();
    focus.intent.clone_from(&focus.said);
    focus
}

fn start(text: &str, most: usize) -> &str {
    &text[..text.floor_char_boundary(most)]
}

#[cfg(test)]
mod tests;
