// SPDX-License-Identifier: MIT
use super::{driver::Driver, *};
use crate::drive::seat::FileSeat;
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
        seat.withdraw_source(&source.id)
            .await
            .map_err(|_| Error::Unavailable(Module::Mnemosyne))?;
        self.sync_withdrawals(Some(source)).await
    }

    // Repair the seat-to-journal gap before exposing a reopened session.
    pub(super) async fn sync_withdrawals(
        &mut self,
        source: Option<SourceRef>,
    ) -> Result<(), Error> {
        let Some(seat) = self.app.parts.seat.as_ref() else {
            return Ok(());
        };
        let items = self.session.items()?;
        let known = crate::host::history::known(items);
        let mut affected = crate::host::history::sources(items, &known);
        affected.extend(crate::host::history::word_sources(
            &self.session,
            items,
            &known,
        ));
        affected.extend(source.iter().cloned());
        affected.sort();
        affected.dedup();
        let mut fallen = crate::host::fallen(seat.as_ref(), &affected)
            .await
            .map_err(|_| Error::Unavailable(Module::Mnemosyne))?;
        // The first arrival in a child is the delegated task. Treat it as
        // one sourced line, just like a note that cites several sources.
        if !self.app.task_sources.is_empty()
            && let Some(task) = items.iter().find(|i| matches!(i.event, Entry::Words(_)))
            && !crate::host::fallen(seat.as_ref(), &self.app.task_sources)
                .await
                .map_err(|_| Error::Unavailable(Module::Mnemosyne))?
                .is_empty()
        {
            let line = self.session.line_source(task, 0);
            if !fallen.contains(&line) {
                fallen.push(line);
            }
        }
        if source.as_ref().is_some_and(|s| !fallen.contains(s)) {
            return Err(Error::Invalid("seat did not confirm withdrawal"));
        }
        let entries = fallen
            .into_iter()
            .filter(|s| !known.contains(s))
            .map(|source| Entry::Withdrawn { source })
            .collect();
        self.session.record_batch(entries).await?;
        Ok(())
    }
}
