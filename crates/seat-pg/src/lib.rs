// SPDX-License-Identifier: AGPL-3.0-only
//! A PostgreSQL commit seat. A name identifies one independent journal.
use psys_outlets::{
    BoxFuture,
    commit::*,
    seat::{Disposition, DriverSeat, SessionSeat, SourceSeat},
};
use psys_storage::{
    pg::{self, Session, WAIT, bits, number},
    schema, wal,
};
use psys_types::{At, Json, Owner, SourceRef};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::{
    sync::Mutex,
    time::{Duration, timeout},
};
use tokio_postgres::{Client, Config, GenericClient, Row, Statement, Transaction, types::ToSql};

pub mod backend;
mod claim;
mod contents;
pub mod files;
mod finish;
mod local;
pub use local::local_config;
mod projection;
pub use projection::PgProjection;
mod read;
mod receipts;
pub use receipts::{LedgerAttempts, LedgerReceipts};
mod sources;

type Result<T> = std::result::Result<T, Unsure>;
type Policy = dyn Fn(&str, &Owner, &str) -> bool + Send + Sync;
type WithdrawalLog = dyn Fn(&str, &str, &str) -> std::io::Result<()> + Send + Sync;

type Params<'a> = &'a [&'a (dyn ToSql + Sync)];

/// Session-local prepared statements. Dropped atomically whenever the
/// underlying connection is replaced or discarded.
struct Statements(HashMap<&'static str, Statement>);

impl Statements {
    fn new() -> Self {
        Self(HashMap::new())
    }

    async fn get(&mut self, client: &impl GenericClient, sql: &'static str) -> Result<Statement> {
        if let Some(stmt) = self.0.get(sql) {
            return Ok(stmt.clone());
        }
        let stmt = client.prepare(sql).await.map_err(db)?;
        self.0.insert(sql, stmt.clone());
        Ok(stmt)
    }

    async fn query(
        &mut self,
        client: &impl GenericClient,
        sql: &'static str,
        params: Params<'_>,
    ) -> Result<Vec<Row>> {
        let stmt = self.get(client, sql).await?;
        client.query(&stmt, params).await.map_err(db)
    }

    async fn query_one(
        &mut self,
        client: &impl GenericClient,
        sql: &'static str,
        params: Params<'_>,
    ) -> Result<Row> {
        let stmt = self.get(client, sql).await?;
        client.query_one(&stmt, params).await.map_err(db)
    }

    async fn query_opt(
        &mut self,
        client: &impl GenericClient,
        sql: &'static str,
        params: Params<'_>,
    ) -> Result<Option<Row>> {
        let stmt = self.get(client, sql).await?;
        client.query_opt(&stmt, params).await.map_err(db)
    }

    async fn execute(
        &mut self,
        client: &impl GenericClient,
        sql: &'static str,
        params: Params<'_>,
    ) -> Result<u64> {
        let stmt = self.get(client, sql).await?;
        client.execute(&stmt, params).await.map_err(db)
    }
}

struct Connection {
    session: Session,
    statements: Statements,
}

impl Connection {
    fn new(session: Session) -> Self {
        Self {
            session,
            statements: Statements::new(),
        }
    }
}

/// Guards a checked-out connection so any error or mid-flight cancellation
/// discards both the session and its prepared statements.
struct Lease<'a> {
    conn: tokio::sync::MutexGuard<'a, Connection>,
    keep: bool,
}

impl Lease<'_> {
    fn parts(&mut self) -> (&mut Session, &mut Statements) {
        let conn = &mut *self.conn;
        (&mut conn.session, &mut conn.statements)
    }

    fn keep(&mut self) {
        self.keep = true;
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        if !self.keep {
            self.conn.session.discard = true;
            self.conn.session.driver.abort();
        }
    }
}

/// One connection per handle. Independent handles coordinate in PostgreSQL.
pub struct PostgresSeat {
    config: Config,
    client: Mutex<Connection>,
    id: i64,
    journal: Option<Journal>,
    allows: Box<Policy>,
    withdrawal_log: Option<Arc<WithdrawalLog>>,
    checkpoint: Arc<Checkpoint>,
}

fn db(error: tokio_postgres::Error) -> Unsure {
    Unsure(pg::Unavailable::from(error).0)
}

