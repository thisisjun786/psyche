// SPDX-License-Identifier: MIT
//! A PostgreSQL commit seat. A name identifies one independent journal.
use psyche_outlets::{BoxFuture, commit::*};
use psyche_runtime::{
    SessionSeat,
    drive::{Disposition, DriverSeat},
};
use psyche_types::{At, Json, Owner, SourceRef};
use std::sync::Arc;
use tokio::{
    sync::Mutex,
    time::{Duration, timeout},
};
use tokio_postgres::{Client, Config, NoTls, Transaction};

mod claim;
mod finish;
mod local;
pub use local::local_config;
mod read;
mod sources;

type Result<T> = std::result::Result<T, Unsure>;
type Policy = dyn Fn(&str, &Owner, &str) -> bool + Send + Sync;
type WithdrawalLog = dyn Fn(&str, &str, &str) -> std::io::Result<()> + Send + Sync;

/// One connection per handle. Independent handles coordinate in PostgreSQL.
pub struct PostgresSeat {
    config: Config,
    client: Mutex<Session>,
    id: i64,
    journal: Option<Journal>,
    allows: Box<Policy>,
    withdrawal_log: Option<Arc<WithdrawalLog>>,
}

// Keep diagnostics useful without exposing configuration, keys or record bodies.
fn db(error: tokio_postgres::Error) -> Unsure {
    let code = error.code().map_or("connection or protocol", |c| c.code());
    Unsure(format!("PostgreSQL engine storage unavailable ({code})"))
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
    .map_err(|_| Unsure("engine storage connection timed out".into()))?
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
    include_str!("../migrations/004.sql"),
    include_str!("../migrations/005.sql"),
    include_str!("../migrations/006.sql"),
    include_str!("../migrations/007_memory.sql"),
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

#[derive(Clone)]
pub struct Journal {
    pub id: String,
    pub token: String,
}

impl Journal {
    async fn lookup(&self, client: &Client) -> Result<i64> {
        client
            .query_opt(
                "SELECT s.id FROM psyche_seat.seats s JOIN psyche_seat.journals j ON j.seat=s.id
                 WHERE s.name=$1 AND j.token::text=$2",
                &[&self.id, &self.token],
            )
            .await
            .map_err(db)?
            .map(|row| row.get(0))
            .ok_or_else(|| Unsure("engine storage journal does not match this folder".into()))
    }
}

enum Open<'a> {
    Named(&'a str),
    Create,
    Resume(Journal),
}

enum LedgerCheck<'a> {
    OnWithdrawal,
    OnOpen(Option<&'a str>),
}

enum WriteLock {
    Seat,
    RecoveryThenSeat,
}

impl PostgresSeat {
    /// Bring an installation's schema up to this version in one transaction.
    /// A failure leaves the earlier schema. A newer schema is refused.
    pub async fn migrate(config: Config) -> Result<()> {
        let mut session = connect(&config).await?;
        let tx = begin(&mut session.client).await?;
        migrate(&tx).await?;
        tx.commit().await.map_err(db)
    }

    /// Run the seat migrations on a fresh recovery target without creating a seat.
    pub async fn prepare(config: Config) -> Result<()> {
        let mut session = connect(&config).await?;
        let tx = begin(&mut session.client).await?;
        migrate(&tx).await?;
        let occupied: bool = tx
            .query_one(
                "SELECT EXISTS (SELECT FROM psyche_seat.seats)
                     OR EXISTS (SELECT FROM psyche_seat.recovery)",
                &[],
            )
            .await
            .map_err(db)?
            .get(0);
        if occupied {
            return Err(Unsure("seat recovery target is not empty".into()));
        }
        tx.commit().await.map_err(db)
    }

    /// Use a trusted local socket or a private transport. Credentials are never logged.
    pub async fn open(config: Config, name: &str) -> Result<Self> {
        Self::bootstrap(config, Open::Named(name), LedgerCheck::OnWithdrawal).await
    }

    /// Create a new application journal, or require an exact existing binding.
    pub async fn open_journal(config: Config, binding: Option<Journal>) -> Result<Self> {
        Self::bootstrap(
            config,
            binding.map_or(Open::Create, Open::Resume),
            LedgerCheck::OnWithdrawal,
        )
        .await
    }

    /// A host that records category changes outside PostgreSQL must use the
    /// enrolled ledger. Check before allocating even an empty journal.
    pub async fn open_journal_with_recovery(
        config: Config,
        binding: Option<Journal>,
        ledger: Option<&str>,
    ) -> Result<Self> {
        Self::bootstrap(
            config,
            binding.map_or(Open::Create, Open::Resume),
            LedgerCheck::OnOpen(ledger),
        )
        .await
    }

    /// Installation-local bridge for product rows and their transaction scope.
    /// This number alone grants no access. Obtain it again after reopening a seat.
    pub fn product_seat_id(&self) -> i64 {
        self.id
    }

    pub fn journal(&self) -> Option<&Journal> {
        self.journal.as_ref()
    }

    async fn bootstrap(mut config: Config, mode: Open<'_>, check: LedgerCheck<'_>) -> Result<Self> {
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
        if let LedgerCheck::OnOpen(ledger) = check
            && tx
                .query_opt(
                    "SELECT FROM psyche_seat.recovery WHERE ledger::text IS DISTINCT FROM $1",
                    &[&ledger],
                )
                .await
                .map_err(db)?
                .is_some()
        {
            return Err(Unsure(
                "the recovery ledger is missing or belongs to another installation".into(),
            ));
        }
        let (id, journal) = match mode {
            Open::Named(name) => {
                tx.execute(
                    "INSERT INTO psyche_seat.seats(name) SELECT $1::text
                     WHERE NOT EXISTS (SELECT FROM psyche_seat.seats WHERE name=$1)",
                    &[&name],
                )
                .await
                .map_err(db)?;
                let row = tx
                    .query_one(
                        "SELECT id FROM psyche_seat.seats s WHERE name=$1
                         AND NOT EXISTS (SELECT FROM psyche_seat.journals WHERE seat=s.id)",
                        &[&name],
                    )
                    .await
                    .map_err(db)?;
                (row.get(0), None)
            }
            Open::Create => {
                let row = tx
                    .query_one(
                        "WITH candidate AS (SELECT gen_random_uuid()::text AS name)
                         INSERT INTO psyche_seat.seats(name)
                         SELECT name FROM candidate c WHERE NOT EXISTS
                         (SELECT FROM psyche_seat.seats WHERE name=c.name)
                         RETURNING id,name",
                        &[],
                    )
                    .await
                    .map_err(db)?;
                let id: i64 = row.get(0);
                let token = tx
                    .query_one(
                        "INSERT INTO psyche_seat.journals(seat) VALUES($1) RETURNING token::text",
                        &[&id],
                    )
                    .await
                    .map_err(db)?
                    .get(0);
                (
                    id,
                    Some(Journal {
                        id: row.get(1),
                        token,
                    }),
                )
            }
            Open::Resume(binding) => (binding.lookup(tx.client()).await?, Some(binding)),
        };
        tx.commit().await.map_err(db)?;
        Ok(Self {
            config,
            client: Mutex::new(client),
            id,
            journal,
            allows: Box::new(|_, _, _| true),
            withdrawal_log: None,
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

    /// On enrolled databases, durably log (ledger UUID, seat name, root source ID)
    /// before commit. Reject mismatched ledgers and tolerate repeated requests.
    pub fn with_withdrawal_log(
        mut self,
        log: impl Fn(&str, &str, &str) -> std::io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.withdrawal_log = Some(Arc::new(log));
        self
    }

    async fn connection(&self) -> Result<tokio::sync::MutexGuard<'_, Session>> {
        let mut client = timeout(WAIT, self.client.lock())
            .await
            .map_err(|_| Unsure("engine storage busy".into()))?;
        if client.discard || client.is_closed() {
            let replacement = connect(&self.config).await?;
            if let Some(binding) = &self.journal
                && binding.lookup(&replacement).await? != self.id
            {
                return Err(Unsure("engine storage journal changed".into()));
            }
            *client = replacement;
        }
        Ok(client)
    }

    // Every writer takes the same row before reading mutable state. Subsequent
    // statements see the preceding commit, even when the lock had to wait.
    async fn writer<'a>(&self, session: &'a mut Session) -> Result<Transaction<'a>> {
        self.lock_writer(session, WriteLock::Seat).await
    }

    async fn lock_writer<'a>(
        &self,
        session: &'a mut Session,
        lock: WriteLock,
    ) -> Result<Transaction<'a>> {
        // Never reuse an interrupted lock acquisition, including cancellation.
        session.discard = true;
        let result = timeout(WAIT, async {
            let tx = begin(&mut session.client).await?;
            if let WriteLock::RecoveryThenSeat = lock {
                // Enrollment takes ACCESS EXCLUSIVE. Wait before locking the seat,
                // then read the binding in a fresh READ COMMITTED statement.
                tx.batch_execute("LOCK TABLE psyche_seat.recovery IN ACCESS SHARE MODE")
                    .await
                    .map_err(db)?;
            }
            tx.query_one(
                "SELECT id FROM psyche_seat.seats WHERE id=$1 FOR UPDATE",
                &[&self.id],
            )
            .await
            .map_err(db)?;
            Ok(tx)
        })
        .await
        .unwrap_or_else(|_| Err(Unsure("engine storage lock timed out".into())));
        if result.is_err() {
            session.driver.abort();
        } else {
            session.discard = false;
        }
        result
    }
}
