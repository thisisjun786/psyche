// SPDX-License-Identifier: AGPL-3.0-only
//! The rows of the clock, deliveries and approvals ([`psys_outlets::rows`]) in PostgreSQL, next to the product's own.
//!
//! - [`PgStore`] has a connection of its own. Every commit is on disk when it
//!   returns, so deliveries can be sent through it.
//! - [`TxStore`] writes in a transaction that the product has open. A schedule or
//!   a message then stands exactly if the product's own rows do. It is not
//!   durable before that commit, and nothing is sent through it.
//!
//! Both read and write the same rows under the same name, and row security keeps
//! them from the rows of every other name.
//!
//! The owner of the database installs the tables with [`PgStore::migrate`] and lets
//! a login use one store with [`PgStore::grant`]. That login needs no other right.
//!
//! [`PgStore::made_from`] ties a record to its source, and the withdrawal of the
//! source removes it. A backup holds the records. The first opening after a restore
//! makes sure that nothing in them happens for a second time.
use crate::LedgerAttempts;
pub use psys_outlets::rows::Subject;
use psys_outlets::{
    BoxFuture,
    delivery::Attempts,
    rows::{Change, Row, RowError as Error, RowStore as Store, Settle},
};
use psys_storage::{
    pg::{Session, Unavailable, begin, bits, connect, number},
    recovery::Ledger,
    schema,
};
use psys_types::At;
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, LazyLock, Mutex as Lock, PoisonError, Weak},
    time::SystemTime,
};
use tokio::sync::Mutex;
use tokio_postgres::{Config, GenericClient, Transaction, error::SqlState};

fn failed(error: tokio_postgres::Error) -> Error {
    match error.code() {
        // Another writer was faster. This one read too early.
        Some(&SqlState::T_R_SERIALIZATION_FAILURE | &SqlState::T_R_DEADLOCK_DETECTED) => {
            Error::Conflict
        }
        // Raised by the migrations of these tables.
        Some(code) if code.code() == "PSB01" => {
            Error::Invalid("the source of this record is withdrawn or unknown")
        }
        // The driver's text can quote a record.
        _ => unsure(error.into()),
    }
}

fn unsure(error: Unavailable) -> Error {
    Error::Unsure(error.0)
}

/// Bring the tables up to this version, in the caller's transaction.
///
/// # Errors
/// Fails if a newer version made the tables or PostgreSQL refuses.
pub async fn install(tx: &Transaction<'_>) -> Result<(), Error> {
    schema::install_backend(tx).await.map_err(refused)
}

fn refused(error: schema::Error) -> Error {
    match error {
        schema::Error::Database(error)
            if error.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE) =>
        {
            no_right()
        }
        schema::Error::Database(error) => failed(error),
        error => Error::Unsure(error.to_string()),
    }
}

fn no_right() -> Error {
    Error::Unsure(
        "this login may not use the store: its owner runs PgStore::migrate and PgStore::grant"
            .into(),
    )
}

fn nameless(name: &str) -> Result<(), Error> {
    if name.is_empty() || unknown(name) {
        return Err(Error::Invalid(
            "a store needs a name without zero characters",
        ));
    }
    Ok(())
}

async fn link(
    tx: &Transaction<'_>,
    name: &str,
    subject: Subject<'_>,
    seat: i64,
    source: &str,
) -> Result<(), Error> {
    let subject = subject.to_string();
    if unknown(&subject) || unknown(source) {
        return Err(Error::Invalid("an ID holds no zero character"));
    }
    let sql = "INSERT INTO psyche_backend.links(store,subject,seat,source)
               VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING";
    let values: [&(dyn tokio_postgres::types::ToSql + Sync); 4] = [&name, &subject, &seat, &source];
    tx.execute(sql, &values).await.map_err(failed)?;
    Ok(())
}

/// The policies show the rows of this store alone until the transaction ends.
async fn choose(tx: &Transaction<'_>, name: &str) -> Result<(), Error> {
    nameless(name)?;
    tx.execute(
        "SELECT set_config('psyche_backend.store', $1, true)",
        &[&name],
    )
    .await
    .map_err(failed)?;
    Ok(())
}

