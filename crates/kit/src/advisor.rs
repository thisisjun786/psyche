// SPDX-License-Identifier: AGPL-3.0-only
//! Lines for the person about a turn that deserves a second look. They come
//! from rules on this computer and ask no model. A line never holds back a
//! call, changes an answer, stops a turn or stands for a permission.
use psys_runtime::advice::{self, Context, RetentionCandidate, RetentionScore, Warning, Why};
use psys_session_journal::Sessions;
use psys_types::{Block, Call, Entry, How, Item, RunId, SessionKey, Stop};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Mutex, PoisonError},
};

/// Called on the writer of the session, so it must return at once.
pub type Tell = dyn Fn(RunId, &str) + Send + Sync;

/// The value of an exchange that a summary should not lose.
const KEEP: u8 = 90;
/// How often a call has to fail unchanged before it is worth a word.
const REPEATS: usize = 2;

/// For `Parts::advisor` of one conversation. Its children are not spoken of.
pub struct Advisor {
    sessions: Sessions,
    key: SessionKey,
    tell: Box<Tell>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The latest proposal and how often it came in a row. The journal is read
    /// only once that could mean something.
    latest: Option<(RunId, String, String, usize)>,
    /// Calls without a certain outcome, as of this journal position.
    uncertain: Option<(u64, BTreeSet<u64>)>,
    /// Exchanges that the person has already heard of.
    told: BTreeSet<u64>,
}

/// One finished call.
struct Ended<'a> {
    seq: u64,
    run: RunId,
    tool: &'a str,
    args: &'a str,
    how: How,
}

fn ended(items: &[Item]) -> Vec<Ended<'_>> {
    let (mut open, mut ended) = (HashMap::new(), Vec::new());
    for item in items {
        match &item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                for block in &answer.blocks {
                    if let Block::Call { id, tool, args, .. } = block {
                        open.insert((item.run, id), (&**tool, &*args.0));
                    }
                }
            }
            Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => {
                if let Some((tool, args)) = open.remove(&(item.run, id)) {
                    ended.push(Ended {
                        seq: item.seq,
                        run: item.run,
                        tool,
                        args,
                        how: *how,
                    });
                }
            }
            _ => {}
        }
    }
    ended
}

/// Where a call ended that may or may not have happened. A later certain end of
/// the same call settles it.
fn uncertain(items: &[Item]) -> BTreeSet<u64> {
    let mut open = HashMap::new();
    for call in ended(items) {
        let same = (call.tool, call.args);
        match call.how {
            How::Unknown => _ = open.insert(same, call.seq),
            How::Done | How::Failed => _ = open.remove(&same),
            How::Blocked | How::Cut => {}
        }
    }
    open.into_values().collect()
}

/// Whether the latest calls of the run were all this one, and all failed.
fn stuck(items: &[Item], run: RunId, call: &Call) -> bool {
    let all = ended(items);
    let last: Vec<_> = (all.iter().rev())
        .filter(|e| e.run == run)
        .take(REPEATS)
        .collect();
    let same = |e: &&Ended<'_>| e.how == How::Failed && e.tool == call.tool && e.args == call.args;
    last.len() == REPEATS && last.iter().all(same)
}

