// SPDX-License-Identifier: AGPL-3.0-only
//! One way to connect to PostgreSQL, to begin a transaction and to bring a schema up
//! to date, for every adapter that keeps its records there. An adapter needs only
//! this crate for it and no other adapter.
use std::fmt;
use tokio::{
    task::JoinHandle,
    time::{Duration, timeout},
};
use tokio_postgres::{Client, Config, IsolationLevel, NoTls, Transaction};

/// How long an adapter waits for a connection or a lock.
pub const WAIT: Duration = Duration::from_secs(8);

/// PostgreSQL did not do it, or did not say. The text is safe to show.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Unavailable(pub String);

impl From<tokio_postgres::Error> for Unavailable {
    // Keep diagnostics useful without exposing configuration, keys or record
    // bodies. The driver's own text can quote a record.
    fn from(error: tokio_postgres::Error) -> Self {
        let code = error.code().map_or("connection or protocol", |c| c.code());
        Self(format!("PostgreSQL engine storage unavailable ({code})"))
    }
}

/// A connection that ends with its owner.
pub struct Session {
    pub client: Client,
    /// Abort it to cut the connection. The server takes an open transaction back.
    pub driver: JoinHandle<Result<(), tokio_postgres::Error>>,
    /// Work was cut short on it. Connect again instead of using it.
    pub discard: bool,
}

impl std::ops::Deref for Session {
    type Target = Client;
    fn deref(&self) -> &Client {
        &self.client
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

/// Connect over a trusted local socket or a private transport.
///
/// # Errors
/// Fails if PostgreSQL refuses or does not answer within [`WAIT`].
pub async fn connect(config: &Config) -> Result<Session, Unavailable> {
    timeout(WAIT, async {
        let (client, connection) = config.connect(NoTls).await?;
        let session = Session {
            client,
            driver: tokio::spawn(connection),
            discard: false,
        };
        session
            .batch_execute("SET lock_timeout='3s'; SET idle_in_transaction_session_timeout='30s'")
            .await?;
        Ok(session)
    })
    .await
    .map_err(|_| Unavailable("engine storage connection timed out".into()))?
}

/// Begin a `READ COMMITTED` transaction whose commit is on disk when it returns.
///
/// # Errors
/// Fails if PostgreSQL does.
pub async fn begin(client: &mut Client) -> Result<Transaction<'_>, Unavailable> {
    let tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()
        .await?;
    tx.batch_execute("SET LOCAL synchronous_commit=on").await?;
    Ok(tx)
}

/// `n` as PostgreSQL's `bigint`, which has no unsigned form. [`number`] takes it back.
#[must_use]
pub fn bits(n: u64) -> i64 {
    n.cast_signed()
}

#[must_use]
pub fn number(n: i64) -> u64 {
    n.cast_unsigned()
}

pub(crate) async fn holds(
    tx: &Transaction<'_>,
    test: impl fmt::Display,
) -> Result<bool, tokio_postgres::Error> {
    Ok(tx.query_one(&*format!("SELECT {test}"), &[]).await?.get(0))
}

/// Run the steps that `schema` lacks and note each in its table `migrations`. False
/// if its history is newer than `steps` or has a gap. The caller holds a lock of its
/// own, and nothing changes until it commits.
///
/// # Errors
/// Fails if PostgreSQL does.
pub async fn upgrade(
    tx: &Transaction<'_>,
    schema: &'static str,
    steps: &[&str],
) -> Result<bool, tokio_postgres::Error> {
    let mut done: Vec<i32> = Vec::new();
    if holds(
        tx,
        format!("to_regclass('{schema}.migrations') IS NOT NULL"),
    )
    .await?
    {
        let sql = format!("SELECT version FROM {schema}.migrations ORDER BY version");
        done.extend(
            tx.query(&*sql, &[])
                .await?
                .iter()
                .map(|row| row.get::<_, i32>(0)),
        );
    }
    let known: Vec<i32> = (1..).take(steps.len()).collect();
    if !known.starts_with(&done) {
        return Ok(false);
    }
    for (version, sql) in known.iter().zip(steps).skip(done.len()) {
        tx.batch_execute(sql).await?;
        let sql = format!("INSERT INTO {schema}.migrations VALUES ($1)");
        tx.execute(&*sql, &[version]).await?;
    }
    Ok(true)
}
