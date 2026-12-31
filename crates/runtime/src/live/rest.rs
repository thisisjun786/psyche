// SPDX-License-Identifier: AGPL-3.0-only
//! Whether a finished answer may end the run while the host still lists open
//! work, and why a run with open work came to rest. The person goes first: an
//! answer that asks, waits or follows a refusal always ends the run. Holding
//! an answer only adds a reminder. It never blocks a call or ends anything.
use super::driver::Driver;
use super::*;
use crate::advice::Unfinished;
use psys_loop::{Event as Input, Mark, State, Why};
use psys_types::{Entry, How as Outcome, Item, Seen, Stop};

/// How often one run may continue past a finished answer.
const HOLDS: u32 = 2;
/// Leave enough turns to do the work and answer, so that a reminder never
/// turns a finished answer into a run that hit its limit.
const SPARE_TURNS: u64 = 4;
/// Rounds of nothing but failures after which another push would not help.
const FAILURES: u32 = 3;
const LISTED: usize = 5;
const ITEM_CHARS: usize = 240;

const OPEN: &str = "work-open";
const HOLD: &str = "work-hold";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rest {
    /// The answer asks the person something.
    Question,
    /// The answer waits for the person without asking.
    Waiting,
    /// A call waits for permission.
    Approval,
    /// The person or a policy said no, or the provider declined to answer.
    Refusal,
    /// The person stopped the run.
    Interrupted,
    RepeatedFailure,
    /// Nothing succeeded since the last reminder.
    NoProgress,
    /// Every reminder was used, or too few turns remain for another.
    Limit,
    /// The model or the runtime could not go on.
    Failed,
}

impl Rest {
    fn name(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Waiting => "waiting",
            Self::Approval => "approval",
            Self::Refusal => "refusal",
            Self::Interrupted => "interrupted",
            Self::RepeatedFailure => "repeated-failure",
            Self::NoProgress => "no-progress",
            Self::Limit => "limit",
            Self::Failed => "failed",
        }
    }
}

/// What the journal says about the run since the person last spoke.
#[derive(Debug, Default)]
struct Facts {
    holds: u32,
    progressed: bool,
    refused: bool,
    /// Rounds in a row without any success.
    failing: u32,
    /// The current round already counts as failing.
    failed: bool,
    denied: bool,
}

impl Facts {
    fn read(items: &[Item], run: RunId) -> Self {
        let mut facts = Self::default();
        for item in items.iter().filter(|item| item.run == run) {
            match &item.event {
                Entry::Placed(_) => {
                    facts = Self {
                        holds: facts.holds,
                        progressed: facts.progressed,
                        ..Self::default()
                    }
                }
                Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                    facts.failed = false;
                    facts.denied = false;
                }
                Entry::ToolResult { how, .. } | Entry::LateTool { how, .. } => facts.settled(*how),
                Entry::ChildSettled(end) => facts.settled(events::child_outcome(end.how)),
                Entry::QuestionClosed { yes: false, .. } => facts.refused = true,
                Entry::Note(name, _) if name == HOLD => {
                    facts.holds += 1;
                    facts.progressed = false;
                }
                _ => {}
            }
        }
        facts
    }

    fn settled(&mut self, how: Outcome) {
        match how {
            Outcome::Done => {
                self.progressed = true;
                self.failing = 0;
            }
            // Parallel failures are one attempt.
            Outcome::Failed | Outcome::Cut if !self.failed => {
                self.failed = true;
                self.failing += 1;
            }
            Outcome::Blocked => self.denied = true,
            _ => {}
        }
    }

    /// Why this answer has to stand, if it does.
    fn rest(&self, text: &str) -> Option<Rest> {
        if self.refused || self.denied {
            Some(Rest::Refusal)
        } else if asks(text) {
            Some(Rest::Question)
        } else if waits(text) {
            Some(Rest::Waiting)
        } else if self.failing >= FAILURES {
            Some(Rest::RepeatedFailure)
        } else if self.holds >= HOLDS {
            Some(Rest::Limit)
        } else if self.holds > 0 && !self.progressed {
            Some(Rest::NoProgress)
        } else {
            None
        }
    }
}

/// The prose of an answer. A question mark in code asks nobody.
fn prose(text: &str) -> impl Iterator<Item = &str> {
    let mut code = false;
    text.lines().filter(move |line| {
        let fence = line.trim_start().starts_with("```");
        code ^= fence;
        !code && !fence
    })
}