/// The first text after every text that starts with `prefix`. `None` if there
/// is no end.
fn end(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        // The range steps over the surrogates, which no text holds.
        if let Some(next) = (last..=char::MAX).nth(1) {
            chars.push(next);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

// PostgreSQL's text holds no such character, so there is no such row.
fn unknown(key: &str) -> bool {
    key.contains('\0')
}

async fn get(db: &impl GenericClient, name: &str, key: &str) -> Result<Option<Row>, Error> {
    if unknown(key) {
        return Ok(None);
    }
    let sql = "SELECT version,body FROM psyche_backend.rows WHERE store=$1 AND key=$2";
    let row = db.query_opt(sql, &[&name, &key]).await.map_err(failed)?;
    Ok(row.map(|row| Row {
        version: number(row.get(0)),
        body: row.get(1),
    }))
}

async fn scan(
    db: &impl GenericClient,
    name: &str,
    prefix: &str,
) -> Result<Vec<(String, Row)>, Error> {
    if unknown(prefix) {
        return Ok(Vec::new());
    }
    let sql = "SELECT key,version,body FROM psyche_backend.rows
               WHERE store=$1 AND key>=$2 AND ($3::text IS NULL OR key<$3) ORDER BY key";
    let rows = db.query(sql, &[&name, &prefix, &end(prefix)]).await;
    let rows = rows.map_err(failed)?.into_iter().map(|row| {
        let saved = Row {
            version: number(row.get(1)),
            body: row.get(2),
        };
        (row.get(0), saved)
    });
    Ok(rows.collect())
}

/// Write all changes. After an error the caller takes the transaction back to
/// where it was.
async fn save(tx: &Transaction<'_>, name: &str, changes: &[Change]) -> Result<(), Error> {
    let mut keys = BTreeSet::new();
    if changes.iter().any(|change| !keys.insert(&change.key)) {
        return Err(Error::Conflict);
    }
    if changes.iter().any(|change| {
        unknown(&change.key) || change.body.as_ref().is_some_and(|body| body.contains('\0'))
    }) {
        return Err(Error::Invalid("a row holds no zero character"));
    }
    // A row that has to be absent is made and taken away again. Until the commit
    // its key then belongs to this writer, which a look alone would not ensure.
    let insert = "INSERT INTO psyche_backend.rows(store,key,version,body)
        SELECT $1,key,1,coalesce(body,'') FROM unnest($2::text[],$3::bigint[],$4::text[]) new(key,expect,body)
        ON CONFLICT DO NOTHING";
    let update = "UPDATE psyche_backend.rows r SET version=r.version+1, body=new.body
        FROM unnest($2::text[],$3::bigint[],$4::text[]) new(key,expect,body)
        WHERE r.store=$1 AND r.key=new.key AND r.version=new.expect";
    let delete = "DELETE FROM psyche_backend.rows r
        USING unnest($2::text[],$3::bigint[],$4::text[]) old(key,expect,body)
        WHERE r.store=$1 AND r.key=old.key AND r.version=greatest(old.expect,1)";
    type Picks = fn(&Change) -> bool;
    let steps: [(Picks, &str); 3] = [
        (|change| change.expect == 0, insert),
        (|change| change.expect > 0 && change.body.is_some(), update),
        (|change| change.body.is_none(), delete),
    ];
    for (picks, sql) in steps {
        let own: Vec<_> = changes.iter().filter(|change| picks(change)).collect();
        if own.is_empty() {
            continue;
        }
        let keys: Vec<_> = own.iter().map(|change| change.key.as_str()).collect();
        let versions: Vec<_> = own.iter().map(|change| bits(change.expect)).collect();
        let bodies: Vec<_> = own.iter().map(|change| change.body.as_deref()).collect();
        let done = tx.execute(sql, &[&name, &keys, &versions, &bodies]).await;
        if done.map_err(failed)? != own.len() as u64 {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

/// A store with a connection of its own. Any number of programs can share it.
pub struct PgStore {
    config: Config,
    name: String,
    attempts: Option<LedgerAttempts>,
    session: Mutex<Option<Session>>,
}

impl PgStore {
    /// Install the tables or bring them up to this version, as their owner. Opening
    /// a store does the same if the login may, so one program alone needs no step
    /// of its own.
    ///
    /// # Errors
    /// Fails if a newer version made the tables or PostgreSQL refuses.
    pub async fn migrate(config: Config) -> Result<(), Error> {
        let mut session = connect(&config).await.map_err(unsure)?;
        let tx = begin(&mut session.client).await.map_err(unsure)?;
        install(&tx).await?;
        tx.commit().await.map_err(failed)
    }

    /// As the owner, let the login `role` use the store `name` and no other, with
    /// [`Self::open`] and [`TxStore`]. The role has to exist. Repeat this on a
    /// restored database, since a backup grants no access.
    ///
    /// # Errors
    /// Refuses a role that row security does not hold, such as a superuser.
    pub async fn grant(config: Config, name: &str, role: &str) -> Result<(), Error> {
        nameless(name)?;
        let mut session = connect(&config).await.map_err(unsure)?;
        let tx = begin(&mut session.client).await.map_err(unsure)?;
        schema::grant_backend(&tx, name, role)
            .await
            .map_err(refused)?;
        tx.commit().await.map_err(failed)
    }

    /// Connect to the store `name`, which keeps the rows of one product apart from
    /// those of another in the same database. Missing or older tables are brought
    /// up to this version if the login owns them.
    ///
    /// The first opening after a restore lets `restored` settle what the backup left
    /// open, in one transaction. For the parts of `psys-backend` pass its `Restored`.
    ///
    /// # Errors
    /// Fails if PostgreSQL cannot be reached, a newer version made the tables, or
    /// this login was not granted the store.
    pub async fn open(config: Config, name: &str, restored: &dyn Settle) -> Result<Self, Error> {
        Self::open_as(config, name, restored, None).await
    }

    /// As [`Self::open`], and keep every attempt of a delivery in the recovery ledger
    /// too, which a restore leaves as it is. What went out after a backup is then
    /// known once that backup is restored, and never goes out again. Every program
    /// that sends from this store has to open it like this.
    ///
    /// # Errors
    /// As there.
    pub async fn open_with_ledger(
        config: Config,
        name: &str,
        restored: &dyn Settle,
        ledger: Ledger,
    ) -> Result<Self, Error> {
        let attempts = LedgerAttempts::new(ledger, name);
        Self::open_as(config, name, restored, Some(attempts)).await
    }

    /// As [`Self::open_with_ledger`] with attempts under a name of their own. That
    /// keeps them for a store whose rows were elsewhere before.
    ///
    /// # Errors
    /// As there.
    pub async fn open_as(
        config: Config,
        name: &str,
        restored: &dyn Settle,
        attempts: Option<LedgerAttempts>,
    ) -> Result<Self, Error> {
        nameless(name)?;
        let mut session = open_session(&config, name).await?;
        if !schema::backend_ready(&session).await.map_err(refused)? {
            let tx = begin(&mut session.client).await.map_err(unsure)?;
            install(&tx).await?;
            tx.commit().await.map_err(failed)?;
        }
        // Without a grant every query would find an empty store.
        let granted = "SELECT psyche_backend.current_store(CURRENT_USER) IS NOT NULL";
        let granted = session.query_one(granted, &[]).await.map_err(failed)?;
        if !granted.get::<_, bool>(0) {
            return Err(no_right());
        }
        let tx = begin(&mut session.client).await.map_err(unsure)?;
        settle_restored(&tx, name, restored, attempts.as_ref()).await?;
        tx.commit().await.map_err(failed)?;
        Ok(Self {
            config,
            name: name.into(),
            attempts,
            session: Mutex::new(Some(session)),
        })
    }

    /// The same rows inside a transaction the product has open on this database.
    #[must_use]
    pub fn within<'a>(&'a self, tx: &'a Transaction<'a>) -> TxStore<'a> {
        TxStore {
            attempts: self.attempts.as_ref(),
            ..TxStore::new(tx, &self.name)
        }
    }

    /// Tie a record to the source that it was made from, in the seat with the number
    /// [`PostgresSeat::product_seat_id`](crate::PostgresSeat::product_seat_id). The
    /// withdrawal of the source, or of anything that it was made from, then removes
    /// the record in the same transaction, and nothing can be recorded under its ID
    /// again. What is on its way at that moment still arrives, and its receipt
    /// finds [`Error::NoSuch`].
    ///
    /// Call this before the record is made, or in one transaction with
    /// [`TxStore::made_from`], so that no crash leaves a record without its source.
    /// A record can have several sources.
    ///
    /// # Errors
    /// [`Error::Invalid`] if the source is withdrawn or the seat does not know it. Use
    /// [`PostgresSeat::register_source`](crate::PostgresSeat::register_source) first.
    pub async fn made_from(
        &self,
        subject: Subject<'_>,
        seat: i64,
        source: &str,
    ) -> Result<(), Error> {
        self.with(async |session| {
            let tx = begin(&mut session.client).await.map_err(unsure)?;
            link(&tx, &self.name, subject, seat, source).await?;
            tx.commit().await.map_err(failed)
        })
        .await
    }

    /// Bring in rows from another store in one transaction. They keep their versions,
    /// so a writer that read one of them there before it changed still ends in
    /// [`Error::Conflict`] here. A row that this store already has stays as it is.
    ///
    /// # Errors
    /// Fails if PostgreSQL does or cannot hold a row, such as one with a zero character.
    pub async fn take_over(&self, rows: &[(String, Row)]) -> Result<(), Error> {
        if rows
            .iter()
            .any(|(key, row)| unknown(key) || unknown(&row.body))
        {
            return Err(Error::Invalid("a row holds no zero character"));
        }
        let keys: Vec<_> = rows.iter().map(|(key, _)| key.as_str()).collect();
        let versions: Vec<_> = rows.iter().map(|(_, row)| bits(row.version)).collect();
        let bodies: Vec<_> = rows.iter().map(|(_, row)| row.body.as_str()).collect();
        self.with(async |session| {
            let sql = "INSERT INTO psyche_backend.rows(store,key,version,body)
                SELECT $1,* FROM unnest($2::text[],$3::bigint[],$4::text[])
                ON CONFLICT DO NOTHING";
            let tx = begin(&mut session.client).await.map_err(unsure)?;
            tx.execute(sql, &[&self.name, &keys, &versions, &bodies])
                .await
                .map_err(failed)?;
            tx.commit().await.map_err(failed)
        })
        .await
    }

    /// Run `work` on the connection. A caller that goes away in the middle leaves
    /// none behind, and the dropped one takes its transaction back.
    async fn with<T>(
        &self,
        work: impl AsyncFnOnce(&mut Session) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut slot = self.session.lock().await;
        let mut session = match slot.take() {
            Some(session) if !session.is_closed() => session,
            _ => open_session(&self.config, &self.name).await?,
        };
        let done = work(&mut session).await;
        // After an unclear result start afresh.
        if !matches!(done, Err(Error::Unsure(_))) {
            *slot = Some(session);
        }
        done
    }
}

/// A connection that only ever sees the rows of `name`.
async fn open_session(config: &Config, name: &str) -> Result<Session, Error> {
    let session = connect(config).await.map_err(unsure)?;
    session
        .execute(
            "SELECT set_config('psyche_backend.store', $1, false)",
            &[&name],
        )
        .await
        .map_err(failed)?;
    Ok(session)
}

/// Every step of this is in one transaction and nothing is sent from it, so an
/// attempt may be recorded before the commit.
struct Settling<'a>(TxStore<'a>);

impl Store for Settling<'_> {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, Error>> {
        self.0.get(key)
    }
    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, Error>> {
        self.0.scan(prefix)
    }
    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), Error>> {
        self.0.commit(changes)
    }
    fn durable(&self) -> bool {
        true
    }
    fn attempts(&self) -> Option<&dyn Attempts> {
        self.0.attempts()
    }
}

