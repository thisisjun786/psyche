// SPDX-License-Identifier: MIT
mod cost;

use self::cost::Costs;
use super::{Commit, Error, driver::Driver, stream::Report};
use crate::host::history;
use psyche_compact::{Accepted, Budget, Recovery, Reduction, Trigger, plan, recover};
use psyche_loop::{Do, Event as Input};
use psyche_model::replay::{replay, replay_with_notes};
use psyche_types::{
    Anchors, Answer, Block, ChildHow, ConversationItem, Entry, Format, How, Item, ModelError,
    Receipt, Request, Reset, Role, Shortened, SourceRef, Stop,
};
use std::collections::BTreeSet;

// Work backwards so a long opening cannot crowd out the last exchange.
// Never turn signed blocks, call arguments or images into instructions.
fn extract(
    messages: &[ConversationItem],
    hidden: &[String],
    notes: &BTreeSet<(usize, usize)>,
) -> String {
    let mut remaining = 1024usize;
    let mut excerpts = Vec::new();
    'history: for (m, message) in messages.iter().enumerate().rev() {
        for (b, block) in message.blocks.iter().enumerate().rev() {
            let note = notes.contains(&(m, b));
            let (label, text) = match block {
                Block::Text(text) if note => ("App", text),
                Block::Text(text) => match message.role {
                    Role::User => ("User", text),
                    Role::Assistant => ("Assistant", text),
                },
                Block::Result { text, .. } => ("Result", text),
                Block::Call { .. } | Block::Image { .. } | Block::Opaque { .. } => continue,
            };
            if text.trim().is_empty() {
                continue;
            }
            // An older exchange can predate today's hidden values. Match the
            // whole block while both sides of the excerpt boundary are intact.
            let block = Answer {
                blocks: vec![Block::Text(text.clone())],
                end: None,
                native_stop: None,
            };
            let Some((masked, _)) = psyche_record::mask_answer(&block, hidden) else {
                continue;
            };
            let [Block::Text(text)] = masked.blocks.as_slice() else {
                continue;
            };
            let end = text.floor_char_boundary(remaining.min(256));
            // A partial note would put later words inside an open boundary.
            if note && end < text.len() {
                continue;
            }
            excerpts.push(format!("{label}: {}", &text[..end]));
            remaining = remaining.saturating_sub(end + label.len() + 3);
            if remaining < 16 {
                break 'history;
            }
        }
    }
    if excerpts.is_empty() {
        return "Earlier exchange omitted.".into();
    }
    excerpts.reverse();
    excerpts.join("\n")
}

#[test]
fn local_excerpt_never_attributes_a_partial_app_note_to_the_person() {
    let raw = "long background ".repeat(30);
    let rendered = psyche_model::replay::note_text(&raw);
    let messages = [ConversationItem {
        role: Role::User,
        blocks: vec![
            Block::Text("open notes.txt".into()),
            Block::Text(rendered.clone()),
        ],
    }];
    assert_eq!(
        extract(&messages, &[], &BTreeSet::from([(0, 1)])),
        "User: open notes.txt"
    );
    assert_eq!(
        extract(&messages, &[], &BTreeSet::new()),
        format!("User: open notes.txt\nUser: {}", &rendered[..256])
    );
}

fn anchors(prefix: &[Item]) -> Anchors {
    let mut anchors = Anchors::default();
    for item in prefix {
        match &item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                for block in &answer.blocks {
                    if let Block::Call { id, .. } = block {
                        anchors.open_calls.push(id.clone());
                    }
                }
            }
            Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => {
                anchors.open_calls.retain(|call| call != id);
                if *how == How::Unknown {
                    anchors.unknown_outcomes.push(id.clone());
                }
            }
            Entry::ChildSettled(child) => {
                anchors.open_calls.retain(|call| call != &child.call_id);
                if child.how == ChildHow::Unknown {
                    anchors.unknown_outcomes.push(child.call_id.clone());
                }
            }
            Entry::Question { id, .. } => anchors.unanswered_questions.push(id.0),
            Entry::QuestionClosed { id, .. } => anchors.unanswered_questions.retain(|q| *q != id.0),
            _ => {}
        }
    }
    anchors
}