/// A question anywhere counts, since choices often follow it. Missing a
/// reminder costs little, while talking over the person does not.
fn asks(text: &str) -> bool {
    prose(text).any(|line| {
        line.char_indices()
            .filter(|(_, c)| matches!(c, '?' | '？'))
            .any(|(at, mark)| {
                line[at + mark.len_utf8()..]
                    .chars()
                    .find(|c| !"?？!！*_\"')]”’」』》".contains(*c))
                    .is_none_or(char::is_whitespace)
            })
    })
}

/// Requests to the person that carry no question mark, at the end of an answer.
fn waits(text: &str) -> bool {
    const WORDS: &[&str] = &[
        "let me know",
        "tell me",
        "please confirm",
        "please provide",
        "please share",
        "please choose",
        "waiting for you",
        "wait for you",
        "need your",
        "need you to",
        "up to you",
        "알려 주",
        "알려주",
        "말씀해 주",
        "말씀해주",
        "정해 주",
        "정해주",
        "골라 주",
        "골라주",
        "확인해 주",
        "확인해주",
        "확인 부탁",
        "기다리겠",
        "기다릴게",
    ];
    let lines: Vec<_> = prose(text).filter(|line| !line.trim().is_empty()).collect();
    lines.iter().rev().take(3).any(|line| {
        let line = line.to_lowercase();
        WORDS.iter().any(|words| line.contains(words))
    })
}

fn note(name: &str, text: String, from: Vec<psys_types::SourceRef>) -> Entry {
    let seen = Seen::ModelOnly;
    Entry::Note(name.into(), Note { text, from, seen })
}

/// Each item keeps its own sources, so a withdrawal removes only that item.
/// The instruction has none and goes last, so the request never lacks input.
fn reminder(work: Vec<Unfinished>) -> Vec<Entry> {
    let more = work.len().saturating_sub(LISTED);
    let mut notes: Vec<_> = work
        .into_iter()
        .take(LISTED)
        .map(|task| {
            let obligation = crate::compact::clip(&task.obligation, ITEM_CHARS);
            note(OPEN, format!("Still open: {obligation}"), task.from)
        })
        .collect();
    let more = match more {
        0 => String::new(),
        n => format!(" {n} more are not listed here."),
    };
    notes.push(note(
        HOLD,
        format!(
            "The work listed as still open is not finished.{more} Go on with it, then give your complete final answer. If you need the person or cannot go on, say so and finish."
        ),
        vec![],
    ));
    notes
}

impl Driver {
    /// The host's open work without withdrawn or empty entries, and the token
    /// room it left for it. A child answers to its parent and has none.
    pub(super) fn open_work(&self) -> Result<(u64, Vec<Unfinished>), Error> {
        let Some(outstanding) = self
            .app
            .parts
            .unfinished
            .as_ref()
            .filter(|_| !self.app.child)
        else {
            return Ok((0, vec![]));
        };
        let (room, mut work) = outstanding(self.advice_context()?);
        let gone = crate::host::history::known(self.session.items()?);
        work.retain(|task| {
            !task.obligation.trim().is_empty() && !task.from.iter().any(|s| gone.contains(s))
        });
        Ok((room, work))
    }

    /// The part of the open work that this run is answering for.
    fn held_work(&self) -> Result<Vec<Unfinished>, Error> {
        let (_, mut work) = self.open_work()?;
        work.retain(|task| task.hold);
        Ok(work)
    }

    /// Continue instead of ending on open work, at most `HOLDS` times in a
    /// run. Empty when the answer stands.
    pub(super) async fn hold_open_work(
        &mut self,
        attempt: u64,
        text: &str,
    ) -> Result<Vec<Entry>, Error> {
        let work = self.held_work()?;
        if work.is_empty() {
            return Ok(vec![]);
        }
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
        // New words or a pending question already decide what comes next.
        if next.state != State::Ended || next.why != Why::Answer {
            return Ok(vec![]);
        }
        let spent = next.turns.saturating_add(SPARE_TURNS) > next.limits.turns;
        let rest = Facts::read(items, self.session.run())
            .rest(text)
            .or(spent.then_some(Rest::Limit));
        match rest {
            Some(rest) => {
                self.rested(rest).await?;
                Ok(vec![])
            }
            None => {
                self.rest = None;
                Ok(reminder(work))
            }
        }
    }

