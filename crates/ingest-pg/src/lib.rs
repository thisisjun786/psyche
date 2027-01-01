// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod read;
mod take;

pub use deadpool_postgres::Pool;
use psys_ingest::{
    Account, Arrival, Ask, BoxFuture, Error, MAX_ID, MessageId, Originals, Page, Query, Read, Room,
    RoomNames, Span, Taken, Version,
};
use psys_storage::{large_files::LargeFiles, schema};
use std::sync::Arc;
use tokio_postgres::{GenericClient, Transaction};

/// The originals of one person in the schema `psyche_ingest`.
pub struct PgIngest {
    pool: Pool,
    holder: String,
    files: Arc<LargeFiles>,
}

// The text of a database error can quote a message.
fn failed(error: tokio_postgres::Error) -> Error {
    let code = error.code().map_or("connection or protocol", |c| c.code());
    Error::Unsure(format!("PostgreSQL ({code})"))
}

fn refused(error: schema::Error) -> Error {
    match error {
        schema::Error::Database(error) => failed(error),
        error => Error::Unsure(error.to_string()),
    }
}

fn unreachable(_: deadpool_postgres::PoolError) -> Error {
    Error::Unsure("PostgreSQL cannot be reached".into())
}

fn number(value: u64) -> Result<i64, Error> {
    i64::try_from(value).map_err(|_| Error::Invalid("a time or size is out of range"))
}

// Only values that passed `number` are stored.
fn count(value: i64) -> u64 {
    value.unsigned_abs()
}

fn check_id(id: &str) -> Result<(), Error> {
    if id.is_empty() || id.len() > MAX_ID || id.contains('\0') {
        return Err(Error::Invalid(
            "an ID has 1 to 800 bytes and no zero character",
        ));
    }
    Ok(())
}

fn check_account(account: &Account) -> Result<(), Error> {
    check_id(&account.connector)?;
    check_id(&account.id)
}

fn check_span(span: Span) -> Result<(i64, i64), Error> {
    if span.from_ms > span.to_ms {
        return Err(Error::Invalid("a span ends before it starts"));
    }
    Ok((number(span.from_ms)?, number(span.to_ms)?))
}

impl PgIngest {
    /// As the owner of the database, install the tables or bring them up to this
    /// version. [`Self::open`] does the same if the login may.
    ///
    /// # Errors
    /// Fails if a newer version made the tables or PostgreSQL refuses.
    pub async fn migrate(pool: &Pool) -> Result<(), Error> {
        let mut db = pool.get().await.map_err(unreachable)?;
        let tx = db.transaction().await.map_err(failed)?;
        schema::install_ingest(&tx).await.map_err(refused)?;
        tx.commit().await.map_err(failed)
    }

    /// As the owner, let the login `role` use the originals of `holder`, beside those
    /// of anyone it was granted before, and of nobody else. Give each person a login
    /// of their own to keep them apart. Repeat this on a restored database.
    ///
    /// # Errors
    /// Refuses a role that row security does not hold, such as a superuser.
    pub async fn grant(pool: &Pool, holder: &str, role: &str) -> Result<(), Error> {
        check_id(holder)?;
        let mut db = pool.get().await.map_err(unreachable)?;
        let tx = db.transaction().await.map_err(failed)?;
        schema::grant_ingest(&tx, holder, role)
            .await
            .map_err(refused)?;
        tx.commit().await.map_err(failed)
    }