/// Whoever takes the mark settles the store once, and another program that opens it
/// waits for that.
async fn settle_restored(
    tx: &Transaction<'_>,
    name: &str,
    restored: &dyn Settle,
    attempts: Option<&LedgerAttempts>,
) -> Result<(), Error> {
    let sql = "DELETE FROM psyche_backend.restored WHERE store=$1";
    if tx.execute(sql, &[&name]).await.map_err(failed)? == 0 {
        return Ok(());
    }
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let ms = since.map_or(0, |time| time.as_millis());
    let now = At(u64::try_from(ms).unwrap_or(u64::MAX));
    let store = TxStore {
        attempts,
        ..TxStore::new(tx, name)
    };
    restored.settle(&Settling(store), now).await
}

impl Store for PgStore {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, Error>> {
        Box::pin(self.with(async |session| get(&session.client, &self.name, key).await))
    }

    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, Error>> {
        Box::pin(self.with(async |session| scan(&session.client, &self.name, prefix).await))
    }

    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(self.with(async move |session| {
            let tx = begin(&mut session.client).await.map_err(unsure)?;
            if let Err(error) = save(&tx, &self.name, &changes).await {
                tx.rollback().await.map_err(failed)?;
                return Err(error);
            }
            tx.commit().await.map_err(failed)
        }))
    }

    fn durable(&self) -> bool {
        true
    }

    fn attempts(&self) -> Option<&dyn Attempts> {
        self.attempts.as_ref().map(|log| log as &dyn Attempts)
    }
}

