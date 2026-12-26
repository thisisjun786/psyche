// SPDX-License-Identifier: MIT
//! A PostgreSQL commit seat. A name identifies one independent journal.
use psyche_outlets::{BoxFuture, commit::*};
use psyche_runtime::{
    SessionSeat,
    drive::{Disposition, DriverSeat},
};
use psyche_types::{At, Json, Owner, SourceRef};
use tokio::sync::Mutex;
use tokio_postgres::{Client, Config, NoTls, Transaction};

mod claim;
mod finish;
mod read;
mod sources;

type Result<T> = std::result::Result<T, Unsure>;
type Policy = dyn Fn(&str, &Owner, &str) -> bool + Send + Sync;

/// One connection per handle. Independent handles coordinate in PostgreSQL.
pub struct PostgresSeat {
    config: Config,
    client: Mutex<Client>,
    id: i64,
    allows: Box<Policy>,
}

// Keep diagnostics useful without exposing configuration, keys or record bodies.
fn db(error: tokio_postgres::Error) -> Unsure {
    let code = error.code().map_or("connection or protocol", |c| c.code());
    Unsure(format!("PostgreSQL seat error ({code})"))
}

fn owner(who: &Owner) -> [&str; 3] {
    [who.product(), who.person(), who.agent()]
}

fn invalid(step: &Step) -> bool {
    step.key.0.contains('\0')
        || step.engine.contains('\0')
        || owner(&step.owner).iter().any(|s| s.contains('\0'))
        || step.basis.iter().any(|s| s.id.contains('\0'))
}

fn bits(n: u64) -> i64 {
    i64::from_be_bytes(n.to_be_bytes())
}

fn number(n: i64) -> u64 {
    u64::from_be_bytes(n.to_be_bytes())
}

fn refs(list: &[SourceRef]) -> (Vec<&str>, Vec<i64>) {
    list.iter()
        .map(|s| (s.id.as_str(), bits(s.revision)))
        .unzip()
}

async fn connect(config: &Config) -> Result<Client> {
    let (client, connection) = config.connect(NoTls).await.map_err(db)?;
    // The driver exits when the last client is dropped. The request awaiting
    // a response receives the connection error, including during COMMIT.
    tokio::spawn(connection);
    Ok(client)
}

const MIGRATIONS: &[&str] = &[include_str!("../migrations/001.sql")];

async fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.batch_execute("SELECT pg_advisory_xact_lock(1886615909, 1936023924)")
        .await
        .map_err(db)?;
    tx.batch_execute(
        "CREATE SCHEMA IF NOT EXISTS psyche_seat;
         CREATE TABLE IF NOT EXISTS psyche_seat.migrations (version integer PRIMARY KEY)",
    )
    .await
    .map_err(db)?;
    let versions = tx
        .query(
            "SELECT version FROM psyche_seat.migrations ORDER BY version",
            &[],
        )
        .await
        .map_err(db)?;
    for (index, row) in versions.iter().enumerate() {
        let version: i32 = row.get(0);
        if version > i32::try_from(MIGRATIONS.len()).unwrap() {
            return Err(Unsure(format!(
                "newer PostgreSQL seat schema version {version}, supported through {}",
                MIGRATIONS.len()
            )));
        }
        if usize::try_from(version).ok() != Some(index + 1) {
            return Err(Unsure(
                "incomplete PostgreSQL seat migration history".into(),
            ));
        }
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(versions.len()) {
        tx.batch_execute(sql).await.map_err(db)?;
        tx.execute(
            "INSERT INTO psyche_seat.migrations VALUES ($1)",
            &[&i32::try_from(index + 1).unwrap()],
        )
        .await
        .map_err(db)?;
    }
    Ok(())
}

impl PostgresSeat {
    /// Use a trusted local socket or a private transport. Credentials are never logged.
    pub async fn open(config: Config, name: &str) -> Result<Self> {
        let mut client = connect(&config).await?;
        let tx = client.transaction().await.map_err(db)?;
        migrate(&tx).await?;
        tx.execute(
            "INSERT INTO psyche_seat.seats(name) SELECT $1::text
             WHERE NOT EXISTS (SELECT FROM psyche_seat.seats WHERE name=$1)",
            &[&name],
        )
        .await
        .map_err(db)?;
        let id = tx
            .query_one("SELECT id FROM psyche_seat.seats WHERE name=$1", &[&name])
            .await
            .map_err(db)?
            .get(0);
        tx.commit().await.map_err(db)?;
        Ok(Self {
            config,
            client: Mutex::new(client),
            id,
            allows: Box::new(|_, _, _| true),
        })
    }

    /// Install the same policy on every handle that can publish proposals.
    pub fn with_kind_policy(
        mut self,
        allows: impl Fn(&str, &Owner, &str) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.allows = Box::new(allows);
        self
    }

    async fn connection(&self) -> Result<tokio::sync::MutexGuard<'_, Client>> {
        let mut client = self.client.lock().await;
        if client.is_closed() {
            *client = connect(&self.config).await?;
        }
        Ok(client)
    }

    // Every writer takes the same row before reading mutable state. Subsequent
    // statements see the preceding commit, even when the lock had to wait.
    async fn writer<'a>(&self, client: &'a mut Client) -> Result<Transaction<'a>> {
        let tx = client
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::ReadCommitted)
            .start()
            .await
            .map_err(db)?;
        tx.query_one(
            "SELECT id FROM psyche_seat.seats WHERE id=$1 FOR UPDATE",
            &[&self.id],
        )
        .await
        .map_err(db)?;
        Ok(tx)
    }
}