async fn connect(config: &Config) -> Result<Session> {
    pg::connect(config).await.map_err(|error| Unsure(error.0))
}

async fn begin(client: &mut Client) -> Result<Transaction<'_>> {
    pg::begin(client).await.map_err(|error| Unsure(error.0))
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

fn refs(list: &[SourceRef]) -> (Vec<&str>, Vec<i64>) {
    list.iter()
        .map(|s| (s.id.as_str(), bits(s.revision)))
        .unzip()
}

fn join_refs(ids: Vec<String>, revisions: Vec<i64>) -> Vec<SourceRef> {
    ids.into_iter()
        .zip(revisions)
        .map(|(id, revision)| SourceRef {
            id,
            revision: number(revision),
        })
        .collect()
}

fn schema_err(error: schema::Error) -> Unsure {
    match error {
        schema::Error::Database(error) => db(error),
        error => Unsure(error.to_string()),
    }
}

/// How long a withdrawal waits for its checkpoint. Slower ones go on alone.
const CHECKPOINT_WAIT: Duration = Duration::from_millis(500);

/// One checkpoint covers every withdrawal that committed before it began.
#[derive(Default)]
struct Checkpoint {
    due: AtomicBool,
    running: Mutex<()>,
}

async fn migrate(tx: &Transaction<'_>) -> Result<()> {
    schema::install(tx).await.map_err(schema_err)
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
            client: Mutex::new(Connection::new(client)),
            id,
            journal,
            allows: Box::new(|_, _, _| true),
            withdrawal_log: None,
            checkpoint: Arc::default(),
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

    async fn connection(&self) -> Result<Lease<'_>> {
        let mut conn = timeout(WAIT, self.client.lock())
            .await
            .map_err(|_| Unsure("engine storage busy".into()))?;
        if conn.session.discard || conn.session.is_closed() {
            let replacement = connect(&self.config).await?;
            if let Some(binding) = &self.journal
                && binding.lookup(&replacement).await? != self.id
            {
                return Err(Unsure("engine storage journal changed".into()));
            }
            *conn = Connection::new(replacement);
        }
        Ok(Lease { conn, keep: false })
    }

    async fn query(&self, sql: &'static str, params: Params<'_>) -> Result<Vec<Row>> {
        let mut lease = self.connection().await?;
        let (session, stmts) = lease.parts();
        let rows = stmts.query(&session.client, sql, params).await?;
        lease.keep();
        Ok(rows)
    }

    async fn query_opt(&self, sql: &'static str, params: Params<'_>) -> Result<Option<Row>> {
        let mut lease = self.connection().await?;
        let (session, stmts) = lease.parts();
        let row = stmts.query_opt(&session.client, sql, params).await?;
        lease.keep();
        Ok(row)
    }

    // Every writer takes the same row before reading mutable state. Subsequent
    // statements see the preceding commit, even when the lock had to wait.
    async fn writer<'a>(
        &self,
        lease: &'a mut Lease<'_>,
    ) -> Result<(Transaction<'a>, &'a mut Statements)> {
        self.lock_writer(lease, WriteLock::Seat).await
    }

    async fn lock_writer<'a>(
        &self,
        lease: &'a mut Lease<'_>,
        lock: WriteLock,
    ) -> Result<(Transaction<'a>, &'a mut Statements)> {
        let (session, stmts) = lease.parts();
        timeout(WAIT, async {
            let tx = begin(&mut session.client).await?;
            if let WriteLock::RecoveryThenSeat = lock {
                // Enrollment takes ACCESS EXCLUSIVE. Wait before locking the seat,
                // then read the binding in a fresh READ COMMITTED statement.
                tx.batch_execute("LOCK TABLE psyche_seat.recovery IN ACCESS SHARE MODE")
                    .await
                    .map_err(db)?;
            }
            stmts
                .query_one(
                    &tx,
                    "SELECT id FROM psyche_seat.seats WHERE id=$1 FOR UPDATE",
                    &[&self.id],
                )
                .await?;
            Ok((tx, stmts))
        })
        .await
        .unwrap_or_else(|_| Err(Unsure("engine storage lock timed out".into())))
    }
}