/// The rows of a [`PgStore`] inside the product's open transaction. Use the
/// `READ COMMITTED` level: a higher one never sees what a faster writer saved,
/// and the change then ends in [`Error::Conflict`].
///
/// A refused change takes back only itself, and the transaction goes on. If the
/// future of a change is dropped midway, roll the whole transaction back.
///
/// Calls on the stores of one transaction take turns. Run no statement of the
/// product while a change is being saved: a refused change would take that
/// statement back too.
pub struct TxStore<'a> {
    tx: &'a Transaction<'a>,
    turn: Arc<Mutex<()>>,
    name: &'a str,
    attempts: Option<&'a LedgerAttempts>,
}

/// The chosen store and the savepoint belong to the transaction, so its stores
/// share one turn. No other transaction has this address while one is borrowed.
fn turn(tx: &Transaction<'_>) -> Arc<Mutex<()>> {
    static TURNS: LazyLock<Lock<HashMap<usize, Weak<Mutex<()>>>>> = LazyLock::new(Lock::default);
    let mut turns = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
    turns.retain(|_, turn| turn.strong_count() > 0);
    let place = turns.entry(std::ptr::from_ref(tx).addr()).or_default();
    place.upgrade().unwrap_or_else(|| {
        let turn = Arc::default();
        *place = Arc::downgrade(&turn);
        turn
    })
}

