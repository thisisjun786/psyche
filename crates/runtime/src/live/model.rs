// SPDX-License-Identifier: MIT
use super::{
    driver::Driver,
    stream::{Attempt, Report},
    *,
};
use crate::host::outbound::PROTECTED_FIELD;
use psyche_loop::{Event as Input, ModelError as Failure};
use psyche_record::StreamingMasker;
use psyche_types::{Block, Cancel, Entry, ModelError, Stop};
impl Driver {
    pub(super) fn defer_preview(&self) -> bool {
        self.app.parts.seat.is_some()
            || self.app.health.required().contains(&Module::Moirai)
            || self.app.health.required().contains(&Module::Cradle)
    }

    async fn place(&mut self, id: MessageId) -> Result<(), Error> {
        let start = self.session.items()?.len();
        self.outlets().place(id).await?;
        self.check_health()?;
        let Some(observer) = self
            .app
            .parts
            .turn_observer
            .clone()
            .filter(|_| !self.app.child)
        else {
            return Ok(());
        };
        self.sync_withdrawals(None).await?;
        let items = self.session.items()?;
        let gone = crate::host::history::known(items);
        let Some((words, source)) = items.iter().find_map(|i| match &i.event {
            Entry::Words(m) if m.id == id => Some((&m.text, self.session.line_source(i, 0))),
            _ => None,
        }) else {
            return Ok(());
        };
        if gone.contains(&source) {
            return Ok(());
        }
        let notes: Vec<_> = items[start..]
            .iter()
            .filter_map(|i| match &i.event {
                Entry::Note(name, note)
                    if name == "moirai.heard" && note.from.iter().all(|s| !gone.contains(s)) =>
                {
                    Some(note)
                }
                _ => None,
            })
            .collect();
        let turn = crate::advice::TurnEvidence {
            context: self.advice_context()?,
            words,
            sources: std::iter::once(source)
                .chain(notes.iter().flat_map(|note| note.from.iter().cloned()))
                .collect(),
            notes,
            health: &self.app.health,
        };
        tokio::select! {
            biased;
            _ = self.stop.token.cancelled() => (),
            _ = self.app.health.stopped() => (),
            _ = tokio::time::timeout(std::time::Duration::from_millis(1500), observer.observe(turn, &self.stop.token)) => (),
        }
        self.check_health()
    }

    pub(super) async fn prepare(&mut self, attempt: u64) -> Result<(), Error> {
        if !self.app.task_sources.is_empty() {
            self.sync_withdrawals(None).await?;
        }
        self.pending_slots().await?;
        if let Some(id) = self.run.reading {
            let items = self.session.items()?;
            let placed = |id| items.iter().any(|i| i.event == Entry::Placed(id));
            if !placed(id) {
                self.place(id).await?;
            } else {
                // A cancelled request still reserves its original prompt.
                // Include the interrupt in the replacement before Ready.
                let pending: Vec<_> = self
                    .run
                    .unread
                    .iter()
                    .filter_map(|&(id, delivery)| {
                        (delivery == Delivery::Immediate && !placed(id)).then_some(id)
                    })
                    .collect();
                for next in pending {
                    self.place(next).await?;
                }
            }
        }
        // Committed with Ready, the list follows the words and their notes.
        // Nothing before them changes, so the cached prefix stays valid.
        let mut entries: Vec<_> = self.running_children()?.into_iter().collect();
        // Every route to the next request has now filled its result slots.
        // Commit the notes with Ready so replay can never see just one.
        entries.extend(self.after_entries().await?);
        if self.stop.token.is_cancelled() {
            return Ok(());
        }
        self.transition(Input::Ready { attempt }, entries).await
    }
    pub(super) async fn send(&mut self, attempt: u64) -> Result<(), Error> {
        let (format, request, reset) = self.request().await?;
        if request
            .messages
            .last()
            .is_none_or(|m| m.role != psyche_types::Role::User)
        {
            return Err(Error::Invalid("no input after previous answer"));
        }
        debug_assert_eq!(self.run.attempt, attempt);
        let items = self.session.items()?;
        let (request, planned) =
            compact::plan_summary(&self.app, self.run.compacted, items, request)?;
        if let (Some(compact::Summary::Automatic(reduction)), Some(advisor)) =
            (&planned, &self.app.parts.advisor)
        {
            let context = self.advice_context()?;
            let scores =
                reduction.score_retention(|candidate| advisor.retention(context, candidate));
            advisor.ranked(context, &scores);
        }
        self.summary = planned;
        self.launch_model(format, request, reset, None)?;
        Ok(())
    }

