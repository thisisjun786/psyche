// SPDX-License-Identifier: MIT
//! A PostgreSQL commit seat. A name identifies one independent journal.
use psyche_outlets::{BoxFuture, commit::*};
use psyche_runtime::{
    SessionSeat,
    drive::{Disposition, DriverSeat},
};
use psyche_types::{At, Json, Owner, SourceRef};
use tokio::{
    sync::Mutex,
    time::{Duration, timeout},
};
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
    client: Mutex<Session>,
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

const WAIT: Duration = Duration::from_secs(8);

struct Session {
    client: Client,
    driver: tokio::task::JoinHandle<std::result::Result<(), tokio_postgres::Error>>,
    discard: bool,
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

async fn connect(config: &Config) -> Result<Session> {
    timeout(WAIT, async {
        let (client, connection) = config.connect(NoTls).await.map_err(db)?;
        let session = Session {
            client,
            driver: tokio::spawn(connection),
            discard: false,
        };
        session
            .batch_execute("SET lock_timeout='3s'; SET idle_in_transaction_session_timeout='30s'")
            .await
            .map_err(db)?;
        Ok(session)
    })
    .await
    .map_err(|_| Unsure("PostgreSQL connection timed out".into()))?
}

async fn begin(client: &mut Client) -> Result<Transaction<'_>> {
    let tx = client
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::ReadCommitted)
        .start()
        .await
        .map_err(db)?;
    tx.batch_execute("SET LOCAL synchronous_commit=on")
        .await
        .map_err(db)?;
    Ok(tx)
}

const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/001.sql"),
    include_str!("../migrations/002.sql"),
    include_str!("../migrations/003.sql"),
];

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
    pub async fn open(mut config: Config, name: &str) -> Result<Self> {
        // Detect a half-open TCP connection without limiting active SQL work.
        config
            .connect_timeout(WAIT)
            .keepalives(true)
            .keepalives_idle(Duration::from_secs(10))
            .keepalives_interval(Duration::from_secs(3))
            .keepalives_retries(3)
            .tcp_user_timeout(Duration::from_secs(20));
        let mut client = connect(&config).await?;
        let tx = begin(&mut client.client).await?;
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

    async fn connection(&self) -> Result<tokio::sync::MutexGuard<'_, Session>> {
        let mut client = timeout(WAIT, self.client.lock())
            .await
            .map_err(|_| Unsure("PostgreSQL handle busy".into()))?;
        if client.discard || client.is_closed() {
            *client = connect(&self.config).await?;
        }
        Ok(client)
    }

    // Every writer takes the same row before reading mutable state. Subsequent
    // statements see the preceding commit, even when the lock had to wait.
    async fn writer<'a>(&self, session: &'a mut Session) -> Result<Transaction<'a>> {
        // Never reuse an interrupted lock acquisition, including cancellation.
        session.discard = true;
        let result = timeout(WAIT, async {
            let tx = begin(&mut session.client).await?;
            tx.query_one(
                "SELECT id FROM psyche_seat.seats WHERE id=$1 FOR UPDATE",
                &[&self.id],
            )
            .await
            .map_err(db)?;
            Ok(tx)
        })
        .await
        .unwrap_or_else(|_| Err(Unsure("PostgreSQL seat lock timed out".into())));
        if result.is_err() {
            session.driver.abort();
        } else {
            session.discard = false;
        }
        result
    }
}
