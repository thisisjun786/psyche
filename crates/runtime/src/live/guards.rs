// SPDX-License-Identifier: AGPL-3.0-only
//! Short reminders about the work, added after the recorded history.
//! The instructions, tools and earlier messages never change, so a provider
//! can keep its cached prefix. The journal alone decides whether to add one.
use super::driver::Driver;
use super::*;
use command::Effect;
use psys_loop::{Event as Input, State, Why};
use psys_types::{Block, Entry, How as Outcome, Item, Kind, Seen, Stop};
use repeats::{Call, Round};
use std::collections::HashMap;

mod command;
mod repeats;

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

/// Names no tools and asks for no check. Repetitions are still noticed.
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
/// Whether the runtime itself wrote this note about the session's own work.
pub(super) fn own(name: &str) -> bool {
    matches!(name, CHECK | PIVOT | super::tasks::NOTE)
}

const FAILURES: u32 = 3;
/// Steps in a row without one call that worked before a run ends by itself.
const SPIN: usize = 50;
/// Why a program that did the same ended.
pub(super) const PROGRAM_SPINS: &str = "its last 50 steps all failed";
/// Why such a run ended, as an [`EventKind::Failure`](super::EventKind::Failure) says it.
pub const SPINS: &str =
    "The last 50 steps all failed, so the run ended. Say what to do next to go on.";
/// Leave enough turns to check, repair and answer. A reminder must never
/// turn a finished answer into a run that hit its limit.
const SPARE_TURNS: u64 = 4;

#[derive(Default)]
struct Progress<'a> {
    unchecked: bool,
    reminded: bool,
    /// The settled calls since the last note about a repetition.
    rounds: Vec<Round<'a>>,
    /// Commands in the background that check the work as it is now.
    checks: std::collections::HashSet<String>,
}

impl<'a> Progress<'a> {
    /// `guards` also follows whether the work was checked. Without them no
    /// command is read, since only the end of a run needs that.
    fn read(items: &'a [Item], run: RunId, guards: Option<&WorkGuards>) -> Self {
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
                Entry::ToolResult { id, how, text, .. } | Entry::LateTool { id, how, text, .. } => {
                    if let Some((tool, args, seq)) = calls.remove(id.as_str()) {
                        state.settled((tool, args, text), *how, guards);
                        let call = Call {
                            tool,
                            args,
                            text,
                            how: *how,
                        };
                        match state.rounds.last_mut().filter(|round| round.seq == seq) {
                            Some(round) => round.calls.push(call),
                            None => state.rounds.push(Round {
                                seq,
                                calls: vec![call],
                            }),
                        }
                    }
                }
                Entry::Note(name, _) if name == CHECK => state.reminded = true,
                Entry::Note(name, _) if name == PIVOT => state.rounds.clear(),
                // New words from the person can change what a retry means.
                Entry::Words(_) => state.rounds.clear(),
                _ => {}
            }
        }
        state
    }

    /// A check that started before this says nothing about it.
    fn changed(&mut self) {
        self.unchecked = true;
        self.checks.clear();
    }

    fn settled(
        &mut self,
        (tool, args, text): (&str, &str, &str),
        how: Outcome,
        guards: Option<&WorkGuards>,
    ) {
        let Some(guards) = guards.filter(|_| how == Outcome::Done) else {
            return;
        };
        let task = super::tasks::named(text);
        if tool == super::tasks::OUTPUT {
            if super::tasks::finished(text) && task.is_some_and(|id| self.checks.contains(id)) {
                self.unchecked = false;
                self.reminded = false;
            }
        } else if (guards.edits)(tool) {
            self.changed();
        } else if (guards.runs)(tool) {
            match effect(args) {
                Effect::Look => {}
                Effect::Change => self.changed(),
                // Only real evidence opens another cycle, so a model that
                // keeps editing without a check hears this once.
                // A command in the background has only started.
                Effect::Run if super::tasks::detached(args) => {
                    self.checks.extend(task.map(str::to_owned));
                }
                Effect::Run => {
                    self.unchecked = false;
                    self.reminded = false;
                }
            }
        }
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

/// Whether the run only fails. A call that worked and new words from the person
/// start the count again.
fn spins(items: &[Item], run: RunId) -> bool {
    let mut count = 0;
    let mut worked = false;
    for item in items.iter().rev().take_while(|item| item.run == run) {
        match &item.event {
            Entry::ToolResult { how, .. } | Entry::LateTool { how, .. } => {
                worked |= *how == Outcome::Done;
            }
            Entry::ChildSettled(end) => worked |= end.how == psys_types::ChildHow::Done,
            Entry::Words(_) => return false,
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                if worked {
                    return false;
                }
                count += 1;
                if count == SPIN {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

impl Driver {
    pub(super) fn spins(&self) -> Result<bool, Error> {
        Ok(spins(self.session.items()?, self.session.run()))
    }

    /// Joins a request that is already due. It never causes one.
    pub(super) fn pivot(&self) -> Result<Option<Entry>, Error> {
        let Some(guards) = self.app.parts.guards.as_ref() else {
            return Ok(None);
        };
        let progress = Progress::read(self.session.items()?, self.session.run(), None);
        Ok(
            repeats::find(&progress.rounds, guards, self.app.parts.classify)
                .map(|repeat| reminder(PIVOT, repeat.text())),
        )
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
        let progress = Progress::read(items, self.session.run(), Some(guards));
        Ok((progress.unchecked && !progress.reminded)
            .then(|| reminder(CHECK, CHECK_TEXT.to_owned())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_in_the_background_counts_once_it_has_finished() {
        let guards = WorkGuards {
            edits: |tool| tool == "edit",
            runs: |tool| tool == "shell",
            verify: true,
        };
        let mut progress = Progress::default();
        const TEST: &str = r#"{"command":"cargo test","background":true}"#;
        const TOUCH: &str = r#"{"command":"touch a.rs","background":true}"#;
        for (tool, args, text, unchecked) in [
            ("edit", "{}", "", true),
            ("shell", TEST, "Started task-3 in the background.", true),
            (
                "task_output",
                "{}",
                "task-3 shell `cargo test` is running for 4 s.",
                true,
            ),
            (
                "task_output",
                "{}",
                "task-3 shell `cargo test` failed after 9 s.",
                true,
            ),
            (
                "task_output",
                "{}",
                "task-3 shell `cargo test` finished after 9 s.\nok",
                false,
            ),
            // A change is no check, and an old check says nothing about it.
            ("shell", TOUCH, "Started task-5 in the background.", true),
            (
                "task_output",
                "{}",
                "task-5 shell `touch a.rs` finished after 0 s.",
                true,
            ),
            (
                "task_output",
                "{}",
                "task-3 shell `cargo test` finished after 9 s.\nok",
                true,
            ),
            ("shell", r#"{"command":"cargo test"}"#, "ok", false),
        ] {
            progress.settled((tool, args, text), Outcome::Done, Some(&guards));
            assert_eq!(progress.unchecked, unchecked, "{tool} {text}");
        }
    }
}
