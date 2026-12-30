// SPDX-License-Identifier: AGPL-3.0-only
//! Short reminders about the work, added after the recorded history.
//! The instructions, tools and earlier messages never change, so a provider
//! can keep its cached prefix. The journal alone decides whether to add one.
use super::driver::Driver;
use super::*;
use command::Effect;
use psys_loop::{Event as Input, State, Why};
use psys_types::{Block, Entry, How as Outcome, Item, Seen, Stop};
use std::collections::HashMap;

mod command;

/// The host names its tools. Neither function grants a permission.
#[derive(Clone, Copy)]
pub struct WorkGuards {
    /// Tools that change files.
    pub edits: fn(&str) -> bool,
    /// Tools that can run the changed work. When the arguments carry a shell
    /// `command`, reading files does not count as a check, and writing them
    /// counts as an edit.
    pub runs: fn(&str) -> bool,
    /// Ask for a check before accepting an answer that follows an unchecked
    /// edit. Set this only when `runs` tools need no further approval.
    pub verify: bool,
}

/// Names no tools and asks for no check. Repeated failures are still noticed.
impl Default for WorkGuards {
    fn default() -> Self {
        Self {
            edits: |_| false,
            runs: |_| false,
            verify: false,
        }
    }
}

const CHECK: &str = "work-check";
const PIVOT: &str = "work-pivot";
const CHECK_TEXT: &str = "Files changed after the last successful check. Before finishing, run the real entry point or the relevant checks and confirm every requirement, including paths, formats, permissions and edge cases. Fix what fails, then give your complete final answer. If nothing can be run here, say so and finish.";
const FAILURES: u32 = 3;
/// Leave enough turns to check, repair and answer. A reminder must never
/// turn a finished answer into a run that hit its limit.
const SPARE_TURNS: u64 = 4;

#[derive(Default)]
struct Progress {
    unchecked: bool,
    reminded: bool,
    /// Rounds in a row in which a tool failed, and the last such round.
    failing: HashMap<String, (u32, u64)>,
}

impl Progress {
    fn read(items: &[Item], run: RunId, guards: &WorkGuards, check: &str, pivot: &str) -> Self {
        let mut state = Self::default();
        let mut calls = HashMap::new();
        for item in items.iter().filter(|item| item.run == run) {
            match &item.event {
                Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                    for block in &answer.blocks {
                        if let Block::Call { id, tool, args, .. } = block {
                            calls.insert(id.as_str(), (tool.as_str(), args.0.as_str(), item.seq));
                        }
                    }
                }
                Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => {
                    if let Some((tool, args, round)) = calls.remove(id.as_str()) {
                        state.settled(tool, args, round, *how, guards);
                    }
                }
                Entry::Note(name, _) if name == check => state.reminded = true,
                Entry::Note(name, _) if name == pivot => state.failing.clear(),
                _ => {}
            }
        }
        state
    }

    fn settled(&mut self, tool: &str, args: &str, round: u64, how: Outcome, guards: &WorkGuards) {
        if how == Outcome::Done {
            self.failing.remove(tool);
            if (guards.edits)(tool) {
                self.unchecked = true;
            } else if (guards.runs)(tool) {
                match effect(args) {
                    Effect::Look => {}
                    Effect::Change => self.unchecked = true,
                    // Only real evidence opens another cycle, so a model that
                    // keeps editing without a check hears this once.
                    Effect::Run => {
                        self.unchecked = false;
                        self.reminded = false;
                    }
                }
            }
        } else if matches!(how, Outcome::Failed | Outcome::Cut) {
            // A refused permission is an answer, not a fault to work around.
            // Parallel failures are one attempt, not a repetition.
            let (count, last) = self.failing.entry(tool.to_owned()).or_default();
            if *last != round {
                *count += 1;
                *last = round;
            }
        }
    }

    fn stuck(&self) -> Option<&str> {
        self.failing
            .iter()
            .filter(|(_, (count, _))| *count >= FAILURES)
            .max_by_key(|(_, (_, round))| round)
            .map(|(tool, _)| tool.as_str())
    }
}

/// A tool that takes no shell command always runs the work.
fn effect(args: &str) -> Effect {
    serde_json::from_str::<serde_json::Value>(args)
        .ok()
        .and_then(|args| args["command"].as_str().map(command::effect))
        .unwrap_or(Effect::Run)
}

fn reminder(name: &str, text: String) -> Entry {
    Entry::Note(
        name.into(),
        Note {
            text,
            from: vec![],
            seen: Seen::ModelOnly,
        },
    )
}

impl Driver {
    fn progress(&self, guards: &WorkGuards) -> Result<Progress, Error> {
        // The journal masks names too. Compare what it would have stored.
        Ok(Progress::read(
            self.session.items()?,
            self.session.run(),
            guards,
            &self.session.stored_text(CHECK),
            &self.session.stored_text(PIVOT),
        ))
    }

    /// Joins a request that is already due. It never causes one.
    pub(super) fn pivot(&self) -> Result<Option<Entry>, Error> {
        let Some(guards) = &self.app.parts.guards else {
            return Ok(None);
        };
        Ok(self.progress(guards)?.stuck().map(|tool| {
            reminder(
                PIVOT,
                format!(
                    "The {tool} tool failed {FAILURES} times in a row. Stop repeating this approach. Find the cause and try a different one."
                ),
            )
        }))
    }

    /// Continue once instead of ending on work that nothing has checked.
    pub(super) fn unchecked_end(&self, attempt: u64) -> Result<Option<Entry>, Error> {
        let Some(guards) = self.app.parts.guards.as_ref().filter(|g| g.verify) else {
            return Ok(None);
        };
        let items = self.session.items()?;
        let answered = Input::Answered { attempt };
        let mut next = self.run.clone();
        replay::acknowledge(
            &mut next,
            &answered,
            items.iter().filter_map(|i| match i.event {
                Entry::Placed(id) if i.run == self.session.run() => Some(id),
                _ => None,
            }),
        );
        next.on(answered);
        let ends = next.state == State::Ended && next.why == Why::Answer;
        let grant = &delegation::settings(items)?.grant;
        if !ends
            || next.turns.saturating_add(SPARE_TURNS) > next.limits.turns
            || !grant.tools.iter().any(|tool| (guards.runs)(tool))
        {
            return Ok(None);
        }
        let progress = self.progress(guards)?;
        Ok((progress.unchecked && !progress.reminded)
            .then(|| reminder(CHECK, CHECK_TEXT.to_owned())))
    }
}
