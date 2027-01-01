// SPDX-License-Identifier: AGPL-3.0-only
//! The records of [`psys_backend`] in PostgreSQL, next to the product's own.
//!
//! - [`PgStore`] has a connection of its own. Every commit is on disk when it
//!   returns, so deliveries can be sent through it.
//! - [`TxStore`] writes in a transaction that the product has open. A schedule or
//!   a message then stands exactly if the product's own rows do. It is not
//!   durable before that commit, and nothing is sent through it.
//!
//! Both read and write the same rows under the same name. A backup leaves them
//! out, because a restored delivery would go out for a second time.
use super::{Session, begin, bits, connect, number};
use psys_backend::{
    Error,
    store::{Change, Row, Store},
};
use psys_outlets::BoxFuture;
use psys_storage::schema;
use std::collections::BTreeSet;
use tokio::sync::Mutex;
use tokio_postgres::{Config, GenericClient, Transaction, error::SqlState};

fn failed(error: tokio_postgres::Error) -> Error {
    match error.code() {
        // Another writer was faster. This one read too early.
        Some(&SqlState::T_R_SERIALIZATION_FAILURE | &SqlState::T_R_DEADLOCK_DETECTED) => {
            Error::Conflict
        }
        // The driver's text can quote a record.
        _ => Error::Unsure(super::db(error).0),
    }
}

fn unsure(error: psys_types::Unsure) -> Error {
    Error::Unsure(error.0)
}

/// Bring the tables up to this version, in the caller's transaction.
///
/// # Errors
/// Fails if a newer version made the tables or PostgreSQL refuses.
pub async fn install(tx: &Transaction<'_>) -> Result<(), Error> {
    schema::install_backend(tx)
        .await
        .map_err(|error| match error {
            schema::Error::Database(error) => failed(error),
            error => Error::Unsure(error.to_string()),
        })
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
    let insert = "INSERT INTO psyche_backend.rows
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
    session: Mutex<Option<Session>>,
}

impl PgStore {
    /// Connect and bring the tables up to this version. `name` keeps the rows of
    /// one product apart from those of another in the same database.
    ///
    /// # Errors
    /// Fails if PostgreSQL cannot be reached or a newer version made the tables.
    pub async fn open(config: Config, name: &str) -> Result<Self, Error> {
        let mut session = connect(&config).await.map_err(unsure)?;
        let tx = begin(&mut session.client).await.map_err(unsure)?;
        install(&tx).await?;
        tx.commit().await.map_err(failed)?;
        Ok(Self {
            config,
            name: name.into(),
            session: Mutex::new(Some(session)),
        })
    }

    /// The same rows inside a transaction the product has open on this database.
    #[must_use]
    pub fn within<'a>(&'a self, tx: &'a Transaction<'a>) -> TxStore<'a> {
        TxStore::new(tx, &self.name)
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
            _ => connect(&self.config).await.map_err(unsure)?,
        };
        let done = work(&mut session).await;
        // After an unclear result start afresh.
        if !matches!(done, Err(Error::Unsure(_))) {
            *slot = Some(session);
        }
        done
    }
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
}

/// The rows of a [`PgStore`] inside the product's open transaction. Use the
/// `READ COMMITTED` level: a higher one never sees what a faster writer saved,
/// and the change then ends in [`Error::Conflict`].
///
/// A refused change takes back only itself, and the transaction goes on. If the
/// future of a change is dropped midway, roll the whole transaction back.
///
/// Calls on one store take turns. Use one store for each transaction, and run no
/// statement of the product while a change is being saved: a refused change would
/// take that statement back too.
pub struct TxStore<'a> {
    tx: Mutex<&'a Transaction<'a>>,
    name: &'a str,
}

impl<'a> TxStore<'a> {
    /// The tables have to exist. [`PgStore::open`] or [`install`] makes them.
    #[must_use]
    pub fn new(tx: &'a Transaction<'a>, name: &'a str) -> Self {
        Self {
            tx: Mutex::new(tx),
            name,
        }
    }
}

impl Store for TxStore<'_> {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, Error>> {
        Box::pin(async move { get(*self.tx.lock().await, self.name, key).await })
    }

    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, Error>> {
        Box::pin(async move { scan(*self.tx.lock().await, self.name, prefix).await })
    }

    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            let tx = self.tx.lock().await;
            let run = |sql| tx.batch_execute(sql);
            run("SAVEPOINT psyche_backend").await.map_err(failed)?;
            let saved = save(&tx, self.name, &changes).await;
            let end = if saved.is_ok() {
                "RELEASE psyche_backend"
            } else {
                "ROLLBACK TO psyche_backend; RELEASE psyche_backend"
            };
            run(end).await.map_err(failed)?;
            saved
        })
    }

    fn durable(&self) -> bool {
        false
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