impl Advisor {
    #[must_use]
    pub fn new(
        sessions: Sessions,
        key: SessionKey,
        tell: impl Fn(RunId, &str) + Send + Sync + 'static,
    ) -> Self {
        Self {
            sessions,
            key,
            tell: Box::new(tell),
            state: Mutex::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// An unreadable journal shows nothing. The turn itself reports that.
    fn read<T>(&self, of: impl FnOnce(&[Item]) -> T) -> Option<T> {
        let entries = self.sessions.current(&self.key).ok()?;
        Some(of(&entries.items))
    }
}

impl advice::Advisor for Advisor {
    fn object(&self, cx: Context<'_>, call: &Call) -> bool {
        if cx.session != &self.key {
            return false;
        }
        let often = {
            let mut state = self.state();
            let often = match &state.latest {
                Some((run, tool, args, often))
                    if *run == cx.run && *tool == call.tool && *args == call.args =>
                {
                    often + 1
                }
                _ => 1,
            };
            state.latest = Some((cx.run, call.tool.clone(), call.args.clone(), often));
            often
        };
        often > REPEATS && self.read(|items| stuck(items, cx.run, call)) == Some(true)
    }

    fn retention(&self, cx: Context<'_>, candidate: &RetentionCandidate) -> Option<u8> {
        if cx.session != &self.key {
            return None;
        }
        let mut state = self.state();
        if state.uncertain.as_ref().map(|(at, _)| *at) != Some(cx.through) {
            state.uncertain = Some((cx.through, self.read(uncertain)?));
        }
        let (_, open) = state.uncertain.as_ref()?;
        let holds = candidate.lines.iter().any(|seq| open.contains(seq));
        holds.then_some(KEEP)
    }

    fn ranked(&self, cx: Context<'_>, scores: &[RetentionScore]) {
        let fresh = {
            let mut state = self.state();
            let kept = scores.iter().filter(|score| score.value >= KEEP);
            kept.filter(|score| state.told.insert(score.first)).count()
        };
        if fresh > 0 {
            (self.tell)(
                cx.run,
                "The messages being summarized hold an action whose outcome is unknown. \
                 Check whether it happened before you have it repeated.",
            );
        }
    }

    fn warn(&self, cx: Context<'_>, warning: Warning) {
        if cx.session != &self.key {
            return;
        }
        let text = match warning {
            Warning::RecheckAnswer => {
                "The answer says that something was done, but no tool result of this turn shows \
                 it. Check it before you rely on it."
            }
            Warning::ToolObjection { .. } => {
                "The agent repeats a call that just failed twice in the same way."
            }
            Warning::UnexpectedStop { why, .. } => match why {
                Why::Limit => {
                    "The turn reached its turn limit, so the work may be unfinished. Send a \
                     message to go on."
                }
                Why::CutOff => {
                    "The model reached its output limit, so the answer is incomplete. Send a \
                     message to go on."
                }
                Why::KeepsDying => {
                    "The turn ended because its steps kept ending without a result. Look at the \
                     last one before you go on."
                }
                // The error itself names these causes.
                _ => return,
            },
        };
        (self.tell)(cx.run, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_types::{Answer, At, Json};

    fn items(calls: &[(u64, &str, &str, How)]) -> Vec<Item> {
        let mut items = Vec::new();
        for (run, tool, args, how) in calls {
            let call = Entry::Answer {
                request: 1,
                attempt: 1,
                answer: Answer {
                    blocks: vec![Block::Call {
                        item_id: None,
                        id: "same".into(),
                        tool: (*tool).into(),
                        args: Json((*args).into()),
                    }],
                    end: Some(Stop::Calls),
                    native_stop: None,
                },
            };
            let result = Entry::ToolResult {
                id: "same".into(),
                text: String::new(),
                how: *how,
                view: 0..0,
                from: vec![],
                gaps: Vec::new(),
                files: Vec::new(),
            };
            for event in [call, result] {
                items.push(Item {
                    seq: items.len() as u64 + 1,
                    revision: 1,
                    at: At(1),
                    run: RunId(*run),
                    event,
                });
            }
        }
        items
    }

    fn call(tool: &str, args: &str) -> Call {
        Call {
            act: psys_types::Act {
                id: 0,
                rev: 0,
                kind: psys_types::Kind::Outward,
            },
            tool: tool.into(),
            args: args.into(),
        }
    }

    #[test]
    fn only_a_call_that_failed_twice_unchanged_is_stuck() {
        use How::*;
        let test = ("shell", "test");
        let stuck = |calls: &[(u64, &str, &str, How)]| {
            super::stuck(&items(calls), RunId(1), &call(test.0, test.1))
        };
        assert!(stuck(&[
            (1, "shell", "test", Failed),
            (1, "shell", "test", Failed)
        ]));
        // An edit in between, another result or another turn is ordinary work.
        for calls in [
            &[(1, "shell", "test", Failed)][..],
            &[
                (1, "shell", "test", Failed),
                (1, "edit", "a", Done),
                (1, "shell", "test", Failed),
            ],
            &[(1, "shell", "test", Failed), (1, "shell", "test", Done)],
            &[(2, "shell", "test", Failed), (2, "shell", "test", Failed)],
        ] {
            assert!(!stuck(calls));
        }
    }

    #[test]
    fn an_unknown_outcome_counts_until_the_same_call_ends_for_certain() {
        use How::*;
        let open = |calls: &[(u64, &str, &str, How)]| uncertain(&items(calls));
        assert_eq!(
            open(&[(1, "send", "a", Unknown), (1, "send", "b", Done)]),
            BTreeSet::from([2])
        );
        assert!(open(&[(1, "send", "a", Unknown), (2, "send", "a", Done)]).is_empty());
        assert!(open(&[(1, "send", "a", Failed), (1, "send", "b", Cut)]).is_empty());
    }
}