impl<'a> TxStore<'a> {
    /// The tables have to exist, and the login of the transaction has to own them or
    /// to have a [grant](PgStore::grant). Open the [`PgStore`] first, which makes
    /// sure of both and settles a restored store.
    #[must_use]
    pub fn new(tx: &'a Transaction<'a>, name: &'a str) -> Self {
        Self {
            tx,
            turn: turn(tx),
            name,
            attempts: None,
        }
    }

    /// As [`PgStore::made_from`], together with the product's own change.
    ///
    /// # Errors
    /// As there. The transaction goes on.
    pub async fn made_from(
        &self,
        subject: Subject<'_>,
        seat: i64,
        source: &str,
    ) -> Result<(), Error> {
        self.change(async |tx| link(tx, self.name, subject, seat, source).await)
            .await
    }

    async fn change(
        &self,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let (_turn, tx) = (self.turn.lock().await, self.tx);
        choose(tx, self.name).await?;
        let run = |sql| tx.batch_execute(sql);
        run("SAVEPOINT psyche_backend").await.map_err(failed)?;
        let saved = work(tx).await;
        let end = if saved.is_ok() {
            "RELEASE psyche_backend"
        } else {
            "ROLLBACK TO psyche_backend; RELEASE psyche_backend"
        };
        run(end).await.map_err(failed)?;
        saved
    }
}

impl Store for TxStore<'_> {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, Error>> {
        Box::pin(async move {
            let (_turn, tx) = (self.turn.lock().await, self.tx);
            choose(tx, self.name).await?;
            get(tx, self.name, key).await
        })
    }

    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, Error>> {
        Box::pin(async move {
            let (_turn, tx) = (self.turn.lock().await, self.tx);
            choose(tx, self.name).await?;
            scan(tx, self.name, prefix).await
        })
    }

    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(self.change(async move |tx| save(tx, self.name, &changes).await))
    }

    fn durable(&self) -> bool {
        false
    }

    fn attempts(&self) -> Option<&dyn Attempts> {
        self.attempts.map(|log| log as &dyn Attempts)
    }
}

#[cfg(test)]
mod tests {
    use super::end;

    #[test]
    fn a_prefix_ends_right_after_its_last_text() {
        assert_eq!(end(""), None);
        assert_eq!(end("\u{10ffff}"), None);
        assert_eq!(end("a/").as_deref(), Some("a0"));
        assert_eq!(end("a\u{10ffff}").as_deref(), Some("b"));
        assert_eq!(end("\u{d7ff}").as_deref(), Some("\u{e000}"));
        let texts = [
            "",
            "a",
            "a/",
            "a/b",
            "a/\u{10ffff}",
            "a0",
            "b",
            "가",
            "각",
            "힣",
            "\u{e000}",
        ];
        for prefix in texts {
            let end = end(prefix);
            for text in texts {
                let inside = text >= prefix && end.as_deref().is_none_or(|end| text < end);
                assert_eq!(inside, text.starts_with(prefix), "{prefix:?} {text:?}");
            }
        }
    }
}