fn sources(prefix: &[Item]) -> Vec<SourceRef> {
    let mut gone = BTreeSet::new();
    let mut from = BTreeSet::new();
    for item in prefix {
        match &item.event {
            Entry::Withdrawn { source } => {
                gone.insert(source);
            }
            Entry::Shortened(s) => {
                from.extend(&s.from);
                from.extend(s.notes.iter().flat_map(|n| &n.from));
            }
            Entry::Note(_, note) => from.extend(&note.from),
            _ => {}
        }
    }
    from.difference(&gone).copied().cloned().collect()
}

impl Driver {
    pub(super) async fn shorten(&mut self, words: String) -> Result<(), Error> {
        if self.active {
            return Err(Error::Busy);
        }
        let items = self.session.items()?;
        let summary = Shortened {
            views: vec![],
            cut: items.last().ok_or(Error::Missing)?.seq,
            summary: words,
            from: sources(&items),
            notes: vec![],
            anchors: anchors(&items),
            reason: "requested".into(),
        };
        self.outlets().shorten(summary).await?;
        Ok(())
    }

    pub(super) async fn request(&mut self) -> Result<(Format, Request, Option<Reset>), Error> {
        if !self.app.task_sources.is_empty() {
            self.sync_withdrawals(None).await?;
        }
        let parts = &self.app.parts;
        history::prepare_with_notes(
            &mut self.session,
            parts.seat.as_deref().map(|seat| seat as &dyn Commit),
            |part, notes| std::future::ready(Ok(extract(&part, &parts.hidden, &notes))),
        )
        .await
        .map_err(|e| match e {
            history::Error::Source(_) => Error::Failure(Error::SOURCE_CHECK_FAILED.into()),
            other => Error::Failure(format!("request preparation failed: {other:?}")),
        })
    }

    pub(super) fn plan_summary(
        &mut self,
        items: &[Item],
        request: Request,
    ) -> Result<Request, Error> {
        let Some(window) = self.app.parts.context_window.filter(|n| *n > 0) else {
            return Ok(request);
        };
        // A cut is durable before the next send. PowerOn, retries and the
        // post-cut Ready do not themselves create more conversation work.
        if self.run.compacted || !new_work(items) {
            return Ok(request);
        }
        let costs = Costs::new(items);
        let used = costs.used(items, &request);
        let budget = budget(window, &request);
        let reduction = match plan(items, (budget, Trigger::Automatic { used }), |i| {
            costs.item(i)
        }) {
            Ok(Some(r)) => r,
            Ok(None) | Err(psyche_compact::Error::NoProgress) => return Ok(request),
            Err(e) => return Err(Error::Failure(format!("cannot plan shortening: {e:?}"))),
        };
        let prompt = reduction
            .request(&request)
            .ok_or(Error::Invalid("missing summary prompt"))?;
        self.summary = Some(Summary::Automatic(reduction));
        Ok(prompt)
    }

    pub(super) async fn recover_length(&mut self, attempt: u64) -> Result<(), Error> {
        let (format, _, reset) = self.request().await?;
        let mut items = self.session.items()?;
        history::Withdrawals::project(&self.session, &mut items);
        // The receipt and cut share a batch. A crash can leave the reducer
        // waiting for Compacted even though the writer already synced both.
        if synced_recovery(&items, self.session.run()) {
            return self
                .input(Input::Compacted {
                    attempt,
                    success: true,
                })
                .await;
        }
        let Some((through, accepted, receipt)) = self.accepted(&items)? else {
            return self.no_room(attempt).await;
        };
        // The rejected suffix is never sent to the summarizer. The accepted
        // front may still fit with the short prompt. Only an actual refusal
        // of this send authorizes a local extract, never a token estimate.
        let prior = Accepted {
            through,
            request: &accepted,
            room: u64::MAX,
        };
        let recovery = recover(&items, Some(prior), cost::message)
            .map_err(|e| Error::Failure(format!("cannot recover context: {e:?}")))?;
        let Some(prompt) = recovery.request().cloned() else {
            return self.no_room(attempt).await;
        };
        self.summary = Some(Summary::Overflow(Box::new(recovery), receipt));
        self.launch_model(format, prompt, reset, &items);
        Ok(())
    }