    /// The originals of `holder`, a name that the host gives a person. `files` takes
    /// the attachments.
    ///
    /// # Errors
    /// Fails if PostgreSQL cannot be reached, a newer version made the tables, or
    /// this login may not read for this person.
    pub async fn open(pool: Pool, holder: &str, files: Arc<LargeFiles>) -> Result<Self, Error> {
        check_id(holder)?;
        // One connection at a time, since the pool may hold only one.
        let mut db = pool.get().await.map_err(unreachable)?;
        if !schema::ingest_ready(&db).await.map_err(refused)? {
            drop(db);
            Self::migrate(&pool).await?;
            db = pool.get().await.map_err(unreachable)?;
        }
        // Without a grant every query would find an empty store.
        let sql = "SELECT pg_has_role(CURRENT_USER,c.relowner,'USAGE')
                       OR psyche_ingest.allowed(CURRENT_USER,$1)
                   FROM pg_catalog.pg_class c WHERE c.oid='psyche_ingest.accounts'::regclass";
        let allowed = db.query_one(sql, &[&holder]).await.map_err(failed)?;
        if !allowed.get::<_, bool>(0) {
            return Err(Error::Invalid(
                "this login may not use these originals: the owner runs PgIngest::grant",
            ));
        }
        drop(db);
        Ok(Self {
            pool,
            holder: holder.into(),
            files,
        })
    }

    async fn db(&self) -> Result<deadpool_postgres::Object, Error> {
        self.pool.get().await.map_err(unreachable)
    }

    /// The account row, locked until the transaction ends. Every change of an
    /// account's messages takes this lock first.
    async fn lock(
        &self,
        tx: &Transaction<'_>,
        account: &Account,
    ) -> Result<(i64, Option<String>), Error> {
        let values: [&(dyn tokio_postgres::types::ToSql + Sync); 3] =
            [&self.holder, &account.connector, &account.id];
        let insert = "INSERT INTO psyche_ingest.accounts(holder,connector,account)
            SELECT $1,$2,$3 WHERE NOT EXISTS (SELECT FROM psyche_ingest.accounts
                WHERE holder=$1 AND connector=$2 AND account=$3) ON CONFLICT DO NOTHING";
        tx.execute(insert, &values).await.map_err(failed)?;
        let select = "SELECT id,cursor FROM psyche_ingest.accounts
            WHERE holder=$1 AND connector=$2 AND account=$3 FOR UPDATE";
        let row = tx.query_one(select, &values).await.map_err(failed)?;
        Ok((row.get(0), row.get(1)))
    }

    async fn set_excluded(&self, room: &Room, excluded: bool) -> Result<(), Error> {
        check_account(&room.account)?;
        check_id(&room.id)?;
        let mut db = self.db().await?;
        let tx = db.transaction().await.map_err(failed)?;
        let (account, _) = self.lock(&tx, &room.account).await?;
        let sql = "INSERT INTO psyche_ingest.rooms(account,room,excluded) VALUES ($1,$2,$3)
            ON CONFLICT (account,room) DO UPDATE SET excluded=excluded.excluded";
        tx.execute(sql, &[&account, &room.id, &excluded])
            .await
            .map_err(failed)?;
        tx.commit().await.map_err(failed)
    }

    async fn excluded_rooms(
        &self,
        db: &impl GenericClient,
        account: &Account,
    ) -> Result<Vec<String>, Error> {
        check_account(account)?;
        let sql = "SELECT r.room FROM psyche_ingest.rooms r
            JOIN psyche_ingest.accounts a ON a.id=r.account
            WHERE a.holder=$1 AND a.connector=$2 AND a.account=$3 AND r.excluded
            ORDER BY r.room COLLATE \"C\"";
        let rows = db
            .query(sql, &[&self.holder, &account.connector, &account.id])
            .await
            .map_err(failed)?;
        Ok(rows.iter().map(|row| row.get(0)).collect())
    }

