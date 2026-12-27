// SPDX-License-Identifier: MIT
use super::{driver::Driver, *};
use crate::drive::seat::FileSeat;
use psyche_record::Session;
use psyche_types::{Entry, SourceRef, Unsure};

/// Withdrawal is a runtime capability. Engines receive only `Commit`.
pub trait SessionSeat: Commit {
    /// Idempotent across restarts. This covers every revision of the ID.
    fn withdraw_source<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), Unsure>>;
}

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
                // No run to stop. Keep the owner channel open for an explicit
                // retry of this same idempotent withdrawal.
                Error::Failure("Withdrawal unconfirmed. Retry the same message.".into())
            }
        })?;
        self.sync_withdrawals(Some(source)).await
    }

    pub(super) async fn sync_withdrawals(
        &mut self,
        source: Option<SourceRef>,
    ) -> Result<(), Error> {
        if self.record_withdrawals(source).await? {
            self.purge_withdrawals().await?;
        }
        Ok(())
    }

    // Check the seat before publishing an opening. Its marker belongs to
    // the same durable batch as any staged recovery entries.
    pub(super) async fn record_withdrawals(
        &mut self,
        source: Option<SourceRef>,
    ) -> Result<bool, Error> {
        let Some(seat) = self.app.parts.seat.as_ref() else {
            return Ok(false);
        };
        record(
            &mut self.session,
            seat.as_ref(),
            source,
            &self.app.task_sources,
        )
        .await
    }

    // Reconcile even an existing marker: the previous process may have
    // died after committing it and before replacing any of the files.
    pub(super) async fn purge_withdrawals(&mut self) -> Result<(), Error> {
        let Some(seat) = self.app.parts.seat.as_ref() else {
            return Ok(());
        };
        if !purge(&mut self.session, seat.as_ref()).await? {
            return Ok(());
        }
        // Keep subscriber positions and approval decisions intact. Discard
        // transient previews, which can split a quote between deltas.
        let mut log = self.feed.log.lock().expect("event log");
        log.previews.clear();
        for (_, event) in &mut log.kept {
            match &mut event.kind {
                EventKind::ToolOutput { text, .. }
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
    task_sources: &[SourceRef],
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
    // The first arrival in a child is the delegated task. Treat it as
    // one sourced line, just like a note that cites several sources.
    if !task_sources.is_empty()
        && let Some(task) = items.iter().find(|i| matches!(i.event, Entry::Words(_)))
        && !crate::host::fallen(seat, task_sources)
            .await
            .map_err(|_| Error::Unavailable(Module::Mnemosyne))?
            .is_empty()
    {
        let line = session.line_source(task, 0);
        if !fallen.contains(&line) {
            fallen.push(line);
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