    fn accepted(&self, items: &[Item]) -> Result<Option<(u64, Request, Receipt)>, Error> {
        // Used and Answer are committed together. Ready alone can precede
        // an automatic cut, and late results may arrive before the receipt.
        for (index, item) in items.iter().enumerate().rev() {
            match &item.event {
                Entry::Withdrawn { .. } | Entry::Shortened(_) | Entry::ModelChanged { .. } => break,
                Entry::Answer {
                    answer,
                    request,
                    attempt,
                } if matches!(answer.end, Some(Stop::Done | Stop::Calls)) => {
                    let Some((used, before)) = items[..index].split_last() else {
                        break;
                    };
                    let Entry::Used(receipt) = &used.event else {
                        break;
                    };
                    if (receipt.request, receipt.attempt) != (*request, *attempt) {
                        break;
                    }
                    let Some(front) = before.iter().rposition(|i| {
                        matches!(
                            i.event,
                            Entry::Loop(Input::Ready { .. })
                                | Entry::Shortened(_)
                                | Entry::ModelChanged { .. }
                        )
                    }) else {
                        break;
                    };
                    let (_, request, _) =
                        replay(self.session.key(), &items[..=front]).map_err(|e| {
                            Error::Failure(format!("cannot replay accepted request: {e:?}"))
                        })?;
                    return Ok(Some((items[front].seq, request, (**receipt).clone())));
                }
                _ => {}
            }
        }
        Ok(None)
    }

    async fn no_room(&mut self, attempt: u64) -> Result<(), Error> {
        self.failure("The current request exceeds the model context and no earlier exchange can be shortened safely.".into());
        self.input(Input::Compacted {
            attempt,
            success: false,
        })
        .await
    }