    async fn remove(&self, messages: &[MessageId]) -> Result<u64, Error> {
        let ids: Vec<i64> = messages.iter().map(|id| id.0).collect();
        let mut db = self.db().await?;
        let tx = db.transaction().await.map_err(failed)?;
        let lock = "SELECT FROM psyche_ingest.accounts a WHERE a.holder=$1 AND a.id IN
            (SELECT r.account FROM psyche_ingest.messages m
             JOIN psyche_ingest.rooms r ON r.id=m.room WHERE m.id=ANY($2))
            ORDER BY a.id FOR UPDATE";
        tx.query(lock, &[&self.holder, &ids])
            .await
            .map_err(failed)?;
        let own = "SELECT m.id FROM psyche_ingest.messages m
            JOIN psyche_ingest.rooms r ON r.id=m.room
            JOIN psyche_ingest.accounts a ON a.id=r.account
            WHERE a.holder=$1 AND m.id=ANY($2)";
        let own = tx.query(own, &[&self.holder, &ids]).await.map_err(failed)?;
        let own: Vec<i64> = own.iter().map(|row| row.get(0)).collect();
        for (table, column) in [
            ("attachments", "message"),
            ("versions", "message"),
            ("messages", "id"),
        ] {
            let sql = format!("DELETE FROM psyche_ingest.{table} WHERE {column}=ANY($1)");
            tx.execute(&*sql, &[&own]).await.map_err(failed)?;
        }
        tx.commit().await.map_err(failed)?;
        Ok(own.len() as u64)
    }
}

impl Originals for PgIngest {
    fn cursor<'a>(&'a self, account: &'a Account) -> BoxFuture<'a, Result<Option<String>, Error>> {
        Box::pin(async move {
            check_account(account)?;
            let sql = "SELECT cursor FROM psyche_ingest.accounts
                WHERE holder=$1 AND connector=$2 AND account=$3";
            let db = self.db().await?;
            let row = db
                .query_opt(sql, &[&self.holder, &account.connector, &account.id])
                .await
                .map_err(failed)?;
            Ok(row.and_then(|row| row.get(0)))
        })
    }

    fn take<'a>(
        &'a self,
        account: &'a Account,
        ask: &'a Ask,
        read: &'a Read,
        now_ms: u64,
    ) -> BoxFuture<'a, Result<Taken, Error>> {
        Box::pin(self.keep(account, ask, read, now_ms))
    }

    fn exclude<'a>(&'a self, room: &'a Room, excluded: bool) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(self.set_excluded(room, excluded))
    }

    fn excluded<'a>(&'a self, account: &'a Account) -> BoxFuture<'a, Result<Vec<String>, Error>> {
        Box::pin(async move {
            let db = self.db().await?;
            self.excluded_rooms(&**db, account).await
        })
    }

    fn accounts(&self) -> BoxFuture<'_, Result<Vec<Account>, Error>> {
        Box::pin(async {
            let sql = "SELECT connector,account FROM psyche_ingest.accounts WHERE holder=$1
                       ORDER BY connector,account";
            let db = self.db().await?;
            let rows = db.query(sql, &[&self.holder]).await.map_err(failed)?;
            let accounts = rows.iter().map(|row| Account {
                connector: row.get(0),
                id: row.get(1),
            });
            Ok(accounts.collect())
        })
    }

    fn rooms<'a>(&'a self, account: &'a Account) -> BoxFuture<'a, Result<RoomNames, Error>> {
        Box::pin(self.list_rooms(account))
    }

    fn coverage<'a>(&'a self, room: &'a Room) -> BoxFuture<'a, Result<Vec<Span>, Error>> {
        Box::pin(self.covered(room))
    }

    fn read<'a>(&'a self, query: &'a Query) -> BoxFuture<'a, Result<Page, Error>> {
        Box::pin(self.page(query))
    }

    fn history(&self, message: MessageId) -> BoxFuture<'_, Result<Vec<Version>, Error>> {
        Box::pin(self.versions(message))
    }

    fn arrived(&self, after: u64, limit: u32) -> BoxFuture<'_, Result<Vec<Arrival>, Error>> {
        Box::pin(self.news(after, limit))
    }

    fn delete<'a>(&'a self, messages: &'a [MessageId]) -> BoxFuture<'a, Result<u64, Error>> {
        Box::pin(self.remove(messages))
    }
}
