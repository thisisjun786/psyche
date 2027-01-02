// SPDX-License-Identifier: AGPL-3.0-only
use super::{
    driver::Driver,
    stream::{Attempt, Report},
    *,
};
use crate::host::session::Placement;
use psys_loop::{Event as Input, ModelError as Failure};
use psys_outlets::{model::Diagnostic, outlets::SelectNotes};
use psys_types::{Block, Cancel, Entry, ModelError, Stop};

// Signed and encrypted items belong to the provider that made them. Another
// may use the same model name, so a name alone cannot tell them apart. The
// encoder keeps only the visible text of an item without a model.
fn unbind(messages: &mut [psys_types::ConversationItem]) {
    for block in messages.iter_mut().flat_map(|m| &mut m.blocks) {
        match block {
            Block::Opaque { model, .. } => model.clear(),
            Block::Call { item_id, .. } => *item_id = None,
            _ => {}
        }
    }
}

/// What [`Driver::attempt`] needs besides the journal.
pub(super) struct Call {
    pub summary: Option<SummaryModel>,
    pub format: Format,
    pub request: psys_types::Request,
    pub reset: Option<psys_types::Reset>,
    /// Estimated tokens of the prompt.
    pub used: u64,
    pub number: u64,
    pub attempt: u64,
}

impl Driver {
    /// The runtime names the calls that open a session. The host judges the rest.
    pub(super) fn kind(&self, tool: &str, args: &str) -> Kind {
        if delegation::opens_session(tool) {
            Kind::Child
        } else {
            self.app.parts.kind(tool, args)
        }
    }

    /// Whether text waits until the run has ended safely. The words beside a
    /// tool call do not: the journal publishes them once their turn is saved.
    /// A screen that can mark an unfinished answer need not wait.
    pub(super) fn defer_preview(&self) -> bool {
        !self.app.parts.interactive_preview
            && (self.app.parts.seat.is_some() || self.app.health.engines().next().is_some())
    }

    async fn place_selected(
        &mut self,
        id: MessageId,
        policy: &dyn SelectNotes,
    ) -> Result<(), Error> {
        let app = self.app.clone();
        let restore = app.parts.plugs.restore.as_deref().unwrap_or(&|_, _| {});
        let mut placed = self.outlets().place_with(id, policy, restore).await?;
        if placed == Placement::UnavailableHistory {
            // Something the summary was made from is gone. Preparing a request
            // rebuilds that summary from the surviving originals.
            self.request().await?;
            placed = self.outlets().place_with(id, policy, restore).await?;
        }
        match placed {
            Placement::Recorded => Ok(()),
            Placement::NeedsCompaction => {
                Err(Error::Failure("the required notes do not fit".into()))
            }
            Placement::UnavailableHistory => Err(Error::Failure(
                "the history is not available to this audience".into(),
            )),
        }
    }

