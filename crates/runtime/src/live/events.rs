// SPDX-License-Identifier: AGPL-3.0-only
//! Public events reconstructed from a session's typed journal.
use psys_types::{
    Act, Block, Call, ChildHow, Entry, How, Item, Kind, QuestionId, QuestionWhy, Receipt, RunId,
    Stop, events::Event as Input,
};
use std::collections::HashMap;

pub(crate) fn child_outcome(how: ChildHow) -> How {
    match how {
        ChildHow::Done => How::Done,
        ChildHow::Failed => How::Failed,
        ChildHow::Blocked => How::Blocked,
        ChildHow::Cut => How::Cut,
        ChildHow::Unknown => How::Unknown,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub run: RunId,
    /// A cursor covers a whole journal item. Advance after ToolEnded for
    /// ToolOutput and after Ended for all preceding Unread events.
    pub seq: Option<u64>,
    pub kind: EventKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Permission,
    /// Decide whether to consider another attempt. This grants no permission.
    Unknown,
    /// Approve the exact retry, with the duplicate warning still visible.
    RetryPermission,
}

impl Reason {
    /// Reconstruct the warning from the same journal on live and replay paths.
    /// Act numbers are unique within a run and stable across revisions.
    pub fn for_question(earlier: &[Item], run: RunId, why: QuestionWhy, call: &Call) -> Self {
        match why {
            QuestionWhy::Unknown => Self::Unknown,
            QuestionWhy::Permission
                if earlier.iter().rev().any(|item| {
                    item.run == run
                        && matches!(&item.event, Entry::Question {
                    why: QuestionWhy::Unknown, call: prior, ..
                } if prior.act.id == call.act.id)
                }) =>
            {
                Self::RetryPermission
            }
            QuestionWhy::Permission => Self::Permission,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventKind {
    /// A transient piece of the reply that is still arriving.
    Text(String),
    /// What the model said beside the tools it called. The turn is recorded, so
    /// this is never a part of the final answer and never the model's
    /// reasoning. It replaces any [`Self::Text`] shown since the last event
    /// with a `seq`.
    Progress {
        text: String,
    },
    Unread {
        id: psys_types::MessageId,
        delivery: psys_types::Delivery,
        placed: bool,
    },
    /// The next model request carries this message, which arrived while the run
    /// was going. The message that opened the run is carried from the start and
    /// has no such event.
    Placed {
        id: psys_types::MessageId,
    },
    ToolStarted {
        call_id: String,
        call: Call,
        proposed: u64,
    },
    ToolOutput {
        call_id: String,
        text: String,
    },
    ToolEnded {
        call_id: String,
        how: How,
    },
    Question {
        id: QuestionId,
        call_id: String,
        call: Call,
        proposed: u64,
        reason: Reason,
    },
    QuestionClosed {
        id: QuestionId,
        yes: bool,
    },
    Retrying {
        after_ms: u64,
        reason: String,
    },
    Shortened {
        reason: String,
    },
    Used(Box<Receipt>),
    /// A model call of a delegated session. The event has no `seq` because
    /// `seq` and `run` here are positions in the child's own journal.
    ChildUsed {
        child: psys_types::SessionKey,
        run: RunId,
        seq: u64,
        receipt: Box<Receipt>,
    },
    /// A delegated session started or finished a tool. It carries the tool's
    /// name alone and, like `ChildUsed`, has no `seq`.
    ChildActivity {
        child: psys_types::SessionKey,
        /// The parent's call that started the session.
        call_id: String,
        /// The tool that started, or none once a tool returned.
        tool: Option<String>,
    },
    /// What a running command shows for the moment, without `seq`. It is a
    /// preview: the finished output comes as `ToolOutput`.
    ToolProgress {
        call_id: String,
        /// The last lines that say something, at most two and short.
        lines: Vec<String>,
        /// Whole seconds without output, once that is worth telling.
        quiet: Option<u64>,
    },
    /// A command went on in the background after its call was answered, without
    /// `seq`. `TaskEnded` follows with the same `id`.
    TaskStarted {
        /// What `task_output` calls it.
        id: String,
    },
    /// A command in the background has ended, without `seq`. The model reads it
    /// with its next request.
    TaskEnded {
        /// What `task_output` calls it.
        id: String,
        how: How,
    },
    Ended {
        why: String,
        answer: Option<String>,
    },
    SummaryUnavailable,
    SummaryDeferred(psys_types::BudgetStop),
    /// The model could not answer and [`Parts::outlive_outage`](crate::Parts)
    /// keeps the session. The end of the run follows, once nothing else of it
    /// is open. `reason` is a fixed text without a provider reply or account.
    ModelUnavailable {
        reason: Option<&'static str>,
        /// When the gateway expects to answer again, if it said so.
        resumes: Option<psys_types::At>,
    },
    /// The model service turned this request down for good, so asking again
    /// does not help. The end of the run follows. A fixed text.
    ModelRefused(&'static str),
    /// The turn cannot go on before another process releases engine storage.
    WaitingForStorage,
    Failure(String),
}

#[derive(Default)]
struct RunState {
    // Answer and Called describe the same acts in order, starting at zero per run.
    calls: Vec<(usize, usize)>,
    kinds: Vec<Kind>,
    unread: Vec<(psys_types::MessageId, psys_types::Delivery)>,
    placed: std::collections::HashSet<psys_types::MessageId>,
    publication: Option<super::Publication>,
    opener: Option<psys_types::MessageId>,
}

impl RunState {
    fn proposed(&self, items: &[Item], id: u64) -> u64 {
        usize::try_from(id)
            .ok()
            .and_then(|index| self.calls.get(index))
            .and_then(|(item_index, _)| items.get(*item_index))
            .map_or(0, |item| item.seq)
    }

    fn started(&self, items: &[Item], id: u64, rev: u64) -> Option<EventKind> {
        let index = usize::try_from(id).ok()?;
        let &(item_index, block_index) = self.calls.get(index)?;
        let item = items.get(item_index)?;
        let Entry::Answer { answer, .. } = &item.event else {
            return None;
        };
        let Block::Call {
            id: call_id,
            tool,
            args,
            ..
        } = answer.blocks.get(block_index)?
        else {
            return None;
        };
        let call = Call {
            act: Act {
                id,
                rev,
                kind: *self.kinds.get(index)?,
            },
            tool: tool.clone(),
            args: args.0.clone(),
        };
        Some(EventKind::ToolStarted {
            call_id: call_id.clone(),
            call,
            proposed: item.seq,
        })
    }
}

#[derive(Default)]
pub(super) struct Projector {
    seen_items: usize,
    seen_lines: usize,
    withdrawn: std::collections::HashSet<(u64, u64)>,
    runs: HashMap<RunId, RunState>,
}

impl Projector {
    pub(super) fn advance(&mut self, items: &[Item], lines: &[psys_types::Json]) -> Vec<Event> {
        for (index, line) in lines.iter().enumerate().skip(self.seen_lines) {
            if let Some((run, decision)) = super::Publication::read(index, line) {
                self.runs.entry(run).or_default().publication = Some(decision);
                continue;
            }
            if !line.0.contains("take-back ") {
                continue;
            }
            let Some(value) = serde_json::from_str::<serde_json::Value>(&line.0).ok() else {
                continue;
            };
            let (Some(run_id), Some(msg_id)) = (
                value["run"].as_u64(),
                value["note"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("take-back "))
                    .and_then(|s| s.parse::<u64>().ok()),
            ) else {
                continue;
            };
            self.withdrawn.insert((run_id, msg_id));
            if let Some(run) = self.runs.get_mut(&RunId(run_id)) {
                run.unread.retain(|(id, _)| id.0 != msg_id);
            }
        }
        self.seen_lines = lines.len();

        let mut events = Vec::new();
        for (item_index, item) in items.iter().enumerate().skip(self.seen_items) {
            let run = self.runs.entry(item.run).or_default();
            let mut discard = false;
            let seq = if matches!(
                item.event,
                Entry::Ended {
                    answer: Some(_),
                    ..
                }
            ) {
                match run.publication {
                    Some(super::Publication::Pending) => {
                        self.seen_items = item_index;
                        return events;
                    }
                    Some(super::Publication::Released(seq)) => seq,
                    Some(super::Publication::Discarded(seq)) => {
                        discard = true;
                        seq
                    }
                    None => item.seq,
                }
            } else {
                item.seq
            };
            let mut emit = |kind| {
                events.push(Event {
                    run: item.run,
                    seq: Some(seq),
                    kind,
                })
            };
            // Only record's complete results are safe to show.
            let mut result = |id: &str, text: &str, how| {
                emit(EventKind::ToolOutput {
                    call_id: id.into(),
                    text: text.into(),
                });
                emit(EventKind::ToolEnded {
                    call_id: id.into(),
                    how,
                });
            };
            match &item.event {
                Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                    for (block_index, block) in answer.blocks.iter().enumerate() {
                        if matches!(block, Block::Call { .. }) {
                            run.calls.push((item_index, block_index));
                        }
                    }
                    let text = super::stream::said(&answer.blocks)
                        .iter()
                        .map(|part| part.trim())
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    if !text.is_empty() {
                        emit(EventKind::Progress { text });
                    }
                }
                Entry::Words(m) => {
                    run.opener.get_or_insert(m.id);
                    if !self.withdrawn.contains(&(item.run.0, m.id.0)) {
                        run.unread.push((m.id, m.delivery))
                    }
                }
                Entry::Placed(id) => {
                    if run.placed.insert(*id) && run.opener != Some(*id) {
                        emit(EventKind::Placed { id: *id });
                    }
                }
                Entry::Loop(e @ (Input::Called { .. } | Input::Answered { .. })) => {
                    run.unread.retain(|(id, _)| !run.placed.contains(id));
                    if let Input::Called { kinds, .. } = e {
                        run.kinds.extend_from_slice(kinds)
                    }
                }
                Entry::Loop(Input::Allowed { id, rev } | Input::Background { id, rev }) => {
                    if let Some(start) = run.started(items, *id, *rev) {
                        emit(start);
                    }
                }
                Entry::Question {
                    why,
                    id,
                    call_id,
                    call,
                } => {
                    let proposed = run.proposed(items, call.act.id);
                    emit(EventKind::Question {
                        id: *id,
                        call_id: call_id.clone(),
                        call: call.clone(),
                        proposed,
                        reason: Reason::for_question(&items[..item_index], item.run, *why, call),
                    });
                }
                Entry::QuestionClosed { id, yes } => {
                    emit(EventKind::QuestionClosed { id: *id, yes: *yes })
                }
                Entry::ToolResult { id, text, how, .. } | Entry::LateTool { id, text, how, .. } => {
                    result(id, text, *how)
                }
                Entry::ChildSettled(child) => {
                    let how = child_outcome(child.how);
                    result(&child.call_id, &child.result, how);
                }
                Entry::Retrying { after_ms, reason } => emit(EventKind::Retrying {
                    after_ms: *after_ms,
                    reason: reason.clone(),
                }),
                Entry::Shortened(s) => emit(EventKind::Shortened {
                    reason: s.reason.clone(),
                }),
                Entry::Used(receipt) => emit(EventKind::Used(receipt.clone())),
                Entry::Ended { why, answer } => {
                    for (id, delivery) in run.unread.drain(..) {
                        emit(EventKind::Unread {
                            id,
                            delivery,
                            placed: run.placed.contains(&id),
                        });
                    }
                    emit(EventKind::Ended {
                        why: if discard {
                            "Stopped".into()
                        } else {
                            why.clone()
                        },
                        answer: if discard { None } else { answer.clone() },
                    });
                }
                _ => {}
            }
        }
        self.seen_items = items.len();
        events
    }
}

#[cfg(test)]
pub(super) fn project(items: &[Item], lines: &[psys_types::Json]) -> Vec<Event> {
    Projector::default().advance(items, lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::{Feed, Live};
    use psys_types::{Answer, At, Json};
    use tokio::sync::{mpsc, watch};

    fn revised_questions_and_late_output() -> Vec<Event> {
        let item = |seq, event| Item {
            seq,
            revision: 1,
            at: At(0),
            run: RunId(7),
            event,
        };
        let question = |rev, why| Entry::Question {
            why,
            id: QuestionId(10 + rev),
            call_id: "c".into(),
            call: Call {
                act: Act {
                    id: 0,
                    rev,
                    kind: Kind::Outward,
                },
                tool: "send".into(),
                args: "{}".into(),
            },
        };
        project(
            &[
                item(
                    5,
                    Entry::Answer {
                        request: 1,
                        attempt: 1,
                        answer: Answer {
                            blocks: vec![Block::Call {
                                item_id: None,
                                id: "c".into(),
                                tool: "send".into(),
                                args: Json("{}".into()),
                            }],
                            end: Some(Stop::Calls),
                            native_stop: None,
                        },
                    },
                ),
                item(7, question(0, QuestionWhy::Unknown)),
                item(
                    8,
                    Entry::QuestionClosed {
                        id: QuestionId(10),
                        yes: true,
                    },
                ),
                item(9, Entry::Loop(Input::Ask { id: 0, rev: 0 })),
                item(10, question(1, QuestionWhy::Permission)),
                item(11, Entry::Pending { id: "c".into() }),
                item(
                    12,
                    Entry::LateTool {
                        id: "c".into(),
                        text: "masked".into(),
                        how: How::Cut,
                        view: 0..1,
                        from: vec![],
                        gaps: Vec::new(),
                        repeats: Vec::new(),
                        files: Vec::new(),
                    },
                ),
            ],
            &[],
        )
    }

    #[test]
    fn revised_questions_keep_the_proposal_and_late_output_shares_the_end_cursor() {
        let events = revised_questions_and_late_output();
        assert!(matches!(
            events[0].kind,
            EventKind::Question {
                proposed: 5,
                reason: Reason::Unknown,
                ..
            }
        ));
        assert!(matches!(
            events[2].kind,
            EventKind::Question {
                id: QuestionId(11),
                proposed: 5,
                reason: Reason::RetryPermission,
                ..
            }
        ));
        assert_eq!(events[3].seq, Some(12));
        assert_eq!(events[4].seq, Some(12));
        assert!(matches!(&events[3].kind, EventKind::ToolOutput { text, .. } if text == "masked"));
        assert!(matches!(
            events[4].kind,
            EventKind::ToolEnded { how: How::Cut, .. }
        ));
    }

    #[tokio::test]
    async fn reissued_question_neither_hides_later_output_nor_repeats_on_replay() {
        let history = revised_questions_and_late_output();
        let live = Live {
            health: crate::RunHealth::new([]),
            workers: std::sync::Arc::default(),
            tx: mpsc::unbounded_channel().0,
            slots: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            stop: Default::default(),
            feed: Feed::new(),
            opened: 12,
            start: history.len(),
            closed: watch::channel(Some(Ok(()))).1,
        };
        for event in &history {
            live.feed.push(event.clone());
        }
        let pending = &history[2];
        live.feed.push(pending.clone());

        assert_eq!(live.events().recv().await.as_ref(), Some(pending));
        for (cursor, expected) in [(8, &history[2..]), (10, &history[3..]), (12, &history[5..])] {
            let mut replay = live.events_after(cursor);
            for event in expected {
                assert_eq!(replay.recv().await.as_ref(), Some(event));
            }
            assert_eq!(replay.recv().await, None);
        }
    }
}

#[cfg(test)]
#[path = "events_tests.rs"]
pub(super) mod equiv_tests;
