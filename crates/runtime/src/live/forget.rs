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

/// Takes back a line of `session`: the seat first, then the journal. `tasks` are the
/// sources behind the first words of a delegated session, empty for any other.
///
/// # Errors
/// A crash or an error after the seat's part leaves all new claims fenced. Retrying
/// the same call completes a missing journal entry without duplicating it.
pub async fn withdraw<S: Store>(
    seat: &dyn SessionSeat,
    session: &mut Session<S>,
    tasks: &[SourceRef],
    source: SourceRef,
) -> Result<(), Error> {
    seat.withdraw_source(&source.id)
        .await
        .map_err(|e| Error::Failure(e.0))?;
    sync(seat, session, tasks, Some(source)).await
}

async fn sync<S: Store>(
    seat: &dyn SessionSeat,
    session: &mut Session<S>,
    tasks: &[SourceRef],
    source: Option<SourceRef>,
) -> Result<(), Error> {
    let items = session.items()?;
    let known = crate::host::history::known(&items);
    let mut affected = crate::host::history::sources(&items, &known);
    affected.extend(crate::host::history::word_sources(session, &items, &known));
    affected.extend(source.iter().cloned());
    affected.sort();
    affected.dedup();
    let mut fallen = crate::host::fallen(seat, &affected)
        .await
        .map_err(|e| Error::Failure(e.0))?;
    // The first arrival in a child is the delegated task. Treat it as
    // one sourced line, just like a note that cites several sources.
    if !tasks.is_empty()
        && let Some(task) = items.iter().find(|i| matches!(i.event, Entry::Words(_)))
        && !crate::host::fallen(seat, tasks)
            .await
            .map_err(|e| Error::Failure(e.0))?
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
    let entries = fallen
        .into_iter()
        .filter(|s| !known.contains(s))
        .map(|source| Entry::Withdrawn { source })
        .collect();
    session.record_batch(entries).await?;
    Ok(())
}

impl Driver {
    pub(super) async fn forget(&mut self, source: SourceRef) -> Result<(), Error> {
        let seat = self
            .app
            .parts
            .seat
            .as_ref()
            .ok_or(Error::Invalid("forget requires a commit seat"))?;
        withdraw(
            seat.as_ref(),
            &mut self.session,
            &self.app.task_sources,
            source,
        )
        .await
    }

    // Repair the seat-to-journal gap before exposing a reopened session.
    pub(super) async fn sync_withdrawals(&mut self) -> Result<(), Error> {
        let Some(seat) = self.app.parts.seat.as_ref() else {
            return Ok(());
        };
        sync(
            seat.as_ref(),
            &mut self.session,
            &self.app.task_sources,
            None,
        )
        .await
    }
}