    async fn place(&mut self, id: MessageId) -> Result<(), Error> {
        let start = self.session.items()?.len();
        // A child hears no parent notes, so there is nothing to select.
        let selector = self.app.parts.selector.clone();
        match selector.filter(|_| !self.app.child) {
            Some(policy) => self.place_selected(id, policy.as_ref()).await?,
            None => self.outlets().place(id).await?,
        }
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
                    if self.app.parts.plugs.recalls(name)
                        && note.from.iter().all(|s| !gone.contains(s)) =>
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
        // A program reads no reminders.
        if self.app.script.is_none() {
            entries.extend(self.pivot()?);
        }
        if self.stop.token.is_cancelled() {
            return Ok(());
        }
        entries.extend(self.task_notes()?);
        self.transition(Input::Ready { attempt }, entries).await
    }
    pub(super) async fn send(&mut self, attempt: u64) -> Result<(), Error> {
        if let Some(code) = self.app.script.clone() {
            return self.step_script(&code).await;
        }
        if self.spins()? {
            self.failure(guards::SPINS.into());
            let error = psys_types::events::ModelError::Fatal;
            return self
                .transition(Input::Failed { attempt, error }, vec![])
                .await;
        }
        let (format, request, reset) = self.request().await?;
        if request
            .messages
            .last()
            .is_none_or(|m| m.role != psys_types::Role::User)
        {
            return Err(Error::Invalid("no input after previous answer"));
        }
        debug_assert_eq!(self.run.attempt, attempt);
        if self.compact.is_none() {
            match self.early_step(&request)? {
                compact::Step::Apply => return self.apply_early(attempt).await,
                compact::Step::Wait => {
                    self.waiting = Some(attempt);
                    return Ok(());
                }
                compact::Step::GoOn => {
                    self.summary = None;
                    return self.launch_model(format, request, reset, None);
                }
                compact::Step::None => {}
            }
        }
        let items = self.session.items()?;
        let asked = self.compact.as_deref();
        let (request, planned) = compact::plan_summary(
            (&self.app, self.session.key()),
            self.run.compacted,
            items,
            request,
            asked,
        )?;
        if planned.is_none() {
            self.compact = None;
        }
        if let Some(compact::Summary::Automatic(reduction)) = &planned {
            self.rank(reduction)?;
        }
        let early = if planned.is_none() && reset.is_none() {
            self.plan_early(&request)?
        } else {
            None
        };
        if planned.is_some() {
            self.discard_early();
        }
        if let Some(compact::Summary::Automatic(reduction)) = &planned {
            let cut = reduction.cut();
            self.quote(cut)?;
        }
        self.summary = match planned {
            Some(summary) => {
                let used = compact::prompt_tokens(self.session.items()?, &request, Some(&summary));
                let Some(whole) = self.fold_first(summary, &request, used)? else {
                    return Ok(());
                };
                Some(whole)
            }
            None => None,
        };
        let Some((reduction, prompt)) = early else {
            return self.launch_model(format, request, reset, None);
        };
        // The conversation goes first. Nothing about it waits for the summary.
        self.launch_model(format, request, reset, None)?;
        self.quote(reduction.cut())?;
        self.launch_early(format, reduction, prompt)
    }

    /// One send of the conversation, or of a summary made from it.
    pub(super) fn attempt(&self, items: &[psys_types::Item], call: Call) -> Attempt {
        let Call {
            summary,
            mut format,
            mut request,
            reset,
            used,
            number,
            attempt,
        } = call;
        let (model, window) = if let Some(route) = summary {
            let profile = &route.profile;
            request.model.clone_from(&profile.model);
            request.effort.clone_from(&profile.effort);
            request.thinking.clone_from(&profile.thinking);
            request.max_output = profile.max_output.unwrap_or(request.max_output);
            // Without a format of its own the route is the parent's connection.
            let home = self.app.link.as_ref().map(|link| link.home);
            if let Some(separate) = route.separate.or(home) {
                format = separate;
                unbind(&mut request.messages);
            }
            let window = self.app.parts.context_window.or(route.window);
            (route.model, window)
        } else {
            let window = self.app.window(self.session.key(), &request.model);
            (self.app.model(self.session.key()), window)
        };
        compact::fit_output(window, used, &mut request);
        Attempt {
            health: self.app.health.clone(),
            model,
            request,
            files: self.session.files(),
            format,
            reset,
            number,
            attempt,
            // A retry still has a preceding attempt for accounting, but
            // cannot use itself as the previous distinct cache breakpoint.
            previous: psys_outlets::usage::preceding(items).cloned(),
            breakpoint: if reset.is_none() {
                psys_outlets::replay::previous(items, self.session.run(), number).cloned()
            } else {
                None
            },
            timeout: self.timeout,
            stop: self.stop.token.clone(),
        }
    }