    pub(super) async fn finish_summary(
        &mut self,
        summary: Summary,
        mut report: Report,
    ) -> Result<(), Error> {
        let attempt = self.run.attempt;
        let overflow = matches!(summary, Summary::Overflow(..));
        self.sync_withdrawals(None).await?;
        // A change in history invalidates summary text, never a provider wait.
        if let Some(error) = report.error.take_if(|e| !matches!(e, ModelError::TooLong)) {
            if !overflow && matches!(error, ModelError::Later { .. }) && !self.run.can_retry() {
                return self.send_unshortened(report).await;
            }
            let failed = self.model_failure(error);
            let entries = report
                .receipt
                .into_iter()
                .map(|r| Entry::Used(Box::new(r)))
                .collect();
            return self.transition(failed, entries).await;
        }
        let mut items = self.session.items()?;
        history::Withdrawals::project(&self.session, &mut items);
        let through = match &summary {
            Summary::Automatic(r) => r.through,
            Summary::Overflow(r, _) => r.through,
        };
        // Unplaced arrivals remain queued in the reducer and are not inputs.
        if items
            .iter()
            .rev()
            .take_while(|i| i.seq > through)
            .any(|i| !matches!(i.event, Entry::Words(_)))
        {
            self.receipt(&mut report).await?;
            self.queue.push_back(if overflow {
                Do::Compact { attempt }
            } else {
                Do::CallModel { attempt }
            });
            return Ok(());
        }
        let text = match report.error.take() {
            Some(ModelError::TooLong) => None,
            None if report.answer.end == Some(Stop::Done) && !report.text.trim().is_empty() => {
                Some(self.session.stored_text(&report.text))
            }
            _ if overflow => {
                self.receipt(&mut report).await?;
                return self.no_room(attempt).await;
            }
            _ => return self.send_unshortened(report).await,
        };
        let local = text.is_none();
        let mut shortened = match summary {
            Summary::Automatic(r) => {
                const NOTICE: &str = "Summary exceeded the context limit. Check the original journal for omitted details.";
                let summary = text.unwrap_or_else(|| NOTICE.into());
                r.finish(Some(summary), vec![])
                    .map_err(|_| Error::Invalid("empty summary"))?
            }
            Summary::Overflow(r, _) => r
                .finish(text.ok_or(ModelError::TooLong), vec![])
                .map_err(|_| Error::Invalid("invalid recovery summary"))?,
        };
        if local {
            // Extract only from the omitted prefix. Later withdrawals must
            // still apply, even if the note itself lies before this cut.
            let prefix: Vec<_> = items
                .into_iter()
                .filter_map(|mut i| {
                    if let Entry::Shortened(s) = &mut i.event {
                        // Earlier views of the surviving tail are not part
                        // of this temporary projection of the prefix.
                        s.views.retain(|(seq, _)| *seq <= shortened.cut);
                    } else if i.seq > shortened.cut
                        && !matches!(
                            i.event,
                            Entry::Withdrawn { .. } | Entry::ModelChanged { .. }
                        )
                    {
                        return None;
                    }
                    Some(i)
                })
                .collect();
            let mut notes = BTreeSet::new();
            let (_, request, _) = replay_with_notes(self.session.key(), &prefix, |m, b| {
                notes.insert((m, b));
            })
            .map_err(|_| Error::Invalid("invalid recovery prefix"))?;
            shortened.summary.push('\n');
            shortened
                .summary
                .push_str(&extract(&request.messages, &self.app.parts.hidden, &notes));
        }
        let batch = report
            .receipt
            .into_iter()
            .map(|r| Entry::Used(Box::new(r)))
            .collect();
        self.outlets().shorten_with(shortened, batch).await?;
        if overflow {
            self.input(Input::Compacted {
                attempt,
                success: true,
            })
            .await?;
        } else {
            self.queue.push_back(Do::CallModel { attempt });
        }
        Ok(())
    }

    async fn send_unshortened(&mut self, mut report: Report) -> Result<(), Error> {
        self.receipt(&mut report).await?;
        // Bypass planning once. An actual length refusal can still trigger Compact.
        let (format, request, reset) = self.request().await?;
        self.launch_model(format, request, reset, &self.session.items()?);
        Ok(())
    }
}

pub(super) enum Summary {
    Automatic(Reduction),
    Overflow(Box<Recovery>, Receipt),
}

// The reason can be masked. Recognize the writer's Used, PlugFailed*,
// Shortened batch instead. A rebuild after a withdrawal has no such receipt.
fn synced_recovery(items: &[Item], run: psyche_types::RunId) -> bool {
    let mut tail = items
        .iter()
        .rev()
        .take_while(|i| i.run == run && !matches!(i.event, Entry::Loop(Input::Failed { .. })));
    while let Some(i) = tail.next() {
        if matches!(i.event, Entry::Shortened(_))
            && tail
                .clone()
                .find(|p| !matches!(p.event, Entry::PlugFailed { .. }))
                .is_some_and(|p| matches!(p.event, Entry::Used(_)))
        {
            return true;
        }
    }
    false
}

fn budget(window: u64, request: &Request) -> Budget {
    let mut budget = Budget::new(window);
    budget.reserve = budget.reserve.max(request.max_output.into());
    if budget.reserve >= window {
        budget.reserve = window / 2;
    }
    budget
}

fn new_work(items: &[Item]) -> bool {
    items
        .iter()
        .rev()
        .take_while(|i| !matches!(i.event, Entry::Shortened(_)))
        .any(|i| match &i.event {
            Entry::Answer { answer, .. } => matches!(answer.end, Some(Stop::Done | Stop::Calls)),
            _ => false,
        })
}
