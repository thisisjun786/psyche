// SPDX-License-Identifier: AGPL-3.0-only
//! Where the conversations of a sessions folder are. A folder that is bound to
//! PostgreSQL keeps them there, next to its engine records, and any other folder
//! keeps them as files.
use crate::{cli::Exit, database, program::Failure, seat};
use psys_ledger_pg::{PostgresSeat, local_config};
use psys_outlets::store::StoreError;
use psys_session_journal::Sessions;
use psys_session_journal_pg::{Lease, PgJournals};
use std::{path::Path, sync::Arc};
use tokio_postgres::Config;

fn failed(error: StoreError) -> Failure {
    let cause = match error {
        StoreError::Taken => {
            "a conversation of this folder is still open in an earlier version of Psyche; close it first"
        }
        StoreError::Newer { .. } => "the conversations of this folder need a newer version",
        StoreError::Damaged { .. } | StoreError::Unsure(_) => {
            "cannot open the conversations of this folder in PostgreSQL"
        }
    };
    Failure::new(Exit::Session, cause)
}

/// Open the conversations of a bound folder, and move in those that an earlier
/// version left as files. This blocks the calling thread.
pub(crate) fn bound(
    config: Config,
    journal: &str,
    dir: &Path,
    lease: Option<Lease>,
) -> Result<Sessions, Failure> {
    let journals = PgJournals::open(config, journal, dir, lease).map_err(failed)?;
    let moved = journals.import_files().map_err(failed)?;
    if moved.sessions > 0 {
        eprintln!(
            "psyche: moved {} conversations into PostgreSQL. Their files stay with the ending .imported",
            moved.sessions
        );
    }
    for path in moved.kept {
        eprintln!(
            "psyche: this conversation file could not be moved into PostgreSQL and stays as it is: {}",
            path.display()
        );
    }
    Ok(journals.sessions())
}

/// The conversations of this folder for a command that opens no engine seat.
///
/// # Errors
/// Fails if the folder is bound to a database that is not set or does not answer.
pub fn of(dir: &Path) -> Result<Sessions, Failure> {
    if !seat::connected(dir) {
        return Ok(Sessions::at(dir));
    }
    let setting = database::chosen()?;
    let setting = setting.as_deref().and_then(|value| value.to_str());
    let setting = setting.ok_or_else(|| {
        Failure::new(
            Exit::Config,
            "this folder keeps its conversations in PostgreSQL; set PSYCHE_SEAT_POSTGRES",
        )
    })?;
    // The caller can be inside an executor, where waiting for another one panics.
    std::thread::scope(|scope| {
        let opening = scope.spawn(|| -> Result<Sessions, Failure> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let (address, lease) = if setting == database::MANAGED {
                let server = database::server()?;
                let (address, held) = runtime.block_on(database::lease(server))?;
                (address, Some(Arc::new(held) as Lease))
            } else {
                (setting.to_owned(), None)
            };
            let (config, _) = local_config(&address)
                .map_err(|_| Failure::new(Exit::Config, database::INVALID))?;
            let binding = seat::binding(&dir.join(seat::MARKER))?;
            // This also proves that the database is the one of this folder.
            let opened = runtime.block_on(PostgresSeat::open_journal(config.clone(), binding));
            let opened = match opened {
                Ok(opened) => opened,
                Err(_) => {
                    let full = runtime.block_on(database::full(&config));
                    return Err(full.unwrap_or_else(seat::foreign));
                }
            };
            let journal = opened
                .journal()
                .ok_or_else(|| failed(StoreError::Unsure(String::new())))?;
            bound(config, &journal.id, dir, lease)
        });
        opening
            .join()
            .unwrap_or_else(|_| Err(failed(StoreError::Unsure(String::new()))))
    })
}
