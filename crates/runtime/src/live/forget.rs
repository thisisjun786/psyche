// SPDX-License-Identifier: AGPL-3.0-only
use super::{driver::Driver, *};
use crate::drive::seat::FileSeat;
use psys_session_journal::Session;
use psys_types::{Block, Cancel, Entry, SourceRef, Unsure};

mod waiting;
pub(super) use waiting::stopped;

pub use psys_outlets::seat::SessionSeat;

impl SessionSeat for FileSeat {
    fn withdraw_source<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move { self.withdraw(id) })
    }
}

impl Driver {
    pub(super) async fn forget(&mut self, source: SourceRef) -> Result<(), Error> {
        let seat = self
            .app
            .parts
            .seat
            .as_ref()
            .ok_or(Error::Invalid("forget requires a commit seat"))?;
        // A crash after this await must leave all new claims fenced. Retrying
        // the same call completes a missing journal entry without duplicating it.
        seat.withdraw_source(&source.id).await.map_err(|_| {
            if self.active {
                Error::Unavailable(Module::Mnemosyne)
            } else {
                // While idle, the owner can retry the same withdrawal in this session.
                Error::Failure("Withdrawal unconfirmed. Retry the same message.".into())
            }
        })?;
        self.sync_withdrawals(Some(source)).await
    }

    pub(super) async fn sync_withdrawals(
        &mut self,
        source: Option<SourceRef>,
    ) -> Result<(), Error> {
        // Finish a withdrawal the person asked for here, even if they stop now.
        let stop = match source {
            Some(_) => Cancel::default(),
            None => self.stop.token.clone(),
        };
        // Someone may have deleted messages, also through a tool of this turn.
        if self.session.take_edits().await? {
            self.clean_up()?;
        }
        // A stop can interrupt the rewrite after its marker is durable.
        let recorded = self.record(source, stop.clone()).await?;
        if !self.app.child {
            // Before anything else can fail or wait.
            let known = crate::host::history::known(self.session.items()?);
            self.app.shelf.lock().expect("shelf").withdraw(known);
        }
        if recorded || self.withdrawn()? > self.purged {
            self.purge(stop).await?;
        }
        Ok(())
    }

    // Check the seat before publishing an opening. Its marker belongs to
    // the same durable batch as any staged recovery entries.
    pub(super) async fn record_withdrawals(&mut self) -> Result<(), Error> {
        let stop = self.opening_stop();
        let result = self.record(None, stop.clone()).await;
        self.owe(&stop, result.map(drop))
    }

    // Reconcile even an existing marker: the previous process may have
    // died after committing it and before replacing any of the files.
    pub(super) async fn purge_withdrawals(&mut self) -> Result<(), Error> {
        let stop = self.opening_stop();
        let result = self.purge(stop.clone()).await;
        self.owe(&stop, result)
    }

    fn opening_stop(&self) -> Cancel {
        if self.app.child {
            self.stop.token.clone()
        } else {
            self.app.parts.opening_stop.clone()
        }
    }

    // A stop must still open the session, so that its end is recorded as a
    // stop. The next request repeats a check that this one left out.
    fn owe(&self, stop: &Cancel, result: Result<(), Error>) -> Result<(), Error> {
        match result {
            Err(error) if stop.is_cancelled() && error == stopped() => {
                self.stop.cancel();
                Ok(())
            }
            result => result,
        }
    }

    fn withdrawn(&self) -> Result<usize, Error> {
        Ok(crate::host::history::known(self.session.items()?).len())
    }

    async fn record(&mut self, source: Option<SourceRef>, stop: Cancel) -> Result<bool, Error> {
        let Some(seat) = self.storage(stop) else {
            return Ok(false);
        };
        record(&mut self.session, &seat, source, &self.app.task_sources)
            .await
            .map_err(|error| seat.cause(error))
    }

    async fn purge(&mut self, stop: Cancel) -> Result<(), Error> {
        let Some(seat) = self.storage(stop) else {
            return Ok(());
        };
        if !purge(&mut self.session, &seat)
            .await
            .map_err(|error| seat.cause(error))?
        {
            return Ok(());
        }
        self.purged = self.withdrawn()?;
        self.clean_up()
    }