    pub(super) fn launch_model(
        &mut self,
        format: Format,
        mut request: psyche_types::Request,
        reset: Option<psyche_types::Reset>,
        override_items: Option<&[psyche_types::Item]>,
    ) -> Result<(), Error> {
        if self.stop.token.is_cancelled() {
            return Ok(());
        }
        let items = match override_items {
            Some(items) => items,
            None => self.session.items()?,
        };
        let number=items.iter().filter(|i| matches!(&i.event,Entry::Answer{answer,..} if matches!(answer.end,Some(Stop::Done|Stop::Calls)))).count() as u64+1;
        let try_no = items
            .iter()
            .rev()
            .find_map(|i| match &i.event {
                Entry::Used(r) if r.request == number => Some(r.attempt.saturating_add(1)),
                _ => None,
            })
            .unwrap_or(1);
        let model = if self.summary.is_some()
            && let Some((name, route)) = &self.app.parts.summary_model
        {
            request.model.clone_from(name);
            request.effort = "low".into();
            request.thinking = None;
            route.clone()
        } else {
            self.app.parts.model.clone()
        };
        let mut send = Attempt {
            health: self.app.health.clone(),
            model,
            hidden: self.app.parts.hidden.clone(),
            request,
            format,
            reset,
            number,
            attempt: try_no,
            // A retry still has a preceding attempt for accounting, but
            // cannot use itself as the previous distinct cache breakpoint.
            previous: items.iter().rev().find_map(|i| match &i.event {
                Entry::Used(r) if !r.rejected => Some((**r).clone()),
                _ => None,
            }),
            breakpoint: if reset.is_none() {
                psyche_model::wire::previous(items, self.session.run(), number).cloned()
            } else {
                None
            },
            timeout: self.timeout,
            stop: self.stop.token.clone(),
        };
        self.session.mark_request();
        if let Some(compact::Summary::Overflow(_, accepted)) = &self.summary {
            // The refused suffix was never accepted as a cache breakpoint.
            send.previous = Some(accepted.clone());
            send.breakpoint.clone_from(&send.previous);
        }
        self.check_health()?;
        let feed = self.feed.clone();
        let defer_preview = self.defer_preview();
        let withdrawals = self.session.withdrawal_filter();
        let hidden = self
            .summary
            .is_none()
            .then(|| self.app.parts.hidden.clone());
        let id = self.session.run();
        let cancel = self.cancel.clone();
        let host = self.app.private.clone();
        self.flight = Some(tokio::spawn(async move {
            let _person = host.person();
            let mut masker = hidden.map(StreamingMasker::model);
            // A preview cannot be retracted if the seat or a required
            // engine fails while the model is still answering.
            let mut shown = None;
            let mut report = send
                .send(cancel, |piece| {
                    if defer_preview {
                        return;
                    }
                    let Some(masker) = &mut masker else { return };
                    // A withdrawal can arrive mid-stream. Wait for the
                    // complete, checked reply before showing another delta.
                    if withdrawals.requires_buffering() {
                        shown.get_or_insert_with(String::new);
                        return;
                    }
                    let text = masker.push(&piece);
                    shown.get_or_insert_with(String::new).push_str(&text);
                    if !text.is_empty() {
                        feed.transient(id, EventKind::Text(text));
                    }
                })
                .await;
            report.shown = shown;
            report
        }));
        Ok(())
    }
    pub(super) async fn receipt(&mut self, report: &mut Report) -> Result<(), Error> {
        if let Some(r) = report.receipt.take() {
            self.session.record(Entry::Used(Box::new(r))).await?;
        }
        Ok(())
    }
    pub(super) async fn returned(&mut self, mut report: Report) -> Result<(), Error> {
        if self.stop.token.is_cancelled() {
            self.cut_receipt = report.receipt;
            return Ok(());
        }
        self.cancel = Cancel::default();
        if let Err(error) = self.check_storage().await {
            if self.stopping(&error) {
                self.cut_receipt = report.receipt;
                return Ok(());
            }
            self.receipt(&mut report).await?;
            return Err(error);
        }
        // Only a provider outage on a separate summary route can be deferred.
        // Failed local protection must never trigger a foreground retry.
        let summary_outage = report.provider_error
            && self.summary.is_some()
            && self.app.parts.summary_model.is_some();
        if (matches!(report.error, Some(ModelError::Fatal(_))) && !summary_outage)
            || (matches!(report.error, Some(ModelError::Later { .. }))
                && report.answer.end.is_none()
                && !matches!(self.summary, Some(compact::Summary::Automatic(_)))
                && !self.run.can_retry())
        {
            self.receipt(&mut report).await?;
            let diagnostic = match report.error.as_ref() {
                Some(ModelError::Fatal(reason)) if reason == PROTECTED_FIELD => {
                    Some(PROTECTED_FIELD)
                }
                Some(error) => psyche_model::responses_diagnostic(error),
                None => None,
            };
            if let Some(reason) = diagnostic {
                self.session.note(reason).await?;
                if self.session.stored_text(reason) == reason {
                    self.app.health.stop_gateway(reason);
                }
            }
            return Err(Error::Unavailable(Module::Gateway));
        }
        if let Some(summary) = self.summary.take() {
            return self.finish_summary(summary, report).await;
        }
        let attempt = self.run.attempt;
        let (number, try_no) = report
            .receipt
            .as_ref()
            .map_or((attempt, 1), |r| (r.request, r.attempt));
        // Judge the durable representation on both first dispatch and revival.
        // A provider signature or identifier cannot be replaced independently.
        match psyche_record::mask_answer(&report.answer, &self.app.parts.hidden) {
            Some((answer, _)) => report.answer = answer,
            None => {
                let reason =
                    "A hidden value in a protected answer field prevented use of this reply.";
                self.failure(reason.into());
                report.answer = psyche_types::Answer {
                    blocks: vec![],
                    end: None,
                    native_stop: Some(reason.into()),
                };
                report.error = Some(ModelError::Later { after_ms: None });
            }
        }
        if report.answer.end.is_none() && report.error.is_some() {
            // A failed stream is usage, never conversation history.
            report.answer.blocks.clear();
        }
        let kinds: Vec<Kind> = report
            .answer
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Call { tool, .. } if tool == delegation::NAME => Some(Kind::Child),
                Block::Call { tool, .. } => Some((self.app.parts.classify)(tool)),
                _ => None,
            })
            .collect();
        let end = report.answer.end.clone();
        // A finished block can replace or supply the deltas. Flush only the
        // suffix the checked answer confirms, never a failed attempt's tail.
        self.session.redact_copies(&mut report.text);
        let tail = match report.shown {
            _ if self.defer_preview() || report.error.is_some() || report.text.is_empty() => None,
            Some(shown) => self
                .session
                .stored_text(&report.text)
                .strip_prefix(&shown)
                .filter(|rest| !rest.is_empty())
                .map(str::to_owned),
            // Keep the existing block-only preview policy.
            None if !self.app.parts.hidden.is_empty() => {
                Some(self.session.stored_text(&report.text))
            }
            None => None,
        };
        // Validation can run product code. A stop during that work still
        // accounts for the attempt, without accepting its answer or calls.
        if self.stop.token.is_cancelled() {
            self.cut_receipt = report.receipt;
            return Ok(());
        }
        let mut entries = Vec::new();
        if let Some(r) = report.receipt.take() {
            entries.push(Entry::Used(Box::new(r)));
        }
        entries.push(Entry::Answer {
            request: number,
            attempt: try_no,
            answer: report.answer,
        });
        let event = if end == Some(Stop::CutOff) {
            Input::CutOff { attempt, kinds }
        } else if let Some(error) = report.error {
            self.model_failure(error)
        } else if end == Some(Stop::Calls) {
            Input::Called { attempt, kinds }
        } else {
            self.hold_answer().await?;
            self.answer = Some(report.text);
            Input::Answered { attempt }
        };
        self.transition(event, entries).await?;
        if let Some(text) = tail {
            self.feed
                .transient(self.session.run(), EventKind::Text(text));
        }
        Ok(())
    }

    pub(super) fn model_failure(&mut self, error: ModelError) -> Input {
        let error = match error {
            ModelError::Later { after_ms } => {
                self.delay = crate::retry_ms(self.run.fails, after_ms);
                Failure::Later
            }
            ModelError::TooLong => {
                if self.run.compacted {
                    self.failure("The shortened request still exceeds the model context.".into());
                }
                Failure::TooLong
            }
            ModelError::Fatal(reason) | ModelError::Refused(reason) => {
                self.failure(self.session.stored_text(&reason));
                Failure::Fatal
            }
            ModelError::BudgetDeferred(reason) => {
                self.failure(format!("Background model deferred by budget ({reason:?})."));
                Failure::Fatal
            }
            ModelError::Cancelled => Failure::Fatal,
        };
        Input::Failed {
            attempt: self.run.attempt,
            error,
        }
    }
}