    pub(super) fn launch_model(
        &mut self,
        format: Format,
        request: psys_types::Request,
        reset: Option<psys_types::Reset>,
        override_items: Option<&[psys_types::Item]>,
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
        let used = compact::prompt_tokens(items, &request, self.summary.as_ref());
        let mut send = self.attempt(
            items,
            Call {
                summary: self
                    .summary
                    .as_ref()
                    .and_then(|_| self.app.parts.summary_for(self.session.key())),
                format,
                request,
                reset,
                used,
                number,
                attempt: try_no,
            },
        );
        self.session.mark_request();
        if let Some(compact::Summary::Folded(..)) = &self.summary {
            // A part continues no earlier request, so nothing of it is cached.
            send.breakpoint = None;
        }
        if let Some(compact::Summary::Overflow(_, accepted)) = &self.summary {
            // The refused suffix was never accepted as a cache breakpoint.
            send.previous = Some(accepted.clone());
            send.breakpoint.clone_from(&send.previous);
        }
        self.check_health()?;
        let feed = self.feed.clone();
        let defer_preview = self.defer_preview();
        let withdrawals = self.session.withdrawal_filter();
        let answering = self.summary.is_none();
        let id = self.session.run();
        let cancel = self.cancel.clone();
        let host = self.app.private.clone();
        self.flight = Some(tokio::spawn(async move {
            let _person = host.person();
            // A preview cannot be retracted if the seat or a required
            // engine fails while the model is still answering.
            let mut shown = None;
            let model = send.model.clone();
            let mut report = send
                .send(cancel, |piece| {
                    if defer_preview || !answering {
                        return;
                    }
                    // A withdrawal can arrive mid-stream. Wait for the
                    // complete, checked reply before showing another delta.
                    if withdrawals.requires_buffering() {
                        shown.get_or_insert_with(String::new);
                        return;
                    }
                    shown.get_or_insert_with(String::new).push_str(&piece);
                    if !piece.is_empty() {
                        feed.transient(id, EventKind::Text(piece));
                    }
                })
                .await;
            report.shown = shown;
            report.diagnostic = report.error.as_ref().and_then(|e| model.diagnostic(e));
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
        if let Some(step) = report.script.take() {
            return self.script_returned(step).await;
        }
        if let Err(error) = self.check_storage().await {
            if self.stopping(&error) {
                self.cut_receipt = report.receipt;
                return Ok(());
            }
            self.receipt(&mut report).await?;
            return Err(error);
        }
        if matches!(report.error, Some(ModelError::LocalPolicyBlock)) {
            // A restart must see the refusal together with any usage receipt.
            let entries = report
                .receipt
                .into_iter()
                .map(|r| Entry::Used(Box::new(r)))
                .collect();
            return self
                .transition(
                    Input::Failed {
                        attempt: self.run.attempt,
                        error: Failure::LocalPolicyBlock,
                    },
                    entries,
                )
                .await;
        }
        // Only a provider outage on a separate summary route can be deferred.
        // Failed local protection must never trigger a foreground retry.
        let summary_outage = self.summary.is_some() && self.app.parts.summarizes();
        let status = report.receipt.as_ref().and_then(|r| r.http_status);
        let status = status.and_then(http_reason);
        // Another connection's outage ends only the child that uses it.
        if self.app.link.is_some() && self.summary.is_none() && report.error.is_some() {
            self.trouble = report.diagnostic.or(status).map(|d| d.text);
            report.hide_reason();
        } else if (matches!(report.error, Some(ModelError::Fatal(_))) && !summary_outage)
            || (matches!(report.error, Some(ModelError::Later { .. }))
                && report.answer.end.is_none()
                && !(self.summary.as_ref()).is_some_and(compact::Summary::automatic)
                && !self.run.can_retry())
        {
            let stop = match &report.error {
                Some(ModelError::Later { .. }) => status.or(Some(Diagnostic {
                    text: "The model retry limit was reached.",
                    resumes: None,
                })),
                _ => report.diagnostic.or(status),
            };
            if !self.app.parts.outlive_outage {
                self.receipt(&mut report).await?;
                if let Some(stop) = stop {
                    self.app.health.gateway_stopped(stop.text, stop.resumes);
                }
                return Err(Error::Unavailable(Module::Gateway));
            }
            self.feed.transient(
                self.session.run(),
                EventKind::ModelUnavailable {
                    reason: stop.map(|stop| stop.text),
                    resumes: stop.and_then(|stop| stop.resumes),
                },
            );
            report.hide_reason();
        } else if self.summary.is_none()
            && matches!(report.error, Some(ModelError::Refused(_)))
            && let Some(reason) = report.diagnostic
        {
            self.feed
                .transient(self.session.run(), EventKind::ModelRefused(reason.text));
        }
        if let Some(summary) = self.summary.take() {
            return self.finish_summary(summary, report).await;
        }
        let attempt = self.run.attempt;
        let (number, try_no) = report
            .receipt
            .as_ref()
            .map_or((attempt, 1), |r| (r.request, r.attempt));
        if report.answer.end.is_none() && report.error.is_some() {
            // A failed stream is usage, never conversation history.
            report.answer.blocks.clear();
            if matches!(report.error, Some(ModelError::MalformedStream(_)))
                && let Some(reason) = report.diagnostic
            {
                report.answer.native_stop = Some(reason.text.into());
            }
        }
        let kinds: Vec<Kind> = report
            .answer
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Call { tool, args, .. } => Some(self.kind(tool, &args.0)),
                _ => None,
            })
            .collect();
        let end = report.answer.end.clone();
        let spoke = !report.text.is_empty();
        // A finished block can replace or supply the deltas. Flush only the
        // suffix the checked answer confirms, never a failed attempt's tail.
        self.session.redact_copies(&mut report.text);
        let mut tail = match report.shown {
            _ if self.defer_preview() || report.error.is_some() || report.text.is_empty() => None,
            // The recorded turn publishes the whole text as `Progress`.
            _ if end == Some(Stop::Calls) => None,
            Some(shown) => report
                .text
                .strip_prefix(&shown)
                .filter(|rest| !rest.is_empty())
                .map(str::to_owned),
            // An answer that came without deltas is previewed whole.
            None => Some(report.text.clone()),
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
        } else if let Some(reminder) = self.unchecked_end(attempt)? {
            // An answer without calls continues the run, on replay as well.
            entries.push(reminder);
            Input::Called { attempt, kinds }
        } else {
            let held = self.hold_open_work(attempt, &report.text).await?;
            if held.is_empty() {
                self.hold_answer().await?;
                self.answer = Some(report.text);
                Input::Answered { attempt }
            } else {
                // Continues the run in the same way.
                entries.extend(held);
                Input::Called { attempt, kinds }
            }
        };
        // The run goes on after words that looked like its answer. On a screen that
        // has shown them, the next ones start a paragraph of their own.
        if self.app.parts.interactive_preview
            && spoke
            && end != Some(Stop::Calls)
            && matches!(event, Input::Called { .. })
        {
            tail.get_or_insert_default().push_str("\n\n");
        }
        let first = self.run.acts.len();
        self.transition(event, entries).await?;
        // Only accepted calls allocate acts, in proposal order.
        let accepted = &self.run.acts[first..];
        for (offset, cause) in report.refused {
            if let Some((act, _)) = accepted.get(offset) {
                self.refused.insert(act.id, cause);
            }
        }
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
            ModelError::LocalPolicyBlock => Failure::LocalPolicyBlock,
            ModelError::MalformedStream(_) => {
                self.delay = crate::retry_ms(self.run.fails, None);
                Failure::MalformedStream
            }
            ModelError::TooLong => {
                if self.run.compacted {
                    self.failure("The shortened request still exceeds the model context.".into());
                }
                Failure::TooLong
            }
            ModelError::Fatal(reason) | ModelError::Refused(reason) => {
                self.failure(reason);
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

/// What an HTTP status alone says about a failure that the model cannot explain
/// itself. The words of the provider stay out.
fn http_reason(status: u16) -> Option<Diagnostic> {
    let text = match status {
        401 => {
            "The model service did not accept the key or sign-in (HTTP 401). Check the API key, or sign in again."
        }
        402 => {
            "This model service has no credits or balance left (HTTP 402). Add credits there, or choose another model."
        }
        403 => {
            "The model service does not allow this account to use the model (HTTP 403). Check the rights of the key, or choose another model."
        }
        404 => {
            "The model service does not know this address or model (HTTP 404). Check the address and the model name."
        }
        429 => {
            "The model service turned every attempt down because its usage or rate limit is reached (HTTP 429). Wait, or choose another model."
        }
        500..=599 => {
            "The model service has a problem of its own (HTTP 5xx), so the key and the settings are not the cause. Try again later, or choose another model."
        }
        _ => return None,
    };
    Some(Diagnostic {
        text,
        resumes: None,
    })
}