    /// Take out of memory what the journal no longer holds.
    fn clean_up(&mut self) -> Result<(), Error> {
        // The journal has the clean copy of every end.
        self.tasks.reload();
        // Keep subscriber positions and approval decisions intact. Discard
        // transient previews, which can split a quote between deltas.
        // A result that repeated a withdrawn line is gone as a whole, and so
        // are the words that the model searched for.
        let mut quoted = std::collections::HashSet::new();
        let mut searched = std::collections::HashSet::new();
        // A provider can use a call ID again, so tell results apart by their item.
        for item in self.session.items()? {
            match &item.event {
                Entry::ToolResult { text, .. } | Entry::LateTool { text, .. }
                    if text == psys_session_journal::WITHDRAWN =>
                {
                    quoted.insert(item.seq);
                }
                Entry::Ended {
                    answer: Some(text), ..
                } if text == psys_session_journal::WITHDRAWN => {
                    quoted.insert(item.seq);
                }
                Entry::Answer { answer, .. } => {
                    let gone = psys_session_journal::WITHDRAWN;
                    let text = |block: &Block| matches!(block, Block::Text(text) if text == gone);
                    if answer.blocks.iter().any(text) {
                        quoted.insert(item.seq);
                    }
                    for block in &answer.blocks {
                        if let Block::Call { id, args, .. } = block
                            && args.0 == psys_session_journal::MASKED_ARGUMENTS
                        {
                            searched.insert((item.seq, id.as_str()));
                        }
                    }
                }
                _ => {}
            }
        }
        let mut log = self.feed.log.lock().expect("event log");
        log.previews.retain(|(_, event)| {
            !matches!(
                event.kind,
                EventKind::Text(_) | EventKind::ToolProgress { .. }
            )
        });
        for (_, event) in &mut log.kept {
            match &mut event.kind {
                EventKind::ToolOutput { text, .. }
                | EventKind::Progress { text }
                | EventKind::Ended {
                    answer: Some(text), ..
                } if event.seq.is_some_and(|seq| quoted.contains(&seq)) => {
                    *text = psys_session_journal::WITHDRAWN.into();
                }
                EventKind::ToolStarted {
                    call_id,
                    call,
                    proposed,
                } if searched.contains(&(*proposed, call_id.as_str())) => {
                    call.args = psys_session_journal::MASKED_ARGUMENTS.into();
                }
                EventKind::ToolOutput { text, .. }
                | EventKind::Progress { text }
                | EventKind::Ended {
                    answer: Some(text), ..
                }
                | EventKind::Failure(text) => self.session.redact_copies(text),
                EventKind::Question { call, .. } | EventKind::ToolStarted { call, .. } => {
                    self.session.redact_call(call);
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Withdraw a specific user arrival under its existing writer lock, without
/// reviving any outstanding model request, tool, or child session.
pub async fn forget_message<S: Store>(
    session: &mut Session<S>,
    seat: &dyn SessionSeat,
    seq: u64,
) -> Result<(), Error> {
    let item = session
        .items()?
        .iter()
        .find(|i| i.seq == seq && matches!(i.event, Entry::Words(_)))
        .ok_or(Error::Invalid("User message unavailable."))?;
    let source = session.line_source(item, 0);
    if !crate::host::history::known(session.items()?).contains(&source) {
        seat.withdraw_source(&source.id)
            .await
            .map_err(|_| Error::Unavailable(Module::Mnemosyne))?;
    }
    record(session, seat, Some(source), &[]).await?;
    purge(session, seat).await?;
    Ok(())
}

async fn record<S: Store>(
    session: &mut Session<S>,
    seat: &dyn SessionSeat,
    source: Option<SourceRef>,
    task_sources: &[Vec<SourceRef>],
) -> Result<bool, Error> {
    let items = session.items()?;
    let known = crate::host::history::known(items);
    let mut affected = crate::host::history::sources(items, &known);
    affected.extend(crate::host::history::word_sources(session, items, &known));
    affected.extend(source.iter().cloned());
    affected.sort();
    affected.dedup();
    let mut fallen = crate::host::fallen(seat, &affected)
        .await
        .map_err(|_| Error::Unavailable(Module::Mnemosyne))?;
    // The first arrival in each run of a child is a delegated task. Treat it
    // as one sourced line, just like a note that cites several sources.
    let opened = items.first().map_or(0, |i| i.run.0);
    for (run, cited) in (opened..).zip(task_sources) {
        if !cited.is_empty()
            && let Some(task) = items
                .iter()
                .find(|i| i.run.0 == run && matches!(i.event, Entry::Words(_)))
            && !crate::host::fallen(seat, cited)
                .await
                .map_err(|_| Error::Unavailable(Module::Mnemosyne))?
                .is_empty()
        {
            let line = session.line_source(task, 0);
            if !fallen.contains(&line) {
                fallen.push(line);
            }
        }
    }
    if source.as_ref().is_some_and(|s| !fallen.contains(s)) {
        return Err(Error::Invalid("seat did not confirm withdrawal"));
    }
    let entries: Vec<_> = fallen
        .into_iter()
        .filter(|s| !known.contains(s))
        .map(|source| Entry::Withdrawn { source })
        .collect();
    let requested = source.is_some() || !entries.is_empty();
    session.record_batch(entries).await?;
    Ok(requested)
}

async fn purge<S: Store>(session: &mut Session<S>, seat: &dyn SessionSeat) -> Result<bool, Error> {
    let mut erased = crate::host::history::known(session.items()?);
    // A note in a different session can cite a fallen engine record
    // absent from the current session. Never publish unrelated IDs as
    // withdrawals in this journal.
    let mut after = 0;
    loop {
        let page = seat
            .fallen_since(after, 256)
            .await
            .map_err(|_| Error::Unavailable(Module::Mnemosyne))?;
        if page.is_empty() {
            break;
        }
        for (seq, source) in page {
            if seq <= after {
                return Err(StoreError::Unsure("invalid withdrawal cursor".into()).into());
            }
            after = seq;
            erased.insert(source);
        }
    }
    if erased.is_empty() {
        return Ok(false);
    }
    session
        .purge_withdrawals(&erased.into_iter().collect::<Vec<_>>())
        .await?;
    Ok(true)
}