    /// Record why the run rests although work is open. The line stays in the
    /// journal and never reaches a model.
    async fn rested(&mut self, rest: Rest) -> Result<(), Error> {
        if self.rest.replace(rest) != Some(rest) {
            self.session.note(&format!("rest {}", rest.name())).await?;
        }
        Ok(())
    }

    /// Every way to rest other than a finished answer.
    pub(super) async fn note_rest(&mut self) -> Result<(), Error> {
        let rest = match (self.run.state, self.run.why) {
            (State::Parked, _) if self.run.acts.iter().any(|(_, m)| *m == Mark::Waiting) => {
                Rest::Approval
            }
            (State::Ended, Why::Stopped | Why::StillRunning) => Rest::Interrupted,
            (State::Ended, Why::Limit) => Rest::Limit,
            (State::Ended, Why::Answer) => return Ok(()),
            (State::Ended, _) => {
                let run = self.session.run();
                let refused = self
                    .session
                    .items()?
                    .iter()
                    .rev()
                    .find_map(|i| match &i.event {
                        Entry::Answer { answer, .. } if i.run == run => {
                            Some(answer.end == Some(Stop::Refused))
                        }
                        _ => None,
                    });
                match refused {
                    Some(true) => Rest::Refusal,
                    _ => Rest::Failed,
                }
            }
            _ => {
                self.rest = None;
                return Ok(());
            }
        };
        if self.rest == Some(rest) || self.held_work()?.is_empty() {
            return Ok(());
        }
        self.rested(rest).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_words_to_the_person_ask_or_wait() {
        for text in [
            "Which one should I keep?",
            "Should I go on?\n\n1. Yes\n2. No",
            "**어느 쪽이 좋으세요?**",
            "どちらにしますか？",
        ] {
            assert!(asks(text), "{text}");
        }
        for text in [
            "Done.",
            "```rust\nlet x = a ? b : c; // why?\n```\nBuilt.",
            "See https://example.com/?q=1 for the log.",
            "The `?` operator and `Option<T?>` are gone.",
        ] {
            assert!(!asks(text) && !waits(text), "{text}");
        }
        assert!(waits("Two files differ.\n\nPlease confirm the second one."));
        assert!(waits("키가 없습니다. 값을 알려 주세요."));
    }

    #[test]
    fn the_person_comes_before_every_reminder() {
        let fresh = Facts::default();
        assert_eq!(fresh.rest("All done."), None);
        assert_eq!(fresh.rest("Which file?"), Some(Rest::Question));
        assert_eq!(fresh.rest("Please confirm."), Some(Rest::Waiting));
        let refused = Facts {
            refused: true,
            ..Default::default()
        };
        assert_eq!(refused.rest("All done."), Some(Rest::Refusal));
        let mut stuck = Facts::default();
        for _ in 0..FAILURES {
            stuck.failed = false;
            stuck.settled(Outcome::Failed);
            stuck.settled(Outcome::Failed);
        }
        assert_eq!(stuck.rest("All done."), Some(Rest::RepeatedFailure));
        stuck.settled(Outcome::Done);
        assert_eq!(stuck.rest("All done."), None);
        let held = |holds, progressed| Facts {
            holds,
            progressed,
            ..Default::default()
        };
        assert_eq!(held(1, true).rest("All done."), None);
        assert_eq!(held(1, false).rest("All done."), Some(Rest::NoProgress));
        assert_eq!(held(HOLDS, true).rest("All done."), Some(Rest::Limit));
    }

    #[test]
    fn a_reminder_stays_short_and_keeps_each_source() {
        let task = |n: usize| Unfinished {
            obligation: format!("{n} {}", "긴 일 ".repeat(200)),
            evidence: String::new(),
            hold: true,
            from: vec![psys_types::SourceRef {
                id: format!("record:{n}"),
                revision: 1,
            }],
        };
        let notes = reminder((0..9).map(task).collect());
        assert_eq!(notes.len(), LISTED + 1);
        let mut total = 0;
        for (n, entry) in notes.iter().enumerate() {
            let Entry::Note(name, note) = entry else {
                panic!("expected notes only");
            };
            total += note.text.chars().count();
            if n < LISTED {
                assert_eq!((name.as_str(), note.from.len()), (OPEN, 1));
            } else {
                assert!(name == HOLD && note.from.is_empty());
                assert!(note.text.contains("4 more"));
            }
        }
        assert!(total < 1_700, "{total}");
    }
}
