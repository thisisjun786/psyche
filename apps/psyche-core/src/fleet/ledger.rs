// SPDX-License-Identifier: AGPL-3.0-only
//! Where the hub keeps its computers and jobs: in PostgreSQL if the settings name
//! one, and in a file otherwise.
use super::{certificate, failed};
use crate::{
    cli::Exit,
    database::{self, Database},
    git,
    program::Failure,
};
use psys_fleet::{
    Applied, BoxFuture, Change, Error, Ledger, hub::Hub, records::Policy, sqlite::SqliteLedger,
};
use psys_fleet_pg::FleetLedger;
use std::{
    fs::{self, File},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

const FILE: &str = "hub.db";
/// The file as it was when its records went to PostgreSQL.
const MOVED: &str = "hub.db.moved";
/// Says that the records are in PostgreSQL, so that a start without the setting
/// does not begin an empty hub.
const MARK: &str = "hub.postgres";
/// Shared by everyone who uses the file, and held alone to move the records.
const LOCK: &str = "ledger.lock";
const PATIENCE: Duration = Duration::from_secs(5);

/// A ledger with what has to last as long as it does.
struct Held<L, K>(L, K);

impl<L: Ledger, K: Send + Sync> Ledger for Held<L, K> {
    fn commit(&self, change: Change) -> BoxFuture<'_, Result<Applied, Error>> {
        self.0.commit(change)
    }
}

pub async fn hub(folder: &Path) -> Result<Hub, Failure> {
    let ledger: Arc<dyn Ledger> = if std::env::var_os(database::SETTING).is_some() {
        Arc::new(postgres(folder).await?)
    } else {
        Arc::new(file(folder)?)
    };
    Ok(Hub::new(ledger, Policy::default()))
}

fn lock(folder: &Path) -> Result<File, Failure> {
    let path = folder.join(LOCK);
    Ok(File::options().create(true).append(true).open(path)?)
}

fn file(folder: &Path) -> Result<Held<SqliteLedger, File>, Failure> {
    let lock = lock(folder)?;
    lock.try_lock_shared()
        .map_err(|_| failed("the records of this hub are moving to PostgreSQL. Try again"))?;
    let (path, mark) = (folder.join(FILE), folder.join(MARK));
    if mark.exists() && !path.exists() {
        return Err(Failure::new(
            Exit::Config,
            format!(
                "the computers and jobs of this hub are in PostgreSQL. Set {} as before, \
                 or remove {} to start with an empty hub",
                database::SETTING,
                mark.display()
            ),
        ));
    }
    let ledger = SqliteLedger::open(&path).map_err(failed)?;
    Ok(Held(ledger, lock))
}

async fn postgres(folder: &Path) -> Result<Held<FleetLedger, Database>, Failure> {
    let (database, config) = git::database().await?;
    // The name tells this hub from others in the same database.
    let certificate = certificate(folder)?;
    let name = certificate.pin().text();
    let ledger = FleetLedger::open(config, name).await.map_err(failed)?;
    if folder.join(FILE).exists() || !folder.join(MARK).exists() {
        take_over(folder, &ledger).await?;
    }
    Ok(Held(ledger, database))
}

/// Bring the records of the file along. A crash before the end repeats this.
async fn take_over(folder: &Path, ledger: &FleetLedger) -> Result<(), Failure> {
    let lock = lock(folder)?;
    let start = Instant::now();
    while lock.try_lock().is_err() {
        if start.elapsed() > PATIENCE {
            return Err(failed(format!(
                "a psyche fleet started without {} still uses the file of this hub. End it first",
                database::SETTING
            )));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let path = folder.join(FILE);
    let contents = if path.exists() {
        let file = SqliteLedger::open(&path).map_err(failed)?;
        Some(file.contents().map_err(failed)?)
    } else {
        None
    };
    let full = contents.as_ref().filter(|contents| !contents.is_empty());
    if let Some(contents) = full {
        ledger.adopt(contents).await.map_err(|error| {
            failed(format!(
                "the records in {} cannot move to PostgreSQL: {error}",
                path.display()
            ))
        })?;
    }
    File::create(folder.join(MARK))?.sync_all()?;
    if full.is_some() {
        fs::rename(&path, folder.join(MOVED))?;
    } else if contents.is_some() {
        fs::remove_file(&path)?;
    }
    Ok(())
}
